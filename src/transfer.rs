// Keep the selection cheap. Only copy on an explicit request, and keep large
// data out of egui's String-based clipboard and off the rendering thread.
use crate::{
    document::{
        Text,
        media::{Cancel, Picture, Textures},
    },
    selection::{SMALL_TEXT_LIMIT, Selection},
    theme::{BORDER, DIM, MINUS, POPUP, button, label, picker_width},
    work::{Work, caught},
};
use anyhow::{Context as _, Result, ensure};
use eframe::egui::*;
use std::{
    io::{self, Seek, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

// Programs on Linux take a copy from a file, which is in memory as well. What is
// copied can have been encrypted.
#[cfg(target_os = "linux")]
type Memory = std::fs::File;
#[cfg(not(target_os = "linux"))]
type Memory = io::Cursor<Vec<u8>>;

fn memory() -> io::Result<io::BufWriter<Memory>> {
    #[cfg(target_os = "linux")]
    let memory = crate::pages::unnamed(&[], true)?;
    #[cfg(not(target_os = "linux"))]
    let memory = Memory::default();
    Ok(io::BufWriter::new(memory))
}

const INLINE: usize = 1024 * 1024;
const WARN_MIB: usize = 64;
const COPYING: &str = "Copying";
const SAVING: &str = "Saving";
const PROMPT: usize = WARN_MIB * 1024 * 1024;
#[derive(Clone)]
enum Request {
    Text {
        text: Arc<Text>,
        selection: Selection,
    },
    Raw(Arc<String>, std::ops::Range<usize>),
    Cells(crate::table::Cells),
    Patch(Arc<crate::git::Snapshot>, String, Option<(usize, usize)>),
}
impl Request {
    fn write(&self, out: &mut (impl Write + Send), cancel: impl Fn() -> bool) -> Result<()> {
        let (text, s) = match self {
            Self::Patch(s, path, hunk) if crate::host::away(&s.root) => {
                return Ok(out.write_all(&crate::ssh::patch(s, path, *hunk, &cancel)?)?);
            }
            Self::Patch(s, path, hunk) => {
                return crate::git::patch::write(s, path, *hunk, out, cancel);
            }
            Self::Cells(cells) => return cells.write(out, cancel),
            Self::Raw(data, range) => return Ok(out.write_all(data[range.clone()].as_bytes())?),
            Self::Text { text, selection } => (text, selection),
        };
        if let Some(book) = &text.book
            && let Some(side) = s.whole
        {
            return book.write_side(side, out, &cancel);
        }
        for page in s.pages(text, &cancel)? {
            ensure!(!cancel(), "Cancelled");
            let other;
            let t = if page == text.page {
                text.as_ref()
            } else {
                other = text
                    .book
                    .as_ref()
                    .context("File changed")?
                    .page(page, &cancel)?;
                &other
            };
            s.write_page(t, out)?;
        }
        Ok(())
    }
    fn prepare(self, cancel: impl Fn() -> bool) -> Result<Prepared> {
        let size = match &self {
            Self::Patch(..) | Self::Cells(_) => None,
            Self::Raw(_, range) => Some(range.len() as u64),
            Self::Text {
                text, selection, ..
            } => selection
                .whole
                .and_then(|s| text.book.as_ref()?.output_size(s)),
        };
        if size.is_some_and(|n| n > PROMPT as u64) {
            return Ok(Prepared::Ask(self, size));
        }
        let mut buf = Preview::default();
        let result = self.write(&mut buf, cancel);
        if buf.exceeded {
            return Ok(Prepared::Ask(self, size));
        }
        result?;
        if let Some(out) = buf.large {
            Prepared::large(out)
        } else {
            Ok(Prepared::Small(String::from_utf8(buf.data)?))
        }
    }
}
#[derive(Default)]
struct Preview {
    data: Vec<u8>,
    large: Option<io::BufWriter<Memory>>,
    len: usize,
    exceeded: bool,
}
impl Write for Preview {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > PROMPT - self.len {
            self.exceeded = true;
            return Err(io::Error::other("Large selection"));
        }
        self.len += bytes.len();
        if self.len > INLINE && self.large.is_none() {
            let mut out = memory()?;
            out.write_all(&self.data)?;
            self.data = Vec::new();
            self.large = Some(out);
        }
        if let Some(out) = &mut self.large {
            out.write_all(bytes)?;
        } else {
            self.data.extend_from_slice(bytes);
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A file that is being written.
pub struct Save {
    pub name: String,
    pub size: Option<u64>,
    done: AtomicU64,
}

impl Save {
    pub fn done(&self) -> u64 {
        self.done.load(Ordering::Relaxed)
    }
}

type Saves = Arc<Mutex<Vec<Arc<Save>>>>;

/// Counts what is written, and is in the list until the file is complete or
/// gone again.
struct Saving {
    temp: Option<tempfile::NamedTempFile>,
    save: Arc<Save>,
    list: Saves,
}

impl Write for Saving {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let file = self.temp.as_mut().expect("kept until the end");
        let n = file.write(bytes)?;
        self.save.done.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Saving {
    fn drop(&mut self) {
        // The window may close as soon as the list is empty.
        self.temp = None;
        let mut list = self.list.lock().unwrap();
        list.retain(|save| !Arc::ptr_eq(save, &self.save));
    }
}

// Nothing is written until the reader has chosen where.
fn write_file(
    name: &str,
    size: Option<u64>,
    list: Saves,
    cancel: Cancel,
    write: impl FnOnce(&mut io::BufWriter<Saving>) -> Result<()>,
) -> Result<Prepared> {
    let path = crate::desktop::ask(|dialog| dialog.set_file_name(name).save_file())
        .context("There is no file dialog to choose a place with")?;
    let Some(path) = path else {
        return Ok(Prepared::Saved);
    };
    let temp = &mut tempfile::Builder::new();
    #[cfg(unix)]
    temp.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666));
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let save = Arc::new(Save {
        name: name.into(),
        size,
        done: Default::default(),
    });
    let temp = temp.tempfile_in(path.parent().context("No folder")?)?;
    list.lock().unwrap().push(save.clone());
    let mut out = io::BufWriter::new(Saving {
        temp: Some(temp),
        save,
        list,
    });
    write(&mut out)?;
    let mut saving = out.into_inner().map_err(io::IntoInnerError::into_error)?;
    ensure!(!cancel(), "Cancelled");
    let temp = saving.temp.take().expect("kept until now");
    temp.persist(path)?;
    Ok(Prepared::Saved)
}

enum Prepared {
    Small(String),
    Ask(Request, Option<u64>),
    Large(Memory, Content),
    Saved,
}
impl Prepared {
    fn large(out: io::BufWriter<Memory>) -> Result<Self> {
        let mut text = out.into_inner()?;
        text.rewind()?;
        Ok(Self::Large(text, Content::Text))
    }
}
#[derive(Clone, Copy)]
pub enum Content {
    Text,
    #[cfg(target_os = "linux")]
    Png,
}
#[cfg(target_os = "linux")]
use std::process::{Child, Command, Stdio};
#[cfg(target_os = "linux")]
struct Owner(Child);
#[cfg(target_os = "linux")]
impl Drop for Owner {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(target_os = "linux")]
fn wl_copy(file: Memory, content: Content) -> Result<Child> {
    let program = crate::process::on_path("wl-copy")
        .context("Install wl-clipboard to copy pictures and large selections")?;
    let mut copy = Command::new(program);
    // It makes a copy to serve, which belongs in memory too.
    if let Some(dir) = dirs::runtime_dir() {
        copy.env("TMPDIR", dir);
    }
    let kind = match content {
        Content::Text => "text/plain;charset=utf-8",
        Content::Png => "image/png",
    };
    copy.args(["--foreground", "--type", kind])
        .stdin(Stdio::from(file))
        .spawn()
        .context("Could not start wl-copy")
}

struct Task {
    verb: &'static str,
    since: Instant,
    work: Work<Result<Prepared>>,
}

#[derive(Default)]
pub struct Transfer {
    // Only the last one can be a copy. The next task replaces it, but never a
    // file that is still being saved.
    tasks: Vec<Task>,
    saves: Saves,
    confirm: Option<(Request, Option<u64>)>,
    error: Option<String>,
    #[cfg(target_os = "linux")]
    owner: Option<Owner>,
}
impl Transfer {
    fn spawn(
        &mut self,
        ctx: &Context,
        verb: &'static str,
        work: impl FnOnce(Cancel) -> Result<Prepared> + Send + 'static,
    ) {
        let work = Work::thread(ctx, move |cancel| {
            // Without a result it would seem to go on forever.
            caught(|| work(cancel)).flatten()
        });
        self.stop_copying();
        let since = Instant::now();
        self.tasks.push(Task { verb, since, work });
    }
    fn stop_copying(&mut self) {
        self.tasks.retain(|task| task.verb != COPYING);
    }
    fn copy_now(&mut self, ctx: &Context, value: String) {
        self.stop_copying();
        if !value.is_empty() {
            ctx.copy_text(value);
        }
    }

    pub fn start(&mut self, ctx: &Context, text: Arc<Text>, selection: Selection) {
        let resident = |page| (page == text.page).then_some(text.as_ref());
        if let Some(value) = selection.small_text(resident, &mut [0; SMALL_TEXT_LIMIT]) {
            return self.copy_now(ctx, value.to_owned());
        }
        let request = Request::Text { text, selection };
        self.spawn(ctx, COPYING, move |cancel| request.prepare(cancel));
    }
    pub fn patch(
        &mut self,
        ctx: &Context,
        s: Arc<crate::git::Snapshot>,
        path: String,
        hunk: Option<(usize, usize)>,
    ) {
        self.spawn(ctx, COPYING, move |cancel| {
            Request::Patch(s, path, hunk).prepare(cancel)
        });
    }
    pub fn raw(&mut self, ctx: &Context, data: Arc<String>, range: std::ops::Range<usize>) {
        if range.len() <= SMALL_TEXT_LIMIT {
            return self.copy_now(ctx, data[range].to_owned());
        }
        self.spawn(ctx, COPYING, move |cancel| {
            Request::Raw(data, range).prepare(cancel)
        });
    }
    pub fn cells(&mut self, ctx: &Context, cells: crate::table::Cells) {
        if let Some(text) = cells.single()
            && text.len() <= SMALL_TEXT_LIMIT
        {
            return self.copy_now(ctx, text.to_owned());
        }
        self.spawn(ctx, COPYING, move |cancel| {
            Request::Cells(cells).prepare(cancel)
        });
    }
    pub fn json_string(&mut self, ctx: &Context, data: Arc<String>, range: std::ops::Range<usize>) {
        if range.len() <= SMALL_TEXT_LIMIT
            && let Ok(value) = serde_json::from_str(&data[range.clone()])
        {
            return self.copy_now(ctx, value);
        }
        self.spawn(ctx, COPYING, move |cancel| {
            let raw = &data[range.clone()];
            let request = if raw.contains('\\') {
                let text: String = serde_json::from_str(raw)?;
                let len = text.len();
                Request::Raw(Arc::new(text), 0..len)
            } else {
                Request::Raw(data, range.start + 1..range.end - 1)
            };
            request.prepare(cancel)
        });
    }
    /// Save one version of what is open where the reader chooses.
    pub fn file(&mut self, ctx: &Context, mut request: crate::document::Request, side: usize) {
        request.download = true;
        let saves = self.saves.clone();
        self.spawn(ctx, SAVING, move |cancel| {
            let (source, name) = crate::document::stored(request, side, cancel)?;
            let size = Some(source.size);
            write_file(&name, size, saves, cancel, |out| {
                source.write(out, cancel)?;
                Ok(())
            })
        });
    }
    /// Encode a picture and offer it without a file.
    pub fn picture(&mut self, ctx: &Context, picture: Arc<Picture>, textures: Textures) {
        self.spawn(ctx, COPYING, move |cancel| {
            let image = picture.image(&textures, cancel)?;
            drop(textures);
            #[cfg(target_os = "linux")]
            {
                use image::codecs::png::{CompressionType, FilterType, PngEncoder};
                let mut png = vec![];
                let (speed, filter) = (CompressionType::Fast, FilterType::Adaptive);
                image.write_with_encoder(PngEncoder::new_with_quality(&mut png, speed, filter))?;
                Ok(Prepared::Large(
                    crate::pages::unnamed(&png, true)?,
                    Content::Png,
                ))
            }
            #[cfg(not(target_os = "linux"))]
            {
                let data = arboard::ImageData {
                    width: image.width() as usize,
                    height: image.height() as usize,
                    bytes: image.into_raw().into(),
                };
                if !cancel() {
                    arboard::Clipboard::new()?.set_image(data)?;
                }
                Ok(Prepared::Saved)
            }
        });
    }
    pub fn busy(&self) -> bool {
        !self.tasks.is_empty()
    }
    /// What is going on, and since when.
    pub fn progress(&self) -> Option<(&'static str, Instant)> {
        self.tasks.last().map(|task| (task.verb, task.since))
    }
    /// The file that is being written, once the reader has chosen where.
    pub fn saving(&self) -> Option<Arc<Save>> {
        self.saves.lock().unwrap().last().cloned()
    }
    /// Whether a file isn't complete yet, or what is left of it isn't gone.
    pub fn unsaved(&self) -> bool {
        self.saves() || self.saving().is_some()
    }
    /// Whether there is something for `stop_saving` to stop.
    pub fn saves(&self) -> bool {
        self.tasks.iter().any(|task| task.verb == SAVING)
    }
    pub fn failed(&self) -> bool {
        self.error.is_some()
    }
    pub fn stop_saving(&mut self) {
        self.tasks.retain(|task| task.verb != SAVING);
    }
    pub fn modal(&self) -> bool {
        self.confirm.is_some() || self.error.is_some()
    }
    /// Stop what `progress` tells.
    pub fn cancel(&mut self) {
        self.tasks.pop();
    }
    pub fn receive(&mut self, ctx: &Context) {
        #[cfg(target_os = "linux")]
        if let Some(owner) = &mut self.owner
            && let Ok(Some(status)) = owner.0.try_wait()
        {
            if !status.success() {
                self.error = Some(format!("wl-copy exited with {status}"));
            }
            self.owner = None;
        }
        while let Some(result) = self.finished() {
            self.deliver(ctx, result);
        }
    }
    fn finished(&mut self) -> Option<Result<Prepared>> {
        let mut tasks = self.tasks.iter_mut().enumerate();
        let (i, result) = tasks.find_map(|(i, task)| Some((i, task.work.take()?)))?;
        self.tasks.remove(i);
        Some(result)
    }
    fn deliver(&mut self, ctx: &Context, result: Result<Prepared>) {
        match result {
            Ok(Prepared::Small(text)) => self.copy_now(ctx, text),
            Ok(Prepared::Ask(request, size)) => self.confirm = Some((request, size)),
            #[cfg(not(target_os = "linux"))]
            Ok(Prepared::Large(file, Content::Text)) => {
                self.spawn(ctx, COPYING, move |cancel| {
                    let text = io::read_to_string(file)?;
                    if !cancel() {
                        arboard::Clipboard::new()?.set_text(text)?;
                    }
                    Ok(Prepared::Saved)
                });
            }
            #[cfg(target_os = "linux")]
            Ok(Prepared::Large(file, content)) => {
                let result = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                    wl_copy(file, content).map(|child| self.owner = Some(Owner(child)))
                } else {
                    crate::xclipboard::serve(file, content)
                };
                if let Err(e) = result {
                    self.error = Some(format!("{e:#}"));
                }
            }
            Ok(Prepared::Saved) => {}
            Err(e) => self.error = Some(format!("{e:#}")),
        }
    }
    pub fn show(&mut self, ctx: &Context) {
        if !self.modal() {
            return;
        }
        let mut action = None;
        let id = Id::unique("large-copy");
        let warning = "Clipboard history and the receiving app may each load the entire selection into memory. Saving writes it directly to a file.";
        let response = Modal::new(id)
            .area(Modal::default_area(id).fade_in(false))
            .frame(
                Frame::new()
                    .fill(POPUP)
                    .inner_margin(16)
                    .corner_radius(8)
                    .stroke(Stroke::new(1., BORDER)),
            )
            .backdrop_color(Color32::from_black_alpha(40))
            .show(ctx, |ui| {
                ui.set_width(picker_width(ctx, 410.));
                if let Some(error) = &self.error {
                    ui.heading("Transfer failed");
                    ui.label(label(error, MINUS));
                    if button(ui, "Close", false).clicked() {
                        ui.close();
                    }
                    return;
                }
                let Some((_, size)) = &self.confirm else {
                    return;
                };
                let amount = size.map_or_else(
                    || format!("more than {WARN_MIB} MiB"),
                    |n| format!("{:.2} MiB", n as f64 / 1048576.),
                );
                ui.heading(format!("Copy {amount}?"));
                ui.add_space(5.);
                ui.label(label(warning, DIM));
                ui.add_space(8.);
                ui.horizontal(|ui| {
                    if button(ui, "Save selection…", true).clicked() {
                        action = Some(true);
                    }
                    if button(ui, "Copy anyway", false).clicked() {
                        action = Some(false);
                    }
                    if button(ui, "Cancel", false).clicked() {
                        ui.close();
                    }
                });
            });
        if let Some(save) = action
            && let Some((req, size)) = self.confirm.take()
        {
            let saves = self.saves.clone();
            self.spawn(ctx, if save { SAVING } else { COPYING }, move |cancel| {
                if save {
                    let name = if matches!(req, Request::Patch(..)) {
                        "change.patch"
                    } else {
                        "selection.txt"
                    };
                    write_file(name, size, saves, cancel, |out| req.write(out, cancel))
                } else {
                    let mut out = memory()?;
                    req.write(&mut out, cancel)?;
                    Prepared::large(out)
                }
            });
        } else if response.should_close() && self.error.take().is_none() {
            self.confirm = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        document::Mode,
        pages::{Book, Source},
    };
    use std::{io::Read, sync::mpsc};

    #[test]
    fn copy_crosses_pages_and_preserves_endings() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = format!("{}xyz\t{}", "abcde\r\n".repeat(1024), "Æ".repeat(600_000));
        std::fs::write(dir.path().join("a"), &source)?;
        let book = Book::new(
            [None, Some(Source::disk(dir.path(), "a")?)],
            Mode::Current,
            Default::default(),
            false,
            0,
            Default::default(),
        )?;
        let mut req = Request::Text {
            text: Arc::new(book.page(0, || false)?),
            selection: Selection {
                anchor_page: 1,
                anchor: (0, 3),
                head: (1023, 1),
                ..Default::default()
            },
        };
        let Prepared::Small(part) = req.clone().prepare(|| false)? else {
            panic!()
        };
        assert_eq!(part, "bcde\r\nxyz");
        let Request::Text { selection, .. } = &mut req else {
            unreachable!()
        };
        selection.whole = Some(1);
        let Prepared::Large(mut file, _) = req.prepare(|| false)? else {
            panic!()
        };
        let mut result = String::new();
        file.read_to_string(&mut result)?;
        assert_eq!(result, source);

        // A single row can extend in both directions from the visible block.
        let text = Arc::new(book.page(2, || false)?);
        let mut selection = Selection::caret(2, None, (1, 0)).line();
        selection.include_segments(&text);
        let mut out = Vec::new();
        Request::Text { text, selection }.write(&mut out, || false)?;
        assert!(out == source.lines().last().unwrap().as_bytes());
        Ok(())
    }
    #[test]
    fn select_all_copies_each_revision_without_interleaving() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = ["old\ttext\r\n".repeat(2200), "new line\n".repeat(3200)];
        let open = |side: usize| -> Result<_> {
            let path = side.to_string();
            std::fs::write(dir.path().join(&path), &source[side])?;
            Ok(Some(Source::disk(dir.path(), &path)?))
        };
        let book = Book::new(
            [open(0)?, open(1)?],
            Mode::Compare,
            Default::default(),
            false,
            0,
            Default::default(),
        )?;
        let text = Arc::new(book.page(1, || false)?);
        for (side, expected) in source.iter().enumerate() {
            let req = Request::Text {
                text: text.clone(),
                selection: Selection {
                    pane: (side == 0).then_some(side),
                    whole: Some(side),
                    ..Default::default()
                },
            };
            let Prepared::Small(part) = req.prepare(|| false)? else {
                panic!()
            };
            assert_eq!(&part, expected);
            assert_eq!(book.output_size(side), Some(expected.len() as u64));
        }
        Ok(())
    }
    #[test]
    fn a_copy_does_not_stop_a_file_from_being_saved() {
        let ctx = Context::default();
        let mut transfer = Transfer::default();
        let (go, wait) = mpsc::channel::<()>();
        let (done, cancelled) = mpsc::channel();
        transfer.spawn(&ctx, SAVING, move |cancel| {
            let _ = wait.recv();
            let _ = done.send(cancel());
            Ok(Prepared::Saved)
        });
        let slow = |cancel: Cancel| {
            while !cancel() {
                std::thread::yield_now();
            }
            Ok(Prepared::Saved)
        };
        transfer.spawn(&ctx, COPYING, slow);
        transfer.copy_now(&ctx, "text".into());
        assert_eq!(transfer.progress().map(|(verb, _)| verb), Some(SAVING));
        go.send(()).unwrap();
        assert_eq!(cancelled.recv(), Ok(false));
        while transfer.busy() {
            transfer.receive(&ctx);
        }
    }
    #[test]
    fn warning_is_strictly_over_threshold() {
        let mut buf = Preview {
            len: PROMPT - 1,
            ..Default::default()
        };
        buf.write_all(b"a").unwrap();
        assert!(!buf.exceeded);
        assert!(buf.write_all(b"b").is_err());
        assert!(buf.exceeded);
    }
}
