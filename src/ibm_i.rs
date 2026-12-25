//! What a line declares in RPG, CL and DDS, the languages of IBM i. A search
//! sees one line at a time, so a line has to tell by itself. Only the list of
//! symbols and a jump within one file know the lines around it.
use crate::language::Language;
use regex::Regex;
use std::{ops::Range, sync::LazyLock};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Procedure,
    Subroutine,
    Structure,
    Enum,
    Prototype,
    Record,
    // The others mean nothing outside of their program.
    Value,
    Field,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Self::Procedure => "procedure",
            Self::Subroutine => "subroutine",
            Self::Structure => "data structure",
            Self::Enum => "enum",
            Self::Prototype => "prototype",
            Self::Record => "record",
            Self::Value => "variable",
            Self::Field => "field",
        }
    }

    /// Has a place in the list of symbols and is found by its name alone.
    pub fn listed(self) -> bool {
        !matches!(self, Self::Value | Self::Field)
    }
}

enum Line {
    Declares(Kind, Range<usize>),
    /// Begins the parameters of a procedure, whose name is above.
    Interface,
    EndProcedure,
}

/// The name that a line declares.
pub fn declared(language: Language, line: &str) -> Option<(Kind, Range<usize>)> {
    match read(language, line, None)? {
        Line::Declares(kind, name) => Some((kind, name)),
        _ => None,
    }
}

fn read(language: Language, line: &str, next: Option<&str>) -> Option<Line> {
    match language {
        Language::RPG => rpg(line, next),
        Language::CL => cl(line),
        Language::DDS => dds(line),
        _ => None,
    }
}

pub struct Symbol {
    pub kind: Kind,
    pub line: usize,
    pub name: Range<usize>,
    /// Where the procedure around it begins.
    within: Option<usize>,
    end: usize,
}

pub fn symbols(language: Language, lines: &[&str]) -> Vec<Symbol> {
    let mut found: Vec<Symbol> = vec![];
    let mut procedure = None;
    let mut prototype = false;
    for (n, line) in lines.iter().enumerate() {
        // The contents of arrays come last.
        if language == Language::RPG
            && let Some(rest) = line.strip_prefix("**")
            && !rest.starts_with('*')
            && !rest.to_ascii_uppercase().starts_with("FREE")
        {
            break;
        }
        let next = lines.get(n + 1).copied().unwrap_or_default();
        match read(language, line, Some(next)) {
            // Nothing refers to the parameters of a prototype.
            Some(Line::Declares(Kind::Field, _)) if prototype => {}
            Some(Line::Declares(kind, name)) => {
                prototype = kind == Kind::Prototype;
                if kind == Kind::Procedure {
                    procedure = Some(found.len());
                }
                let within = procedure.filter(|_| kind != Kind::Procedure);
                found.push(Symbol {
                    kind,
                    line: n,
                    name,
                    within: within.map(|i| found[i].line),
                    end: lines.len(),
                });
            }
            Some(Line::Interface) => prototype = false,
            Some(Line::EndProcedure) => {
                if let Some(i) = procedure.take() {
                    found[i].end = n;
                }
            }
            None => {}
        }
    }
    found
}

/// Where a file declares what a name on this line means. Empty if that is up
/// to other files. A prototype alone only repeats what another one declares.
pub fn resolve(language: Language, text: &str, name: &str, line: usize) -> Vec<Symbol> {
    let lines: Vec<_> = text.lines().collect();
    let mut found = symbols(language, &lines);
    let around = |s: &&Symbol| s.kind == Kind::Procedure && (s.line..=s.end).contains(&line);
    let here = found.iter().find(around).map(|s| s.line);
    found.retain(|s| same(&lines[s.line][s.name.clone()], name) && s.kind != Kind::Prototype);
    // A name inside the procedure hides the one outside.
    let hidden = here.is_some() && found.iter().any(|s| s.within == here);
    found.retain(|s| s.within == here.filter(|_| hidden));
    // A calculation can give the length of a variable once more.
    let mut variable = false;
    found.retain(|s| s.kind != Kind::Value || !std::mem::replace(&mut variable, true));
    found
}

