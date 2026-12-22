pub mod svg;
pub mod video;

use crate::diff::Highlights;
use crate::{
    files::Files,
    language::{Highlighter, Language},
    pages::{Book, FileInfo, Format, Options, Source, is_svg},
};
use anyhow::{Context, Result, ensure};
use eframe::{
    egui::{self, Color32, TextureId},
    egui_wgpu::RenderState,
};
use hayro_svg::hayro_syntax::Pdf;
use std::{
    io::Cursor,
    path::Path,
    sync::{Arc, OnceLock, RwLock},
};

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    Previous,
    #[default]
    Compare,
    Current,
}
impl Mode {
    pub fn only(kind: char) -> Option<Self> {
        match kind {
            'A' => Some(Self::Current),
            'D' => Some(Self::Previous),
            _ => None,
        }
    }
    pub fn sides(self, kind: char) -> [bool; 2] {
        let before =
            self != Self::Current && kind != 'A' && (kind != '=' || self == Self::Previous);
        let after = self != Self::Previous && kind != 'D';
        [before, after]
    }
}

// Keep the failing side attached until the UI can name the actual revision.
#[derive(Debug)]
pub struct Side(pub usize);

impl std::fmt::Display for Side {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(["Previous version", "Current version"][self.0])
    }
}

pub enum Document {
    Missing,
    Error(anyhow::Error),
    Text(Arc<Text>),
    Images(Pictures),
    Json(Box<crate::json::Explorer>),
    Archive(crate::pages::archive::Listing),
    Table(Box<crate::table::Table>),
}

pub struct Pictures {
    pub pics: [Option<Arc<Picture>>; 2],
    pub file_info: FileInfo,
    pub media: Media,
}
pub enum Media {
    Image,
    Pdf(Pagination),
    Video(Box<video::Player>),
}
impl Pictures {
    pub fn pdf(&self) -> Option<&Pagination> {
        if let Media::Pdf(p) = &self.media {
            Some(p)
        } else {
            None
        }
    }
    pub fn format(&self) -> Format {
        match self.media {
            Media::Image => Format::Image,
            Media::Pdf(_) => Format::Pdf,
            Media::Video(_) => Format::Video,
        }
    }
    pub fn position(&self) -> usize {
        match &self.media {
            Media::Image => 0,
            Media::Pdf(p) => p.page,
            Media::Video(v) => v.position(),
        }
    }
}

pub struct Pagination {
    pub page: usize,
    pub counts: [usize; 2],
    pub source: Arc<PdfPair>,
}

pub struct PdfPair {
    file_info: FileInfo,
    files: [Option<Pdf>; 2],
}

pub struct Picture {
    pub size: egui::Vec2,
    pub pixels: Pixels,
}

pub enum Pixels {
    Bitmap(Texture),
    Vector(vello::Scene),
    Preview(svg::Preview),
}

pub struct Texture {
    pub id: TextureId,
    state: RenderState,
}

impl Drop for Texture {
    fn drop(&mut self) {
        self.state.renderer.write().free_texture(&self.id);
    }
}

impl Texture {
    fn register(gpu: &RenderState, view: &wgpu::TextureView) -> Self {
        let id = gpu.renderer.write().register_native_texture(
            &gpu.device,
            view,
            wgpu::FilterMode::Linear,
        );
        Self {
            id,
            state: gpu.clone(),
        }
    }
}

fn texture(gpu: &RenderState, w: u32, h: u32, usage: wgpu::TextureUsages) -> wgpu::Texture {
    let extent = wgpu::Extent3d {
        width: w,
        height: h,
        depth_or_array_layers: 1,
    };
    gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("review image"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        view_formats: &[],
        usage: wgpu::TextureUsages::TEXTURE_BINDING | usage,
    })
}

fn rgba(
    gpu: &RenderState,
    w: u32,
    h: u32,
    pixels: &[u8],
    usage: wgpu::TextureUsages,
) -> wgpu::TextureView {
    let texture = texture(gpu, w, h, wgpu::TextureUsages::COPY_DST | usage);
    upload(&gpu.queue, &texture, pixels);
    texture.create_view(&Default::default())
}

