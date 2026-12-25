//! Output captured from a terminal. Escape codes become colors while the
//! source is read, so paging, search and selection only see the text.
use super::{Input, Source};
use crate::{
    document::{Line, Spans},
    theme,
};
use eframe::egui::Color32;
use encoding_rs::{Decoder, Encoding};
use std::{
    io::{self, Cursor, Read},
    sync::{Arc, Mutex},
};

// A longer line is passed on in parts.
const LINE: usize = 64 * 1024;

/// Where the color changes, by byte of the text without its codes. Complete
/// for everything that has been read from the source.
#[derive(Default)]
pub struct Inks(Vec<(u64, Color32)>);

pub type SharedInks = Arc<Mutex<Inks>>;

impl Inks {
    /// The spans of successive lines, the first of which starts at `at`.
    pub fn spans(&self, mut at: u64, lines: &[Line]) -> Vec<Spans> {
        let mut next = self.0.partition_point(|(start, _)| *start <= at);
        let line = |line: &Line| {
            let start = at;
            let end = at + line.raw.len() as u64;
            let mut spans = vec![];
            while at < end {
                while self.0.get(next).is_some_and(|(start, _)| *start <= at) {
                    next += 1;
                }
                let ink = next.checked_sub(1).map_or(theme::CODE, |i| self.0[i].1);
                at = self.0.get(next).map_or(end, |(start, _)| end.min(*start));
                spans.push(((at - start) as usize, ink));
            }
            at = end + line.ending.len() as u64;
            spans
        };
        lines.iter().map(line).collect()
    }
}

#[derive(Default)]
struct Style {
    text: Option<Color32>,
    fill: Option<Color32>,
    faint: bool,
}

impl Style {
    fn apply(&mut self, code: &str) {
        let mut codes = code.split([';', ':']).map(|n| n.parse().unwrap_or(0));
        while let Some(n) = codes.next() {
            match n {
                0 => *self = Self::default(),
                2 => self.faint = true,
                22 => self.faint = false,
                30..=37 => self.text = Some(theme::terminal(n - 30)),
                90..=97 => self.text = Some(theme::terminal(n - 82)),
                // Black and white only set a label apart from the screen.
                41..=46 => self.fill = Some(theme::terminal(n - 40)),
                101..=106 => self.fill = Some(theme::terminal(n - 100)),
                39 => self.text = None,
                40 | 47 | 49 | 100 | 107 => self.fill = None,
                38 | 48 | 58 => {
                    let mut byte = || codes.next().unwrap_or(0);
                    let color = match byte() {
                        5 => theme::terminal(byte()),
                        2 => theme::legible(Color32::from_rgb(byte(), byte(), byte())),
                        _ => continue,
                    };
                    match n {
                        38 => self.text = Some(color),
                        48 => self.fill = None,
                        _ => (),
                    }
                }
                _ => (),
            }
        }
    }

    // A label printed on a color shows that color. The surfaces behind text
    // belong to selections, matches and changes.
    fn ink(&self) -> Color32 {
        let plain = if self.faint { theme::DIM } else { theme::CODE };
        self.fill.or(self.text).unwrap_or(plain)
    }
}

#[derive(Default)]
enum State {
    #[default]
    Text,
    Escape,
    /// The parameters of a control sequence.
    Control(String),
    /// A window title, the address of a link or another message.
    Message,
}

struct Screen {
    inks: SharedInks,
    written: u64,
    state: State,
    style: Style,
    // The line being written, and the color it started with.
    line: String,
    before: Color32,
    changes: Vec<(usize, Color32)>,
    returned: bool,
}

impl Screen {
    fn write(&mut self, text: &str, out: &mut String) {
        for c in text.chars() {
            if c == '\n' {
                if std::mem::take(&mut self.returned) {
                    self.line.push('\r');
                }
                self.line.push(c);
                self.finish(out);
                self.state = State::Text;
                continue;
            }
            match (&mut self.state, c) {
                (State::Escape, '[') => self.state = State::Control(String::new()),
                (State::Escape, ']' | 'P' | 'X' | '^' | '_') => self.state = State::Message,
                // Selecting a character set takes one more character.
                (State::Escape, ' '..='/') => (),
                (State::Escape, _) => self.state = State::Text,
                (_, '\x1b') => self.state = State::Escape,
                (State::Control(code), '@'..='~') => {
                    let code = std::mem::take(code);
                    self.state = State::Text;
                    match c {
                        'm' => self.style.apply(&code),
                        'K' if self.returned || code == "2" => self.clear(),
                        _ => (),
                    }
                }
                (State::Control(code), _) if code.len() < 64 => code.push(c),
                (State::Control(_), _) => self.state = State::Text,
                (State::Message, '\x07') => self.state = State::Text,
                (State::Message, _) | (State::Text, '\x07') => (),
                (State::Text, '\r') => self.returned = true,
                (State::Text, _) => self.put(c, out),
            }
        }
    }

    fn put(&mut self, c: char, out: &mut String) {
        if self.returned {
            self.clear();
        }
        let ink = self.style.ink();
        if self.ink() != ink && !c.is_whitespace() {
            self.changes.push((self.line.len(), ink));
        }
        self.line.push(c);
        if self.line.len() >= LINE {
            self.finish(out);
        }
    }

    fn ink(&self) -> Color32 {
        self.changes.last().map_or(self.before, |(_, ink)| *ink)
    }

    // Progress that overwrites itself only leaves its last state.
    fn clear(&mut self) {
        self.returned = false;
        self.line.clear();
        self.changes.clear();
    }

