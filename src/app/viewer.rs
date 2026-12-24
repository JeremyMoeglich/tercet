//! Viewer selection, format changes and transitions back to source.
//! Window commands enter through viewer, viewer_picker and explore_json.
mod details;
mod empty;
mod header;
mod picker;
mod render;

pub(super) use details::git_info;
use details::{file_details, file_notes};

use super::*;
use crate::{document::Navigation, language::Language, pages::FileInfo};

impl Session {
    pub(super) fn navigation(&self) -> Option<&dyn Navigation> {
        match self.doc.as_ref()? {
            Document::Json(e) => Some(e.as_ref()),
            Document::Table(t) => Some(t.as_ref()),
            Document::Markdown(page) => Some(page.as_ref()),
            Document::Text(_)
            | Document::Images(_)
            | Document::Archive(_)
            | Document::Missing
            | Document::Error(_) => None,
        }
    }

    pub(super) fn navigation_mut(&mut self) -> Option<&mut dyn Navigation> {
        match self.doc.as_mut()? {
            Document::Json(e) => Some(e.as_mut()),
            Document::Table(t) => Some(t.as_mut()),
            Document::Markdown(page) => Some(page.as_mut()),
            Document::Text(_)
            | Document::Images(_)
            | Document::Archive(_)
            | Document::Missing
            | Document::Error(_) => None,
        }
    }

    pub(super) fn formatted_return(&self) -> bool {
        matches!(self.doc, Some(Document::Json(_)))
            && self.history.files.back().is_some_and(|visit| {
                visit.options.format == Format::JsonFormatted
                    && visit.archive.path == self.archive.path
                    && self
                        .current
                        .as_ref()
                        .is_some_and(|file| file.path == visit.hit.path)
            })
    }

    // Later views of this file start from what was found in it.
    pub(super) fn settle_format(&mut self) {
        if let Some(hit) = &self.current {
            let found = self.display_info(&hit.path).file;
            self.view.options = self.view.options.settle(found);
        }
    }

    fn display_info(&self, path: &str) -> DisplayInfo {
        let options = self.view.options;
        let (file, format, encoding) = match &self.doc {
            Some(Document::Text(t)) if t.book.as_ref().is_some_and(|b| b.hex) => {
                (t.file_info, Format::Hex, "")
            }
            Some(Document::Text(t)) => {
                let format = if options.format == Format::JsonFormatted {
                    Format::JsonFormatted
                } else {
                    Format::Text
                };
                (t.file_info, format, t.encoding)
            }
            Some(Document::Table(table)) => (table.info, Format::Table, table.encoding),
            Some(Document::Markdown(page)) => (page.info, Format::Markdown, page.encoding),
            Some(Document::Archive(dir)) => (dir.index.info, Format::Archive, ""),
            Some(Document::Images(images)) => (images.file_info, images.format(), ""),
            Some(Document::Json(tree)) => {
                let (file, encoding) = tree.info();
                (file, Format::JsonExplorer, encoding)
            }
            Some(Document::Missing | Document::Error(_)) | None => {
                let file = FileInfo::for_path(self.archive.name().unwrap_or(path));
                (file, options.resolve(file), "")
            }
        };
        DisplayInfo {
            file,
            format,
            encoding,
        }
    }

    pub(super) fn go_to_section(&mut self, name: &str) {
        if self.view.options.format != Format::Markdown {
            return;
        }
        if let Some(Document::Markdown(page)) = &mut self.doc {
            page.follow(name);
        } else {
            let place = crate::markdown::Location::anchor(name);
            self.bookmark = Some(Arc::new(Bookmark::Markdown(place)));
        }
    }

    fn switched(&self) -> Option<Options> {
        let info = self.display_info(&self.current.as_ref()?.path);
        let options = self.view.options;
        let (_, _, format, language) = alternative(self, info.file, info.format, options)?;
        Some(Options {
            format,
            language,
            ..options
        })
    }
}

// FileInfo describes the detected input. The displayed format can differ,
// e.g. after opening a workbook as an archive or falling back to hex.
#[derive(Clone, Copy)]
struct DisplayInfo {
    file: FileInfo,
    format: Format,
    encoding: &'static str,
}

fn links<'a>(
    moves: Option<&'a crate::moves::Links>,
    hit: &Hit,
    format: Format,
) -> &'a [crate::moves::Link] {
    if format != Format::Text {
        &[]
    } else {
        moves
            .and_then(|m| m.get(&hit.path))
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
}