fn upload(queue: &wgpu::Queue, texture: &wgpu::Texture, pixels: &[u8]) {
    queue.write_texture(
        texture.as_image_copy(),
        pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4 * texture.width()),
            rows_per_image: None,
        },
        texture.size(),
    );
}

#[derive(Clone)]
struct Textures {
    gpu: RenderState,
    premultiply: wgpu::RenderPipeline,
}
impl Textures {
    // Vello and bitmap decoders need this pass. resvg
    // already produces the premultiplied RGBA that egui samples.
    fn premultiply(&self, view: &wgpu::TextureView) {
        let gpu = &self.gpu;
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Premultiply image"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.premultiply);
            pass.draw(0..3, 0..1);
        }
        gpu.queue.submit([encoder.finish()]);
    }
}

#[derive(Clone, Copy)]
pub enum Jump {
    Start,
    Lines {
        side: usize,
        first: usize,
        last: usize,
    },
    Selection(crate::selection::Selection),
    Line {
        side: usize,
        line: usize,
        column: usize,
    },
    // Resolve this position between JSON source and its formatted
    // presentation on the loader, before finding the destination page.
    JsonField {
        side: usize,
        line: usize,
        column: usize,
    },
    Restore {
        side: usize,
        line: usize,
        column: usize,
        caret: crate::track::Caret,
        context: Option<crate::track::LineContext>,
    },
    // Current knows the next changed line. A diff may need to find
    // the next hunk across page boundaries. Neither places a caret.
    Gutter(usize),
    Change {
        back: bool,
    },
}

// A page turn reads the open document. A refresh always opens a new one.
pub enum Page {
    Text(Arc<Book>, usize),
    Pdf(Arc<PdfPair>),
}

pub struct Request {
    pub files: Files,
    pub read_only: bool,
    pub path: String,
    pub members: Vec<Arc<str>>,
    pub archives: crate::pages::archive::Stack,
    pub jump: Option<Jump>,
    pub ignore_space: bool,
    pub block: usize,
    pub mode: Mode,
    pub options: Options,
    pub page: Option<Page>,
    pub reading: Option<crate::track::Reading>,
}

pub struct Loader {
    textures: Textures,
    svgs: svg::Cache,
}

impl Loader {
    pub fn new(gpu: RenderState) -> Self {
        let premultiply = crate::paint::premultiply(&gpu.device);
        Self {
            textures: Textures { gpu, premultiply },
            svgs: svg::Cache::default(),
        }
    }

    pub fn vectors(&self) -> Result<svg::Vectors> {
        svg::Vectors::new(self.textures.clone())
    }