    fn finish(&mut self, out: &mut String) {
        self.before = self.ink();
        let at = self.written;
        let changes = self.changes.drain(..);
        let changes = changes.map(|(byte, ink)| (at + byte as u64, ink));
        self.inks.lock().unwrap().0.extend(changes);
        self.written += self.line.len() as u64;
        out.push_str(&self.line);
        self.line.clear();
    }
}

struct Reader {
    input: io::Chain<Cursor<Vec<u8>>, Input>,
    decoder: Decoder,
    screen: Screen,
    ready: String,
    at: usize,
    done: bool,
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut raw = [0; 16384];
        // UTF-8 takes at most three bytes for one in any other encoding.
        let mut text = String::with_capacity(raw.len() * 3 + 16);
        while self.at == self.ready.len() && !self.done {
            self.ready.clear();
            self.at = 0;
            let n = self.input.read(&mut raw)?;
            self.done = n == 0;
            text.clear();
            let _ = self
                .decoder
                .decode_to_string(&raw[..n], &mut text, self.done);
            self.screen.write(&text, &mut self.ready);
            if self.done {
                self.screen.finish(&mut self.ready);
            }
        }
        let n = (&self.ready.as_bytes()[self.at..]).read(buf)?;
        self.at += n;
        Ok(n)
    }
}

impl Source {
    /// What the terminal showed. Lines keep their numbers.
    pub fn terminal(self, encoding: &'static Encoding) -> Self {
        let inks = SharedInks::default();
        let reader = Reader {
            input: Cursor::new(self.prefix).chain(self.input),
            decoder: encoding.new_decoder_with_bom_removal(),
            screen: Screen {
                inks: inks.clone(),
                written: 0,
                state: State::Text,
                style: Style::default(),
                line: String::new(),
                before: theme::CODE,
                changes: vec![],
                returned: false,
            },
            ready: String::new(),
            at: 0,
            done: false,
        };
        Self {
            input: Input::Expanded(Box::new(reader)),
            prefix: vec![],
            original_encoding: Some(encoding.name()),
            path: None,
            inks: Some(inks),
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        document::{Mode, Text},
        format::{FileInfo, Format},
        language::Language,
        pages::{Book, ROWS, SMALL_FILE},
    };
    use anyhow::Result;
    use encoding_rs::UTF_8;

    fn shown(data: &str) -> Result<Vec<(String, Spans)>> {
        let mut source = Source::bytes(data.as_bytes().to_vec()).terminal(UTF_8);
        let text = source.small_text(UTF_8)?.unwrap();
        let text = Text::single(&text, "log", 1);
        let inks = source.inks.unwrap();
        let spans = inks.lock().unwrap().spans(0, &text.lines[1]);
        let lines = text.lines[1].iter().map(|l| l.raw.clone());
        Ok(lines.zip(spans).collect())
    }

    #[test]
    fn codes_become_colors_and_the_last_progress_is_kept() -> Result<()> {
        use theme::*;
        let line = |text: &str, spans: &[(usize, Color32)]| (text.to_owned(), spans.to_vec());
        assert_eq!(
            shown(
                "\x1b[1m\x1b[38;5;9merror\x1b[0m\x1b(B: \u{fc}\n\
                 1/2\r2/2\r\x1b[Kdone \x1b[32mok\r\n\
                 still\x1b[m not\n\
                 \x1b[30;41m FAIL \x1b[0m \x1b]8;;https://a.dev\x1b\\b\x1b]8;;\x07\n\
                 cut \x1b[3\n\
                 50%\r"
            )?,
            [
                line("error: \u{fc}", &[(5, MINUS), (9, CODE)]),
                line("done ok", &[(5, CODE), (7, PLUS)]),
                line("still not", &[(6, PLUS), (9, CODE)]),
                line(" FAIL  b", &[(1, CODE), (7, MINUS), (8, CODE)]),
                line("cut ", &[(4, CODE)]),
                line("50%", &[(3, CODE)]),
            ]
        );
        Ok(())
    }

    #[test]
    fn pages_keep_a_color_that_started_earlier() -> Result<()> {
        let mut data = String::from("\x1b[31m");
        while data.len() as u64 <= SMALL_FILE {
            data.push_str("1/2\r\x1b[Kfailed\n");
        }
        data.push_str("\x1b[0mlast\n");
        let source = [None, Some(Source::bytes(data.into_bytes()))];
        let info = FileInfo::detect("build.log", &source, 0);
        assert_eq!(info.format, Format::Terminal);
        let source = source.map(|s| s.map(|s| s.terminal(UTF_8)));
        let compare = Default::default();
        let book = Book::new(source, Mode::Current, compare, false, 0, info)?;
        let ink = |text: &Text, n: usize| {
            let styles = text.styles(Language::TERMINAL).unwrap();
            (text.lines[1][n].raw.clone(), styles.get(1, n).cloned())
        };
        let page = book.page(3, || false)?;
        assert_eq!(page.number(1, 0), 3 * ROWS);
        let failed = ("failed".to_owned(), Some(vec![(6, theme::MINUS)]));
        assert_eq!(ink(&page, 0), failed);
        let page = book.page(usize::MAX, || false)?;
        let last = page.lines[1].len() - 1;
        assert_eq!(ink(&page, last - 1), failed);
        assert_eq!(
            ink(&page, last),
            ("last".into(), Some(vec![(4, theme::CODE)]))
        );
        Ok(())
    }
}
