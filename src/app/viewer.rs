//! Viewer selection, format changes and transitions back to source.
//! Window commands enter through viewer, viewer_picker and explore_json.
mod details;
mod empty;
mod header;
mod picker;
mod render;
pub(super) mod unlock;

pub(super) use details::git_info;
use details::{file_details, file_notes};

use super::*;
use crate::{
    document::Navigation,
    format::FileInfo,
    formatted,
    language::Language,
    overlap::{Overlap, Overlaps},
};

impl Session {
    pub(super) fn navigation(&self) -> Option<&dyn Navigation> {
        match self.doc.as_ref()? {
            Document::Json(e) => Some(e.as_ref()),
            Document::Table(t) => Some(t.as_ref()),
            Document::Markdown(page) => Some(page.as_ref()),
            Document::Font(font) => Some(font.as_ref()),
            Document::Text(_)
            | Document::Images(_)
            | Document::Pdf(_)
            | Document::Archive(_)
            | Document::Missing
            | Document::Error { .. } => None,
        }
    }

    pub(super) fn navigation_mut(&mut self) -> Option<&mut dyn Navigation> {
        match self.doc.as_mut()? {
            Document::Json(e) => Some(e.as_mut()),
            Document::Table(t) => Some(t.as_mut()),
            Document::Markdown(page) => Some(page.as_mut()),
            Document::Font(font) => Some(font.as_mut()),
            Document::Text(_)
            | Document::Images(_)
            | Document::Pdf(_)
            | Document::Archive(_)
            | Document::Missing
            | Document::Error { .. } => None,
        }
    }

    /// None if the changes in what is open aren't up to a viewer.
    pub(super) fn viewer_changes(&self) -> Option<bool> {
        Some(match self.doc.as_ref()? {
            Document::Images(pics) => ImageZoom::has_places(pics),
            Document::Pdf(pages) => pages.has_changes(),
            _ => self.navigation()?.has_changes(),
        })
    }

    pub(super) fn step_viewer(&mut self, back: bool, wrap: bool) -> Option<bool> {
        Some(match self.doc.as_mut()? {
            Document::Images(pics) => self.view.zoom.step(pics, back, wrap),
            Document::Pdf(pages) => pages.step_change(back, wrap),
            _ => self.navigation_mut()?.step_change(back, wrap),
        })
    }

    pub(super) fn formatted_return(&self) -> bool {
        matches!(self.doc, Some(Document::Json(_)))
            && (self.archive.entry.is_some()
                || self.history.files.back().is_some_and(|visit| {
                    visit.options.format == Format::Formatted
                        && visit.archive.same(&self.archive)
                        && self
                            .current
                            .as_ref()
                            .is_some_and(|file| file.path == visit.hit.path)
                }))
    }

    // Later views of this file start from what was found in it.
    pub(super) fn settle_format(&mut self) {
        let Some(hit) = &self.current else { return };
        let DisplayInfo { file, format, .. } = self.display_info(&hit.path);
        let mut options = self.view.options.settle(file);
        // On its own, either version would open as a preview.
        let preview = file.table.is_some() || file.terminal || file.format == Format::Image;
        if options.format == Format::Auto && format == Format::Text && preview {
            options.format = Format::Text;
            options.language.get_or_insert(file.language);
        }
        self.view.options = options;
    }