    fn picture(&mut self, data: Vec<u8>) -> Result<Arc<Picture>> {
        if is_svg(&data) {
            return self.svgs.open(&self.textures.gpu, data);
        }
        let mut reader = image::ImageReader::new(Cursor::new(data)).with_guessed_format()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(192 << 20);
        reader.limits(limits);
        let img = reader.decode()?.into_rgba8();
        let (w, h) = img.dimensions();
        ensure!(
            w > 0 && h > 0 && w <= 8192 && h <= 8192,
            "Unsupported image dimensions"
        );
        let view = rgba(
            &self.textures.gpu,
            w,
            h,
            &img,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        self.textures.premultiply(&view);
        Ok(Arc::new(Picture {
            size: egui::vec2(w as f32, h as f32),
            pixels: Pixels::Bitmap(Texture::register(&self.textures.gpu, &view)),
        }))
    }

    pub fn clear(&mut self) {
        self.svgs = Default::default();
    }

    pub fn pdf_page(&mut self, pdf: &Arc<PdfPair>, requested: usize) -> Result<Document> {
        let counts = pdf
            .files
            .each_ref()
            .map(|file| file.as_ref().map_or(0, |f| f.pages().len()));
        let count = counts[0].max(counts[1]);
        ensure!(count > 0, "PDF contains no pages");
        let page = requested.min(count - 1);
        let mut pics = [None, None];
        for (i, file) in pdf.files.iter().enumerate() {
            if let Some(p) = file.as_ref().and_then(|f| f.pages().get(page)) {
                let svg = hayro_svg::convert(
                    p,
                    &hayro_svg::RenderCache::new(),
                    &Default::default(),
                    &hayro_svg::SvgRenderSettings { bg_color: [255; 4] },
                );
                pics[i] = Some(
                    self.svgs
                        .open(&self.textures.gpu, svg.into_bytes())
                        .context(Side(i))?,
                );
            }
        }
        Ok(Document::Images(Pictures {
            pics,
            file_info: pdf.file_info,
            media: Media::Pdf(Pagination {
                page,
                counts,
                source: pdf.clone(),
            }),
        }))
    }

    fn preview(
        &mut self,
        sources: &mut [Option<Source>; 2],
        format: Format,
        file_info: FileInfo,
        page: usize,
    ) -> Result<Document> {
        if format == Format::Pdf {
            let mut pair = PdfPair {
                file_info,
                files: [None, None],
            };
            for (i, (file, src)) in pair.files.iter_mut().zip(sources).enumerate() {
                if let Some(src) = src
                    && src.size > 0
                {
                    *file = Some(Pdf::new(src.all().context(Side(i))?).context(Side(i))?);
                }
            }
            self.pdf_page(&Arc::new(pair), page)
        } else {
            let mut pics = [None, None];
            for (i, (pic, src)) in pics.iter_mut().zip(sources).enumerate() {
                if let Some(src) = src
                    && src.size > 0
                {
                    *pic = Some(self.picture(src.all().context(Side(i))?).context(Side(i))?);
                }
            }
            ensure!(pics.iter().any(Option::is_some), "Empty image");
            Ok(Document::Images(Pictures {
                pics,
                file_info,
                media: Media::Image,
            }))
        }
    }

    pub fn load(
        &mut self,
        request: &mut Request,
        cancelled: impl Fn() -> bool,
    ) -> Result<Document> {
        let options = request.options;
        let root = request.files.root();
        let s = request.files.comparison();
        let path = request.path.as_str();
        let mode = request.mode;
        let block = request.block;
        let ch = s.and_then(|s| s.changes.get(path));
        let old = ch.and_then(|c| c.old.as_deref()).unwrap_or(path);
        let kind = ch.map(|c| c.kind).unwrap_or('=');
        let [read_old, read_new] = mode.sides(kind);
        if ch.is_some_and(|c| c.unmerged)
            && let Some(s) = s
        {
            ensure!(
                !((read_old && s.left == crate::git::INDEX)
                    || (read_new && s.right.as_deref() == Some(crate::git::INDEX))),
                "Unresolved conflict · This path has no single staged version. Choose Uncommitted changes to compare it with HEAD."
            );
        }
        let modes = ch.map_or([0; 2], |c| c.modes);
        let source = |side: usize, rev, name| {
            if s.is_none() {
                Source::disk(root, name)
            } else if modes[side] == crate::git::GITLINK {
                Source::gitlink(root, rev, name)
            } else {
                Source::from_git(root, rev, name, &cancelled)
            }
        };
        let depth = request.members.len();
        let archives = &mut request.archives;
        let browse = options.format == Format::Archive
            || (options.format == Format::Auto
                && archives
                    .get(depth)
                    .is_none_or(|dir| dir.info.automatic() == Format::Archive));
        archives.truncate(depth + usize::from(browse));
        if let Some(dir) = archives.get(depth) {
            return Ok(Document::Archive(dir.listing()));
        }
        // On refresh, replay the path by name on each side. Ordinary
        // navigation can start inside the deepest still-open archive.
        let mut sources = loop {
            let at = archives.len();
            let mut pair = if let Some(dir) = archives.last() {
                let key = &request.members[at - 1];
                let read = |side| {
                    dir.member(key, side, crate::pages::EXPANDED_LIMIT, &cancelled)
                        .context(Side(side))
                };
                let pair = [read(0)?, read(1)?];
                ensure!(
                    pair.iter().any(Option::is_some),
                    "This version of the archive does not contain {key}"
                );
                pair
            } else {
                [
                    read_old
                        .then(|| source(0, s.map(|s| s.left.as_str()), old))
                        .transpose()?,
                    read_new
                        .then(|| source(1, s.and_then(|s| s.right.as_deref()), path))
                        .transpose()?,
                ]
            };
            if at != depth || options.format != Format::Compressed {
                for (i, side) in pair.iter_mut().enumerate() {
                    *side = side
                        .take()
                        .map(|src| src.decompress(&cancelled).context(Side(i)))
                        .transpose()?;
                }
            }
            if at == depth {
                break pair;
            }
            let name = at
                .checked_sub(1)
                .map_or(path, |i| request.members[i].as_ref());
            let mut info = FileInfo::detect(name, &pair, 0);
            info.member = at != 0;
            archives.push(crate::pages::archive::Directory::open(
                pair, info, &cancelled,
            )?);
        };
        let member = request.members.last().map(AsRef::as_ref);
        let old = member.unwrap_or(old);
        let path = member.unwrap_or(path);
        let name = if mode == Mode::Previous { old } else { path };
        let name = sources
            .iter()
            .rev()
            .flatten()
            .next()
            .map_or(name, |src| src.inner(name));
        let mut file_info = FileInfo::detect(name, &sources, options.encoding);
        file_info.member = member.is_some();
        if modes
            .iter()
            .any(|&m| matches!(m, crate::git::SYMLINK | crate::git::GITLINK))
            && file_info.format == Format::Text
        {
            file_info.language = Language::PLAIN;
            file_info.table = None;
        }
        let mut format = options.resolve(file_info);
        if options.format == Format::Auto
            && format == Format::Hex
            && let [Some(a), Some(b)] = &sources
            && let Some((i, size)) = a
                .lfs_size()
                .map(|n| (0, n))
                .or_else(|| b.lfs_size().map(|n| (1, n)))
        {
            return Err(anyhow::anyhow!(
                "This version contains only a Git LFS pointer to a {size}-byte file."
            ))
            .context(Side(i));
        }
        if format == Format::Table {
            let kind = crate::table::Input::of(file_info);
            match crate::table::Table::load(&mut sources, file_info, options.encoding, &cancelled) {
                Ok(table) => return Ok(Document::Table(Box::new(table))),
                Err(e) if options.format == Format::Auto && e.is::<crate::table::NotWorkbook>() => {
                    file_info.table = None;
                    format = Format::Archive;
                }
                // Files that exceed the table limits still have the ordinary
                // paged text reader. Explicit Table requests explain the limit.
                Err(e)
                    if options.format == Format::Auto
                        && kind != crate::table::Input::Workbook
                        && !e.is::<std::io::Error>() =>
                {
                    format = Format::Text;
                }
                Err(e) => return Err(e.context(crate::table::Problem(kind))),
            }
        }
        if format == Format::Video {
            return video::Player::open(&self.textures.gpu, sources, file_info, block, &cancelled)
                .map(Document::Images)
                .context(video::Problem);
        }
        if format == Format::Archive {
            let dir = crate::pages::archive::Directory::open(sources, file_info, &cancelled)?;
            archives.push(dir.clone());
            return Ok(Document::Archive(dir.listing()));
        }
        if file_info.member
            && matches!(
                format,
                Format::JsonFormatted | Format::JsonExplorer | Format::Pdf
            )
        {
            ensure!(
                sources.iter().flatten().all(|s| s.size <= 64 << 20),
                "Entry exceeds the 64 MiB preview limit. Choose source or Hex."
            );
        }
        let render = format == Format::JsonFormatted;
        if render || matches!(request.jump, Some(Jump::JsonField { .. })) {
            for (i, (src, path)) in sources.iter_mut().zip([old, path]).enumerate() {
                let Some(source) = src else { continue };
                let point = match request.jump {
                    Some(Jump::JsonField { side, line, column }) if i == side => {
                        Some((line, column))
                    }
                    _ if render => None,
                    _ => continue,
                };
                ensure!(!cancelled(), "Cancelled");
                let target = crate::json::format::source(
                    source,
                    options.encoding,
                    source.inner(path),
                    render,
                    point,
                    &cancelled,
                )
                .context(Side(i))?;
                if point.is_some() {
                    request.jump = Some(target.map_or(Jump::Start, |(line, column)| Jump::Line {
                        side: i,
                        line,
                        column,
                    }));
                }
            }
        }
        let max = sources
            .iter()
            .flatten()
            .map(|s| s.size)
            .max()
            .unwrap_or_default();
        if matches!(format, Format::Image | Format::Pdf) {
            if max <= 64 << 20 || options.format == Format::Pdf {
                match self.preview(&mut sources, format, file_info, block) {
                    Ok(doc) => return Ok(doc),
                    Err(err)
                        if options.format != Format::Auto
                            || sources.iter().all(Option::is_some) =>
                    {
                        return Err(err.context("Cannot preview file"));
                    }
                    // The decoder consumed the inputs. Reopen for the fallback.
                    Err(_) => {
                        request.options.format = Format::Hex;
                        return self.load(request, cancelled);
                    }
                }
            }
            ensure!(
                options.format == Format::Auto,
                "Image exceeds the preview limit. Choose Hex or a source language."
            );
            format = Format::Hex;
        }
        if format == Format::JsonExplorer {
            let mut data = [None, None];
            let mut encoding = "";
            for (i, src) in sources.iter_mut().enumerate() {
                if let Some(src) = src {
                    let enc = src.encoding(options.encoding);
                    encoding = enc.name();
                    let bytes = src.all()?;
                    let (text, errors) = enc.decode_with_bom_removal(&bytes);
                    if errors {
                        return Err(anyhow::anyhow!("Cannot decode JSON as {encoding}"))
                            .context(Side(i));
                    }
                    data[i] = Some(text.into_owned());
                }
            }
            let mut explorer = crate::json::Explorer::parse(
                data,
                file_info,
                encoding,
                crate::json::input::lines_path(name),
                &cancelled,
            )
            .context("Cannot show JSON explorer")?;
            if let Some(Jump::Line { side, line, column }) = request.jump {
                explorer.select_source(side, line, column);
            }
            return Ok(Document::Json(Box::new(explorer)));
        }
        let mut data = [String::new(), String::new()];
        let mut encoding = "";
        let mut paged = format == Format::Hex || max > crate::pages::SMALL_FILE;
        if !paged {
            for (i, src) in sources.iter_mut().enumerate() {
                if let Some(src) = src {
                    let enc = src.encoding(options.encoding);
                    encoding = src.original_encoding.unwrap_or(enc.name());
                    let Some(text) = src.small_text(enc)? else {
                        paged = true;
                        break;
                    };
                    data[i] = text;
                }
            }
        }
        let comparison = if kind == '=' && s.is_some() {
            Comparison::Same
        } else if request.ignore_space && format.is_text() && mode != Mode::Previous && kind != 'A'
        {
            Comparison::IgnoreSpace
        } else {
            Comparison::Exact
        };
        let t = if paged {
            Book::new(
                sources,
                mode,
                comparison,
                format == Format::Hex,
                options.encoding,
                file_info,
            )?
            .page(0, cancelled)?
        } else {
            let editable = !request.read_only
                && format == Format::Text
                && file_info.source_lines()
                && encoding == "UTF-8"
                && sources[1]
                    .as_ref()
                    .is_some_and(|src| src.writable(&data[1]))
                && !root
                    .join(crate::files::relative(path))
                    .components()
                    .any(|c| c.as_os_str().eq_ignore_ascii_case(".git"));
            // Re-read both sources on a refresh. If their decoded contents
            // match exactly, keep the diff, syntax spans and view layout.
            if let Some(old) = request.reading.as_ref().map(|r| &r.text)
                && old.book.is_none()
                && old.file_info == file_info
                && old.encoding == encoding
                && old.editable == editable
                && old.comparison == comparison
                && old.matches(&data, mode, comparison == Comparison::Same)
            {
                return Ok(Document::Text(old.clone()));
            }
            let mut text = Text::from_sides(&data, mode, comparison, file_info);
            text.encoding = encoding;
            if editable {
                text.allow_input(mode);
            }
            text
        };
        Ok(Document::Text(Arc::new(t)))
    }
}

pub fn extension(p: &str) -> String {
    Path::new(p)
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub a: Option<usize>,
    pub b: Option<usize>,
    pub changed: bool,
}
impl Row {
    pub fn line(self, side: usize) -> Option<usize> {
        [self.a, self.b][side]
    }

