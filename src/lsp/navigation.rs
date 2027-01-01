use super::{uses::BYTES, uses::read, *};
use crate::usage::Source;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Definition,
    References,
}

// Definition links and ordinary locations both use UTF-16 offsets.
pub(super) fn location(root: &Path, loc: &Value, target: Target) -> Option<Hit> {
    let uri = loc["targetUri"].as_str().or(loc["uri"].as_str())?;
    let url = Url::parse(uri).ok()?;
    if url.scheme() != "file" || url.host_str().is_some() || url.path().starts_with("//") {
        return None;
    }
    let path = url.to_file_path().ok()?;
    let relative = path.strip_prefix(root).ok();
    let external = relative.is_none();
    if external
        && (target != Target::Definition
            || !path.is_absolute()
            || !path.symlink_metadata().ok()?.is_file())
    {
        return None;
    }
    let start = loc
        .pointer("/targetSelectionRange/start")
        .or_else(|| loc.pointer("/range/start"))?;
    Some(Hit {
        line: Some(start["line"].as_u64()? as usize),
        column: start["character"].as_u64()? as usize,
        external,
        disk: external,
        ..Hit::file(files::display(relative.unwrap_or(&path))?.into_owned())
    })
}

impl Server {
    pub(super) fn definitions(
        &mut self,
        root: &Path,
        line: usize,
        column: usize,
        cancel: &impl Fn() -> bool,
    ) -> Result<Vec<Hit>> {
        let reply = self.query("textDocument/definition", line, column, cancel)?;
        let places = reply
            .as_array()
            .map_or(std::slice::from_ref(&reply), Vec::as_slice);
        let mut found: Vec<_> = places
            .iter()
            .filter_map(|loc| location(root, loc, Target::Definition))
            .collect();
        // A library can declare one type in many places. Any of them will do.
        if found.iter().all(|h| h.external) {
            found.truncate(1);
        } else {
            found.retain(|h| !h.external);
        }
        Ok(found)
    }
}

impl Session {
    /// Where a name is declared. Several places are told apart by their text.
    pub fn lookup(
        &mut self,
        files: &Files,
        pos: &Position,
        cancel: impl Fn() -> bool,
    ) -> Result<Vec<Hit>> {
        let question = Question::Elsewhere;
        self.agree(files, &pos.path, pos.language, pos.base, question, &cancel)?;
        let mut found = self.definitions(files.root(), pos, &cancel)?;
        if found.len() > 1 {
            found = distinguish(files.root(), found, pos);
        }
        for hit in &mut found {
            if hit.preview.is_empty() {
                hit.preview.clone_from(&pos.word);
                hit.mark = Some(0..pos.word.len());
            }
            self.place(files, hit);
        }
        Ok(found)
    }

    // The server's order, with its best answer first.
    pub(super) fn definitions(
        &mut self,
        root: &Path,
        pos: &Position,
        cancel: &impl Fn() -> bool,
    ) -> Result<Vec<Hit>> {
        let server = self.document(root, &pos.path, pos.language, false, cancel)?;
        let mut found = server.definitions(root, pos.line, pos.column, cancel)?;
        // They name the variable before the field that has its name.
        if found.len() > 1
            && let Some(file) = &server.file
            && let Some(source) = Source::parse(pos.language, &file.text)
            && source.shorthand((pos.line, pos.column))
        {
            found.truncate(1);
        }
        // Some TS servers resolve to the import first. Follow it once.
        if server.name == TS {
            let text = &server.file.as_ref().unwrap().text;
            let import = |h: &Hit| {
                h.relative() == pos.path
                    && h.line != Some(pos.line)
                    && (text.lines().nth(h.line.unwrap()))
                        .is_some_and(|l| l.trim_start().starts_with("import "))
            };
            if let Some(at) = found.iter().find(|h| import(h)).cloned() {
                found.retain(|h| !import(h));
                if found.is_empty() {
                    found = server.definitions(root, at.line.unwrap(), at.column, cancel)?;
                }
                if found.is_empty() {
                    found = vec![at];
                }
            }
        }
        // An empty answer is authoritative once the project has loaded. Only a
        // failure should fall back to looking for a similar name in its text.
        if let Some(reason) = server.failed.as_ref().filter(|_| found.is_empty()) {
            bail!("{reason}");
        }
        Ok(found)
    }
}

