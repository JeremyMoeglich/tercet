use super::*;
use crate::{language::Language, pages::FileInfo};

impl Review {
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

    pub(super) fn file_info(&self, path: &str) -> (FileInfo, Format, &'static str) {
        let options = self.view.options;
        match &self.doc {
            Some(Document::Text(t)) => (
                t.file_info,
                if t.book.as_ref().is_some_and(|b| b.hex) {
                    Format::Hex
                } else if options.format == Format::JsonFormatted {
                    Format::JsonFormatted
                } else {
                    Format::Text
                },
                if t.book.as_ref().is_some_and(|b| b.hex) {
                    ""
                } else {
                    t.encoding
                },
            ),
            Some(Document::Table(table)) => (table.info, Format::Table, table.encoding),
            Some(Document::Archive(dir)) => (dir.index.info, Format::Archive, ""),
            Some(Document::Images(images)) => (images.file_info, images.format(), ""),
            Some(Document::Json(tree)) => {
                let (file, encoding) = tree.info();
                (file, Format::JsonExplorer, encoding)
            }
            _ => {
                let file = FileInfo::for_path(self.archive.name().unwrap_or(path));
                (file, options.resolve(file), "")
            }
        }
    }
}

// Move annotations use raw source coordinates.
pub(super) fn links<'a>(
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

pub(super) fn name(format: Format, lang: Language, svg: bool) -> &'static str {
    match format {
        Format::Auto => "Automatic",
        Format::Image if svg => "SVG preview",
        Format::Image => "Image preview",
        Format::Hex => "Hex",
        Format::Compressed => "Compressed bytes",
        Format::Archive => "Archive",
        Format::Table => "Table",
        Format::Video => "Video",
        Format::Pdf => "PDF pages",
        Format::JsonExplorer => "JSON explorer",
        Format::JsonFormatted => "Formatted JSON",
        Format::Text => lang.0,
    }
}

pub(super) fn alternative(
    review: &Review,
    file: FileInfo,
    actual: Format,
    options: Options,
) -> Option<(Icon, &'static str, Format, Option<Language>)> {
    let source = options.language.unwrap_or(file.language);
    match (actual, file.format) {
        (Format::Table, Format::Archive) => {
            Some((Icon::File, "Browse workbook parts", Format::Archive, None))
        }
        (Format::Table, _) => Some((
            Icon::CodeXml,
            "Show this cell in the source   Enter",
            Format::Text,
            Some(file.language),
        )),
        (Format::Text | Format::Archive, _) if file.table.is_some() => {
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
            "Inspect JSON field in explorer   F12",
            Format::JsonExplorer,
            None,
        )),
        (Format::JsonExplorer, _) if review.formatted_return() => Some((
            Icon::CodeXml,
            "Show field in formatted JSON   F12",
            Format::JsonFormatted,
            Some(Language::JSON),
        )),
        (Format::JsonExplorer, _) => Some((
            Icon::CodeXml,
            "Show field in JSON source   F12",
            Format::Text,
            Some(Language::JSON),
        )),
        (Format::Hex, Format::Pdf) => Some((Icon::FileText, "View PDF pages", Format::Pdf, None)),
        _ => None,
    }
}

