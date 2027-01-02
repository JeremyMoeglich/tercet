//! A source row owns its menu while the pointer moves over the popup.
//! Return actions only for the current frame, never as state on the file.
use super::*;
use crate::{git::Snapshot, links, lsp::Target, selection::SMALL_TEXT_LIMIT, text_menu::Action};

pub enum TextAction {
    Copy(Selection),
    CopyPath(String),
    Edit(Event),
    Origin(usize, usize),
    Revert(usize),
    /// A byte of one version.
    Byte(usize, u64),
    Explore,
    Navigate(Position, Target),
    Follow(Link, usize),
    // Otherwise do what a click here would without a link, from there.
    Open(Candidates, Option<(Option<Selection>, Box<TextAction>)>),
    OpenTarget(links::Target),
}

impl View {
    pub(super) fn copy(&self, t: &Text) -> Option<TextAction> {
        let mut s = self.selection?;
        if s.empty() {
            s = s.line();
            s.include_segments(self.source_cell(t, false)?.0);
            // Up to the next line, to take the line ending along.
            s.head = (s.head.0 + 1, 0);
        }
        Some(TextAction::Copy(s))
    }

    // A place to paste into a conversation. The code finds it again after
    // an edit above. Lines that aren't on disk name their version.
    pub fn reference(
        &self,
        t: &Text,
        hit: &Hit,
        snapshot: Option<&Snapshot>,
        (row, mut side, line): (usize, usize, usize),
    ) -> String {
        let excerpt = self.selection.and_then(|s| s.excerpt(t, side, row));
        let mut lines = (line, line);
        if let Some(e) = &excerpt {
            (side, lines) = (e.side, e.lines);
        }
        let path = hit.path_on_side(snapshot, side == 0);
        // The older of two folders has no other name than its path.
        let folder = snapshot.and_then(|s| s.folder(true));
        let folder = folder.filter(|_| side == 0 && hit.in_comparison(snapshot));
        let mut out = format!("{}:{}", crate::files::clipboard(path, folder), lines.0 + 1);
        if lines.1 > lines.0 {
            out += &format!("-{}", lines.1 + 1);
        }
        let version = snapshot
            .filter(|_| hit.in_comparison(snapshot))
            .and_then(|s| s.revision(side == 0))
            .map(|rev| match rev {
                crate::git::INDEX => "staged",
                rev => crate::git::ref_label(rev),
            });
        match version {
            Some(rev) if side == 0 => out += &format!(" (old version, {rev})"),
            Some(rev) => out += &format!(" ({rev})"),
            None => {}
        }
        if let Some(e) = excerpt.filter(|e| e.code.len() <= SMALL_TEXT_LIMIT) {
            let fence = if e.code.contains("```") {
                "````"
            } else {
                "```"
            };
            let kind = if e.patch { "diff" } else { "" };
            out += &format!("\n{fence}{kind}\n{}{fence}\n", e.code);
        }
        out
    }

    pub(super) fn select_all(&mut self, ctx: &Context) {
        if let Some(s) = &mut self.selection {
            s.fragments = [None; 2];
            s.whole = Some(s.pane.unwrap_or(usize::from(self.mode != Mode::Previous)));
            if s.kind != SelectionKind::Active {
                s.kind = SelectionKind::Reading;
            }
            ctx.request_repaint();
        }
    }

