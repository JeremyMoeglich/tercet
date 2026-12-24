// egui's X11 backend writes the whole property in a single request. INCR
// instead lets each paste target pull chunks at its own rate.
use crate::transfer::Content;
use anyhow::{Result, ensure};
use std::{collections::HashMap, fs::File, os::unix::fs::FileExt};
use x11rb::{
    CURRENT_TIME, NONE,
    connection::Connection,
    protocol::{Event, xproto::*},
    wrapper::ConnectionExt as _,
};

x11rb::atom_manager! {
    Atoms: Replies {
        CLIPBOARD, TARGETS, INCR, UTF8_STRING,
        UTF8: b"text/plain;charset=utf-8", TEXT: b"text/plain",
        PNG: b"image/png",
    }
}

pub fn serve(file: File, content: Content) -> Result<()> {
    let len = file.metadata()?.len();
    let (conn, screen) = x11rb::connect(None)?;
    let atoms = Atoms::new(&conn)?.reply()?;
    let window = conn.generate_id()?;
    conn.create_window(
        0,
        window,
        conn.setup().roots[screen].root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &Default::default(),
    )?
    .check()?;
    conn.set_selection_owner(window, atoms.CLIPBOARD, CURRENT_TIME)?
        .check()?;
    ensure!(
        conn.get_selection_owner(atoms.CLIPBOARD)?.reply()?.owner == window,
        "X11 rejected clipboard ownership"
    );
    std::thread::spawn(move || {
        let run = || -> Result<()> {
            let targets = match content {
                Content::Text => vec![atoms.UTF8_STRING, atoms.UTF8, atoms.TEXT],
                Content::Png => vec![atoms.PNG],
            };
            let mut transfers = HashMap::new();
            let mut buf = vec![0; 64 * 1024];
            loop {
                match conn.wait_for_event()? {
                    Event::SelectionClear(_) => break,
                    Event::SelectionRequest(e) => {
                        let mut prop = if e.property == NONE {
                            e.target
                        } else {
                            e.property
                        };
                        if e.target == atoms.TARGETS {
                            conn.change_property32(
                                PropMode::REPLACE,
                                e.requestor,
                                prop,
                                AtomEnum::ATOM,
                                &[&[atoms.TARGETS], &targets[..]].concat(),
                            )?;
                        } else if targets.contains(&e.target) {
                            conn.change_window_attributes(
                                e.requestor,
                                &ChangeWindowAttributesAux::new().event_mask(
                                    EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY,
                                ),
                            )?;
                            conn.change_property32(
                                PropMode::REPLACE,
                                e.requestor,
                                prop,
                                atoms.INCR,
                                &[len.min(u32::MAX as u64) as u32],
                            )?;
                            transfers.insert((e.requestor, prop), (e.target, 0u64));
                        } else {
                            prop = NONE;
                        }
                        conn.send_event(
                            false,
                            e.requestor,
                            EventMask::NO_EVENT,
                            SelectionNotifyEvent {
                                response_type: SELECTION_NOTIFY_EVENT,
                                sequence: 0,
                                time: e.time,
                                requestor: e.requestor,
                                selection: e.selection,
                                target: e.target,
                                property: prop,
                            },
                        )?;
                    }
                    Event::PropertyNotify(e) if e.state == Property::DELETE => {
                        let key = (e.window, e.atom);
                        if let Some((target, at)) = transfers.get_mut(&key) {
                            let n = file.read_at(&mut buf, *at)?;
                            conn.change_property8(
                                PropMode::REPLACE,
                                e.window,
                                e.atom,
                                *target,
                                &buf[..n],
                            )?;
                            *at += n as u64;
                            if n == 0 {
                                transfers.remove(&key);
                            }
                        }
                    }
                    Event::DestroyNotify(e) => transfers.retain(|(w, _), _| *w != e.window),
                    _ => continue,
                }
                conn.flush()?;
            }
            Ok(())
        };
        if let Err(e) = run() {
            eprintln!("Clipboard transfer failed: {e:#}");
        }
    });
    Ok(())
}
