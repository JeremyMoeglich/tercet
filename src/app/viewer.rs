use super::*;
use crate::{
    document::{Pagination, Text},
    language::Language,
    pages::FileInfo,
};

impl Document {
    pub(super) fn info(&self, options: Options) -> (FileInfo, Format, &'static str) {
        match self {
            Self::Text(t) => (
                t.file_info,
                if t.book.as_ref().is_some_and(|b| b.hex) {
                    Format::Hex
                } else if options.format == Format::JsonFormatted {
                    Format::JsonFormatted
                } else {
                    Format::Text
                },
                t.encoding,
            ),
            Self::Images(images) => (
                images.file_info,
                if images.pdf.is_some() {
                    Format::Pdf
                } else {
                    Format::Image
                },
                "",
            ),
            Self::Json(tree) => {
                let (file, encoding) = tree.info();
                (file, Format::JsonExplorer, encoding)
            }
        }
    }
}

// Move annotations use raw source coordinates.
pub(super) fn links<'a>(
    moves: &'a crate::moves::Links,
    path: &str,
    format: Format,
) -> &'a [crate::moves::Link] {
    if format == Format::JsonFormatted {
        &[]
    } else {
        moves.get(path).map(Vec::as_slice).unwrap_or_default()
    }
}

fn name(format: Format, lang: Language, svg: bool) -> &'static str {
    match format {
        Format::Auto => "Automatic",
        Format::Image if svg => "SVG preview",
        Format::Image => "Image preview",
        Format::Hex => "Hex",
        Format::Pdf => "PDF pages",
        Format::JsonExplorer => "JSON explorer",
        Format::JsonFormatted => "Formatted JSON",
        Format::Text => lang.0,
    }
}