fn choices(file: FileInfo, options: Options, query: &str) -> Vec<Options> {
    let q = query.trim().trim_start_matches('.').to_lowercase();
    let mut list = Vec::new();
    let mut add = |format, language| {
        let choice = Options {
            format,
            language,
            encoding: options.encoding,
        };
        if !list.contains(&choice) {
            list.push(choice);
        }
    };
    add(Format::Auto, None);
    if file.table.is_some() {
        add(Format::Table, None);
    }
    if file.format != Format::Text {
        add(file.format, None);
    }
    add(Format::Text, Some(file.language));
    if file.language == Language::JSON
        || options.language == Some(Language::JSON)
        || options.format == Format::JsonExplorer
    {
        add(Format::Text, Some(Language::JSON));
        add(Format::JsonExplorer, None);
        add(Format::JsonFormatted, Some(Language::JSON));
    }
    if options.format != Format::Auto && options.format != Format::Text
        || options.language.is_some()
    {
        add(options.format, options.language);
    }
    add(Format::Text, Some(Language::PLAIN));
    add(Format::Hex, None);
    if file.compressed() {
        add(Format::Compressed, None);
    }
    // Keep relevant views at the top. Unlikely overrides remain searchable.
    let pinned = list.len();
    for &language in Language::all() {
        let c = Options {
            format: Format::Text,
            language: Some(language),
            encoding: options.encoding,
        };
        if !list[..pinned].contains(&c) {
            list.push(c);
        }
    }
    for format in [
        Format::Image,
        Format::Pdf,
        Format::Video,
        Format::Table,
        Format::Archive,
        Format::JsonExplorer,
    ] {
        let c = Options {
            format,
            language: None,
            encoding: options.encoding,
        };
        if !list[..pinned].contains(&c) {
            list.push(c);
        }
    }
    if !list.iter().any(|c| c.format == Format::JsonFormatted) {
        list.push(Options {
            format: Format::JsonFormatted,
            language: Some(Language::JSON),
            encoding: options.encoding,
        });
    }
    if q.is_empty() {
        return list;
    }
    let mut ranked = list
        .into_iter()
        .filter_map(|choice| {
            let lang = choice.language.unwrap_or_default();
            let lower = name(choice.format, lang, false).to_lowercase();
            let aliases: &[&str] = match choice.format {
                Format::Image => &[
                    "svg", "png", "jpeg", "jpg", "gif", "webp", "bmp", "ico", "preview",
                ],
                Format::Video => &[
                    "mp4", "mkv", "webm", "mov", "avi", "mpeg", "h264", "hevc", "vp9", "av1",
                    "movie",
                ],
                Format::Table => &[
                    "spreadsheet",
                    "excel",
                    "csv",
                    "tsv",
                    "xlsx",
                    "xlsm",
                    "workbook",
                    "cells",
                ],
                Format::Hex => &["binary", "bytes"],
                Format::Compressed => &["raw", "gzip", "zstd"],
                Format::Archive => &["zip", "tar", "tgz", "jar"],
                Format::Text if lang == Language::PLAIN => &["text", "source"],
                Format::Text if lang == Language::XML => &["svg source"],
                Format::Text if lang == Language::JSON => &["json source"],
                Format::JsonFormatted => &[
                    "pretty",
                    "pretty print",
                    "format",
                    "oxc",
                    "oxfmt",
                    "json format",
                ],
                Format::JsonExplorer => &[
                    "tree",
                    "structured",
                    "columns",
                    "jsonhero",
                    "json hero",
                    "explorer",
                ],
                _ => &[],
            };
            let score = if lower == q {
                0
            } else if aliases.contains(&q.as_str())
                || choice
                    .language
                    .is_some_and(|l| l.extensions().any(|e| e.eq_ignore_ascii_case(&q)))
            {
                1
            } else if lower.starts_with(&q) {
                2
            } else if lower.contains(&q) || aliases.iter().any(|a| a.contains(&q)) {
                3
            } else {
                return None;
            };
            Some((score, choice))
        })
        .collect::<Vec<_>>();
    ranked.sort_by_key(|r| r.0);
    ranked.into_iter().map(|(_, c)| c).collect()
}

