//! The shape of a sound file. Two versions share a time axis, with the
//! stretches that differ in color.
use super::{
    images::{CONTROLS, Files, ImageAction, file_items, listen_item, media_bar},
    *,
};
use crate::{
    document::media::{
        audio::{Bucket, Wave, difference},
        video::{Player, clock},
    },
    icons::Icons,
    keys,
    text_menu::{self, FileAction, Item},
};
use std::ops::Range;

const HEAD: f32 = 58.;

#[derive(Clone, Copy)]
enum Choice {
    PlayHere,
    Pause,
    Listen,
    File(FileAction),
}

pub(super) fn show(
    ui: &mut Ui,
    icons: &Icons,
    player: &mut Player,
    volume: &mut u8,
    names: [&str; 2],
    files: &Files,
    active: bool,
) -> Option<ImageAction> {
    let (area, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
    let (bar, area) = area.split_top_bottom_at_y(area.top() + CONTROLS);
    media_bar(ui, icons, player, volume, bar, names, active);
    let mut body = area.shrink2(vec2(24., 12.));
    let sides: Vec<_> = (0..2).filter(|&i| player.waves()[i].is_some()).collect();
    if sides.len() > 1 {
        // For the result below them.
        body.max.y -= 22.;
    }
    let height = (body.height() / sides.len() as f32).min(HEAD + 220.);
    if body.width() < 40. || height < HEAD + 20. {
        return None;
    }
    let top = body.center().y - height * sides.len() as f32 / 2.;
    let lane = |row: usize| {
        let min = pos2(body.left(), top + row as f32 * height);
        Rect::from_min_size(min, vec2(body.width(), height))
    };
    let whole = Rect::from_min_max(lane(0).min, lane(sides.len() - 1).max);
    let duration = player.duration();
    let response = ui.interact(whole, ui.scope_id().with("wave"), Sense::click_and_drag());
    let time = |at: Pos2| f64::from(remap_clamp(at.x, body.x_range(), 0. ..=1.)) * duration;
    if (response.dragged_by(PointerButton::Primary) || response.clicked())
        && let Some(at) = response.interact_pointer_pos()
    {
        player.jump(time(at));
        ui.ctx().request_repaint();
    }
    let mut action = None;
    if let Some(at) = text_menu::opened(&response) {
        let row = ((at.y - top) / height).max(0.) as usize;
        let side = sides[row.min(sides.len() - 1)];
        let pause = player.playing();
        let chosen = text_menu::show(
            &response,
            &[
                &[
                    Some(Item::new("Play from here", None, Choice::PlayHere)),
                    pause.then(|| Item::new("Pause", Some(keys::PLAY), Choice::Pause)),
                    listen_item(player, side, names[side], Choice::Listen),
                ],
                &file_items(files, side, Choice::File),
            ],
        );
        match chosen {
            Some(Choice::PlayHere) => player.play_from(time(at)),
            Some(Choice::Pause) => player.toggle(),
            Some(Choice::Listen) => player.listen(side),
            Some(Choice::File(file)) => action = Some(ImageAction::File(file, side)),
            None => (),
        }
        if chosen.is_some() {
            ui.ctx().request_repaint();
        }
    }

    let waves = player.waves();
    let tracks = player.tracks();
    let found = if let [Some(a), Some(b)] = waves {
        Some(difference(a, b))
    } else {
        None
    };
    let pixels = (body.width() * ui.pixels_per_point()) as usize;
    let x = |time: f64| body.left() + (time / duration) as f32 * body.width();
    let position = x(player.time());
    for (row, &i) in sides.iter().enumerate() {
        let (Some(wave), Some(track)) = (waves[i], tracks[i]) else {
            continue;
        };
        let lane = lane(row);
        let ink = &DIFF[i];
        let title = if sides.len() > 1 {
            format!("{}   ·   {}", names[i], track.detail)
        } else {
            track.detail.clone()
        };
        let painter = ui.painter_at(lane);
        let font = FontId::proportional(13.);
        painter.text(lane.min, Align2::LEFT_TOP, title, font.clone(), DIM);
        let mut at = lane.min + vec2(0., 23.);
        for tag in &track.tags {
            let same = tracks[1 - i].is_none_or(|other| other.tags.contains(tag));
            let color = if same { FG } else { ink.sign };
            let text = painter.text(at, Align2::LEFT_TOP, &tag[1], font.clone(), color);
            at.x = text.right() + 18.;
        }
        let room = wave_in(lane);
        match wave.finished() {
            None => ui
                .ctx()
                .request_repaint_after(std::time::Duration::from_millis(50)),
            Some(Err(error)) => {
                painter.text(room.min, Align2::LEFT_TOP, error, font, MINUS);
            }
            Some(Ok(())) => (),
        }
        painter.hline(room.x_range(), room.center().y, Stroke::new(1., BORDER));
        let other = waves[1 - i];
        let column = room.width() / pixels as f32;
        let mut bars = Mesh::default();
        for (n, span) in columns(wave, other, pixels, duration) {
            let left = room.left() + n as f32 * column;
            let changed = span.changed;
            let color = match (changed, left < position) {
                (true, _) => ink.sign,
                (false, true) => ACCENT,
                (false, false) => DIM,
            };
            for (size, strength) in [(span.peak, 0.45), (span.level, 1.)] {
                let half = f32::from(size) / 255. * room.height() / 2.;
                let y = room.center().y;
                let rect = Rect::from_min_max(pos2(left, y - half), pos2(left + column, y + half));
                bars.add_colored_rect(rect, color.gamma_multiply(strength));
            }
        }
        painter.add(bars);
    }
    let painter = ui.painter();
    for row in 0..sides.len() {
        let room = wave_in(lane(row));
        painter.vline(position, room.y_range(), Stroke::new(1.5, FG));
    }
    if let Some(found) = found {
        let done = waves.iter().flatten().all(|w| w.finished().is_some());
        let text = match found {
            Some(at) => {
                let at = at as f64 * waves[0].map_or(0., |w| w.step);
                format!("The sound differs from {}", clock(at))
            }
            None if done => "Both sound the same".into(),
            None => "Comparing…".into(),
        };
        let at = pos2(whole.center().x, whole.bottom() + 14.);
        painter.text(
            at,
            Align2::CENTER_CENTER,
            text,
            FontId::proportional(13.),
            DIM,
        );
    }
    if let Some(at) = response.hover_pos() {
        response
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text_at_pointer(clock(time(at)));
    }
    action
}

fn wave_in(lane: Rect) -> Rect {
    Rect::from_min_max(lane.min + vec2(0., HEAD - 6.), lane.max - vec2(0., 10.))
}

struct Span {
    peak: u8,
    level: u8,
    changed: bool,
}

// The loudest moment in each column of pixels.
fn columns(wave: &Wave, other: Option<&Wave>, pixels: usize, duration: f64) -> Vec<(usize, Span)> {
    let range = |n: usize, len: usize| -> Range<usize> {
        let at = |n: usize| (n as f64 / pixels as f64 * duration / wave.step) as usize;
        let start = at(n).min(len);
        start..at(n + 1).max(start + 1).min(len)
    };
    let ended = other.is_some_and(|w| w.finished().is_some());
    let draw = |own: &[Bucket], other: Option<&[Bucket]>| {
        let mut out = Vec::with_capacity(pixels);
        for n in 0..pixels {
            let span = range(n, own.len());
            if span.is_empty() {
                break;
            }
            let changed = other.is_some_and(|other| {
                span.clone()
                    .any(|i| other.get(i).map_or(ended, |b| *b != own[i]))
            });
            let own = &own[span];
            out.push((
                n,
                Span {
                    peak: own.iter().map(|b| b.peak).max().unwrap_or_default(),
                    level: own.iter().map(|b| b.level).max().unwrap_or_default(),
                    changed,
                },
            ));
        }
        out
    };
    match other {
        Some(other) => wave.with(|own| other.with(|other| draw(own, Some(other)))),
        None => wave.with(|own| draw(own, None)),
    }
}