/// The files that a program copies in and those it opens, by their names
/// without folder and extension.
pub fn files(text: &str) -> [Vec<String>; 2] {
    static NAMES: LazyLock<Regex> = LazyLock::new(|| {
        let name = r#"['"]?(?:[^\s'"()]*[/,])?([^\s*'"()./,;]+)"#;
        let pattern = format!(
            r"(?im)^.{{0,6}} */(?:copy|include) +{name}|^(?:.{{5}}F|.{{0,6}} *dcl-f +| *DCLF +(?:FILE *\( *)?){name}"
        );
        Regex::new(&pattern).unwrap()
    });
    [1, 2].map(|group| {
        let names = NAMES.captures_iter(text).filter_map(|c| c.get(group));
        names.map(|name| name.as_str().to_owned()).collect()
    })
}

/// Whether a path has one of these names. A test can have its own copy of a
/// file, as in `orders.SCREEN.dds`.
pub fn is_named(path: &str, names: &[String]) -> bool {
    let file = path.rsplit('/').next().unwrap_or(path);
    let mut parts = file.split('.');
    parts.any(|part| names.iter().any(|name| same(name, part)))
}

pub fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || a.to_uppercase() == b.to_uppercase()
}

/// What shares its columns with this byte, as they can follow each other
/// without a space: `PgetCust` or, in RPG III, `MOVELTOTAL`.
pub fn cell(language: Language, line: &str, byte: usize) -> Range<usize> {
    let at = Columns(line);
    if language == Language::RPG && at.old_calculation() {
        let cells = [(18, 27), (28, 32), (33, 42), (43, 48)].map(|(a, b)| at.range(a, b));
        if let Some(cell) = cells.into_iter().find(|cell| cell.contains(&byte)) {
            return cell;
        }
    }
    match declared(language, line) {
        Some((_, name)) if byte < name.start => 0..name.start,
        Some((_, name)) if byte > name.end => name.end..line.len(),
        Some((_, name)) => name,
        None => 0..line.len(),
    }
}

/// Columns count from 1, as in the manuals.
struct Columns<'a>(&'a str);

impl<'a> Columns<'a> {
    fn range(&self, from: usize, to: usize) -> Range<usize> {
        let byte = |n| {
            if self.0.is_ascii() {
                return self.0.len().min(n);
            }
            (self.0.char_indices().nth(n)).map_or(self.0.len(), |(i, _)| i)
        };
        byte(from - 1)..byte(to)
    }

    fn text(&self, from: usize, to: usize) -> &'a str {
        &self.0[self.range(from, to)]
    }

    fn only(&self, from: usize, to: usize, chars: &str) -> bool {
        let known = |c: char| c == ' ' || chars.contains(c.to_ascii_uppercase());
        self.text(from, to).chars().all(known)
    }

    fn blank(&self, from: usize, to: usize) -> bool {
        self.only(from, to, "")
    }

    /// The name that fills these columns by itself.
    fn name(&self, from: usize, to: usize) -> Option<Range<usize>> {
        let range = self.range(from, to);
        let text = &self.0[range.clone()];
        let start = range.start + text.len() - text.trim_start().len();
        let name = start..start + text.trim().len();
        is_name(&self.0[name.clone()]).then_some(name)
    }

    // Before RPG IV, which has its operations from column 26.
    fn old_calculation(&self) -> bool {
        self.only(6, 6, "C")
            && self.blank(26, 27)
            && self.text(28, 28).starts_with(char::is_alphabetic)
    }
}

fn is_name(text: &str) -> bool {
    text.starts_with(|c: char| Language::RPG.name_char(c) && !c.is_numeric())
        && text.chars().all(|c| Language::RPG.name_char(c))
}

fn dds(line: &str) -> Option<Line> {
    let at = Columns(line);
    let kind = match at.text(17, 17) {
        "R" | "r" => Kind::Record,
        " " => Kind::Field,
        _ => return None,
    };
    let starts = at.only(6, 6, "A") && !at.text(7, 7).starts_with('*');
    let name = at.name(19, 28).filter(|_| starts && at.blank(18, 18))?;
    Some(Line::Declares(kind, name))
}