impl App {
    pub(super) fn file_error(&mut self, ui: &mut Ui) {
        let r = &self.review;
        let Some(Document::Error(error)) = &r.doc else {
            return;
        };
        ui.add_space((ui.available_height() - 112.).max(0.) * 0.4);
        if r.change().is_some_and(|c| c.conflict.is_some())
            && r.s.as_ref().is_some_and(|s| s.indexed())
            && let Some(hit) = &r.current
        {
            ui.label("There is no single staged version until the conflict is resolved.");
            ui.add_space(6.);
            if button(ui, "Compare HEAD to disk", true).clicked() {
                let path = hit.path.clone();
                self.review_layer(ui.ctx(), Local::All, &path);
            }
            return;
        }
        let format = r.view.options.format;
        let labels = r.file_labels();
        let failed = error
            .downcast_ref::<crate::document::Side>()
            .map(|side| side.0)
            .filter(|_| {
                r.view.mode == Mode::Compare
                    && r.change().is_some()
                    && r.only().is_none()
                    && r.entry_only().is_none()
            });
        let video = error.is::<crate::document::video::Problem>();
        let json = matches!(format, Format::JsonExplorer | Format::JsonFormatted);
        if error.is::<crate::document::Side>() || json {
            let title = match format {
                Format::JsonExplorer => "Cannot open JSON explorer",
                Format::JsonFormatted => "Cannot format JSON",
                _ if video => "Cannot preview video",
                _ => "Cannot open file",
            };
            let title = match failed {
                Some(i) => format!("{} · {title}", labels[i]),
                None => title.to_owned(),
            };
            ui.label(RichText::new(title).size(18.));
            ui.label(label(error.root_cause().to_string(), MINUS));
            ui.add_space(6.);
        } else {
            ui.label(label(format!("{error:#}"), MINUS));
        }
        if json && button(ui, hint(ui, "Show source", keys::DEFINITION), false).clicked() {
            self.explore_json();
            return;
        }
        if let Some(i) = failed
            && button(ui, format!("Open {} only", labels[1 - i]), false).clicked()
        {
            self.change_mode(if i == 0 {
                Mode::Current
            } else {
                Mode::Previous
            });
            return;
        }
        if json {
            return;
        }
        let open = commands::Action::FileOnDisk(Desktop::DefaultApp);
        if video && self.available(open) && button(ui, Desktop::DefaultApp.label(), false).clicked()
        {
            self.run(ui.ctx(), open);
            return;
        }
        let alternative = if let Some(crate::table::Problem(kind)) =
            error.downcast_ref::<crate::table::Problem>()
        {
            Some(if *kind == crate::table::Input::Workbook {
                ("Browse archive", Format::Archive)
            } else {
                ("Show source", Format::Text)
            })
        } else if error.is::<crate::pages::Compression>() {
            Some(("Show compressed bytes", Format::Compressed))
        } else if failed.is_some()
            || video
            || format == Format::Archive
            || error.is::<crate::pages::archive::Kind>()
        {
            Some(("Show Hex", Format::Hex))
        } else {
            None
        };
        if let Some((text, other)) = alternative
            && other != format
            && button(ui, text, false).clicked()
        {
            self.interpret(Options {
                format: other,
                ..r.view.options
            });
        } else if button(ui, hint(ui, "Retry", keys::REFRESH), false).clicked() {
            self.refresh();
        }
    }

    pub(super) fn missing_file(&mut self, ui: &mut Ui) {
        let r = &self.review;
        let title = match r.s.as_ref().and_then(|s| s.right.as_deref()) {
            Some(crate::git::INDEX) => "File missing from staging area",
            Some(_) => "File not in this revision",
            None => "File not on disk",
        };
        ui.add_space(ui.available_height().max(0.) * 0.4);
        ui.label(RichText::new(title).size(20.));
        ui.add_space(8.);
        if self.can_step_change() {
            if button(ui, hint(ui, "Next change", keys::NEXT_CHANGE), true).clicked() {
                self.step_changes(1);
            }
        } else if button(ui, hint(ui, "Go to file", keys::FILES), false).clicked() {
            self.dialog(Dialog::Paths);
        }
    }

