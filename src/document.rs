use crate::{
    git::Snapshot,
    pages::{Book, Format, Options, Source, is_svg},
};
use anyhow::{Result, ensure};
use eframe::{
    egui::{self, Color32, TextureId},
    egui_wgpu::RenderState,
};
use imara_diff::{Algorithm, Diff, InternedInput};
use std::{
    io::{Cursor, Read},
    path::Path,
    sync::{Arc, LazyLock, OnceLock},
};
use syntect::{easy::HighlightLines, parsing::SyntaxSet};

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
    Text(Arc<Text>),
    Images([Option<Picture>; 2]),
}
pub struct Picture {
    pub id: TextureId,
    pub size: egui::Vec2,
    state: RenderState,
}
impl Drop for Picture {
    fn drop(&mut self) {
        self.state.renderer.write().free_texture(&self.id);
    }
}

pub struct Loader {
    gpu: RenderState,
    svg: Option<vello::Renderer>,
    premultiply: wgpu::RenderPipeline,
}

impl Loader {
    pub fn new(gpu: RenderState) -> Self {
        let premultiply = crate::paint::premultiply(&gpu.device);
        Self {
            gpu,
            svg: None,
            premultiply,
        }
    }

    fn picture(&mut self, data: &[u8], svg: bool) -> Result<Picture> {
        let mut raster = None;
        let mut scene = None;
        let (w, h, size) = if svg {
            use vello_svg::usvg;
            let mut opts = usvg::Options::default();
            opts.image_href_resolver.resolve_string = Box::new(|_, _| None);
            opts.fontdb_mut().load_system_fonts();
            let tree = usvg::Tree::from_data(data, &opts)?;
            let sz = tree.size();
            let scale = (2048.0 / sz.width().max(sz.height())).min(6.0);
            let mut drawing = vello::Scene::new();
            vello_svg::append_tree_with_transform(
                &mut drawing,
                &tree,
                vello::kurbo::Affine::scale(scale as f64),
            );
            scene = Some(drawing);
            (
                (sz.width() * scale).ceil() as u32,
                (sz.height() * scale).ceil() as u32,
                egui::vec2(sz.width(), sz.height()),
            )
        } else {
            let mut reader = image::ImageReader::new(Cursor::new(data)).with_guessed_format()?;
            let mut limits = image::Limits::default();
            limits.max_image_width = Some(8192);
            limits.max_image_height = Some(8192);
            limits.max_alloc = Some(192 << 20);
            reader.limits(limits);
            let img = reader.decode()?.into_rgba8();
            let (w, h) = img.dimensions();
            raster = Some(img);
            (w, h, egui::vec2(w as f32, h as f32))
        };
        self.upload(w, h, size, raster, scene)
    }

