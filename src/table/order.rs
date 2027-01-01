//! One order for the cells of every kind of table. In either direction,
//! numbers come before text and empty cells come last. Case doesn't matter.
//! Only delimited text has to guess what is a number.
use rusqlite::types::{Value as Sql, ValueRef};
use std::cmp::Ordering;

#[derive(Clone, Copy, PartialEq)]
pub struct Order {
    pub col: u32,
    pub descending: bool,
}

/// The same order in a query.
pub fn sql(column: &str, descending: bool) -> String {
    let direction = if descending { "DESC" } else { "ASC" };
    let kinds = "WHEN 'text' THEN 1 WHEN 'blob' THEN 2 WHEN 'null' THEN 3 ELSE 0";
    format!("CASE typeof({column}) {kinds} END, {column} COLLATE NOCASE {direction}")
}

pub enum Key {
    /// Large integers differ by less than a float can tell.
    Number(f64, i64),
    /// In lowercase, as far as ASCII goes.
    Text(Box<[u8]>),
    Blob(Box<[u8]>),
    Empty,
}

impl From<ValueRef<'_>> for Key {
    fn from(value: ValueRef) -> Self {
        match value {
            ValueRef::Null => Self::Empty,
            ValueRef::Integer(n) => Self::Number(n as f64, n),
            ValueRef::Real(n) => Self::number(n),
            ValueRef::Text(text) => Self::Text(text.to_ascii_lowercase().into()),
            ValueRef::Blob(data) => Self::Blob(data.into()),
        }
    }
}

impl Key {
    pub fn number(n: f64) -> Self {
        // There is only one zero.
        Self::Number(n + 0., n as i64)
    }

    pub fn size(&self) -> usize {
        size_of::<Self>()
            + match self {
                Self::Text(data) | Self::Blob(data) => data.len(),
                _ => 0,
            }
    }

    fn rank(&self) -> u8 {
        match self {
            Self::Number(..) => 0,
            Self::Text(_) => 1,
            Self::Blob(_) => 2,
            Self::Empty => 3,
        }
    }

    /// The same order between the bytes of two keys. See `compare_bytes`.
    pub fn write(&self, out: &mut Vec<u8>) {
        out.push(self.rank());
        match self {
            Self::Number(n, whole) => {
                let bits = n.to_bits() as i64;
                // The smaller of two negative numbers has the larger bits.
                let bits = bits ^ ((bits >> 63) as u64 >> 1) as i64;
                for part in [bits, *whole] {
                    out.extend((part ^ i64::MIN).to_be_bytes());
                }
            }
            Self::Text(data) | Self::Blob(data) => out.extend(data),
            Self::Empty => (),
        }
    }

    fn compare(&self, other: &Self, descending: bool) -> Ordering {
        let order = match (self, other) {
            (Self::Number(a, i), Self::Number(b, j)) => a.total_cmp(b).then(i.cmp(j)),
            (Self::Text(a), Self::Text(b)) | (Self::Blob(a), Self::Blob(b)) => a.cmp(b),
            _ => return self.rank().cmp(&other.rank()),
        };
        if descending { order.reverse() } else { order }
    }
}

pub fn compare_bytes(a: &[u8], b: &[u8], descending: bool) -> Ordering {
    let order = a[1..].cmp(&b[1..]);
    let order = if descending { order.reverse() } else { order };
    a[0].cmp(&b[0]).then(order)
}

/// Which value comes where. Equal ones stay as they were.
pub fn places(keys: Vec<Key>, descending: bool) -> Vec<u32> {
    let mut keys: Vec<_> = keys.into_iter().zip(0..).collect();
    keys.sort_by(|(a, _), (b, _)| a.compare(b, descending));
    keys.into_iter().map(|(_, place)| place).collect()
}

/// How the cells of a column read. Text has no types, so what most of them look
/// like decides for all. One address or version made up of digits keeps its
/// place among the others.
pub struct Reading {
    numbers: bool,
    addresses: bool,
    /// What the first number counts, if that isn't a size.
    unit: Box<str>,
    decimal: char,
}

/// What the cells of a column look like, counted one after the other.
#[derive(Clone, Default)]
pub struct Tally {
    all: u64,
    numbers: u64,
    addresses: u64,
    /// Some are codes or versions.
    names: bool,
    /// Some addresses read as nothing else.
    letters: bool,
    /// These are more than a number.
    words: u64,
    unit: Option<Box<str>>,
    decimal: Option<char>,
}