    pub(super) fn empty_viewer(&mut self, ui: &mut Ui) {
        let r = &self.review;
        ui.add_space((ui.available_height() - 210.).max(0.) * 0.45);
        if self.unavailable()
            && let Some(problem) = self.warning()
        {
            let title = ui.label(RichText::new(problem.title.as_ref()).size(20.));
            if matches!(problem.action, commands::Action::Refresh) {
                ui.add(Label::new(label(problem.detail, DIM)).wrap());
            } else {
                title.on_hover_text(problem.detail);
            }
            ui.add_space(6.);
            let open = matches!(problem.action, commands::Action::Open(Dialog::Scopes));
            if let Some(action) = problem.control(ui, self.busy) {
                self.run(ui.ctx(), action);
            }
            if !open
                && self.review.location.comparison().is_some()
                && button(ui, "Browse files on disk", false).clicked()
            {
                self.sidebar_hidden = false;
                self.on_disk(ui.ctx());
            }
            if !open && button(ui, hint(ui, "Open project", keys::SCOPES), false).clicked() {
                self.dialog(Dialog::Scopes);
            }
        } else if (self.busy && !r.disk_list() && r.s.is_none())
            || (r.rows.is_empty() && r.filtering)
        {
            ui.spinner();
            ui.label(label(
                if r.disk_list() {
                    "Reading folder…"
                } else {
                    "Reading changes…"
                },
                DIM,
            ));
        } else {
            let empty = r.rows.is_empty();
            let (title, other) = if empty {
                r.empty_list()
            } else {
                ("Select a file".into(), None)
            };
            ui.label(RichText::new(title).size(20.));
            ui.add_space(8.);
            if let Some((name, action)) = &other
                && button(ui, name, true).clicked()
            {
                self.run(ui.ctx(), *action);
                return;
            }
            if empty && r.filter.active() {
                if button(ui, "Clear filters", other.is_none()).clicked() {
                    self.review.filter.clear();
                    self.refilter();
                }
            } else if empty && r.filter.all {
                if button(ui, hint(ui, "Refresh folder", keys::REFRESH), true).clicked() {
                    self.refresh();
                }
            } else {
                let browse = if r.snapshot() {
                    "Browse this snapshot"
                } else {
                    "Browse files on disk"
                };
                if empty && button(ui, browse, other.is_none()).clicked() {
                    self.sidebar_hidden = false;
                    self.show_all(true);
                }
                if button(ui, hint(ui, "Open file", keys::FILES), !empty).clicked() {
                    self.dialog(Dialog::Paths)
                }
            }
        }
    }