fn cl(line: &str) -> Option<Line> {
    static DECLARES: LazyLock<Regex> = LazyLock::new(|| {
        let name = r"[\p{L}_#@$£§][\p{L}\d_#@$£§]*";
        let pattern = format!(
            r"(?ix)^\s*(?: ({name}): | (?:{name}:\s*)? (?:
                DCL\s+(?:VAR\s*\(\s*)?&({name}) | SUBR\s+(?:SUBR\s*\(\s*)?({name}) ))"
        );
        // A # would begin a comment in this mode.
        Regex::new(&pattern.replace('#', r"\#")).unwrap()
    });
    let names = DECLARES.captures(line)?;
    let kinds = [Kind::Value, Kind::Value, Kind::Subroutine];
    let declares = |(i, kind)| Some(Line::Declares(kind, names.get(i + 1)?.range()));
    kinds.into_iter().enumerate().find_map(declares)
}

fn rpg(line: &str, next: Option<&str>) -> Option<Line> {
    if line.trim_start().starts_with("//") {
        return None;
    }
    let at = Columns(line);
    let fixed = match at.text(6, 6).to_ascii_uppercase().as_str() {
        "P" | "D" => definition(line, next),
        "C" => calculation(&at),
        "F" => file(&at),
        "I" => input(&at),
        // An array, in RPG III.
        "E" if at.blank(7, 10) && !at.blank(36, 39) && at.only(33, 39, "0123456789") => {
            value(at.name(27, 32))
        }
        _ => None,
    };
    fixed.or_else(|| free(line))
}

fn value(name: Option<Range<usize>>) -> Option<Line> {
    Some(Line::Declares(Kind::Value, name?))
}

// Lines that begin with P and D. A long name ends in ... and leaves the rest
// of its line to the next one. Without that, take it for what most of them
// are.
fn definition(line: &str, next: Option<&str>) -> Option<Line> {
    let at = Columns(line);
    let rest = &line[at.range(7, 7).start..];
    let long = rest.trim().split_once("...").map(|(name, _)| name);
    let (name, at) = match long.filter(|name| is_name(name)) {
        Some(name) => {
            let start = line.len() - rest.trim_start().len();
            let name = start..start + name.len();
            let Some(next) = next else {
                let procedure = at.only(6, 6, "P");
                let kind = if procedure {
                    Kind::Procedure
                } else {
                    Kind::Prototype
                };
                return Some(Line::Declares(kind, name));
            };
            (Some(name), Columns(next))
        }
        None => (at.name(7, 21), at),
    };
    let word = at.text(24, 25).to_ascii_uppercase();
    if at.only(6, 6, "P") {
        return match word.trim_end() {
            "B" => Some(Line::Declares(Kind::Procedure, name?)),
            "E" => Some(Line::EndProcedure),
            _ => None,
        };
    }
    let kind = match word.trim_end() {
        "PI" => return Some(Line::Interface),
        "PR" => Kind::Prototype,
        "DS" => Kind::Structure,
        "S" | "C" => Kind::Value,
        // Free-form statements can begin in the same column.
        "" if at.only(22, 22, "E") && at.only(23, 23, "SU") && at.blank(43, 43) => Kind::Field,
        _ => return None,
    };
    Some(Line::Declares(kind, name?))
}

fn calculation(at: &Columns) -> Option<Line> {
    let old = at.old_calculation();
    let (factor, operation, result, length) = if old {
        ((18, 27), (28, 32), (43, 48), (49, 51))
    } else {
        ((12, 25), (26, 35), (50, 63), (64, 68))
    };
    match at
        .text(operation.0, operation.1)
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "BEGSR" => {
            return Some(Line::Declares(
                Kind::Subroutine,
                at.name(factor.0, factor.1)?,
            ));
        }
        "TAG" | "KLIST" | "PLIST" => return value(at.name(factor.0, factor.1)),
        "DEFN" | "DEFINE" if at.text(factor.0, factor.1).trim() == "*LIKE" => {
            return value(at.name(result.0, result.1));
        }
        _ => {}
    }
    // Any operation can declare its result by giving it a length.
    let digits = at.text(length.0, length.1);
    let sized = !digits.trim().is_empty() && at.only(length.0, length.1, "0123456789");
    let sized = sized && digits.ends_with(|c: char| c.is_ascii_digit());
    value(at.name(result.0, result.1).filter(|_| sized))
}