    // Unified rows display the newer line except for deletions.
    pub fn side(self) -> usize {
        usize::from(self.b.is_some())
    }
}
#[derive(Default)]
pub struct Line {
    pub raw: String,
    pub ending: &'static str,
    pub highlights: Highlights,
}
pub(crate) type Spans = Vec<(usize, Color32)>;
pub struct Styles {
    language: Language,
    pub lines: [Vec<OnceLock<Spans>>; 2],
}
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Comparison {
    #[default]
    Exact,
    Same,
    IgnoreSpace,
}

#[derive(Default)]
pub struct Text {
    pub comparison: Comparison,
    pub editable: bool,
    pub lines: [Vec<Line>; 2],
    pub unified: Vec<Row>,
    pub split: Vec<Row>,
    pub max_width: usize,
    pub page: usize,
    pub book: Option<Arc<Book>>,
    pub positions: [Vec<(usize, usize)>; 2],
    pub endings: [&'static str; 2],
    pub encoding: &'static str,
    pub file_info: FileInfo,
    can_color: bool,
    styles: RwLock<Option<Arc<Styles>>>,
}
pub fn split_ending(s: &str) -> (&str, &'static str) {
    if let Some(raw) = s.strip_suffix("\r\n") {
        (raw, "\r\n")
    } else if let Some(raw) = s.strip_suffix('\n') {
        (raw, "\n")
    } else {
        (s, "")
    }
}
fn set_lines(lines: &mut Vec<Line>, data: &str) {
    let mut parts = data.split_inclusive('\n').map(split_ending);
    for (i, line) in lines.iter_mut().enumerate() {
        let Some((raw, ending)) = parts.next() else {
            lines.truncate(i);
            return;
        };
        raw.clone_into(&mut line.raw);
        line.ending = ending;
        line.highlights = Box::default();
    }
    lines.extend(parts.map(|(raw, ending)| Line {
        raw: raw.into(),
        ending,
        ..Default::default()
    }));
}

impl Text {
    pub fn update_endings(&mut self) {
        self.endings = self.lines.each_ref().map(|lines| {
            let lf = lines.iter().any(|l| l.ending == "\n");
            let crlf = lines.iter().any(|l| l.ending == "\r\n");
            match (lf, crlf) {
                (true, true) => "Mixed LF and CRLF",
                (true, false) => "LF",
                (false, true) => "CRLF",
                (false, false) => "",
            }
        });
    }

