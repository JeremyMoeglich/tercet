//! Rank the available formats and languages for Open as.
use super::*;

fn choices(file: FileInfo, options: Options, query: &str) -> Vec<Options> {
    let options = options.settle(file);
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
    if file.language == Language::MARKDOWN {
        add(Format::Markdown, None);
    }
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
        Format::Markdown,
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
                Format::Audio => &["sound", "music"],
                Format::Table => &[
                    "spreadsheet",
                    "excel",
                    "csv",
                    "tsv",
                    "xlsx",
                    "xlsm",
                    "workbook",
                    "cells",
                    "sqlite",
                    "database",
                    "db",
                ],
                Format::Markdown => &["md", "preview", "rendered", "readme"],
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
    pub(in crate::app) fn viewer_picker(&mut self, ctx: &Context) {
        let Some(hit) = &self.session.current else {
            self.close();
            return;
        };
        let file = self.session.display_info(&hit.path).file;
        let mut options = self.session.view.options;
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
                            Format::Auto | Format::Lines => {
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
                                "CSV, XLSX, SQLite"
                            }
                            Format::Archive => {
                                self.icons.file(&p, "x.zip", icon, ink.dim);
                                "ZIP, tar"
                            }
                            Format::Video => {
                                self.icons.file(&p, "x.mp4", icon, ink.dim);
                                "FFmpeg"
                            }
                            Format::Audio => {
                                self.icons.file(&p, "x.mp3", icon, ink.dim);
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
                            Format::Markdown => {
                                self.icons.paint(&p, Icon::FileText, icon, 15., ink.dim);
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