fn file(at: &Columns) -> Option<Line> {
    let types = |n| !at.blank(n, n) && at.only(n, n, "IOUC");
    let formats = |n| !at.blank(n, n) && at.only(n, n, "EF");
    let name = match () {
        _ if types(17) && formats(22) => at.name(7, 16),
        _ if types(15) && formats(19) => at.name(7, 14),
        _ => None,
    };
    value(name)
}

// The columns of a field in RPG IV and before.
fn input(at: &Columns) -> Option<Line> {
    if at.text(19, 20).eq_ignore_ascii_case("DS") {
        return Some(Line::Declares(Kind::Structure, at.name(7, 16)?));
    }
    let name = at.name(49, 62).or_else(|| at.name(53, 58));
    let name = name.filter(|_| at.blank(7, 20))?;
    Some(Line::Declares(Kind::Field, name))
}

fn free(line: &str) -> Option<Line> {
    static DECLARES: LazyLock<Regex> = LazyLock::new(|| {
        let name = r"([\p{L}_#@$£§][\p{L}\d_#@$£§]*)";
        // A change mark or a number can come first.
        let pattern = format!(
            r"(?i)^(?:[^/]{{5}} )?\s*(?:(end-proc|dcl-pi)\b|(dcl-\w+|begsr)\s+{name}|{name}\s+(?:bindec|char|date|float|graph|ind|int|like|likeds|likefile|likerec|object|packed|pointer|sqltype|time|timestamp|ucs2|uns|varchar|vargraph|varucs2|zoned)(?:\s*[(;]|\s+[a-z]|\s*$))"
        );
        Regex::new(&pattern).unwrap()
    });
    let found = DECLARES.captures(line)?;
    if let Some(word) = found.get(1) {
        let ends = word.as_str().eq_ignore_ascii_case("end-proc");
        return Some(if ends {
            Line::EndProcedure
        } else {
            Line::Interface
        });
    }
    let Some(word) = found.get(2) else {
        return Some(Line::Declares(Kind::Field, found.get(4)?.range()));
    };
    let kind = match word.as_str().to_ascii_lowercase().as_str() {
        "dcl-proc" => Kind::Procedure,
        "begsr" => Kind::Subroutine,
        "dcl-ds" => Kind::Structure,
        "dcl-enum" => Kind::Enum,
        "dcl-pr" => Kind::Prototype,
        "dcl-subf" | "dcl-parm" => Kind::Field,
        _ => Kind::Value,
    };
    Some(Line::Declares(kind, found.get(3)?.range()))
}

