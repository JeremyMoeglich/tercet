//! Rank the available formats and languages for Open as.
use super::*;

fn choices(file: FileInfo, options: Options, query: &str) -> Vec<Options> {
    let options = options.settle(file);
    let q = query.trim().trim_start_matches('.').to_lowercase();
    // As in "svg source".
    let source = q.strip_suffix(" source");
    let q = source.unwrap_or(&q);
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
    for &format in Format::ALL {
        if matches!(
            format,
            Format::Auto | Format::Lines | Format::Text | Format::Compressed
        ) || list[..pinned].iter().any(|c| c.format == format)
        {
            continue;
        }
        list.push(Options {
            format,
            language: (format == Format::JsonFormatted).then_some(Language::JSON),
            encoding: options.encoding,
        });
    }
    if q.is_empty() {
        return list;
    }
    let mut ranked = list
        .into_iter()
        .filter(|choice| source.is_none() || choice.format == Format::Text)
        .filter_map(|choice| {
            let lang = choice.language.unwrap_or_default();
            let about = choice.format.about();
            let title = choice.format.title(lang).to_lowercase();
            let [short, detail] = [about.short, about.detail].map(str::to_lowercase);
            let mut terms = about.extensions.iter().chain(about.words);
            let score = if title == q {
                0
            } else if short == q
                || title.split(' ').any(|word| word == q)
                || terms.clone().any(|&term| term == q)
                || choice
                    .language
                    .is_some_and(|l| l.extensions().any(|e| e.eq_ignore_ascii_case(q)))
            {
                1
            } else if title.starts_with(q) {
                2
            } else if title.contains(q) || detail.contains(q) || terms.any(|term| term.contains(q))
            {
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
        let opening = self.picker.focus;
        let menu = anchored(
            ctx,
            Id::unique("viewer-picker"),
            anchor,
            true,
            width,
            |ui| {
                let first = std::mem::take(&mut self.picker.focus);
                let edit = search_field(
                    ui,
                    query_field(&mut self.picker.list.query)
                        .id_salt("filter-viewers")
                        .hint_text("View, language or file extension"),
                    first,
                );
                let choices = choices(file, options, &self.picker.list.query);
                if choices.is_empty() {
                    ui.label(label("No matching views", DIM));
                    return;
                }
                if first {
                    self.picker.list.chosen = choices
                        .iter()
                        .position(|c| *c == options)
                        .unwrap_or_default();
                }
                if edit.changed() {
                    self.picker.list.chosen = 0;
                }
                ui.add_space(3.);
                let step = list_step(ui, (height / 27.) as usize);
                let scroll = picker_list(
                    ui,
                    height,
                    27.,
                    choices.len(),
                    &mut self.picker.list.chosen,
                    first || edit.changed(),
                    step,
                );
                if ctx.input(keys::enter) {
                    picked = Some(choices[self.picker.list.chosen]);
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
                            (i == self.picker.list.chosen).then_some(r.id),
                            r.hovered(),
                        );
                        let at = rect.left_center();
                        let icon = at + vec2(16., 0.);
                        let about = c.format.about();
                        let ext = lang.extensions().next().unwrap_or("");
                        let detail = match c.format {
                            Format::Auto => file.automatic().title(file.language),
                            Format::Text if lang == file.language && lang != Language::PLAIN => {
                                "Source"
                            }
                            Format::Text => ext,
                            _ => about.detail,
                        };
                        if c.format == Format::Text {
                            self.icons.file(&p, &format!("x.{ext}"), icon, ink.dim);
                        } else {
                            self.icons.paint(&p, about.icon, icon, 15., ink.dim);
                        }
                        let title = c.format.title(lang);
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
        let list = |path, q| choices(FileInfo::expect(path), Options::default(), q);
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
        assert_eq!(list("foo", "mp3")[0].format, Format::Audio);
        assert_eq!(list("a.json", "source")[0], json[1]);
        assert_eq!(list("a.svg", "svg source")[0], svg[2]);
        assert_eq!(list("foo", "text")[0].language, Some(Language::PLAIN));
    }
}