    // Give the caret a place in an empty file or after the final LF.
    // The insertion row contributes no bytes and isn't a diff token.
    pub fn allow_input(&mut self, mode: Mode) {
        self.editable = true;
        if !self.missing_newline(1) {
            let row = Row {
                a: None,
                b: Some(self.lines[1].len()),
                changed: false,
            };
            self.lines[1].push(Line {
                raw: String::new(),
                ending: "",
                highlights: Box::default(),
            });
            self.unified.push(row);
            if mode == Mode::Compare {
                self.split.push(row);
            }
        }
    }

    pub fn missing_newline(&self, side: usize) -> bool {
        self.lines[side]
            .last()
            .is_some_and(|l| l.ending.is_empty() && !l.raw.is_empty())
            && self
                .book
                .as_ref()
                .is_none_or(|b| !b.hex && b.at_end(side, self.page))
    }

    pub fn position(&self, side: usize, n: usize) -> (usize, usize) {
        if self.book.as_ref().is_some_and(|b| b.hex) {
            (self.page * crate::pages::ROWS + n, 0)
        } else {
            self.positions[side].get(n).copied().unwrap_or((n, 0))
        }
    }
    pub fn source_position(&self, side: usize, n: usize, column: usize) -> (usize, usize) {
        let (line, start) = self.position(side, n);
        let raw = &self.lines[side][n].raw;
        let byte = crate::selection::byte_at(raw, column);
        (line, start + raw[..byte].encode_utf16().count())
    }

