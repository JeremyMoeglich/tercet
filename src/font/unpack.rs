//! Recognizes fonts and takes them out of the packaging for the web.
use anyhow::{Context, Result, anyhow, bail, ensure};
use std::io::Read;

// What wuff takes a WOFF2 file up to. The others get no more.
const LIMIT: u64 = 128 << 20;

fn be16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(*b.get(at..)?.first_chunk()?))
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(*b.get(at..)?.first_chunk()?))
}

fn is_sfnt(version: &[u8]) -> bool {
    matches!(version, [0, 1, 0, 0] | b"OTTO" | b"true")
}

/// The usual extension of a font that starts like this. The signatures are
/// short, and some are words, so what follows has to fit as well.
pub fn extension(b: &[u8]) -> Option<&'static str> {
    let signature = b.get(..4)?;
    let flavor = b.get(4..8)?;
    let web = is_sfnt(flavor) || flavor == b"ttcf";
    match signature {
        b"wOFF" if web && be16(b, 14)? == 0 => Some("woff"),
        b"wOF2" if web && be16(b, 14)? == 0 => Some("woff2"),
        b"ttcf" if matches!(be32(b, 4)?, 0x10000 | 0x20000) && be32(b, 8)? > 0 => Some("ttc"),
        _ if is_sfnt(signature) => {
            let tables = 1..=256;
            let tag = b.get(12..16)?;
            let named = tag.iter().all(|c| matches!(c, b' '..=b'~'));
            let found = tables.contains(&be16(b, 4)?) && named;
            found.then_some(if signature == b"OTTO" { "otf" } else { "ttf" })
        }
        _ => None,
    }
}

/// The font as it is installed.
pub fn unpack(data: Vec<u8>) -> Result<Vec<u8>> {
    match extension(&data) {
        Some("woff") => woff(&data),
        Some("woff2") => woff2(&data),
        Some(_) => Ok(data),
        None => bail!(
            "It doesn't start like a font. TrueType, OpenType, collections of them, WOFF and WOFF2 can be shown"
        ),
    }
}

fn woff(data: &[u8]) -> Result<Vec<u8>> {
    let mut problem = None;
    let mut total = 0;
    let mut inflate = |packed: &[u8], size: usize| {
        total += size as u64;
        let read = || {
            ensure!(total <= LIMIT, "Its tables are larger than 128 MiB");
            read(flate2::read::ZlibDecoder::new(packed), size)
        };
        read().map_err(|error| {
            let said = format!("{error:#}");
            problem = Some(error.context("Cannot decompress a table of this WOFF file"));
            said.into()
        })
    };
    let font = wuff::decompress_woff1_with_custom_z(data, &mut inflate);
    font.map_err(|error| {
        problem.unwrap_or_else(|| {
            anyhow!(error).context(
                "The header or the list of tables of this WOFF file is damaged, or it isn't as long as it says",
            )
        })
    })
}

fn woff2(data: &[u8]) -> Result<Vec<u8>> {
    let mut problem = None;
    let mut decompressed = false;
    let mut inflate = |packed: &[u8], size: usize| match read(
        brotli_decompressor::Decompressor::new(packed, 1 << 16),
        size,
    ) {
        Ok(tables) => {
            decompressed = true;
            Ok(tables)
        }
        Err(error) => {
            let said = format!("{error:#}");
            problem = Some(error.context("Cannot decompress the tables of this WOFF2 file"));
            Err(said.into())
        }
    };
    let font = wuff::decompress_woff2_with_custom_brotli(data, &mut inflate);
    // The library says no more than that it failed, so at least say where.
    font.map_err(|error| {
        problem.unwrap_or_else(|| {
            anyhow!(error).context(if decompressed {
                "The tables of this WOFF2 file are damaged. Its glyf, loca, hhea and hmtx can't be put together"
            } else {
                "The header or the list of tables of this WOFF2 file is damaged, or it isn't as long as it says, or its tables are larger than 128 MiB or a hundred times the file"
            })
        })
    })
}

// One byte more would be too much, and tells that there is more.
fn read(packed: impl Read, size: usize) -> Result<Vec<u8>> {
    let mut out = vec![];
    packed.take(size as u64 + 1).read_to_end(&mut out)?;
    let length = out.len();
    if length > size {
        bail!("There is more than the {size} bytes it is meant to have");
    }
    (length == size)
        .then_some(out)
        .with_context(|| format!("It ends after {length} of {size} bytes"))
}
