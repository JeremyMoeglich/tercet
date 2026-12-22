pub mod svg;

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
use imara_diff::{Algorithm, Diff, InternedInput};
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

pub enum Document {
    Missing,
    Error(anyhow::Error),
    Text(Arc<Text>),
    Images(Pictures),
    Json(Box<crate::json::Explorer>),
}

pub struct Pictures {
    pub pics: [Option<Arc<Picture>>; 2],
    pub file_info: FileInfo,
    pub pdf: Option<Pagination>,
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
    gpu.queue.write_texture(
        texture.as_image_copy(),
        pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4 * w),
            rows_per_image: None,
        },
        texture.size(),
    );
    texture.create_view(&Default::default())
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
    Version {
        side: usize,
        line: usize,
        column: usize,
        caret: crate::track::Caret,
    },
    History {
        page: usize,
        line: usize,
        base: bool,
        column: usize,
        caret: crate::track::Caret,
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
    pub path: String,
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
                pics[i] = Some(self.svgs.open(&self.textures.gpu, svg.into_bytes())?);
            }
        }
        Ok(Document::Images(Pictures {
            pics,
            file_info: pdf.file_info,
            pdf: Some(Pagination {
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
            for (file, src) in pair.files.iter_mut().zip(sources) {
                if let Some(src) = src
                    && src.size > 0
                {
                    *file = Some(Pdf::new(src.all()?)?);
                }
            }
            self.pdf_page(&Arc::new(pair), page)
        } else {
            let mut pics = [None, None];
            for (pic, src) in pics.iter_mut().zip(sources) {
                if let Some(src) = src
                    && src.size > 0
                {
                    *pic = Some(self.picture(src.all()?)?);
                }
            }
            ensure!(pics.iter().any(Option::is_some), "Empty image");
            Ok(Document::Images(Pictures {
                pics,
                file_info,
                pdf: None,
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
        let mut sources = [
            read_old
                .then(|| source(0, s.map(|s| s.left.as_str()), old))
                .transpose()?,
            read_new
                .then(|| source(1, s.and_then(|s| s.right.as_deref()), path))
                .transpose()?,
        ];
        let name = if mode == Mode::Previous { old } else { path };
        let mut file_info = FileInfo::detect(name, &sources, options.encoding);
        if modes
            .iter()
            .any(|&m| matches!(m, crate::git::SYMLINK | crate::git::GITLINK))
            && file_info.format == Format::Text
        {
            file_info.language = Language::PLAIN;
        }
        let mut format = options.resolve(file_info);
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
                    path,
                    render,
                    point,
                    &cancelled,
                )
                .context(crate::json::input::Side(i))?;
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
                    Err(err) if options.format != Format::Auto => {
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
                            .context(crate::json::input::Side(i));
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
            let editable = format == Format::Text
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
type Highlights = Box<[std::ops::Range<usize>]>;

// Keep common runs intact within a changed pair. Trim the ends first so
// the usual single edit needs no token table. Whole-file rewrites have a
// bounded character-diff budget and still get the prefix/suffix treatment.
fn intraline(a: &str, b: &str, budget: &mut usize) -> [Highlights; 2] {
    use crate::selection::columns;
    use unicode_segmentation::UnicodeSegmentation;
    if a == b || a.len().max(b.len()) > 2000 {
        return Default::default();
    }
    let shared = |(a, b): &(&str, &str)| a == b;
    let start: usize = a
        .graphemes(true)
        .zip(b.graphemes(true))
        .take_while(shared)
        .map(|(g, _)| g.len())
        .sum();
    let end: usize = a[start..]
        .graphemes(true)
        .rev()
        .zip(b[start..].graphemes(true).rev())
        .take_while(shared)
        .map(|(g, _)| g.len())
        .sum();
    let offset = columns(&a[..start]);
    let changed = [a, b].map(|s| &s[start..s.len() - end]);
    let size = changed[0].len() + changed[1].len();
    if size > (*budget).min(768) || changed.iter().any(|s| s.len() < 5) {
        if start + end < 3 {
            return Default::default();
        }
        return changed.map(|s| -> Highlights {
            if s.is_empty() {
                Box::default()
            } else {
                let span = offset..offset + columns(s);
                Box::new([span])
            }
        });
    }
    *budget -= size;
    let mut input = InternedInput::default();
    input.update_before(changed[0].graphemes(true));
    input.update_after(changed[1].graphemes(true));
    let diff = Diff::compute(Algorithm::Myers, &input);
    let common = input.before.len() - diff.count_removals() as usize;
    if start + end + common < 3 {
        return Default::default();
    }
    let mut hunks = Vec::<imara_diff::Hunk>::new();
    for h in diff.hunks() {
        if let Some(last) = hunks.last_mut()
            && h.before.start - last.before.end < 3
        {
            last.before.end = h.before.end;
            last.after.end = h.after.end;
        } else {
            hunks.push(h);
        }
    }
    if hunks.len() > 24 {
        return Default::default();
    }
    [0, 1].map(|side| {
        let mut col = offset;
        let mut offsets = vec![col];
        for g in changed[side].graphemes(true) {
            col += columns(g);
            offsets.push(col);
        }
        hunks
            .iter()
            .filter_map(|h| {
                let r = if side == 0 { &h.before } else { &h.after };
                (!r.is_empty()).then(|| offsets[r.start as usize]..offsets[r.end as usize])
            })
            .collect()
    })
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

impl Comparison {
    // Normalize only diff tokens. Keep one token per source line, even
    // when an unterminated last line consists entirely of whitespace.
    pub fn diff(self, old: &[u8], new: &[u8]) -> Diff {
        fn tokens(data: &[u8]) -> impl Iterator<Item = std::borrow::Cow<'_, [u8]>> {
            data.split_inclusive(|&b| b == b'\n').map(|line| {
                let space = |&b: &u8| b != b'\n' && b.is_ascii_whitespace();
                let mut token = std::borrow::Cow::Borrowed(line);
                if line.iter().any(space) {
                    token.to_mut().retain(|b| !space(b));
                }
                token
            })
        }
        fn compute<T: AsRef<[u8]>>(input: &InternedInput<T>) -> Diff {
            let mut diff = Diff::compute(Algorithm::Histogram, input);
            diff.postprocess_lines(input);
            diff
        }
        if self == Self::IgnoreSpace {
            let mut input = InternedInput::default();
            input.update_before(tokens(old));
            input.update_after(tokens(new));
            compute(&input)
        } else {
            compute(&InternedInput::new(old, new))
        }
    }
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
        let mut data = String::with_capacity(self.file_info.bytes[side].unwrap_or(0) as usize);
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
                    spans.push((len, color));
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

    fn compare(&mut self, diff: Diff) {
        let Self {
            lines,
            unified,
            split,
            ..
        } = self;
        let (mut i, mut j) = (0, 0);
        let equal = |i: usize, j: usize, n: usize, u: &mut Vec<Row>, s: &mut Vec<Row>| {
            for k in 0..n {
                let row = Row {
                    a: Some(i + k),
                    b: Some(j + k),
                    changed: false,
                };
                u.push(row);
                s.push(row);
            }
        };
        for h in diff.hunks() {
            let l = h.before.start as usize..h.before.end as usize;
            let r = h.after.start as usize..h.after.end as usize;
            equal(i, j, l.start - i, unified, split);
            for k in l.clone() {
                unified.push(Row {
                    a: Some(k),
                    b: None,
                    changed: true,
                });
            }
            for k in r.clone() {
                unified.push(Row {
                    a: None,
                    b: Some(k),
                    changed: true,
                });
            }
            for k in 0..l.len().max(r.len()) {
                split.push(Row {
                    a: (k < l.len()).then_some(l.start + k),
                    b: (k < r.len()).then_some(r.start + k),
                    changed: true,
                });
            }
            i = l.end;
            j = r.end;
        }
        equal(i, j, lines[0].len() - i, unified, split);
        let mut budget = 128 * 1024;
        for row in split.iter() {
            if row.changed
                && let (Some(i), Some(j)) = (row.a, row.b)
            {
                let [left, right] = intraline(&lines[0][i].raw, &lines[1][j].raw, &mut budget);
                lines[0][i].highlights = left;
                lines[1][j].highlights = right;
            }
        }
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
