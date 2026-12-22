use super::*;
use crate::{
    files,
    search::{Hit, LIMIT},
};
use std::io::Read;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Definition,
    References,
}

// Definition links and ordinary locations both use UTF-16 offsets.
fn location(root: &Path, loc: &Value, target: Target) -> Option<Hit> {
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

impl Session {
    pub fn lookup(
        &mut self,
        root: &Path,
        pos: &Position,
        cancel: impl Fn() -> bool,
    ) -> Result<Option<Hit>> {
        ensure!(!pos.base, "Historical source");
        let server = self.document(root, &pos.path, pos.language, false, &cancel)?;
        let mut import: Option<Hit> = None;
        for attempt in 0..2 {
            let (line, column) = import
                .as_ref()
                .map_or((pos.line, pos.column), |h| (h.line.unwrap(), h.column));
            let v = server.query("textDocument/definition", line, column, &cancel)?;
            let locations = v
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(&v));
            for loc in locations {
                let Some(mut hit) = location(root, loc, Target::Definition) else {
                    continue;
                };
                hit.preview.clone_from(&pos.word);
                hit.mark = Some(0..pos.word.len());
                let line = hit.line.unwrap();
                if attempt == 0
                    && server.name == TS
                    && hit.relative() == pos.path
                    && line != pos.line
                    && server
                        .file
                        .as_ref()
                        .unwrap()
                        .text
                        .lines()
                        .nth(line)
                        .is_some_and(|l| l.trim_start().starts_with("import "))
                {
                    import = Some(hit);
                    continue;
                }
                return Ok(Some(hit));
            }
            // Some TS servers resolve to the import first. Follow it once.
            if import.is_none() {
                break;
            }
        }
        // An empty answer is authoritative. Only a failed request should
        // fall back to looking for a similar name in project text.
        Ok(import)
    }

    pub fn references(
        &mut self,
        root: &Path,
        pos: &Position,
        cancel: impl Fn() -> bool,
    ) -> Result<Vec<Hit>> {
        ensure!(!pos.base, "Historical source");
        let server = self.document(root, &pos.path, pos.language, false, &cancel)?;
        let reply = server.query("textDocument/references", pos.line, pos.column, &cancel)?;
        let mut hits = reply
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .filter_map(|loc| location(root, loc, Target::References))
            .take(LIMIT + 1)
            .collect::<Vec<_>>();
        hits.sort_unstable_by(|a, b| (&a.path, a.line, a.column).cmp(&(&b.path, b.line, b.column)));
        hits.dedup();
        // Read each source once. The result remains navigable if preview
        // text is missing or the server returned a very large project.
        let mut budget = 32 << 20;
        for group in hits.chunk_by_mut(|a, b| a.path == b.path) {
            ensure!(!cancel(), "Cancelled");
            let path = group[0].relative();
            let mut text = String::new();
            if budget > 0
                && files::entry_type(root, &path).is_some_and(|ty| ty.is_file())
                && let Ok(file) = std::fs::File::open(root.join(path))
            {
                let mut reader = file.take(budget.min(16 << 20));
                let limit = reader.limit();
                let _ = reader.read_to_string(&mut text);
                budget -= limit - reader.limit();
            }
            let mut lines = text
                .strip_prefix('\u{feff}')
                .unwrap_or(&text)
                .lines()
                .enumerate()
                .peekable();
            for spans in group.chunk_by_mut(|a, b| a.line == b.line) {
                let n = spans[0].line.unwrap();
                while lines.next_if(|(i, _)| *i < n).is_some() {}
                if let Some((i, line)) = lines.peek()
                    && *i == n
                {
                    preview(spans, line, pos.language);
                } else {
                    for hit in spans {
                        hit.preview.clone_from(&pos.word);
                        hit.mark = Some(0..pos.word.len());
                    }
                }
            }
        }
        Ok(hits)
    }
}

// Sorted UTF-16 offsets let us scan even a long minified line only once.
// The rendered highlight indexes the shortened UTF-8 string.
fn preview(hits: &mut [Hit], line: &str, language: Language) {
    let mut chars = line.char_indices().peekable();
    let mut column = 0;
    for hit in hits {
        while let Some((_, ch)) = chars.next_if(|(_, ch)| column + ch.len_utf16() <= hit.column) {
            column += ch.len_utf16();
        }
        let at = chars.peek().map_or(line.len(), |&(i, _)| i);
        let start = line[..at]
            .char_indices()
            .rev()
            .nth(24)
            .map_or(0, |(i, _)| i);
        let prefix = line[start..at].trim_start();
        let tail = &line[at..line.ceil_char_boundary((at + 320).min(line.len()))];
        let word = tail.find(|c| !language.name_char(c)).unwrap_or(tail.len());
        hit.preview = format!("{prefix}{tail}").replace('\t', " ");
        hit.mark = Some(prefix.len()..prefix.len() + word);
    }
}