fn name(format: Format, lang: Language, svg: bool) -> &'static str {
    match format {
        Format::Auto | Format::Lines => "Automatic",
        Format::Image if svg => "SVG preview",
        Format::Image => "Image preview",
        Format::Hex => "Hex",
        Format::Compressed => "Compressed bytes",
        Format::Archive => "Archive",
        Format::Table => "Table",
        Format::Video => "Video",
        Format::Audio => "Audio",
        Format::Pdf => "PDF pages",
        Format::JsonExplorer => "JSON explorer",
        Format::JsonFormatted => "Formatted JSON",
        Format::Markdown => "Markdown preview",
        Format::Text => lang.0,
    }
}

fn alternative(
    session: &Session,
    file: FileInfo,
    actual: Format,
    options: Options,
) -> Option<(Icon, &'static str, Format, Option<Language>)> {
    let source = options.language.unwrap_or(file.language);
    match (actual, file.format) {
        (Format::Table, Format::Hex) => None,
        (Format::Table, Format::Archive) => {
            Some((Icon::File, "Browse workbook parts", Format::Archive, None))
        }
        (Format::Table, _) => Some((
            Icon::CodeXml,
            "Show this cell in the source",
            Format::Text,
            Some(file.language),
        )),
        (Format::Text | Format::Archive | Format::Hex, _) if file.table.is_some() => {
            Some((Icon::Table, "View cells as a table", Format::Table, None))
        }
        (Format::Image, _) if file.language == Language::XML => Some((
            Icon::CodeXml,
            "Read SVG source",
            Format::Text,
            Some(Language::XML),
        )),
        (Format::Text, Format::Image) if source == Language::XML => {
            Some((Icon::Image, "Preview SVG", Format::Image, None))
        }
        (Format::Text | Format::JsonFormatted, _) if source == Language::JSON => Some((
            Icon::Braces,
            "Inspect JSON field in explorer",
            Format::JsonExplorer,
            None,
        )),
        (Format::JsonExplorer, _) if session.formatted_return() => Some((
            Icon::CodeXml,
            "Show field in formatted JSON",
            Format::JsonFormatted,
            Some(Language::JSON),
        )),
        (Format::JsonExplorer, _) => Some((
            Icon::CodeXml,
            "Show field in JSON source",
            Format::Text,
            Some(Language::JSON),
        )),
        (Format::Markdown, _) => Some((
            Icon::CodeXml,
            "Show this place in the source",
            Format::Text,
            Some(Language::MARKDOWN),
        )),
        (Format::Text, _) if source == Language::MARKDOWN => {
            Some((Icon::FileText, "Preview the page", Format::Markdown, None))
        }
        (Format::Hex, Format::Pdf) => Some((Icon::FileText, "View PDF pages", Format::Pdf, None)),
        _ => None,
    }
}

impl App {
    pub(super) fn explore_json(&mut self) {
        let mut options = self.session.view.options;
        if matches!(
            self.session.doc,
            Some(Document::Json(_) | Document::Error(_))
        ) {
            options.format = if self.session.formatted_return() {
                Format::JsonFormatted
            } else {
                Format::Text
            };
            options.language = Some(Language::JSON);
        } else {
            options.format = Format::JsonExplorer;
            options.language = None;
        }
        self.interpret(options);
    }

    pub(super) fn can_switch_view(&self) -> bool {
        self.loading.is_none()
            && !matches!(self.session.doc, None | Some(Document::Missing))
            && self.session.switched().is_some()
    }

    pub(super) fn switch_view(&mut self) {
        if let Some(options) = self.session.switched() {
            self.interpret(options);
        }
    }