    pub fn upload(
        &mut self,
        w: u32,
        h: u32,
        size: egui::Vec2,
        raster: Option<image::RgbaImage>,
        scene: Option<vello::Scene>,
    ) -> Result<Picture> {
        let gpu = &self.gpu;
        ensure!(
            w > 0 && h > 0 && w <= 8192 && h <= 8192,
            "Unsupported image dimensions"
        );
        let extent = wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        };
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("review image"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            view_formats: &[],
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::STORAGE_BINDING
                | wgpu::TextureUsages::COPY_DST,
        });
        let view = texture.create_view(&Default::default());
        if let Some(img) = raster {
            gpu.queue.write_texture(
                texture.as_image_copy(),
                &img,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * w),
                    rows_per_image: None,
                },
                extent,
            );
        } else if let Some(scene) = scene {
            if self.svg.is_none() {
                self.svg = Some(vello::Renderer::new(
                    &gpu.device,
                    vello::RendererOptions {
                        use_cpu: false,
                        antialiasing_support: vello::AaSupport::area_only(),
                        ..Default::default()
                    },
                )?);
            }
            self.svg.as_mut().unwrap().render_to_texture(
                &gpu.device,
                &gpu.queue,
                &scene,
                &view,
                &vello::RenderParams {
                    width: w,
                    height: h,
                    base_color: vello::peniko::Color::TRANSPARENT,
                    antialiasing_method: vello::AaConfig::Area,
                },
            )?;
        }
        // Vello and the image decoders both produce straight alpha. Convert
        // once before egui samples the texture, including at antialiased edges.
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Premultiply image"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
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
        let id = gpu.renderer.write().register_native_texture(
            &gpu.device,
            &view,
            wgpu::FilterMode::Linear,
        );
        Ok(Picture {
            id,
            size,
            state: gpu.clone(),
        })
    }

    pub fn load(
        &mut self,
        s: &Snapshot,
        path: &str,
        mode: Mode,
        options: Options,
        cancelled: impl Fn() -> bool,
    ) -> Result<Document> {
        let ch = s.changes.get(path);
        let old = ch.and_then(|c| c.old.as_deref()).unwrap_or(path);
        let kind = ch.map(|c| c.kind).unwrap_or('=');
        let [read_old, read_new] = mode.sides(kind);
        let mut sources = [
            read_old
                .then(|| Source::open(&s.root, Some(&s.left), old))
                .transpose()?,
            read_new
                .then(|| Source::open(&s.root, s.right.as_deref(), path))
                .transpose()?,
        ];
        let ext = extension(if mode == Mode::Previous { old } else { path });
        let mut format = options.format;
        if format == Format::Auto {
            let mut guesses = sources
                .iter()
                .flatten()
                .filter(|s| s.size > 0)
                .map(Source::guess);
            format = guesses.next().unwrap_or(Format::Text);
            if guesses.any(|g| g != format) {
                format = Format::Hex;
            }
        }
        let max = sources
            .iter()
            .flatten()
            .map(|s| s.size)
            .max()
            .unwrap_or_default();
        if format == Format::Image {
            // Fall back to the bytes even when a codec cannot decode a preview.
            if max <= 64 << 20 {
                let mut pics = [None, None];
                let mut failed = None;
                for (i, src) in sources.iter_mut().enumerate() {
                    if let Some(src) = src
                        && src.size > 0
                    {
                        let data = src.all()?;
                        match self.picture(&data, is_svg(&data)) {
                            Ok(pic) => pics[i] = Some(pic),
                            Err(e) => {
                                failed = Some(e);
                                break;
                            }
                        }
                    }
                }
                if let Some(err) = failed {
                    if options.format == Format::Image {
                        return Err(err);
                    }
                    return self.load(
                        s,
                        path,
                        mode,
                        Options {
                            format: Format::Hex,
                            ..options
                        },
                        cancelled,
                    );
                }
                return Ok(Document::Images(pics));
            }
            format = Format::Hex;
        }
        let mut data = [String::new(), String::new()];
        let mut encoding = "";
        let mut paged = format == Format::Hex || max > 2 << 20;
        if !paged {
            for (i, src) in sources.iter_mut().enumerate() {
                if let Some(src) = src {
                    let enc = src.encoding(options.encoding);
                    encoding = enc.name();
                    src.input.read_to_end(&mut src.prefix)?;
                    data[i] = enc.decode_with_bom_removal(&src.prefix).0.into_owned();
                    let mut lines = 0;
                    if data[i].lines().any(|line| {
                        lines += 1;
                        lines > 50000 || line.len() > 16384
                    }) {
                        paged = true;
                        break;
                    }
                }
            }
        }
        let t = if paged {
            Book::new(
                sources,
                mode,
                kind == '=',
                format == Format::Hex,
                options.encoding,
                ext,
            )?
            .page(0, cancelled)?
        } else {
            let mut text = Text::from_sides(&data, mode, kind == '=', &ext);
            text.encoding = encoding;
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
pub struct Line {
    pub raw: String,
    pub ending: &'static str,
    pub highlight: Option<(usize, usize)>,
    pub colors: OnceLock<Vec<(usize, Color32)>>,
}
pub struct Text {
    pub lines: [Vec<Line>; 2],
    pub unified: Vec<Row>,
    pub split: Vec<Row>,
    pub max_width: usize,
    pub page: usize,
    pub book: Option<Arc<Book>>,
    pub numbers: [Vec<usize>; 2],
    pub encoding: &'static str,
    syntax: Option<String>,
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
fn lines(data: &str) -> Vec<Line> {
    data.split_inclusive('\n')
        .map(|s| {
            let (raw, ending) = split_ending(s);
            Line {
                raw: raw.to_owned(),
                ending,
                highlight: None,
                colors: OnceLock::new(),
            }
        })
        .collect()
}
impl Text {
    pub fn number(&self, side: usize, n: usize) -> usize {
        self.numbers[side].get(n).copied().unwrap_or(n)
    }
    pub fn from_sides([a, b]: &[String; 2], mode: Mode, same: bool, ext: &str) -> Self {
        match mode {
            Mode::Previous => Text::single(a, ext, 0),
            Mode::Current => Text::single(b, ext, 1),
            Mode::Compare => Text::new(if same { b } else { a }, b, ext),
        }
    }
    pub fn cacheable(&self) -> bool {
        self.book.is_none() && self.syntax.is_some() && self.unified.len() < 8000
    }

    // Only the syntax worker writes colors. The UI can paint the same lines
    // immediately and keep selection and scroll state as spans become ready.
    pub fn colorize(&self, cancel: impl Fn() -> bool, repaint: impl Fn()) {
        static SYNTAX: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);
        static THEME: LazyLock<syntect::highlighting::Theme> = LazyLock::new(crate::theme::syntax);
        let Some(ext) = self.syntax.as_deref() else {
            return;
        };
        let Some(syntax) = SYNTAX.find_syntax_by_extension(match ext {
            "ts" | "tsx" | "jsx" => "js",
            e => e,
        }) else {
            return;
        };
        let mut line_buf = String::new();
        for side in [1, 0] {
            let lines = &self.lines[side];
            if lines.last().is_none_or(|l| l.colors.get().is_some()) {
                continue;
            }
            let mut hl = HighlightLines::new(syntax, &THEME);
            for (i, line) in lines.iter().enumerate() {
                if cancel() {
                    return;
                }
                line_buf.clear();
                line_buf.push_str(&line.raw);
                line_buf.push('\n');
                let mut spans = vec![];
                if let Ok(parts) = hl.highlight_line(&line_buf, &SYNTAX) {
                    let mut len = 0;
                    for (style, part) in parts {
                        let c = style.foreground;
                        len += part.len();
                        spans.push((len, Color32::from_rgb(c.r, c.g, c.b)));
                    }
                }
                let _ = line.colors.set(spans);
                if i % 256 == 63 {
                    repaint();
                }
            }
            repaint();
        }
    }
    pub fn new(a: &str, b: &str, ext: &str) -> Self {
        let input = InternedInput::new(a, b);
        let mut diff = Diff::compute(Algorithm::Histogram, &input);
        diff.postprocess_lines(&input);
        let mut unified = vec![];
        let mut split = vec![];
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
            equal(i, j, l.start - i, &mut unified, &mut split);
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
        equal(i, j, input.before.len() - i, &mut unified, &mut split);
        let mut lines = [lines(a), lines(b)];
        for row in &split {
            if !row.changed {
                continue;
            }
            if let (Some(i), Some(j)) = (row.a, row.b) {
                let a = &lines[0][i].raw;
                let b = &lines[1][j].raw;
                if a.len().max(b.len()) > 2000 {
                    continue;
                }
                let a = a.replace('\t', "    ");
                let b = b.replace('\t', "    ");
                let start = a.chars().zip(b.chars()).take_while(|(a, b)| a == b).count();
                let end = a
                    .chars()
                    .rev()
                    .zip(b.chars().rev())
                    .take_while(|(a, b)| a == b)
                    .count();
                if start + end < 3 {
                    continue;
                }
                for (line, len) in [(0, a.chars().count()), (1, b.chars().count())] {
                    if len > start + end {
                        lines[line][if line == 0 { i } else { j }].highlight =
                            Some((start, len - end));
                    }
                }
            }
        }
        Self::finish(lines, unified, split, ext, a.len() + b.len())
    }
    pub fn single(data: &str, ext: &str, side: usize) -> Self {
        let mut source = [vec![], vec![]];
        source[side] = lines(data);
        let rows = (0..source[side].len())
            .map(|i| Row {
                a: (side == 0).then_some(i),
                b: (side == 1).then_some(i),
                changed: false,
            })
            .collect();
        Self::finish(source, rows, vec![], ext, data.len())
    }
    fn finish(
        lines: [Vec<Line>; 2],
        unified: Vec<Row>,
        split: Vec<Row>,
        ext: &str,
        bytes: usize,
    ) -> Self {
        let max_width = lines
            .iter()
            .flatten()
            .map(|l| {
                l.raw.len().min(16384)
                    + l.raw.bytes().take(16384).filter(|b| *b == b'\t').count() * 3
            })
            .max()
            .unwrap_or_default();
        let syntax = (bytes <= 700_000 && lines.iter().flatten().all(|l| l.raw.len() < 3000))
            .then(|| ext.to_owned());
        Self {
            syntax,
            lines,
            unified,
            split,
            max_width,
            page: 0,
            book: None,
            numbers: Default::default(),
            encoding: "",
        }
    }
}
