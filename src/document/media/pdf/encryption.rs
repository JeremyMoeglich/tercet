//! Opens a PDF with an empty password if it has one, and else with those that
//! the reader has entered.
use crate::pages::secret::{Attempt, Closed, Locked, Passwords};
use anyhow::Result;
use hayro_svg::hayro_syntax::{
    DecryptionError, LoadPdfError, Pdf,
    object::{Dict, Name, dict::keys},
    reader::{Reader, ReaderContext, ReaderExt},
};
use memchr::memmem;
use std::sync::Arc;

pub(super) fn open(data: Vec<u8>, passwords: &Passwords) -> Result<Pdf> {
    let data = Arc::new(data);
    let error = match Pdf::new(data.clone()) {
        Ok(pdf) => return Ok(pdf),
        Err(error) => error,
    };
    let encryption = Encryption::of(&data);
    let closed = |what: String, why| Err(Closed { what, why }.into());
    match (error, &encryption) {
        (LoadPdfError::Decryption(DecryptionError::PasswordProtected), _) => (),
        (_, Some(found)) if let Some(what) = &found.closed => {
            return closed(
                what.clone(),
                "Tercet can only open PDFs that take a password",
            );
        }
        (LoadPdfError::Decryption(DecryptionError::UnsupportedAlgorithm), Some(found)) => {
            let what = format!("Encrypted with {}", found.cipher);
            return closed(what, "Tercet can’t decrypt this");
        }
        // Its table of objects is damaged, and a search for them only finds
        // those that aren't encrypted.
        (LoadPdfError::Invalid, Some(_)) => (),
        _ => return Err(error.into()),
    }
    let locked = Locked::with(encryption.map(|found| found.cipher), None);
    passwords.open(locked, |password| {
        Ok(match Pdf::new_with_password(data.clone(), password) {
            Ok(pdf) => Attempt::Opened(pdf),
            Err(LoadPdfError::Decryption(DecryptionError::PasswordProtected)) => Attempt::Wrong,
            Err(error) => Attempt::Doubtful(error.into()),
        })
    })
}

/// What the file says about it, which is never encrypted itself.
struct Encryption {
    cipher: String,
    /// What it takes instead of a password.
    closed: Option<String>,
}

impl Encryption {
    fn of(data: &[u8]) -> Option<Self> {
        let dict = dictionary(data)?;
        let name = |dict: &Dict, key: &[u8]| {
            let name = dict.get::<Name>(key)?;
            Some(String::from_utf8_lossy(&name).into_owned())
        };
        let filter = name(&dict, keys::FILTER)?;
        let version = dict.get::<u8>(keys::V).unwrap_or(0);
        let bits = |default| dict.get::<u16>(keys::LENGTH).unwrap_or(default);
        let cipher = match version {
            1 => "RC4 (40 bit)".into(),
            2 | 3 => format!("RC4 ({} bit)", bits(40)),
            4.. => {
                let method = || {
                    let used = dict.get::<Name>(keys::STM_F)?;
                    let filters = dict.get::<Dict>(keys::CF)?;
                    name(&filters.get::<Dict>(&*used)?, keys::CFM)
                };
                match method().as_deref() {
                    Some("V2") => format!("RC4 ({} bit)", bits(128)),
                    Some("AESV2") => "AES-128".into(),
                    Some("AESV3") => "AES-256".into(),
                    Some(other) => format!("{other} (version {version})"),
                    None => format!("version {version} of PDF encryption"),
                }
            }
            0 => "a method of its own".into(),
        };
        let certificates = || {
            let kind = name(&dict, keys::SUB_FILTER).unwrap_or_default();
            filter == "Adobe.PubSec" || kind.starts_with("adbe.pkcs7.")
        };
        let closed = match filter.as_str() {
            "Standard" => None,
            _ if certificates() => Some("Encrypted for the owners of certificates".into()),
            _ => Some(format!("Encrypted by {filter}")),
        };
        Some(Self { cipher, closed })
    }
}

// The last trailer counts. It holds the dictionary or its number.
fn dictionary(data: &[u8]) -> Option<Dict<'_>> {
    const KEY: &[u8] = b"/Encrypt";
    let places = memmem::rfind_iter(data, KEY);
    places
        .map(|at| data[at + KEY.len()..].trim_ascii_start())
        .find_map(|rest| {
            if rest.starts_with(b"<<") {
                return parse(rest);
            }
            let mut words = rest
                .split(u8::is_ascii_whitespace)
                .filter(|w| !w.is_empty());
            let mut number = || str::from_utf8(words.next()?).ok()?.parse::<u32>().ok();
            let object = format!("{} {} obj", number()?, number()?);
            memmem::rfind_iter(data, &object)
                .filter(|&at| at.checked_sub(1).is_none_or(|i| !data[i].is_ascii_digit()))
                .find_map(|at| parse(data[at + object.len()..].trim_ascii_start()))
        })
}

fn parse(data: &[u8]) -> Option<Dict<'_>> {
    Reader::new(data).read_with_context(&ReaderContext::dummy())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Only the page is missing its text, which would be encrypted.
    fn file(dictionary: &str) -> Vec<u8> {
        format!(
            "%PDF-1.6\n\
             1 0 obj <</Pages 2 0 R/Type/Catalog>> endobj\n\
             2 0 obj <</Count 1/Kids[3 0 R]/Type/Pages>> endobj\n\
             3 0 obj <</MediaBox[0 0 30 20]/Parent 2 0 R/Type/Page>> endobj\n\
             14 0 obj <</Filter/Other>> endobj\n\
             4 0 obj <<{dictionary}>> endobj\n\
             trailer <</Root 1 0 R/Size 5/ID[<31415926535897932384626433832795>\
             <31415926535897932384626433832795>]/Encrypt 4 0 R>>\n"
        )
        .into_bytes()
    }

    #[test]
    fn a_password_opens_it_and_anything_else_is_named() {
        // Written by qpdf, for the reader “a” and the owner “b”.
        let protected = file(
            "/CF<</StdCF<</AuthEvent/DocOpen/CFM/AESV2/Length 16>>>>\
             /Filter/Standard/Length 128/P -4/R 4/V 4/StmF/StdCF/StrF/StdCF\
             /O<55127418c9ebc20453257b375a0ef69e314a673f6228d5c4dd316749e26de72c>\
             /U<d47137dc76cf7f7eb521e30e7b1cef4f0021446990b9e4114071a4d9104984c1>",
        );
        let passwords = Passwords::default();
        let locked = |passwords: &Passwords| {
            let error = open(protected.clone(), passwords).err().unwrap();
            error.downcast::<Locked>().unwrap()
        };
        let first = locked(&passwords);
        assert_eq!(first.to_string(), "Encrypted with AES-128");
        assert_eq!(first.problem, None);
        passwords.enter("c".into());
        assert!(locked(&passwords).problem.is_some());
        for password in ["a", "b"] {
            let passwords = Passwords::default();
            passwords.enter(password.into());
            let pdf = open(protected.clone(), &passwords).unwrap();
            assert_eq!(pdf.pages().len(), 1, "{password}");
        }

        let certificates = file("/Filter/Adobe.PubSec/SubFilter/adbe.pkcs7.s5/V 4");
        let error = open(certificates, &passwords).err().unwrap();
        let closed = error.downcast::<Closed>().unwrap();
        assert_eq!(closed.what, "Encrypted for the owners of certificates");
        let error = open(b"%PDF-1.6\n/Encrypted".to_vec(), &passwords).err();
        assert!(error.unwrap().is::<LoadPdfError>());
    }
}
