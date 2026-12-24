use super::*;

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

impl Session {
    pub fn lookup(
        &mut self,
        files: &Files,
        pos: &Position,
        cancel: impl Fn() -> bool,
    ) -> Result<Option<Hit>> {
        self.agree(files, &pos.path, pos.language, pos.base, &cancel)?;
        let mut found = self.definition(files.root(), pos, &cancel)?;
        if let Some(hit) = &mut found {
            self.place(files, hit);
        }
        Ok(found)
    }

    pub(super) fn definition(
        &mut self,
        root: &Path,
        pos: &Position,
        cancel: &impl Fn() -> bool,
    ) -> Result<Option<Hit>> {
        let server = self.document(root, &pos.path, pos.language, false, cancel)?;
        let mut import: Option<Hit> = None;
        for attempt in 0..2 {
            let (line, column) = import
                .as_ref()
                .map_or((pos.line, pos.column), |h| (h.line.unwrap(), h.column));
            let v = server.query("textDocument/definition", line, column, cancel)?;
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
        // An empty answer is authoritative once the project has loaded. Only a
        // failure should fall back to looking for a similar name in its text.
        ensure!(import.is_some() || !server.failed, FAILED);
        Ok(import)
    }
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
