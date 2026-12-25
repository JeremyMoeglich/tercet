//! How the rows of a hex view are laid out.
use std::fmt::Write as _;

pub fn hex_dump(data: &[u8], offset: u64) -> String {
    let mut text = String::with_capacity(data.len() * 5);
    for (i, row) in data.chunks(16).enumerate() {
        let _ = write!(text, "{:08X}  ", offset + (16 * i) as u64);
        for j in 0..16 {
            if j == 8 {
                text.push(' ');
            }
            if let Some(b) = row.get(j) {
                let _ = write!(text, "{b:02X} ");
            } else {
                text.push_str("   ");
            }
        }
        text.push(' ');
        for b in row {
            text.push(if b.is_ascii_graphic() || *b == 32 {
                *b as char
            } else {
                '.'
            });
        }
        text.push('\n');
    }
    text
}

// Where hex_dump writes the digits and the character of a byte.
pub fn hex_columns(offset: u64) -> [usize; 2] {
    let start = (offset.checked_ilog(16).unwrap_or(0) as usize + 1).max(8) + 2;
    let byte = (offset % 16) as usize;
    [start + byte * 3 + usize::from(byte >= 8), start + 50 + byte]
}