    fn display_info(&self, path: &str) -> DisplayInfo {
        let options = self.view.options;
        let (file, format, encoding) = match &self.doc {
            Some(Document::Text(t)) if t.is_hex() => (t.file_info, Format::Hex, ""),
            Some(Document::Text(t)) => {
                let format = match options.format {
                    Format::Formatted => Format::Formatted,
                    _ if options.terminal(t.file_info) => Format::Terminal,
                    _ => Format::Text,
                };
                (t.file_info, format, t.encoding)
            }
            Some(Document::Table(table)) => (table.info, Format::Table, table.encoding),
            Some(Document::Markdown(page)) => (page.info, Format::Markdown, page.encoding),
            Some(Document::Archive(dir)) => (dir.index.info, Format::Archive, ""),
            Some(Document::Images(images)) => (images.file_info, images.format(), ""),
            Some(Document::Pdf(pages)) => (pages.info, Format::Pdf, ""),
            Some(Document::Font(font)) => (font.info, Format::Font, ""),
            Some(Document::Json(tree)) => {
                let (file, encoding) = tree.info();
                (file, Format::JsonExplorer, encoding)
            }
            Some(Document::Missing | Document::Error { .. }) | None => {
                let file = match self.doc {
                    Some(Document::Error { info, .. }) => info,
                    _ => None,
                };
                let file =
                    file.unwrap_or_else(|| FileInfo::expect(self.archive.name().unwrap_or(path)));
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
        let (_, format, language) = alternative(self, info, options)?;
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

fn overlap<'a>(
    overlaps: &'a Overlaps,
    hit: &Hit,
    format: Format,
    file: FileInfo,
    snapshot: Option<&Snapshot>,
) -> Option<&'a Arc<Overlap>> {
    let text = format == Format::Text && file.source_lines();
    // The same path on disk can hold other lines than the comparison.
    let known = text && hit.in_comparison(snapshot);
    overlaps.get(&hit.path).filter(|_| known)
}

// The view that the switch leads to, and what it does.
type Alternative = (&'static str, Format, Option<Language>);

fn alternative(session: &Session, info: DisplayInfo, options: Options) -> Option<Alternative> {
    let DisplayInfo {
        file,
        format: actual,
        ..
    } = info;
    if let Some(Document::Error { info, error, .. }) = &session.doc {
        return recovery(*info, error, actual, options);
    }
    let source = options.language_of(file);
    match (actual, file.format) {
        // A database, or not known until the file is read.
        (Format::Table, Format::Hex | Format::Table) => None,
        (Format::Table, Format::Archive) => Some(("Browse workbook parts", Format::Archive, None)),
        (Format::Table, _) => Some((
            "Show this cell in the source",
            Format::Text,
            Some(file.language),
        )),
        (Format::Text | Format::Archive | Format::Hex, _) if file.table.is_some() => {
            Some(("View cells as a table", Format::Table, None))
        }
        (Format::Image, _) if file.lines => Some(("Read the source", Format::Text, None)),
        (Format::Text, Format::Image) => Some(("Preview the image", Format::Image, None)),
        // Nobody reads a file that is a single line.
        (Format::Text, _)
            if formatted::offered(source) && (source == Language::XML || minified(session)) =>
        {
            Some((formatted::title(source), Format::Formatted, Some(source)))
        }
        (Format::Text | Format::Formatted, _) if source == Language::JSON => {
            Some(("Inspect JSON field in explorer", Format::JsonExplorer, None))
        }
        (Format::JsonExplorer, _) if session.formatted_return() => Some((
            "Show field in formatted JSON",
            Format::Formatted,
            Some(Language::JSON),
        )),
        (Format::JsonExplorer, _) => Some((
            "Show field in JSON source",
            Format::Text,
            Some(Language::JSON),
        )),
        (Format::Formatted, _) => {
            Some(("Show this place in the source", Format::Text, Some(source)))
        }
        (Format::Markdown, _) => Some((
            "Show this place in the source",
            Format::Text,
            Some(Language::MARKDOWN),
        )),
        (Format::Text, _) if source == Language::MARKDOWN => {
            Some(("Preview the page", Format::Markdown, None))
        }
        (Format::Terminal, _) => Some((
            "Show this place in the source",
            Format::Text,
            Some(file.language),
        )),
        (Format::Text, _) if file.terminal => {
            Some(("Preview the terminal output", Format::Terminal, None))
        }
        (Format::Hex, Format::Pdf) => Some(("View PDF pages", Format::Pdf, None)),
        (Format::Hex, Format::Font) => Some(("View the font", Format::Font, None)),
        _ => None,
    }
}

fn minified(session: &Session) -> bool {
    const LONG: usize = 1000;
    let Some(Document::Text(t)) = &session.doc else {
        return false;
    };
    (t.lines.iter().flatten()).any(|line| line.raw.len() > LONG)
}

// What a file that failed to open can still be read as.
fn recovery(
    file: Option<FileInfo>,
    error: &anyhow::Error,
    failed: Format,
    options: Options,
) -> Option<Alternative> {
    let Some(file) = file else {
        // Nothing of it could be unpacked.
        let packed = error.is::<crate::pages::Compression>();
        return packed.then_some(("Show compressed bytes", Format::Compressed, None));
    };
    match failed {
        Format::Text => None,
        Format::Hex if options.format != Format::Auto => None,
        Format::Table if file.format == Format::Archive => {
            Some(("Browse archive", Format::Archive, None))
        }
        _ if file.lines && failed != Format::Hex => {
            // Keep the choice of a language for a file without one.
            let chosen = matches!(failed, Format::JsonExplorer | Format::Formatted)
                && file.language == Language::PLAIN;
            let language = chosen.then(|| options.language.unwrap_or(Language::JSON));
            Some(("Show source", Format::Text, language))
        }
        _ => Some(("Show Hex", Format::Hex, None)),
    }
}

impl App {
    pub(super) fn explore_json(&mut self) {
        let mut options = self.session.view.options;
        if matches!(
            self.session.doc,
            Some(Document::Json(_) | Document::Error { .. })
        ) {
            options.format = if self.session.formatted_return() {
                Format::Formatted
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

    pub(super) fn can_format(&self) -> bool {
        let r = &self.session;
        self.loading.is_none() && matches!(&r.doc, Some(Document::Text(t)) if r.view.formattable(t))
    }

    pub(super) fn switch_formatted(&mut self) {
        let Some(Document::Text(t)) = &self.session.doc else {
            return;
        };
        let options = self.session.view.options;
        self.interpret(Options {
            format: match options.format {
                Format::Formatted => Format::Text,
                _ => Format::Formatted,
            },
            language: Some(options.language_of(t.file_info)),
            ..options
        });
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
        let translate =
            (view.options.format == Format::Formatted) != (options.format == Format::Formatted);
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
                let diff =
                    view.mode == Mode::Compare && t.comparison != crate::document::Comparison::Same;
                if view.selection.is_some()
                    || !diff && (view.scroll != Vec2::ZERO || view.reading_page != 0)
                {
                    view.reading_position(t)
                } else {
                    None
                }
            }
            // Without its codes, a line has other columns.
            Document::Text(t)
                if view.options.resolve(t.file_info).is_text()
                    && text
                    && view.options.terminal(t.file_info) != options.terminal(t.file_info) =>
            {
                let moved = view.selection.is_some() || view.scroll != Vec2::ZERO;
                moved
                    .then(|| view.reading_position(t))
                    .flatten()
                    .map(|(side, line, _)| (side, line, 0))
            }
            Document::Table(_) if target == Format::Archive => None,
            Document::Archive(_) if target == Format::Table => None,
            Document::Text(t)
                if view.json_text(t) && options.format == Format::JsonExplorer
                    || view.formattable(t) && text && translate =>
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
                Jump::Formatted { side, line, column }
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
                None | Some(Document::Missing | Document::Error { .. })
            )
        {
            return;
        }
        self.session.view.hover = None;
        self.jobs.cancel_hover();
        if previous.encoding == options.encoding
            && self.loading.is_none()
            && let Some(Document::Text(t)) = &self.session.doc
            && !t.is_hex()
            && previous.format != Format::Formatted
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
            Some(Document::Error { error, .. }) if options.format == Format::Text => {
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
impl Session {
    pub(super) fn can_ignore_space(&self) -> bool {
        self.view.mode != Mode::Previous && self.only().is_none() && self.change().is_some()
    }
}

#[test]
fn a_preview_leads_to_the_source_and_back() {
    use crate::pages::Source;
    let session = Session::new(Location::worktree("shop".into()));
    let there = |path: &str, sides: [Option<&str>; 2], options: Options| {
        let sources = sides.map(|s| Some(Source::bytes(s?.into())));
        let file = FileInfo::detect(path, &sources, 0);
        let info = DisplayInfo {
            file,
            format: options.resolve(file),
            encoding: "UTF-8",
        };
        let (_, format, language) = alternative(&session, info, options).unwrap();
        Options {
            format,
            language,
            ..options
        }
    };
    let log = "\x1b[32mok\x1b[m\n";
    // A comparison starts with the source.
    for (path, sides, first) in [
        ("a.log", [None, Some(log)], Format::Text),
        ("a.log", [Some("ok"), Some(log)], Format::Terminal),
        ("a.csv", [None, Some("a,b")], Format::Text),
        ("a.svg", [None, Some("<svg/>")], Format::Text),
        ("a.md", [None, Some("# A")], Format::Markdown),
    ] {
        let switched = there(path, sides, Options::default());
        assert_eq!(switched.format, first, "{path}");
        let back = there(path, sides, switched);
        assert_eq!(first == Format::Text, back.format != Format::Text, "{path}");
    }
}