    pub fn number(&self, side: usize, n: usize) -> usize {
        self.position(side, n).0
    }
    pub fn from_sides(
        [a, b]: &[String; 2],
        mode: Mode,
        comparison: Comparison,
        file_info: FileInfo,
    ) -> Self {
        Self {
            comparison,
            file_info,
            ..Default::default()
        }
        .build(a, b, mode)
    }

    pub fn contents(&self, side: usize) -> String {
        let mut data = String::with_capacity(
            self.file_info.bytes[side]
                .unwrap_or(0)
                .min(crate::pages::SMALL_FILE) as usize,
        );
        data.extend(
            self.lines[side]
                .iter()
                .flat_map(|l| [l.raw.as_str(), l.ending]),
        );
        data
    }

    pub fn edited(self: Arc<Self>, data: &str, mode: Mode, bom: bool) -> Self {
        debug_assert!(self.editable && self.book.is_none());
        let before = self.contents(0);
        let mut file_info = self.file_info;
        file_info.bytes[1] = Some(data.len() as u64 + 3 * u64::from(bom));
        let comparison = if mode == Mode::Compare && self.comparison == Comparison::Same {
            Comparison::Exact
        } else {
            self.comparison
        };
        // Reuse storage only when no background reader still needs the old
        // text. A new Arc invalidates the view's layout and selection caches.
        let mut text = Self {
            comparison,
            file_info,
            encoding: self.encoding,
            styles: Default::default(),
            ..Arc::into_inner(self).unwrap_or_default()
        }
        .build(&before, data, mode);
        text.allow_input(mode);
        text
    }

