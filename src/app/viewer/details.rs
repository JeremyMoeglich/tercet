//! File facts shared by the header, file notes and sidebar.
use super::*;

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
}
pub(in crate::app) fn git_info(change: &crate::git::Change) -> Option<String> {
    use crate::git::{GITLINK, SYMLINK};
    let [a, b] = change.modes;
    let mode = |value| match value {
        SYMLINK => "Symbolic link",
        GITLINK if change.nested => "Nested repository",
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
        notes.push(mode(a.max(b)).into());
    }
    (!notes.is_empty()).then(|| notes.join("    ·    "))
}

// Keep durable properties in the path tooltip. The extra row is for
// conflicts, mode changes, and differences that the text alone conceals.
pub(super) fn file_details(ui: &mut Ui, r: &Session, format: Format) {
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
        && let crate::document::media::Media::Video(player) = &pics.media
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

// A checkout can convert line endings that a commit converts back. Git then
// leaves them out of its line counts.
fn restored(r: &Session, t: &crate::document::Text) -> bool {
    let [old, new] = t.endings.map(|ending| ending.ends_with("CRLF"));
    let count = r.current.as_ref().and_then(|hit| r.stats.get(&hit.path));
    old != new
        && r.s.as_ref().is_some_and(|s| s.right.is_none())
        && count.map_or(r.stats.is_empty(), |n| n.plus * 2 <= t.lines[1].len())
}

pub(super) fn file_notes(ui: &mut Ui, r: &Session, format: Format) -> Option<commands::Action> {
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
        // The header shows where a link leads.
        let link = [a, b].iter().all(|m| matches!(*m, 0 | SYMLINK));
        if !link
            && (a != b || b == GITLINK)
            && let Some(summary) = git_info(c)
        {
            notes.push(summary);
        }
    }
    if format == Format::Text
        && let Some(Document::Text(t)) = &r.doc
        && t.endings[0] != t.endings[1]
        && !t.endings.contains(&"")
        && !restored(r, t)
    {
        let [a, b] = t.endings;
        let block = if t.book.is_some() {
            " in this block"
        } else {
            ""
        };
        notes.push(format!("Line endings{block}   {a} → {b}"));
    }
    let broken = match &r.doc {
        Some(Document::Text(t)) => t.book.as_ref().and_then(|b| b.status().err()),
        _ => None,
    };
    if let Some(e) = &broken {
        notes.push(format!("Incomplete file · {e}"));
    }
    let ignoring = r.change().is_some()
        && matches!(&r.doc, Some(Document::Text(t)) if t.comparison == crate::document::Comparison::IgnoreSpace);
    let repository = r.repository();
    if notes.is_empty() && !ignoring && !partial && !repository {
        return None;
    }
    let message = notes.join("    ·    ");
    let color = if conflict.is_some() || broken.is_some() {
        MINUS
    } else {
        DIM
    };
    let mut action = None;
    // The strip starts at the header's line.
    ui.add_space(1. - ui.spacing().item_spacing.y);
    Frame::new()
        .fill(PANEL)
        .inner_margin(Margin::symmetric(14, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if repository
                    && button(ui, "Open repository", true)
                        .on_hover_ui(|ui| {
                            let range = change.and_then(|c| c.submodule(!r.snapshot()));
                            ui.label(
                                range.map_or_else(|| "Open its own changes".into(), |c| c.label()),
                            );
                            ui.weak("Enter");
                        })
                        .clicked()
                {
                    action = Some(commands::Action::OpenAround);
                }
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
                    ui.add(Label::new(label(message, color)).truncate());
                }
            });
        });
    action
}