impl Tally {
    pub fn add(&mut self, cell: &str) {
        let text = cell.trim();
        if text.is_empty() {
            return;
        }
        self.all += 1;
        let (number, unit) = amount(text);
        let mut numeric = self::numeric(number);
        let word = match unit {
            "" => !numeric,
            // Nothing else can follow a number that is still one, and only a
            // word such as `inf` is one without digits.
            "%" | "." => !self::numeric(text),
            _ => !number.is_empty() || !self::numeric(text),
        };
        self.words += u64::from(word);
        if numeric {
            let common = self.unit.get_or_insert_with(|| unit.into());
            numeric = scale(unit).is_some() || unit == &**common;
        }
        if numeric {
            self.numbers += 1;
            self.decimal = self.decimal.or_else(|| decimal(number));
        }
        let address = address(text).is_some();
        self.addresses += u64::from(address);
        // A code such as 007 isn't the number 7, but sorts like it.
        let code = text.len() > 1 && text.starts_with('0');
        self.names |= code && text.bytes().all(|b| b.is_ascii_digit());
        self.names |= !numeric && version(text);
        // A word such as "bad" is no address.
        self.letters |= !numeric && address && text.starts_with(|c: char| c.is_ascii_digit());
    }

    /// For cells further down. What the first number counts decides for all.
    pub fn after(&self) -> Self {
        Self {
            unit: self.unit.clone(),
            ..Self::default()
        }
    }

    pub fn merge(&mut self, other: &Self) {
        self.all += other.all;
        self.numbers += other.numbers;
        self.addresses += other.addresses;
        self.names |= other.names;
        self.letters |= other.letters;
        self.words += other.words;
        self.unit = self.unit.take().or_else(|| other.unit.clone());
        self.decimal = self.decimal.or(other.decimal);
    }

    /// Whether most of them are numbers. One `n/a` in a large file doesn't
    /// move all others.
    pub fn numeric(&self) -> Option<bool> {
        (self.all > 0).then_some(self.words * 2 < self.all)
    }

    pub fn reading(&self) -> Reading {
        let addresses =
            self.letters && self.addresses > self.numbers && self.addresses * 2 >= self.all;
        Reading {
            numbers: !addresses && !self.names && self.numbers * 2 >= self.all,
            addresses,
            unit: self.unit.clone().unwrap_or_default(),
            decimal: self.decimal.unwrap_or('.'),
        }
    }
}

impl Reading {
    pub fn of(cells: &[impl AsRef<str>]) -> Self {
        let mut tally = Tally::default();
        cells.iter().for_each(|cell| tally.add(cell.as_ref()));
        tally.reading()
    }

    fn number(&self, text: &str) -> bool {
        let (number, unit) = amount(text);
        self.numbers && numeric(number) && (scale(unit).is_some() || unit == &*self.unit)
    }

    pub fn key(&self, cell: &str) -> Key {
        match cell.trim() {
            "" => Key::Empty,
            text if self.number(text) => match text.parse() {
                Ok(n) => Key::from(ValueRef::Integer(n)),
                Err(_) => {
                    let (number, unit) = amount(text);
                    Key::number(parse(number, self.decimal) * scale(unit).unwrap_or(1.))
                }
            },
            text => match address(text).filter(|_| self.addresses) {
                // These come before any other text.
                Some(digits) => {
                    Key::Text([&[0], &*run(&digits.to_ascii_lowercase())].concat().into())
                }
                None => Key::Text(natural(text)),
            },
        }
    }

    /// The type of the column for SQLite.
    pub fn affinity(&self) -> &'static str {
        if self.numbers { "NUMERIC" } else { "TEXT" }
    }

    /// What a cell is for SQLite. An empty one is neither more nor less than
    /// any number.
    pub fn value(&self, cell: &str) -> Sql {
        match self.numbers.then(|| self.key(cell)) {
            Some(Key::Empty) => Sql::Null,
            Some(Key::Number(n, whole)) if whole as f64 == n => Sql::Integer(whole),
            Some(Key::Number(n, _)) => Sql::Real(n),
            _ => Sql::Text(cell.to_owned()),
        }
    }
}

/// The digits of a hexadecimal number.
fn address(text: &str) -> Option<&str> {
    let digits = text.strip_prefix("0x").or(text.strip_prefix("0X"));
    let digits = digits.unwrap_or(text);
    let hex = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_hexdigit());
    hex.then_some(digits)
}

fn version(text: &str) -> bool {
    let parts = text.trim_start_matches(['v', 'V']).split('.');
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    parts.clone().count() > 2 && parts.into_iter().all(digits)
}

/// Digits that compare by value, whatever their number.
fn run(digits: &str) -> Vec<u8> {
    let digits = digits.trim_start_matches('0').as_bytes();
    [&[digits.len().min(64) as u8], digits].concat()
}

/// Text in which 2 comes before 10. Names such as sub_14000c0 end in an address.
fn natural(text: &str) -> Box<[u8]> {
    let mut key = vec![];
    let text = text.to_ascii_lowercase();
    let mut rest = text.as_str();
    while let Some(start) = rest.find(|c: char| c.is_ascii_digit()) {
        let (before, digits) = rest.split_at(start);
        let end = |inside: fn(&u8) -> bool| digits.bytes().take_while(inside).count();
        let word = end(u8::is_ascii_alphanumeric);
        let hex = word >= 6 && address(&digits[..word]).is_some();
        let (digits, after) = digits.split_at(if hex { word } else { end(u8::is_ascii_digit) });
        key.extend([before.as_bytes(), b"0", &run(digits)].concat());
        rest = after;
    }
    key.extend(rest.as_bytes());
    key.into()
}