    fn matches(&self, [a, b]: &[String; 2], mode: Mode, same: bool) -> bool {
        let a = if same && mode == Mode::Compare { b } else { a };
        self.lines.iter().zip([a, b]).all(|(lines, data)| {
            lines
                .iter()
                .filter(|l| !l.raw.is_empty() || !l.ending.is_empty())
                .map(|l| (l.raw.as_str(), l.ending))
                .eq(data.split_inclusive('\n').map(split_ending))
        })
    }

    pub fn cacheable(&self) -> bool {
        self.book.is_none() && self.can_color && self.unified.len() < 8000
    }

    pub fn styles(&self, language: Language) -> Option<Arc<Styles>> {
        self.styles
            .read()
            .unwrap()
            .as_ref()
            .filter(|s| s.language == language)
            .cloned()
    }

    // Only the syntax worker writes spans. Readers can finish a frame with
    // the old set while a new language starts on the same diff and lines.
    pub fn colorize(&self, language: Language, cancel: impl Fn() -> bool, repaint: impl Fn()) {
        if (!self.can_color && language != Language::JSON)
            || language == Language::PLAIN
            || self.book.as_ref().is_some_and(|b| b.hex)
            || cancel()
        {
            return;
        }
        let styles = self.styles(language).unwrap_or_else(|| {
            let styles = Arc::new(Styles {
                language,
                lines: self
                    .lines
                    .each_ref()
                    .map(|side| (0..side.len()).map(|_| OnceLock::new()).collect()),
            });
            *self.styles.write().unwrap() = Some(styles.clone());
            styles
        });
        let mut line_buf = String::new();
        for side in [1, 0] {
            let lines = &self.lines[side];
            if styles.lines[side].last().is_none_or(|l| l.get().is_some()) {
                continue;
            }
            if language == Language::JSON {
                let mut lexer = crate::json::format::Lexer::default();
                let mut start = 0;
                for rows in lines.split_inclusive(|l| !l.ending.is_empty()) {
                    if cancel() {
                        return;
                    }
                    let end = start + rows.len();
                    lexer.highlight(rows, &styles.lines[side][start..end]);
                    if start / 256 != end / 256 {
                        repaint();
                    }
                    start = end;
                }
                repaint();
                continue;
            }
            let mut hl = Highlighter::new(language);
            for (i, line) in lines.iter().enumerate() {
                if cancel() {
                    return;
                }
                line_buf.clear();
                line_buf.push_str(&line.raw);
                line_buf.push('\n');
                let mut spans = vec![];
                let mut len = 0;
                hl.line(&line_buf, |part, color| {
                    len += part.len();
                    if let Some((end, previous)) = spans.last_mut()
                        && (*previous == color || part.trim().is_empty())
                    {
                        *end = len;
                    } else {
                        spans.push((len, color));
                    }
                });
                let _ = styles.lines[side][i].set(spans);
                if i % 256 == 63 {
                    repaint();
                }
            }
            repaint();
        }
    }
    #[cfg(test)]
    pub fn new(a: &str, b: &str, file_info: impl Into<FileInfo>) -> Self {
        Self {
            file_info: file_info.into(),
            ..Default::default()
        }
        .build(a, b, Mode::Compare)
    }