#[test]
fn a_line_declares_a_name_by_its_columns_or_its_first_word() {
    use Kind::*;
    let show =
        |language, line: &str| declared(language, line).map(|(k, r)| (k, line[r].to_owned()));
    for (language, line, expected) in [
        (
            Language::RPG,
            "     PgetCust          B                  EXPORT",
            Some((Procedure, "getCust")),
        ),
        (Language::RPG, "     PgetCust          E", None),
        (
            Language::RPG,
            "0001 D  ORDER          DS",
            Some((Structure, "ORDER")),
        ),
        (
            Language::RPG,
            "     D ship            PR            10I 0",
            Some((Prototype, "ship")),
        ),
        (Language::RPG, "     D getCust         PI", None),
        (
            Language::RPG,
            "     D £TOTAL          S              9  2",
            Some((Value, "£TOTAL")),
        ),
        (
            Language::RPG,
            "     D CITY                   1     20",
            Some((Field, "CITY")),
        ),
        (Language::RPG, "     D* ORDER          DS", None),
        (
            Language::RPG,
            "     C     TAXES         BEGSR",
            Some((Subroutine, "TAXES")),
        ),
        (
            Language::RPG,
            "     CSR         TAXES     BEGSR",
            Some((Subroutine, "TAXES")),
        ),
        (
            Language::RPG,
            "     C                   MOVE      A             B                10 2",
            Some((Value, "B")),
        ),
        (
            Language::RPG,
            "     C                   MOVE      A             B",
            None,
        ),
        (
            Language::RPG,
            "     C                     MOVELNAME      SAVED  20",
            Some((Value, "SAVED")),
        ),
        (
            Language::RPG,
            "     FORDERS    IF   E           K DISK",
            Some((Value, "ORDERS")),
        ),
        (
            Language::RPG,
            "     IPSDS       SDS",
            Some((Structure, "PSDS")),
        ),
        (
            Language::RPG,
            "     I                                        1  100NUM",
            Some((Field, "NUM")),
        ),
        (Language::RPG, "     DoSomething(ORDER);", None),
        (
            Language::RPG,
            "  Dcl-Enum colors qualified;",
            Some((Enum, "colors")),
        ),
        (
            Language::RPG,
            "    rate packed(5:2) const;",
            Some((Field, "rate")),
        ),
        (Language::RPG, "  return rate;", None),
        (Language::RPG, "  // dcl-proc ship;", None),
        (Language::CL, "  SUBR SUBR(LOG)", Some((Subroutine, "LOG"))),
        (Language::CL, "  DCL VAR(&N) TYPE(*DEC)", Some((Value, "N"))),
        (Language::CL, "DONE: RETURN", Some((Value, "DONE"))),
        (Language::CL, "  CHGVAR &N 1", None),
        (
            Language::DDS,
            "00010A          R CUSTOMER                  TEXT('One')",
            Some((Record, "CUSTOMER")),
        ),
        (
            Language::DDS,
            "     A  40        CITY          20A  O  3  2",
            Some((Field, "CITY")),
        ),
        (Language::DDS, "     A          K CITY", None),
        (Language::DDS, "     A* The       CITY", None),
    ] {
        let expected = expected.map(|(kind, name)| (kind, name.to_owned()));
        assert_eq!(show(language, line), expected, "{line}");
    }
}

#[test]
fn a_program_resolves_the_names_it_declares() {
    let text = "      * One
     D total           PR
     D  rate                          5  2
     D rate            S              5  2
     Ptotal            B
     D total           PI
     D  city                         20
     C                   EVAL      RATE = 1
     P                 E
     Pother...
     P                 B
     D rate            S              9  0
     C                   EVAL      RATE = 1
     Pother...
     P                 E
**CTDATA NAMES
     D late            S              9  0
";
    let find = |name, line| {
        let found = resolve(Language::RPG, text, name, line);
        found.into_iter().map(|s| s.line).collect::<Vec<_>>()
    };
    assert_eq!(find("RATE", 7), [3]);
    assert_eq!(find("RATE", 12), [11]);
    assert_eq!(find("TOTAL", 1), [4]);
    assert_eq!(find("CITY", 6), [6]);
    assert_eq!(find("CITY", 12), [0; 0]);
    assert_eq!(find("OTHER", 1), [9]);
    assert_eq!(find("LATE", 0), [0; 0]);
    let text = "      /COPY QILEGEN,£PDS\n/include 'src/ship.rpgleinc' // x\n// no /copy
     FORDERS    IF   E           K DISK\n     F                                     USROPN
     F* old\n  dcl-f SCREEN workstn;\n  DCLF FILE(LIB/PAPER) RCDFMT(ONE)";
    let [copied, opened] = files(text);
    assert_eq!(copied, ["£PDS", "ship"]);
    assert_eq!(opened, ["ORDERS", "SCREEN", "PAPER"]);
    assert!(is_named("a/test.Screen.dds", &opened) && !is_named("screen/a.dds", &opened));
}