    // Follow the same place between source, table, JSON and Markdown views.
    fn navigate_format(&mut self, options: Options) -> Option<()> {
        let r = &self.session;
        let view = &r.view;
        let translate = (view.options.format == Format::JsonFormatted)
            != (options.format == Format::JsonFormatted);
        let doc = r.doc.as_ref()?;
        let target = options.resolve(r.display_info(&r.current.as_ref()?.path).file);
        let text = target.is_text();
        let position = match doc {
            Document::Table(t) if text => t.source(),
            Document::Markdown(page) if text => page.source(),
            Document::Text(t) if target == Format::Markdown && t.file_info.source_lines() => {
                let top = view.scroll == Vec2::ZERO && view.mode != Mode::Compare;
                (view.selection.is_some() || !top)
                    .then(|| view.reading_position(t))
                    .flatten()
            }
            Document::Text(t) if target == Format::Table && t.file_info.table.is_some() => {
                // In a diff, the initial scroll is to a changed row,
                // not necessarily its first changed column.
                if view.selection.is_some()
                    || view.mode != Mode::Compare
                        && (view.scroll != Vec2::ZERO || view.reading_page != 0)
                {
                    view.reading_position(t)
                } else {
                    None
                }
            }
            Document::Table(_) if target == Format::Archive => None,
            Document::Archive(_) if target == Format::Table => None,
            Document::Text(t)
                if view.json_text(t)
                    && (options.format == Format::JsonExplorer || text && translate) =>
            {
                if view.find.open && view.focus.is_some() && view.selection.is_none() {
                    view.source_position(t)
                } else if view.selection.is_some()
                    || view.focus.is_some()
                    || view.reading_page != 0
                    || view.scroll != Vec2::ZERO
                {
                    view.reading_position(t)
                } else {
                    None
                }
            }
            Document::Json(e) if text => Some(e.source(usize::from(!r.current.as_ref()?.base))),
            _ => return None,
        };
        let mut visit = r.visit()?;
        self.session.remember(visit.clone());
        visit.options = options;
        visit.viewport = None;
        visit.block = 0;
        visit.hit.line = None;
        if target == Format::Markdown {
            visit.bookmark = None;
        }
        let jump = position.map(|(side, line, column)| {
            visit.hit.base = side == 0;
            visit.bookmark = None;
            if translate {
                Jump::JsonField { side, line, column }
            } else {
                Jump::Line { side, line, column }
            }
        });
        self.restore_at(visit, jump, None);
        self.session.leave_text();
        Some(())
    }

    fn interpret(&mut self, options: Options) {
        if self.session.current.is_none() || self.navigate_format(options).is_some() {
            return;
        }
        let previous = std::mem::replace(&mut self.session.view.options, options);
        if options == previous
            && !matches!(
                self.session.doc,
                None | Some(Document::Missing | Document::Error(_))
            )
        {
            return;
        }
        self.session.view.hover = None;
        self.jobs.cancel_hover();
        if previous.encoding == options.encoding
            && self.loading.is_none()
            && let Some(Document::Text(t)) = &self.session.doc
            && !t.book.as_ref().is_some_and(|b| b.hex)
            && previous.format != Format::JsonFormatted
            && options.resolve(t.file_info) == Format::Text
        {
            self.session.view.overview = Default::default();
            self.text_services(t);
            for neighbor in self.session.view.paging.neighbors.iter().flatten() {
                self.text_services(neighbor);
            }
            return;
        }
        let jump = match &self.session.doc {
            Some(Document::Error(error)) if options.format == Format::Text => {
                crate::json::input::problem_line(error).map(|(side, line)| Jump::Line {
                    side,
                    line,
                    column: 0,
                })
            }
            _ => None,
        };
        let r = &mut self.session;
        r.view.find.close();
        r.view.zoom = Default::default();
        r.view.preferred_column = None;
        r.block = 0;
        r.doc = None;
        r.pending = Some(jump.unwrap_or(Jump::Start).into());
        r.leave_text();
        self.read_current(None);
    }
}
impl FileInfo {
    fn for_path(path: &str) -> Self {
        let extension = extension(path);
        let format = match extension.as_str() {
            "mp4" | "webm" | "mkv" | "mov" | "avi" | "mpeg" => Format::Video,
            "mp3" | "m4a" | "aac" | "flac" | "wav" | "ogg" | "opus" | "aiff" => Format::Audio,
            "pdf" => Format::Pdf,
            "svg" | "png" | "jpeg" | "jpg" | "webp" | "gif" | "bmp" | "ico" => Format::Image,
            _ => Format::Text,
        };
        Self {
            format,
            language: Language::detect(path, ""),
            lines: format == Format::Text || extension == "svg",
            ..Default::default()
        }
    }
}

impl Session {
    pub(super) fn can_ignore_space(&self) -> bool {
        self.view.mode != Mode::Previous && self.only().is_none() && self.change().is_some()
    }
}

impl App {
    pub(super) fn toggle_ignore_space(&mut self) {
        self.session.view.ignore_space ^= true;
        self.load(None);
    }
}