    #[cfg(test)]
    pub fn single(data: &str, file_info: impl Into<FileInfo>, side: usize) -> Self {
        let mode = [Mode::Previous, Mode::Current][side];
        Self {
            file_info: file_info.into(),
            ..Default::default()
        }
        .build(data, data, mode)
    }

    fn build(mut self, a: &str, b: &str, mode: Mode) -> Self {
        let (a, b) = match mode {
            Mode::Previous => (a, ""),
            Mode::Current => ("", b),
            Mode::Compare if self.comparison == Comparison::Same => (b, b),
            Mode::Compare => (a, b),
        };
        set_lines(&mut self.lines[0], a);
        set_lines(&mut self.lines[1], b);
        self.unified.clear();
        self.split.clear();
        if mode == Mode::Compare {
            self.compare(self.comparison.diff(a.as_bytes(), b.as_bytes()));
        } else {
            let side = usize::from(mode == Mode::Current);
            self.unified
                .extend((0..self.lines[side].len()).map(|i| Row {
                    a: (side == 0).then_some(i),
                    b: (side == 1).then_some(i),
                    changed: false,
                }));
        }
        self.max_width = self
            .lines
            .iter()
            .flatten()
            .map(|l| l.raw.len() + l.raw.bytes().filter(|b| *b == b'\t').count() * 3)
            .max()
            .unwrap_or_default();
        self.can_color =
            a.len() + b.len() <= 700_000 && self.lines.iter().flatten().all(|l| l.raw.len() < 3000);
        self.update_endings();
        self
    }
}

#[test]
fn reuse_requires_both_decoded_sides_including_line_endings() {
    let text = Text::new("a\r\n", "b\n", "rs");
    assert!(text.matches(&["a\r\n".into(), "b\n".into()], Mode::Compare, false));
    assert!(!text.matches(&["a\n".into(), "b\n".into()], Mode::Compare, false));
    assert!(!text.matches(&["a\r\n".into(), "b".into()], Mode::Compare, false));
    let same = Text::new("b", "b", "rs");
    assert!(same.matches(&[String::new(), "b".into()], Mode::Compare, true));
    assert!(!same.matches(&[String::new(), "b".into()], Mode::Compare, false));
}

#[test]
fn editing_back_to_the_base_clears_old_hunks_and_character_highlights() {
    let base = "let a = 1;\r\n";
    let mut t = Text::new(base, "let a = 10;\r\nextra", "rs");
    t.allow_input(Mode::Compare);
    assert!(!t.lines[1][0].highlights.is_empty());
    let t = Arc::new(t).edited(base, Mode::Compare, true);
    assert_eq!(t.contents(1), base);
    assert_eq!(t.file_info.bytes[1], Some(base.len() as u64 + 3));
    assert!(t.lines.iter().flatten().all(|l| l.highlights.is_empty()));
    assert_eq!(t.split, t.unified);
    assert_eq!(t.split.len(), 2);
    assert!(t.split.iter().all(|row| !row.changed));
}