    pub(super) fn line_menu(
        &mut self,
        response: &Response,
        t: &Text,
        hit: &Hit,
        snapshot: Option<&Snapshot>,
        (i, side): (usize, usize),
        (symbol, link): (Option<Position>, Option<links::Target>),
    ) -> Option<TextAction> {
        let ctx = &response.ctx;
        let rows = self.rows(t);
        let row = rows[i];
        let line = t.number(side, row.line(side)?);
        let hex = t.is_hex();
        let selection = self.selection.filter(|s| !s.empty());
        let copy_action = if selection.is_some() {
            Action::Copy
        } else {
            Action::CopyLine
        };
        let source = !hex
            && t.file_info.source_lines()
            && self.options.format != crate::format::Format::Formatted;
        let git = source && hit.in_comparison(snapshot);
        let hosted =
            snapshot.and_then(|s| Some((&s.remote.as_ref()?.project, s.revision(side == 0)?)));
        let writable = side == 1 && self.selection.is_some_and(|s| s.edit_points(t).is_some());
        let origin = git && snapshot.is_some_and(Snapshot::in_git);
        let json = self.json_text(t);
        let places = self.leads_to(t);
        let single = match hex {
            true => self.sought_bytes(t).is_some(),
            false => selection.is_some_and(|s| s.single_line()),
        };
        let text = [
            Some(copy_action),
            (writable && selection.is_some()).then_some(Action::Cut),
            writable.then_some(Action::Paste),
            Some(Action::SelectAll),
        ];
        let links = text_menu::link(link.as_ref());
        let lookup = [
            single.then_some(Action::Find),
            json.then_some(Action::Explore),
            (symbol.is_some() && !json).then_some(Action::Navigate(Target::Definition)),
            symbol
                .is_some()
                .then_some(Action::Navigate(Target::References)),
        ];
        let places = places.map(|place| place.map(|(at, big)| Action::Byte(at, big)));
        let about = [
            source.then_some(Action::CopyLocation),
            (git && hosted.is_some()).then_some(Action::Permalink),
            origin.then_some(Action::Origin),
            (row.changed && t.editable).then_some(Action::Revert),
        ];
        // Selected text is mostly there to be copied. Otherwise the menu is
        // about the name or the link at the pointer.
        let groups: [&[_]; 5] = if selection.is_some() {
            [&text, &links, &lookup, &places, &about]
        } else {
            [&links, &lookup, &places, &text, &about]
        };
        let action = text_menu::show(response, &groups)?;
        // An explicit context command can edit a reading selection.
        // Simply opening or dismissing the menu cannot.
        if matches!(action, Action::Cut | Action::Paste)
            && let Some(s) = &mut self.selection
        {
            s.kind = SelectionKind::Active;
        }
        match action {
            Action::Cut => return Some(TextAction::Edit(Event::Cut)),
            Action::Paste => {
                // Ctrl+V already read the clipboard. Only a pointer click
                // needs to request it from the window system.
                if let Some(paste) = ctx.input_mut(|input| {
                    let at = input
                        .events
                        .iter()
                        .position(|e| matches!(e, Event::Paste(_)))?;
                    Some(input.events.remove(at))
                }) {
                    return Some(TextAction::Edit(paste));
                }
                ctx.send_viewport_cmd(ViewportCommand::RequestPaste);
            }
            Action::Copy | Action::CopyLine => return self.copy(t),
            Action::Explore => return Some(TextAction::Explore),
            Action::Origin => return Some(TextAction::Origin(side, line)),
            Action::Byte(at, _) => return Some(TextAction::Byte(side, at)),
            Action::Revert => return Some(TextAction::Revert(i)),
            Action::CopyLocation | Action::Permalink => {
                let path = hit.path_on_side(snapshot, side == 0);
                if action == Action::Permalink {
                    let (project, id) = hosted?;
                    let lines = selection
                        .and_then(|sel| sel.source_lines(t, side, i))
                        .unwrap_or((line, line));
                    return Some(TextAction::CopyPath(project.permalink(id, path, lines)));
                }
                return Some(TextAction::CopyPath(self.reference(
                    t,
                    hit,
                    snapshot,
                    (i, side, line),
                )));
            }
            Action::SelectAll => self.select_all(ctx),
            Action::Find => self.open_find(t),
            Action::Navigate(target) => return symbol.map(|p| TextAction::Navigate(p, target)),
            Action::OpenLink | Action::OpenFile | Action::ShowFolder => {
                return link.map(TextAction::OpenTarget);
            }
            Action::CopyLink => {
                if let Some(links::Target::Url(url)) = link {
                    ctx.copy_text(url.into());
                }
            }
            Action::CopyFragment => unreachable!(),
        }
        None
    }
}

#[test]
fn a_reference_names_the_version_and_carries_the_selection() {
    let t = Text::new("one\ntwo\nend\n", "one\nTWO\nend\n", "rs");
    let s = Snapshot {
        left: crate::git::Left::Revision("814f4a422927b82f5f8a43f8fab6d3839e3983f2".into()),
        ..Default::default()
    };
    let hit = Hit::file("a.rs");
    // Unified rows are one, two, TWO, end.
    let copied = |rows: Option<(usize, usize)>, place| {
        let view = View {
            selection: rows.map(|(a, b)| Selection {
                anchor: (a, 1),
                head: (b, 2),
                ..Default::default()
            }),
            ..Default::default()
        };
        view.reference(&t, &hit, Some(&s), place)
    };
    assert_eq!(copied(None, (2, 1, 1)), "a.rs:2");
    assert_eq!(copied(None, (1, 0, 1)), "a.rs:2 (old version, 814f4a422)");
    assert_eq!(
        copied(Some((2, 3)), (2, 1, 1)),
        "a.rs:2-3\n```\nTWO\nend\n```\n"
    );
    assert_eq!(
        copied(Some((0, 2)), (0, 1, 0)),
        "a.rs:1-2\n```diff\n one\n-two\n+TWO\n```\n"
    );
}