pub(super) fn alternative(
    file: FileInfo,
    actual: Format,
    options: Options,
) -> Option<(Icon, &'static str, Format, Option<Language>)> {
    let source = options.language.unwrap_or(file.language);
    match (actual, file.format) {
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
            "Open JSON explorer",
            Format::JsonExplorer,
            None,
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
    for format in [Format::Image, Format::Pdf, Format::JsonExplorer] {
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
                Format::Hex => &["binary", "bytes"],
                Format::Text if lang == Language::PLAIN => &["text", "source"],
                Format::Text if lang == Language::XML => &["svg source"],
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
    pub(super) fn failed_comparison(&self) -> bool {
        !self.review.filter.all
            && self.review.cmp.is_some()
            && self.review.s.is_none()
            && !self.problem.is_empty()
            && self.review.current.is_none()
    }

    pub(super) fn empty_viewer(&mut self, ui: &mut Ui) {
        let r = &self.review;
        ui.add_space((ui.available_height() - 210.).max(0.) * 0.45);
        if r.root.as_os_str().is_empty() {
            ui.label(RichText::new("Open a folder or Git worktree").size(20.));
            if button(ui, hint(ui, "Browse scopes", keys::SCOPES), true).clicked() {
                self.dialog(Dialog::Scopes);
            }
        } else if self.failed_comparison() {
            ui.label(RichText::new("Comparison unavailable").size(20.));
            ui.add(Label::new(label(&self.problem, MINUS)).wrap());
            ui.add_space(6.);
            if button(ui, "Compare HEAD to working tree", true).clicked() {
                self.switch(
                    ui.ctx(),
                    self.review.root.clone(),
                    Some(Compare {
                        base: "HEAD".into(),
                        target: String::new(),
                    }),
                    true,
                );
            }
            if button(ui, hint(ui, "Switch worktree", keys::WORKTREES), false).clicked() {
                self.dialog(Dialog::Trees);
            }
            if button(ui, "Browse files on disk", false).clicked() {
                self.sidebar_hidden = false;
                self.show_all(true);
            }
            if button(ui, hint(ui, "Switch scope", keys::SCOPES), false).clicked() {
                self.dialog(Dialog::Scopes);
            }
        } else if (self.busy && !r.filter.all && r.s.is_none())
            || (r.rows.is_empty() && r.filtering)
        {
            ui.spinner();
            ui.label(label(
                if r.filter.all {
                    "Reading folder…"
                } else {
                    "Reading changes…"
                },
                DIM,
            ));
        } else {
            let empty = r.rows.is_empty();
            let title = if empty {
                r.empty_list()
            } else {
                "Select a file"
            };
            ui.label(RichText::new(title).size(20.));
            ui.add_space(8.);
            if empty && r.filter.active() {
                if button(ui, "Clear filters", true).clicked() {
                    self.review.filter.clear();
                    self.refilter();
                }
            } else if empty && r.filter.all {
                if button(ui, hint(ui, "Refresh folder", keys::REFRESH), true).clicked() {
                    self.refresh();
                }
            } else {
                if empty && button(ui, "Browse files on disk", true).clicked() {
                    self.sidebar_hidden = false;
                    self.show_all(true);
                }
                if button(ui, hint(ui, "Open file", keys::FILES), !empty).clicked() {
                    self.dialog(Dialog::Paths)
                }
            }
        }
    }

    pub(super) fn text_services(&self, t: &Arc<Text>) {
        let lang = self
            .review
            .view
            .options
            .language
            .unwrap_or(t.file_info.language);
        if t.book.as_ref().is_some_and(|b| b.hex) {
            return;
        }
        self.jobs.highlight(t, lang);
        if t.book.is_none()
            && self.review.view.mode != Mode::Previous
            && crate::lsp::primary(lang)
            && let Some(hit) = &self.review.current
            && (hit.disk || self.review.s.as_ref().is_some_and(|s| s.right.is_none()))
        {
            self.jobs
                .prepare(self.review.root.clone(), hit.relative().into_owned(), lang);
        }
    }

    pub(super) fn interpret(&mut self, options: Options) {
        let Some(hit) = &self.review.current else {
            return;
        };
        if options == Options::default() {
            self.review.interpretations.remove(&hit.path);
        } else {
            self.review
                .interpretations
                .insert(hit.path.clone(), options);
        }
        let previous = std::mem::replace(&mut self.review.view.options, options);
        if options == previous && self.review.doc.as_ref().is_some_and(Result::is_ok) {
            return;
        }
        self.review.view.hover = None;
        self.jobs.cancel_hover();
        if previous.encoding == options.encoding
            && !self.loading
            && let Some(Ok(Document::Text(t))) = &self.review.doc
            && !t.book.as_ref().is_some_and(|b| b.hex)
            && previous.format != Format::JsonFormatted
            && options.resolve(t.file_info) == Format::Text
        {
            self.review.view.overview = Default::default();
            self.text_services(t);
            for neighbor in self.review.view.paging.neighbors.iter().flatten() {
                self.jobs.highlight(
                    neighbor,
                    options.language.unwrap_or(neighbor.file_info.language),
                );
            }
            return;
        }
        self.review.view.find.close();
        self.review.view.zoom = Default::default();
        self.review.view.preferred_column = None;
        self.review.block = 0;
        self.review.doc = None;
        self.review.pending = true;
        self.load(None);
    }

    pub(super) fn viewer_picker(&mut self, ctx: &Context) {
        let Some(hit) = &self.review.current else {
            self.close();
            return;
        };
        let file = self
            .review
            .doc
            .as_ref()
            .and_then(|d| d.as_ref().ok())
            .map(|doc| doc.info(self.review.view.options).0)
            .unwrap_or_else(|| FileInfo::for_path(&hit.path));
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
        let key = |key| ctx.input(|i| i.key_pressed(key));
        let width = (ctx.content_rect().width() - 32.).clamp(170., 328.);
        let height = (ctx.content_rect().bottom() - anchor.bottom() - 90.).clamp(54., 432.);
        let menu = anchored(
            ctx,
            Id::unique("viewer-picker"),
            anchor,
            true,
            width,
            |ui| {
                let edit = ui.add(
                    TextEdit::singleline(&mut self.query)
                        .id_salt("filter-viewers")
                        .desired_width(width)
                        .margin(7)
                        .hint_text("View, language or file extension"),
                );
                let first = std::mem::take(&mut self.focus);
                if first {
                    edit.request_focus();
                }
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
                let scroll = picker_list(
                    ui,
                    height,
                    27.,
                    choices.len(),
                    &mut self.chosen,
                    first || edit.changed(),
                )
                .id_salt("views");
                if key(Key::Enter) {
                    picked = Some(choices[self.chosen]);
                }
                scroll.show_rows(ui, 27., choices.len(), |ui, range| {
                    for i in range {
                        let c = choices[i];
                        let lang = c.language.unwrap_or_default();
                        let (rect, r) =
                            ui.allocate_exact_size(vec2(ui.available_width(), 27.), Sense::click());
                        let p = ui.painter().with_clip_rect(rect);
                        let ink =
                            self.foil
                                .row(&p, Surface::Picker, rect, i == self.chosen, r.hovered());
                        let at = rect.left_center();
                        let icon = at + vec2(16., 0.);
                        let detail = match c.format {
                            Format::Auto => {
                                self.icons.paint(&p, Icon::RefreshCw, icon, 14., ink.dim);
                                name(file.format, file.language, svg)
                            }
                            Format::Image => {
                                self.icons.paint(&p, Icon::Image, icon, 15., ink.dim);
                                ""
                            }
                            Format::Hex => {
                                self.icons.paint(&p, Icon::Binary, icon, 15., ink.dim);
                                "Binary"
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
        } else if key(Key::Escape)
            || (ctx.input(|i| i.pointer.any_pressed())
                && !menu.contains_pointer()
                && !ctx.input(|i| i.pointer.hover_pos().is_some_and(|p| anchor.contains(p))))
        {
            self.close();
        }
    }
}

impl FileInfo {
    pub(super) fn description(self) -> Option<String> {
        match self.bytes {
            [Some(a), Some(b)] => Some(format!("{a} → {b} bytes   ({:+})", b as i128 - a as i128)),
            [Some(n), None] | [None, Some(n)] => Some(format!("{n} bytes")),
            _ => None,
        }
    }

    pub(super) fn for_path(path: &str) -> Self {
        Self {
            format: match extension(path).as_str() {
                "pdf" => Format::Pdf,
                "svg" | "png" | "jpeg" | "jpg" | "webp" | "gif" | "bmp" | "ico" => Format::Image,
                _ => Format::Text,
            },
            language: Language::detect(path, ""),
            ..Default::default()
        }
    }
}

pub(super) fn menus(
    ui: &mut Ui,
    icons: &Icons,
    options: &mut Options,
    (file, actual, encoding): (FileInfo, Format, &str),
    tight: bool,
    narrow: bool,
) -> Response {
    let lang = options.language.unwrap_or(file.language);
    let svg = file.format == Format::Image && file.language == Language::XML;
    let title = name(actual, lang, svg);
    let toggle = ui
        .add_sized(
            vec2(
                if narrow {
                    56.
                } else if tight {
                    93.
                } else if actual.has_encoding() {
                    150.
                } else {
                    132.
                },
                27.,
            ),
            Button::new(label(if narrow { "View" } else { title }, FG))
                .right_text(icons.image(Icon::ChevronDown, DIM))
                .truncate(),
        )
        .on_hover_text(hint(
            ui,
            &format!("Change view or language · {title}"),
            keys::VIEWER,
        ));
    if actual.has_encoding() {
        let selected = if options.encoding == 0 {
            if encoding.is_empty() {
                "Auto"
            } else {
                encoding
            }
        } else {
            ENCODINGS[options.encoding]
        };
        ComboBox::from_id_salt("encoding")
            .selected_text(if narrow { "Aa" } else { selected })
            .width(if narrow {
                50.
            } else if tight {
                86.
            } else {
                110.
            })
            .show_ui(ui, |ui| {
                for (i, enc) in ENCODINGS.iter().enumerate() {
                    ui.selectable_value(&mut options.encoding, i, *enc);
                }
            })
            .response
            .on_hover_text(format!("Text encoding · {selected}"));
    }
    toggle
}

pub(super) fn pdf_controls(
    ui: &mut Ui,
    icons: &Icons,
    pdf: &Pagination,
    active: bool,
    loading: bool,
) -> Option<usize> {
    let [a, b] = pdf.counts;
    let count = a.max(b);
    let mut page = pdf.page + 1;
    ui.horizontal(|ui| {
        ui.add_space(8.);
        let ctx = ui.ctx().clone();
        let key = |k| active && !loading && ctx.input(|i| i.key_pressed(k));
        if icons
            .button(ui, Icon::ArrowLeft, "", false)
            .on_hover_text("Previous page   Page Up")
            .clicked()
            || key(Key::PageUp)
        {
            page = page.saturating_sub(1).max(1);
        }
        ui.add(
            DragValue::new(&mut page)
                .range(1..=count)
                .speed(0.1)
                .update_while_editing(false),
        );
        ui.label(label(format!("of {count}"), DIM));
        if icons
            .button(ui, Icon::ArrowRight, "", false)
            .on_hover_text("Next page   Page Down")
            .clicked()
            || key(Key::PageDown)
        {
            page = (page + 1).min(count);
        }
        if loading {
            ui.spinner();
        }
        if a != b && a.min(b) > 0 {
            ui.label(label(format!("Previous {a}    Current {b}"), DIM));
            if page > a.min(b) {
                let (message, color) = if page > a {
                    ("Added page", PLUS)
                } else {
                    ("Removed page", MINUS)
                };
                ui.label(label(message, color));
            }
        }
    });
    (page != pdf.page + 1).then_some(page - 1)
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

pub(super) fn whitespace(ui: &mut Ui, icons: &Icons, view: &mut View, comparing: bool) -> bool {
    let control = icons.button(ui, Icon::Pilcrow, "", view.whitespace);
    if control.clicked() {
        view.whitespace ^= true;
    }
    let mut toggle = false;
    let hint = if comparing {
        control.context_menu(|ui| {
            ui.checkbox(&mut view.whitespace, "Show whitespace and line endings");
            if ui
                .selectable_label(view.ignore_space, "Ignore whitespace in this comparison")
                .on_hover_text(
                    "Ignore changes to spaces, tabs and CR within lines, including inside strings",
                )
                .clicked()
            {
                toggle = true;
                ui.close();
            }
        });
        "Show whitespace and line endings · Right-click for comparison options"
    } else {
        "Show whitespace and line endings"
    };
    control.on_hover_text(hint);
    toggle
}

pub(super) fn file_info(ui: &mut Ui, r: &Review, format: Format) -> bool {
    let change = r.change();
    let conflict = change.is_some_and(|c| c.unmerged);
    let mut notes = Vec::new();
    if conflict {
        notes.push("Unresolved merge conflict".into());
    }
    if let Some(summary) = change.and_then(git_info) {
        notes.push(summary);
    }
    if format == Format::Text
        && !change.is_some_and(|c| c.modes.contains(&crate::git::SYMLINK))
        && let Some(Ok(Document::Text(t))) = &r.doc
    {
        let [a, b] = t.endings;
        let block = if t.book.is_some() {
            " in this block"
        } else {
            ""
        };
        if !a.is_empty() && !b.is_empty() && a != b {
            notes.push(format!("Line endings{block}   {a} → {b}"));
        } else if a.starts_with("Mixed") || b.starts_with("Mixed") {
            notes.push(format!("Mixed LF and CRLF{block}"));
        }
        let missing = [t.missing_newline(0), t.missing_newline(1)];
        let compare = r.view.mode == Mode::Compare;
        if missing != [false, false] {
            let side = match missing {
                [true, false] if compare => " in Previous",
                [false, true] if compare => " in Current",
                _ => "",
            };
            notes.push(format!("No final newline{side}"));
        }
    }
    let ignoring = matches!(&r.doc, Some(Ok(Document::Text(t))) if t.comparison == crate::document::Comparison::IgnoreSpace);
    if notes.is_empty() && !ignoring {
        return false;
    }
    let message = notes.join("    ·    ");
    let mut reset = false;
    Frame::new()
        .fill(PANEL)
        .inner_margin(Margin::symmetric(14, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if ignoring {
                    reset = button(ui, "Ignoring whitespace  ×", true)
                        .on_hover_text("Include whitespace changes")
                        .clicked();
                }
                if !message.is_empty() {
                    ui.add(
                        Label::new(label(&message, if conflict { MINUS } else { DIM })).truncate(),
                    )
                    .on_hover_text(message);
                }
            });
        });
    reset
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
