//! A short-lived answer about a field. Lookups run on the language
//! worker. Moving to a different field drops the destination of the reply.
mod guide;
mod source;
use super::{Index, Part, input, short};
use crate::{document::Text, files::Files, theme::*};
use anyhow::{Context as _, Result};
use eframe::egui::*;
use guide::Guide;
use serde_json::Value;
use source::Location;
use std::{
    collections::VecDeque,
    sync::{Arc, OnceLock, Weak},
};

#[derive(Default)]
pub struct Hint {
    reply: Option<Arc<OnceLock<Help>>>,
    loading: bool,
}

struct Help {
    name: String,
    local: Option<String>,
    note: String,
    load: Option<String>,
    guide: Guide,
}

enum Field {
    Position(Arc<Text>, usize, usize),
    Selected(Arc<Index>, usize),
}

pub struct Request {
    field: Field,
    pub side: usize,
    pub archive: Option<Weak<crate::pages::archive::Directory>>,
    load: Option<String>,
    reply: Weak<OnceLock<Help>>,
}

impl Hint {
    pub fn hover(&mut self, text: Arc<Text>, side: usize, line: usize, column: usize) -> Request {
        self.ask(Field::Position(text, line, column), side, None)
    }

    pub(super) fn selected(
        &mut self,
        data: &Arc<Index>,
        id: usize,
        side: usize,
        load: Option<String>,
    ) -> Request {
        self.ask(Field::Selected(data.clone(), id), side, load)
    }

    fn ask(&mut self, field: Field, side: usize, load: Option<String>) -> Request {
        self.loading = load.is_some();
        let reply = self.reply.insert(Arc::new(OnceLock::new()));
        Request {
            field,
            side,
            archive: None,
            load,
            reply: Arc::downgrade(reply),
        }
    }

    pub(super) fn new_field(&self) -> bool {
        self.reply.is_none()
    }
    pub(super) fn height(&self, ui: &Ui) -> f32 {
        match self.get() {
            Some(h) if !h.guide.empty() || !h.note.is_empty() => {
                (ui.available_height() * 0.35).clamp(70., 196.) + 17.
            }
            Some(_) => 46.,
            None if self.loading => 46.,
            None => 0.,
        }
    }

    fn get(&self) -> Option<&Help> {
        self.reply.as_ref()?.get()
    }

    pub(super) fn local(&self) -> Option<&str> {
        self.get()?.local.as_deref()
    }

    pub fn tooltip(&self, response: &Response) {
        if let Some(help) = self.get() {
            Tooltip::for_widget(response)
                .at_pointer()
                .gap(10.)
                .width(430.)
                .show(|ui| {
                    ui.set_max_width(430.);
                    help.body(ui);
                    ui.add(Label::new(label(&help.name, DIM)).truncate());
                });
        }
    }

    pub(super) fn inspector(&self, ui: &mut Ui, related: bool) -> Option<String> {
        let Some(help) = self.get() else {
            if self.loading {
                ui.separator();
                ui.label(label("Loading schema…", DIM));
            }
            return None;
        };
        let mut load = None;
        ui.separator();
        ui.horizontal(|ui| {
            if let Some(url) = &help.load
                && button(
                    ui,
                    if help.note.is_empty() {
                        "Load"
                    } else {
                        "Retry"
                    },
                    false,
                )
                .on_hover_text(format!("Download schema for this session\n{url}"))
                .clicked()
            {
                load = Some(url.clone());
            }
            ui.add(Label::new(label(&help.name, DIM)).truncate())
                .on_hover_text(&help.name);
        });
        if !help.guide.empty() || !help.note.is_empty() {
            let reserve = if related {
                (ui.available_height() * 0.4).clamp(66., 206.)
            } else {
                0.
            };
            ScrollArea::vertical()
                .id_salt("field-help")
                .max_height((ui.available_height() - reserve).max(38.))
                .min_scrolled_height(30.)
                .auto_shrink([false, true])
                .show(ui, |ui| help.body(ui));
        }
        load
    }
}

impl Help {
    fn body(&self, ui: &mut Ui) {
        let g = &self.guide;
        if !self.note.is_empty() {
            ui.add(Label::new(label(&self.note, DIM)).wrap());
        }
        if !g.title.is_empty() {
            ui.add(Label::new(label(&g.title, if g.deprecated { MINUS } else { ACCENT })).wrap());
        }
        if !g.description.is_empty() {
            ui.add(Label::new(label(&g.description, FG)).wrap());
        }
        for detail in &g.details {
            ui.add(Label::new(label(detail, DIM)).wrap());
        }
    }
}

// Shared between hovers on the active text only. Dropping the document
// releases both indexes, even when the next file has no schema.
#[derive(Default)]
pub struct Sources([OnceLock<Option<Index>>; 2]);

#[derive(Default)]
pub struct Reader {
    downloads: VecDeque<(String, Arc<Value>)>,
}