// The fields of a union belong to several types, and the pattern `{ size }`
// names both a variable and a field. Overloads are one answer, as are a
// constructor and its class. Where one of the names is the place asked about,
// the others are meant, unless they are in the same file and no grammar tells
// them from overloads.
fn distinguish(root: &Path, mut found: Vec<Hit>, pos: &Position) -> Vec<Hit> {
    found.sort_by_key(|h| !pos.at(h));
    let mut budget = BYTES;
    let mut list = vec![];
    while let Some(first) = found.first() {
        let path = first.path.clone();
        let (mut here, rest) = found.into_iter().partition(|h| h.path == path);
        found = rest;
        let text = read(root, &files::relative(&path), &mut budget).unwrap_or_default();
        if let Some(source) = Source::parse(Language::detect(&path, ""), &text) {
            let mut scopes = HashSet::new();
            here.retain_mut(|h: &mut Hit| {
                let at = (h.line.unwrap(), h.column);
                h.within = source.around(at).unwrap_or_default();
                source.scope(at).is_none_or(|scope| scopes.insert(scope))
            });
        } else if pos.at(&here[0]) {
            here.truncate(1);
        }
        here.sort_by_key(|h| (h.line, h.column));
        preview(&mut here, &text, pos);
        list.append(&mut here);
    }
    if list.len() > 1 {
        list.retain(|h| !pos.at(h));
    }
    list
}

// Hits arrive in file order. They stay navigable without their text.
pub(super) fn preview(hits: &mut [Hit], text: &str, pos: &Position) {
    let mut lines = text.lines().enumerate().peekable();
    for spans in hits.chunk_by_mut(|a, b| a.line == b.line) {
        let n = spans[0].line.unwrap();
        while lines.next_if(|(i, _)| *i < n).is_some() {}
        if let Some((i, line)) = lines.peek()
            && *i == n
        {
            preview_line(spans, line, pos.language);
        } else {
            for hit in spans {
                hit.preview.clone_from(&pos.word);
                hit.mark = Some(0..pos.word.len());
            }
        }
    }
}

// Sorted UTF-16 offsets let us scan even a long minified line only once.
// The rendered highlight indexes the shortened UTF-8 string.
fn preview_line(hits: &mut [Hit], line: &str, language: Language) {
    let mut chars = line.char_indices().peekable();
    let mut column = 0;
    for hit in hits {
        while let Some((_, ch)) = chars.next_if(|(_, ch)| column + ch.len_utf16() <= hit.column) {
            column += ch.len_utf16();
        }
        let at = chars.peek().map_or(line.len(), |&(i, _)| i);
        let tail = &line[at..line.ceil_char_boundary((at + 320).min(line.len()))];
        let word = tail.find(|c| !language.name_char(c)).unwrap_or(tail.len());
        crate::search::preview(hit, line.as_bytes(), at..at + word);
    }
}

#[test]
fn several_places_are_told_apart() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::write(
        dir.path().join("a.ts"),
        "type S = { size: 1 } | { size: 2 };
class Box { constructor() {} }
export function over(a: 1): void;
export function over(a: 2): void {}
function use() { const { size } = s; }
interface Ring { size: 3 }
",
    )?;
    let hit = |line, column| Hit {
        line: Some(line),
        column,
        ..Hit::file("a.ts")
    };
    let ask = |line, column, found: &[(usize, usize)]| -> Vec<String> {
        let pos = Position {
            language: Language("TypeScript"),
            path: "a.ts".into(),
            line,
            column,
            word: String::new(),
            base: false,
            prose: false,
        };
        let found = found.iter().map(|&(line, column)| hit(line, column));
        let list = distinguish(dir.path(), found.collect(), &pos);
        let place = |h: &Hit| format!("{} {}:{}", h.within, h.line.unwrap(), h.column);
        list.iter().map(place).collect()
    };
    let fields = [(5, 17), (0, 25), (0, 11)];
    assert_eq!(ask(9, 0, &fields), ["S 0:11", "S 0:25", "Ring 5:17"]);
    // The best match, unless it is the one already on screen.
    assert_eq!(ask(9, 0, &[(3, 16), (2, 16)]), ["over 3:16"]);
    assert_eq!(ask(2, 16, &[(3, 16), (2, 16)]), ["over 2:16"]);
    assert_eq!(ask(9, 0, &[(1, 12), (1, 6)]), ["Box.constructor 1:12"]);
    // A shorthand pattern declares a variable and names a field.
    assert_eq!(ask(4, 25, &[(4, 25), (5, 17)]), ["Ring 5:17"]);
    Ok(())
}
