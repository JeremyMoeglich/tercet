//! A source row owns its menu while the pointer moves over the popup.
//! Return actions only for the current frame, never as state on the file.
use super::*;
use crate::{git::Snapshot, text_menu::Action};

pub enum TextAction {
    Copy(Selection),
    CopyPath(String),
    Edit(Event),
    Origin(usize, usize),
    CopyHunk(usize, usize),
    Explore,
    Navigate(Position, Target),
    Follow(Link, usize),
}

impl View {
    pub(super) fn copy(&self, t: &Text) -> Option<TextAction> {
        let mut s = self.selection?;
        if s.empty() {
            s = s.line();
            s.include_segments(self.source_cell(t, false)?.0);
        }
        Some(TextAction::Copy(s))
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
        symbol: Option<Position>,
    ) -> Option<TextAction> {
        let ctx = &response.ctx;
        let change = hit.change(snapshot);
        let rows = self.rows(t);
        let row = rows[i];
        let line = t.number(side, row.line(side)?);
        let hex = t.book.as_ref().is_some_and(|b| b.hex);
        let selection = self.selection.filter(|s| !s.empty());
        let copy_action = if selection.is_some() {
            Action::Copy
        } else {
            Action::CopyLine
        };
        let source = !hex
            && t.file_info.source_lines()
            && self.options.format != crate::pages::Format::JsonFormatted;
        let git = source && hit.in_comparison(snapshot);
        let hosted =
            snapshot.and_then(|s| Some((&s.remote.as_ref()?.project, s.revision(side == 0)?)));
        let writable =
            side == 1 && t.editable && self.selection.is_some_and(|s| s.edit_points(t).is_some());
        let patch = git
            && change.is_some_and(|c| c.has_patch(true))
            && t.comparison != crate::document::Comparison::Same
            && (row.changed || self.mode != Mode::Compare);
        let json = self.json_text(t);
        let action = text_menu::show(
            response,
            &[
                &[
                    Some(copy_action),
                    (writable && selection.is_some()).then_some(Action::Cut),
                    writable.then_some(Action::Paste),
                    Some(Action::SelectAll),
                ],
                &[
                    selection
                        .is_some_and(|s| s.single_line())
                        .then_some(Action::Find),
                    json.then_some(Action::Explore),
                    (symbol.is_some() && !json).then_some(Action::Navigate(Target::Definition)),
                    symbol
                        .is_some()
                        .then_some(Action::Navigate(Target::References)),
                ],
                &[
                    source.then_some(Action::CopyLocation),
                    (git && hosted.is_some()).then_some(Action::Permalink),
                    patch.then_some(Action::CopyHunk),
                    git.then_some(Action::Origin),
                ],
            ],
        )?;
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
            Action::CopyHunk => return Some(TextAction::CopyHunk(side, line)),
            Action::CopyLocation | Action::Permalink => {
                let path = hit.path_on_side(snapshot, side == 0);
                if action == Action::Permalink {
                    let (project, id) = hosted?;
                    let lines = selection
                        .and_then(|sel| sel.source_lines(t, side, i))
                        .unwrap_or((line, line));
                    return Some(TextAction::CopyPath(project.permalink(id, path, lines)));
                } else {
                    let path = crate::files::clipboard(path, None);
                    return Some(TextAction::CopyPath(format!("{path}:{}", line + 1)));
                }
            }
            Action::SelectAll => self.select_all(ctx),
            Action::Find => self.open_find(t),
            Action::Navigate(target) => return symbol.map(|p| TextAction::Navigate(p, target)),
            Action::CopyFragment => unreachable!(),
        }
        None
    }
}