/// A number and its unit.
fn amount(text: &str) -> (&str, &str) {
    let end = text
        .rfind(|c: char| c.is_ascii_digit())
        .map_or(0, |i| i + 1);
    let (number, unit) = text.split_at(end);
    (number, unit.trim())
}

/// How much a unit stands for beside others of its kind.
fn scale(unit: &str) -> Option<f64> {
    if matches!(unit, "" | "%" | "B" | "bytes") {
        return Some(1.);
    }
    // A single small letter can be meters or minutes.
    let prefix = unit.strip_suffix("iB").or(unit.strip_suffix(['B', 'b']));
    let prefix = prefix.unwrap_or(unit);
    let power = ["k", "M", "G", "T", "P"].iter().position(|p| {
        *p == prefix || p.eq_ignore_ascii_case(prefix) && (prefix == "K" || prefix != unit)
    })?;
    Some(1024f64.powi(power as i32 + 1))
}

/// Whether this reads as a number, in English or German notation. A date
/// with dots is none, as only thousands come in groups of three.
pub fn numeric(text: &str) -> bool {
    let text = text.trim();
    let text = text.strip_suffix('%').unwrap_or(text).trim_end();
    if text.parse::<f64>().is_ok() {
        return true;
    }
    let digits = text.strip_prefix(['+', '-', '−']).unwrap_or(text);
    if !(digits.bytes()).all(|b| b.is_ascii_digit() || matches!(b, b'.' | b',')) {
        return false;
    }
    let groups: Vec<_> = digits.split(['.', ',']).collect();
    let plain = |s: &&str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let [_, thousands @ .., _] = &groups[..] else {
        return groups.iter().all(plain);
    };
    groups.iter().all(plain) && thousands.iter().all(|s| s.len() == 3)
}

/// The decimal separator, if this number tells. A group of three digits alone
/// could follow either.
fn decimal(number: &str) -> Option<char> {
    let (whole, rest) = number.rsplit_once(['.', ','])?;
    let last = char::from(number.as_bytes()[whole.len()]);
    let other = if last == '.' { ',' } else { '.' };
    if whole.contains(last) {
        Some(other)
    } else {
        (whole.contains(other) || rest.len() != 3).then_some(last)
    }
}

fn parse(text: &str, decimal: char) -> f64 {
    let thousands = if decimal == '.' { ',' } else { '.' };
    let text = text
        .replace(thousands, "")
        .replace(decimal, ".")
        .replace('−', "-");
    text.parse().unwrap_or(f64::NAN)
}

#[test]
fn a_column_of_text_sorts_the_way_it_reads() {
    let sorted = |cells: &[&str], descending| {
        let reading = Reading::of(cells);
        let keys = cells.iter().map(|c| reading.key(c)).collect();
        let places = places(keys, descending).into_iter();
        places
            .map(|i| cells[i as usize].to_string())
            .collect::<Vec<_>>()
    };
    let columns: &[(&[&str], usize)] = &[
        // The numbers, which come first either way, and the rest.
        (&["9.5", "10", "1,200", "a", "B", "n/a"], 3),
        (&["−3", "0", "2,5", "12 %", "1.000,75", "1.234"], 6),
        (&["900 B", "2 KB", "10 KB", "1.5 MB", "1 GB"], 5),
        (&["1.25 ms", "1.5 ms", "12 ms", "n/a"], 3),
        (&["1234567890123456788", "1234567890123456789"], 2),
        // Some of these look like numbers with an exponent.
        (
            &["9f", "1400010e0", "140001e00", "14050e000", "140510000"],
            0,
        ),
        (&["0x0", "0x9", "0x7da0", "0x10b00", "n/a"], 0),
        (&["1.2", "1.9.1", "1.10", "1.10.2", "2.0"], 0),
        (&["r2", "r10", "S1"], 0),
        (&["0010", "20", "0100"], 0),
        (&["f_9", "f_1400010b0", "f_140001e00", "g"], 0),
    ];
    for (cells, numbers) in columns {
        let mut mixed = cells.to_vec();
        mixed.reverse();
        mixed.insert(1, "");
        let mut down = mixed.clone();
        down.retain(|c| !c.is_empty());
        down.rotate_left(cells.len() - numbers);
        down.push("");
        assert_eq!(sorted(&mixed, false), [*cells, &[""]].concat());
        assert_eq!(sorted(&mixed, true), down);
    }
}

#[test]
fn numbers_are_told_from_dates_and_versions() {
    for text in [
        "0",
        "-1.5",
        "1e-07",
        "+2,17%",
        "1.234,50",
        "1,234,567",
        "12 %",
    ] {
        assert!(numeric(text), "{text}");
    }
    for text in [
        "",
        "-",
        "%",
        "28.03.2024",
        "2024-03-28",
        "1.2.3",
        "12ms",
        "1,,5",
    ] {
        assert!(!numeric(text), "{text}");
    }
}