impl Reader {
    pub fn run(
        &mut self,
        sources: &Sources,
        files: &Files,
        path: &str,
        request: Request,
        stale: impl Fn() -> bool,
    ) -> bool {
        let side = request.side;
        let file = match &request.field {
            Field::Position(t, ..) => t.file_info,
            Field::Selected(index, _) => index.file_info,
        };
        let member = request
            .archive
            .as_ref()
            .and_then(Weak::upgrade)
            .map(|dir| dir.path_on_side(path, side));
        let path = member.as_deref().unwrap_or(path);
        let path = file.packed[side].map_or(path, |c| c.inner(path));
        let cancel = || stale() || (request.load.is_none() && request.reply.strong_count() == 0);
        if cancel() || input::lines_path(path) {
            return false;
        }
        let (data, id, hover) = match &request.field {
            Field::Position(t, line, column) => {
                let index = sources.0[side].get_or_init(|| {
                    if t.book.is_some()
                        || source::implicit(path).is_none()
                            && !t.lines[side]
                                .iter()
                                .any(|l| l.raw.contains("$schema") || l.raw.contains(r"\u"))
                    {
                        return None;
                    }
                    let mut sides = [None, None];
                    sides[side] = Some(t.contents(side));
                    Index::parse(sides, t.file_info, t.encoding, false, &stale).ok()
                });
                let Some(data) = index else { return false };
                let (line, column) = t.source_position(side, *line, *column);
                (data, data.at_source(side, line, column), true)
            }
            Field::Selected(data, id) => (data.as_ref(), *id, false),
        };
        if data.is_records(0) || cancel() {
            return false;
        }
        let Some(mut help) = self.explain(files, path, data, id, &request, cancel) else {
            return false;
        };
        if hover {
            let declaration =
                data.nodes[id].parent == 0 && data.nodes[id].field() == Some("$schema");
            if help.load.is_some() && declaration {
                help.note = "Press F12 to load this schema in the JSON explorer".into();
            } else if !declaration && (help.guide.empty() || !help.note.is_empty()) {
                return false;
            }
        }
        request
            .reply
            .upgrade()
            .is_some_and(|slot| slot.set(help).is_ok())
    }

    fn explain(
        &mut self,
        files: &Files,
        path: &str,
        data: &Index,
        id: usize,
        request: &Request,
        cancel: impl Fn() -> bool,
    ) -> Option<Help> {
        let side = request.side;
        let explicit = source::declared(data, side);
        let assumed = if explicit.is_none() {
            Some(source::implicit(path)?)
        } else {
            None
        };
        let mut help = Help {
            name: "Schema".into(),
            local: None,
            note: String::new(),
            load: None,
            guide: Guide::default(),
        };
        let result = (|| -> Result<()> {
            let address = explicit
                .map(serde_json::from_str::<String>)
                .transpose()
                .context("Expected an address in $schema")?;
            let address = address.as_deref().unwrap_or_default();
            let (base, fragment) = address.split_once('#').unwrap_or((address, ""));
            let mut location = match assumed {
                Some(name) => Location::Bundled(name),
                None => Location::from(
                    if data.file_info.member {
                        std::path::Path::new("")
                    } else {
                        files.root()
                    },
                    path,
                    base,
                )?,
            };
            if let Location::Local(local) = &mut location {
                if data.file_info.member {
                    // Relative resolution drops a leading "./". In a tarball
                    // it can be part of every literal member name.
                    if path.starts_with("./") {
                        local.insert_str(0, "./");
                    }
                    anyhow::ensure!(
                        request.archive.is_some(),
                        "Reopen archive to read this schema"
                    );
                } else {
                    help.local = Some(local.clone());
                }
            }
            let origin = if matches!(location, Location::Bundled(_)) {
                "Bundled schema"
            } else {
                "Schema"
            };
            help.name = format!("{origin} · {}", location.label());
            if data.compare {
                help.name.insert_str(
                    0,
                    if side == 0 {
                        "Previous · "
                    } else {
                        "Current · "
                    },
                );
            }
            let root = if let Location::Web(url) = &location {
                if let Some((_, cached)) = self.downloads.iter().find(|(k, _)| k == url) {
                    cached.clone()
                } else {
                    help.load = Some(url.clone());
                    if request.load.as_ref() != Some(url) {
                        return Ok(());
                    }
                    let schema = location.read(files, side, request.archive.as_ref(), cancel)?;
                    self.downloads.truncate(3);
                    self.downloads.push_front((url.clone(), schema.clone()));
                    help.load = None;
                    schema
                }
            } else {
                location.read(files, side, request.archive.as_ref(), cancel)?
            };
            let fragment = percent_encoding::percent_decode_str(fragment).decode_utf8()?;
            let node = root
                .pointer(&fragment)
                .context("Schema fragment not found")?;
            help.guide = Guide::lookup(&root, node, data, id, side, explicit.is_none());
            Ok(())
        })();
        if let Err(e) = result {
            help.note = short(&e.to_string(), 220);
        }
        Some(help)
    }
}

#[test]
fn explicit_schema_follows_a_tagged_item_and_overrides_package_defaults() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::write(
        dir.path().join("shape 1.json"),
        r##"{
        "properties":{"rules":{"type":"array","items":{"$ref":"#/$defs/Rule"}}},
        "$defs":{"Rule":{"oneOf":[
            {"properties":{"kind":{"const":"file"},"a/b":{"description":"Local path"}}},
            {"properties":{"kind":{"const":"web"},"a/b":{"description":"Website"}},"required":["a/b"]}
        ]}}
    }"##,
    )?;
    let raw = r#"{"$schema":"../shape%201.json","rules":[{"kind":"web","a/b":"abc"}]}"#;
    let data = Arc::new(Index::parse(
        [None, Some(raw.into())],
        Default::default(),
        "UTF-8",
        false,
        &|| false,
    )?);
    let id = super::resolve(&data, "/rules/0/a~1b", 1).unwrap();
    let mut hint = Hint::default();
    let mut reader = Reader::default();
    let files = Files::Folder(dir.path().into());
    let request = hint.selected(&data, id, 1, None);
    assert!(reader.run(
        &Sources::default(),
        &files,
        "sub/package.json",
        request,
        || false
    ));
    let g = &hint.get().unwrap().guide;
    assert_eq!(g.description, "Website");
    assert_eq!(g.title, "required");
    for url in [
        "%2e%2e/other.json",
        "./.git/config",
        "http://example.test/x",
        "https://id:pass@example.org/",
    ] {
        assert!(Location::from(dir.path(), "package.json", url).is_err());
    }
    Ok(())
}