    pub(super) fn explore_json(&mut self) {
        let mut options = self.review.view.options;
        if matches!(
            self.review.doc,
            Some(Document::Json(_) | Document::Error(_))
        ) {
            options.format = if self.review.formatted_return() {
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

    // Follow the same field between source, table and JSON views.
    fn navigate_format(&mut self, options: Options) -> Option<()> {
        let r = &self.review;
        let view = &r.view;
        let translate = (view.options.format == Format::JsonFormatted)
            != (options.format == Format::JsonFormatted);
        let doc = r.doc.as_ref()?;
        let target = options.resolve(r.file_info(&r.current.as_ref()?.path).0);
        let text = target.is_text();
        let position = match doc {
            Document::Table(t) if text => t.source(),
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
        self.review.remember(visit.clone());
        visit.options = options;
        visit.viewport = None;
        visit.block = 0;
        visit.hit.line = None;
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
        self.review.leave_text();
        Some(())
    }

    pub(super) fn interpret(&mut self, options: Options) {
        if self.review.current.is_none() || self.navigate_format(options).is_some() {
            return;
        }
        let previous = std::mem::replace(&mut self.review.view.options, options);
        if options == previous
            && !matches!(
                self.review.doc,
                None | Some(Document::Missing | Document::Error(_))
            )
        {
            return;
        }
        self.review.view.hover = None;
        self.jobs.cancel_hover();
        if previous.encoding == options.encoding
            && self.loading.is_none()
            && let Some(Document::Text(t)) = &self.review.doc
            && !t.book.as_ref().is_some_and(|b| b.hex)
            && previous.format != Format::JsonFormatted
            && options.resolve(t.file_info) == Format::Text
        {
            self.review.view.overview = Default::default();
            self.text_services(t);
            for neighbor in self.review.view.paging.neighbors.iter().flatten() {
                self.text_services(neighbor);
            }
            return;
        }
        let jump = match &self.review.doc {
            Some(Document::Error(error)) if options.format == Format::Text => {
                crate::json::input::problem_line(error).map(|(side, line)| Jump::Line {
                    side,
                    line,
                    column: 0,
                })
            }
            _ => None,
        };
        let r = &mut self.review;
        r.view.find.close();
        r.view.zoom = Default::default();
        r.view.preferred_column = None;
        r.block = 0;
        r.doc = None;
        r.pending = Some(jump.unwrap_or(Jump::Start).into());
        r.leave_text();
        self.read_current(None);
    }

    pub(super) fn viewer_picker(&mut self, ctx: &Context) {
        let Some(hit) = &self.review.current else {
            self.close();
            return;
        };
        let file = self.review.file_info(&hit.path).0;
        let mut options = self.review.view.options;
        if options.format == Format::Text && options.language.is_none() {
            options.language = Some(file.language);
        }
        let svg = file.format == Format::Image && file.language == Language::XML;
        let anchor = if self.viewer_button.is_positive() {
            self.viewer_button
        } else {
            Rect::from_center_size(
                ctx.content_rect().center_top() + vec2(0., 72.),
                vec2(260., 1.),
            )
        };
        let mut picked = None;
        let width = (ctx.content_rect().width() - 32.).clamp(170., 328.);
        let height = (ctx.content_rect().bottom() - anchor.bottom() - 90.).clamp(54., 432.);
        // The click in the View menu can arrive in one frame with its
        // release. It opened this picker and cannot also dismiss it.
        let opening = self.focus;
        let menu = anchored(
            ctx,
            Id::unique("viewer-picker"),
            anchor,
            true,
            width,
            |ui| {
                let first = std::mem::take(&mut self.focus);
                let edit = search_field(
                    ui,
                    query_field(&mut self.query)
                        .id_salt("filter-viewers")
                        .hint_text("View, language or file extension"),
                    first,
                );
                let choices = choices(file, options, &self.query);
                if choices.is_empty() {
                    ui.label(label("No matching views", DIM));
                    return;
                }
                if first {
                    self.chosen = choices
                        .iter()
                        .position(|c| *c == options)
                        .unwrap_or_default();
                }
                if edit.changed() {
                    self.chosen = 0;
                }
                ui.add_space(3.);
                let step = list_step(ui, (height / 27.) as usize);
                let scroll = picker_list(
                    ui,
                    height,
                    27.,
                    choices.len(),
                    &mut self.chosen,
                    first || edit.changed(),
                    step,
                );
                if ctx.input(keys::enter) {
                    picked = Some(choices[self.chosen]);
                }
                scroll.show_rows(ui, 27., choices.len(), |ui, range| {
                    for i in range {
                        let c = choices[i];
                        let lang = c.language.unwrap_or_default();
                        let (rect, r) =
                            ui.allocate_exact_size(vec2(ui.available_width(), 27.), Sense::click());
                        let p = ui.painter().with_clip_rect(rect);
                        let ink = self.foil.row(
                            &p,
                            Surface::Picker,
                            rect,
                            (i == self.chosen).then_some(r.id),
                            r.hovered(),
                        );
                        let at = rect.left_center();
                        let icon = at + vec2(16., 0.);
                        let detail = match c.format {
                            Format::Auto => {
                                self.icons.paint(&p, Icon::RefreshCw, icon, 14., ink.dim);
                                name(file.automatic(), file.language, svg)
                            }
                            Format::Image => {
                                self.icons.paint(&p, Icon::Image, icon, 15., ink.dim);
                                ""
                            }
                            Format::Hex | Format::Compressed => {
                                self.icons.paint(&p, Icon::Binary, icon, 15., ink.dim);
                                "Binary"
                            }
                            Format::Table => {
                                self.icons.paint(&p, Icon::Table, icon, 15., ink.dim);
                                "CSV, TSV, XLSX"
                            }
                            Format::Archive => {
                                self.icons.file(&p, "x.zip", icon, ink.dim);
                                "ZIP, tar"
                            }
                            Format::Video => {
                                self.icons.file(&p, "x.mp4", icon, ink.dim);
                                "FFmpeg"
                            }
                            Format::Pdf => {
                                self.icons.file(&p, "x.pdf", icon, ink.dim);
                                ""
                            }
                            Format::JsonFormatted => {
                                self.icons.paint(&p, Icon::ListTree, icon, 15., ink.dim);
                                "Oxc"
                            }
                            Format::JsonExplorer => {
                                self.icons.paint(&p, Icon::Braces, icon, 15., ink.dim);
                                ""
                            }
                            Format::Text => {
                                let ext = lang.extensions().next().unwrap_or("");
                                self.icons.file(&p, &format!("x.{ext}"), icon, ink.dim);
                                if svg && lang == Language::XML {
                                    "SVG source"
                                } else if lang == file.language && lang != Language::PLAIN {
                                    "Source"
                                } else {
                                    ext
                                }
                            }
                        };
                        let title = name(c.format, lang, svg);
                        let end = p
                            .text(
                                at + vec2(32., 0.),
                                Align2::LEFT_CENTER,
                                title,
                                FontId::proportional(13.),
                                ink.fg,
                            )
                            .right();
                        let right = rect.right_center() - vec2(36., 0.);
                        if right.x - end > detail.chars().count() as f32 * 7. + 10. {
                            p.text(
                                right,
                                Align2::RIGHT_CENTER,
                                detail,
                                FontId::proportional(12.),
                                ink.dim,
                            );
                        }
                        if c == options {
                            self.icons.paint(
                                &p,
                                Icon::Check,
                                rect.right_center() - vec2(16., 0.),
                                15.,
                                ACCENT,
                            );
                        }
                        if r.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                            picked = Some(c);
                        }
                    }
                });
            },
        )
        .response;
        if let Some(c) = picked {
            self.close();
            self.interpret(c);
        } else if ctx.input(|i| i.key_pressed(Key::Escape))
            || (!opening && ctx.input(|i| i.pointer.any_pressed()) && !menu.contains_pointer())
        {
            self.close();
        }
    }
}

impl FileInfo {
    pub(super) fn description(self) -> Option<String> {
        let size = match self.bytes {
            [Some(a), Some(b)] => Some(format!("{a} → {b} bytes   ({:+})", b as i128 - a as i128)),
            [Some(n), None] | [None, Some(n)] => Some(format!("{n} bytes")),
            _ => None,
        }?;
        let Some(method) = self.packed.into_iter().rev().flatten().next() else {
            return Some(size);
        };
        Some(format!(
            "{size}   ·   {}   ·   Decompressed preview",
            method.label()
        ))
    }

    pub(super) fn for_path(path: &str) -> Self {
        Self {
            format: match extension(path).as_str() {
                "mp4" | "webm" | "mkv" | "mov" | "avi" | "mpeg" => Format::Video,
                "pdf" => Format::Pdf,
                "svg" | "png" | "jpeg" | "jpg" | "webp" | "gif" | "bmp" | "ico" => Format::Image,
                _ => Format::Text,
            },
            language: Language::detect(path, ""),
            ..Default::default()
        }
    }
}

pub(super) fn git_info(change: &crate::git::Change) -> Option<String> {
    use crate::git::{GITLINK, SYMLINK};
    let [a, b] = change.modes;
    let mode = |value| match value {
        SYMLINK => "Symbolic link",
        GITLINK => "Submodule",
        0o100755 => "Executable",
        _ => "Regular file",
    };
    let mut notes = Vec::new();
    if let Some(score) = change.similarity {
        notes.push(format!("Renamed   ·   {score}% similar"));
    }
    if a != 0 && b != 0 && a != b {
        notes.push(format!("{} {a:06o}  →  {} {b:06o}", mode(a), mode(b)));
    } else if matches!(a.max(b), SYMLINK | GITLINK | 0o100755) {
        notes.push(format!("{}   {:06o}", mode(a.max(b)), a.max(b)));
    }
    (!notes.is_empty()).then(|| notes.join("    ·    "))
}

impl Review {
    pub(super) fn can_ignore_space(&self) -> bool {
        self.view.mode != Mode::Previous && self.only().is_none() && self.change().is_some()
    }
}

impl App {
    pub(super) fn toggle_ignore_space(&mut self) {
        self.review.view.ignore_space ^= true;
        self.load(None);
    }
}

// Keep durable properties in the path tooltip. The extra row is for
// conflicts, mode changes, and differences that the text alone conceals.
pub(super) fn file_details(ui: &mut Ui, r: &Review, format: Format) {
    if let Some(summary) = r.change().and_then(git_info) {
        ui.weak(summary);
    }
    if let Some(Document::Images(pics)) = &r.doc
        && let Some(pdf) = pics.pdf()
    {
        let names = r.file_labels();
        for (i, count) in pdf.counts.into_iter().enumerate() {
            if count == 0 {
                continue;
            }
            let name = names[i];
            let unit = if count == 1 { "page" } else { "pages" };
            let size = pics.pics[i]
                .as_ref()
                .map(|p| format!("   ·   {} × {} pt", p.size.x, p.size.y))
                .unwrap_or_default();
            ui.weak(format!("{name}    {count} {unit}{size}"));
        }
    }
    if let Some(Document::Images(pics)) = &r.doc
        && let crate::document::Media::Video(player) = &pics.media
    {
        for (name, track) in r.file_labels().into_iter().zip(player.tracks()) {
            if let Some(track) = track {
                ui.weak(format!("{name}    {}", track.detail));
            }
        }
    }
    if format != Format::Text
        || r.change()
            .is_some_and(|c| c.modes.contains(&crate::git::SYMLINK))
    {
        return;
    }
    let Some(Document::Text(t)) = &r.doc else {
        return;
    };
    let names = r.file_labels();
    let block = if t.book.is_some() {
        " in this block"
    } else {
        ""
    };
    for (side, ending) in t.endings.into_iter().enumerate() {
        let detail = match (ending, t.missing_newline(side)) {
            ("", false) => continue,
            ("", true) => "No final newline".to_owned(),
            (e, false) => e.to_owned(),
            (e, true) => format!("{e}   ·   No final newline"),
        };
        let name = names[side];
        ui.weak(format!("{name}{block}   {detail}"));
    }
}

pub(super) fn file_notes(ui: &mut Ui, r: &Review, format: Format) -> Option<commands::Action> {
    use crate::git::{GITLINK, SYMLINK};
    let change = r.change();
    let conflict = change.and_then(|c| c.conflict);
    let mut notes = Vec::new();
    if let Some(why) = conflict {
        notes.push(why.label().into());
    }
    let partial = r.s.as_ref().is_some_and(|s| {
        r.current
            .as_ref()
            .is_some_and(|hit| !hit.external && s.partial.contains(&hit.path))
    });
    if let Some(c) = change {
        let [a, b] = c.modes;
        if (a != b || matches!(b, SYMLINK | GITLINK))
            && let Some(summary) = git_info(c)
        {
            notes.push(summary);
        }
    }
    if format == Format::Text
        && let Some(Document::Text(t)) = &r.doc
        && t.endings[0] != t.endings[1]
        && !t.endings.contains(&"")
    {
        let [a, b] = t.endings;
        let block = if t.book.is_some() {
            " in this block"
        } else {
            ""
        };
        notes.push(format!("Line endings{block}   {a} → {b}"));
    }
    let ignoring = r.change().is_some()
        && matches!(&r.doc, Some(Document::Text(t)) if t.comparison == crate::document::Comparison::IgnoreSpace);
    if notes.is_empty() && !ignoring && !partial {
        return None;
    }
    let message = notes.join("    ·    ");
    let mut action = None;
    Frame::new()
        .fill(PANEL)
        .inner_margin(Margin::symmetric(14, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if partial
                    && button(ui, "Staged version differs", true)
                        .on_hover_text("Review the staged version that would go in a commit")
                        .clicked()
                {
                    action = Some(commands::Action::Working(Local::Staged));
                }
                if ignoring
                    && button(ui, "Ignoring whitespace  ×", true)
                        .on_hover_text("Include whitespace changes")
                        .clicked()
                {
                    action = Some(commands::Action::IgnoreSpace);
                }
                if !message.is_empty() {
                    ui.add(
                        Label::new(label(message, if conflict.is_some() { MINUS } else { DIM }))
                            .truncate(),
                    );
                }
            });
        });
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn relevant_views_first_and_searchable_by_extension() {
        let list = |path, q| choices(FileInfo::for_path(path), Options::default(), q);
        let svg = list("a.svg", "");
        assert_eq!(svg[1].format, Format::Image);
        assert_eq!(svg[2].language, Some(Language::XML));
        let json = list("a.json", "");
        assert_eq!(json[1].language, Some(Language::JSON));
        assert_eq!(json[2].format, Format::JsonExplorer);
        assert_eq!(json[3].format, Format::JsonFormatted);
        assert_eq!(list("data.json", "pretty")[0], json[3]);
        assert_eq!(list("foo", "oxc")[0].format, Format::JsonFormatted);
        assert_eq!(list("data.json", "json")[0].format, Format::Text);
        assert_eq!(list("foo", "pdf")[0].format, Format::Pdf);
        assert_eq!(list("foo", ".tsx")[0].language, Some(Language("TSX")));
        assert_eq!(list("foo", "rs")[0].language, Some(Language("Rust")));
        assert_eq!(list("foo", "text")[0].language, Some(Language::PLAIN));
    }
}
