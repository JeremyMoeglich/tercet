use crate::{
    document::media::Texture,
    git::Change,
    theme::{ACCENT, DIM, FG, beside, label, measure},
};
use anyhow::Context as _;
use eframe::{egui::*, egui_wgpu::RenderState};
use resvg::{
    tiny_skia::{Pixmap, Transform},
    usvg,
};
use std::collections::HashMap;

// One texture for the controls and virtualized tree. A tile is
// rendered at 32 px, so controls stay sharp on high-density displays.
// The enum discriminant is the tile index. A missing tile is a compile error.
macro_rules! controls {
    ($($name:ident),* $(,)?) => {
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub enum Icon { $($name),* }
        const ICONS: &[lucide_static_svg::Icon] = &[$(lucide_static_svg::Icon::$name),*];
    };
}
controls! {
    Pin,
    PinOff,
    FolderPlus,
    Undo2,
    PanelLeft,
    CircleCheck,
    Keyboard,
    Shield,
    ShieldCheck,
    ShieldOff,
    GitBranch,
    GitCompare,
    Cloud,
    GitPullRequest,
    GitMergeConflict,
    Tag,
    GitCommitHorizontal,
    ChevronDown,
    ChevronUp,
    ChevronRight,
    ArrowLeft,
    ArrowUp,
    ArrowDown,
    ArrowRight,
    FileSearch,
    FileText,
    File,
    RotateCcwClock,
    Search,
    CaseSensitive,
    WholeWord,
    Regex,
    FolderOpen,
    FolderSymlink,
    RefreshCw,
    Ellipsis,
    Plus,
    Minus,
    ArrowRightLeft,
    Waypoints,
    CodeXml,
    X,
    ListFilter,
    ListTree,
    Check,
    Table,
    Play,
    Pause,
    VolumeX,
    Volume2,
    Image,
    Maximize,
    Minimize,
    Binary,
    ALargeSmall,
    Braces,
    Brackets,
    Copy,
    Hash,
    Quote,
    ToggleLeft,
    CircleOff,
}

const COLS: usize = 32;
const TILE: u32 = 32;

#[derive(serde::Deserialize)]
struct FileTypes {
    names: HashMap<String, usize>,
    extensions: HashMap<String, usize>,
    svgs: Vec<String>,
}
impl FileTypes {
    fn lookup(&self, path: &str) -> Option<usize> {
        let lower = path.to_lowercase();
        let name = lower.rsplit('/').next()?;
        let pair = lower
            .rmatch_indices('/')
            .nth(1)
            .map_or(lower.as_str(), |(i, _)| &lower[i + 1..]);
        if let Some(&v) = self.names.get(pair).or_else(|| self.names.get(name)) {
            return Some(v);
        }
        // Prefer declaration and test suffixes such as d.ts over plain ts.
        crate::language::versions(name).find_map(|name| {
            let mut ends = name.match_indices('.').map(|(i, _)| &name[i + 1..]);
            ends.find_map(|end| self.extensions.get(end).copied())
        })
    }
}
// Center Lucide strokes on the same physical pixel phase on every row.
// Odd logical row heights and fractional scroll positions must not change
// the sampling of a symmetric icon between its two axes.
fn icon_rect(center: Pos2, size: f32, ppp: f32) -> Rect {
    let pixels = (size * ppp).round().max(1.);
    let origin = (center.to_vec2() * ppp - Vec2::splat(pixels / 2.)).round() / ppp;
    Rect::from_min_size(origin.to_pos2(), Vec2::splat(pixels / ppp))
}

/// All icons, drawn while the window is still being set up.
pub struct Sheet {
    atlas: Pixmap,
    types: FileTypes,
}
impl Sheet {
    pub fn draw() -> anyhow::Result<Self> {
        let mut types: FileTypes = serde_json::from_str(include_str!("../assets/material.json"))?;
        let rows = (types.svgs.len() + ICONS.len()).div_ceil(COLS);
        let mut atlas =
            Pixmap::new(COLS as u32 * TILE, rows as u32 * TILE).context("Invalid icon atlas")?;
        let opts = usvg::Options::default();
        let controls = ICONS
            .iter()
            .map(|icon| icon.svg_str().replace("currentColor", "white"));
        for (i, svg) in controls.chain(std::mem::take(&mut types.svgs)).enumerate() {
            let tree = usvg::Tree::from_str(&svg, &opts)?;
            let sz = tree.size();
            let tile = TILE as f32;
            let scale = tile / sz.width().max(sz.height());
            let x = (i % COLS) as f32 * tile + (tile - sz.width() * scale) / 2.;
            let y = (i / COLS) as f32 * tile + (tile - sz.height() * scale) / 2.;
            resvg::render(
                &tree,
                Transform::from_translate(x, y).pre_scale(scale, scale),
                &mut atlas.as_mut(),
            );
        }
        Ok(Self { atlas, types })
    }
}

pub struct Icons {
    atlas: Texture,
    pub checker: TextureHandle,
    types: FileTypes,
    rows: usize,
}
impl Icons {
    pub fn new(Sheet { atlas, types }: Sheet, gpu: &RenderState, ctx: &Context) -> Self {
        let [a, b] = [152, 202].map(Color32::from_gray);
        let checker = ctx.load_texture(
            "transparency",
            ColorImage::new([2, 2], vec![a, b, b, a]),
            TextureOptions::NEAREST_REPEAT,
        );
        Self {
            rows: (atlas.height() / TILE) as usize,
            atlas: Texture::new(gpu, atlas.width(), atlas.height(), atlas.data()),
            types,
            checker,
        }
    }
    fn tile(&self, i: usize) -> Rect {
        let w = 1. / COLS as f32;
        let h = 1. / self.rows as f32;
        Rect::from_min_size(
            pos2((i % COLS) as f32 * w, (i / COLS) as f32 * h),
            vec2(w, h),
        )
    }
    pub fn file(&self, p: &Painter, path: &str, center: Pos2, fallback: Color32) {
        if let Some(i) = self.types.lookup(path) {
            p.image(
                self.atlas.id,
                icon_rect(center, 16., p.pixels_per_point()),
                self.tile(i + ICONS.len()),
                Color32::WHITE,
            );
        } else {
            self.paint(p, Icon::File, center, 15., fallback);
        }
    }
    /// A file, or a repository that takes the place of one.
    pub fn entry(
        &self,
        p: &Painter,
        path: &str,
        change: Option<&Change>,
        center: Pos2,
        color: Color32,
    ) {
        if change.is_some_and(Change::repository) {
            self.paint(p, Icon::FolderOpen, center, 15., color);
        } else {
            self.file(p, path, center, color);
        }
    }
    pub fn paint(&self, p: &Painter, icon: Icon, center: Pos2, size: f32, color: Color32) {
        p.image(
            self.atlas.id,
            icon_rect(center, size, p.pixels_per_point()),
            self.tile(icon as usize),
            color,
        );
    }
    pub fn image(&self, icon: Icon, color: Color32) -> Image<'static> {
        Image::new((self.atlas.id, Vec2::splat(16.)))
            .uv(self.tile(icon as usize))
            .tint(color)
    }
    pub fn row_action(&self, ui: &Ui, response: Response, icon: Icon, title: &str) -> bool {
        let r = response.rect;
        let hot = response.hovered() || response.is_pointer_button_down_on();
        let p = ui.painter();
        if hot {
            let alpha = if response.is_pointer_button_down_on() {
                48
            } else {
                28
            };
            p.rect_filled(r.shrink(2.), 5, Color32::from_white_alpha(alpha));
        }
        self.paint(
            p,
            icon,
            r.center(),
            16.,
            if hot { Color32::WHITE } else { FG },
        );
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, title));
        let response = response.on_hover_cursor(CursorIcon::PointingHand);
        beside(&response, r).show(|ui| ui.label(title));
        response.clicked()
    }
    pub fn button<'a>(
        &self,
        ui: &mut Ui,
        icon: Icon,
        title: impl Into<Title<'a>>,
        active: bool,
    ) -> Response {
        let color = if active { ACCENT } else { FG };
        let image = self.image(icon, color);
        Self::control(ui, named(image, title, color), active)
    }

    /// A button that turns into its opposite in place, with room for both names.
    pub fn switch(&self, ui: &mut Ui, icon: Icon, [name, opposite]: [&str; 2]) -> Response {
        if name.is_empty() {
            return self.button(ui, icon, "", false);
        }
        let image = self.image(icon, FG);
        let spare = (measure(ui, opposite) - measure(ui, name)).max(0.);
        let space = |width| Atom::paint(vec2(width, 1.), |_, _| {});
        let (side, gap) = (space(spare / 2.), space(ui.spacing().icon_spacing));
        let content = (side.clone(), image, gap, label(name, FG), side);
        Self::control(ui, Button::new(content).gap(0.), false)
    }

    pub fn dropdown<'a>(
        &self,
        ui: &mut Ui,
        icon: Icon,
        title: impl Into<Title<'a>>,
        active: bool,
    ) -> Response {
        let color = if active { ACCENT } else { FG };
        let btn = named(self.image(icon, color), title, color)
            .truncate()
            .right_text(self.image(Icon::ChevronDown, color));
        Self::control(ui, btn, active)
    }

    /// What a dropdown needs beside its title.
    pub fn around_title(ui: &Ui) -> f32 {
        let spacing = ui.spacing();
        46. + 2. * spacing.button_padding.x + spacing.item_spacing.x
    }

    fn control(ui: &mut Ui, btn: Button<'_>, active: bool) -> Response {
        ui.add(
            btn.min_size(vec2(28., 27.))
                .selected(active)
                .frame_when_inactive(active)
                .stroke(Stroke::NONE),
        )
    }
}

/// The name on a button, and what follows it in dim text.
pub struct Title<'a>(&'a str, &'a str);

impl<'a, T: AsRef<str> + ?Sized> From<&'a T> for Title<'a> {
    fn from(text: &'a T) -> Self {
        Self(text.as_ref(), "")
    }
}

impl<'a> From<(&'a str, &'a str)> for Title<'a> {
    fn from((text, note): (&'a str, &'a str)) -> Self {
        Self(text, note)
    }
}

// Where nothing is left of a name, the icon says as much alone.
fn named<'a, 'b>(image: Image<'a>, title: impl Into<Title<'b>>, color: Color32) -> Button<'a> {
    let Title(text, note) = title.into();
    if matches!(text, "" | "…") {
        Button::new(image)
    } else if note.is_empty() {
        Button::new((image, label(text, color)))
    } else {
        Button::new((image, label(text, color), label(format!(" {note}"), DIM)))
    }
}

#[test]
fn material_catalog() {
    let types: FileTypes = serde_json::from_str(include_str!("../assets/material.json")).unwrap();
    let opts = usvg::Options::default();
    for svg in &types.svgs {
        usvg::Tree::from_str(svg, &opts).unwrap();
    }
    for &index in types.names.values().chain(types.extensions.values()) {
        assert!(index < types.svgs.len());
    }
    for path in [
        "main.rs",
        "App.tsx",
        "src/index.js",
        "x.py",
        "module.cpp",
        "a.swift",
        "foo.zig",
        "x.go",
        "image.svg",
        "README.md",
        "Dockerfile",
        "package.json",
        ".gitignore",
    ] {
        assert!(types.lookup(path).is_some(), "{path}");
    }
    assert_eq!(types.lookup("SRC/main.RS"), types.lookup("main.rs"));
    assert_ne!(
        types.lookup("settings.json"),
        types.lookup("sub/package.json")
    );
    assert_eq!(types.lookup("new.unknownxyz"), None);
}

#[test]
fn status_icons_share_physical_pixel_grid() {
    for scale in [1., 1.25, 1.5, 2.] {
        for y in [13.5, 40.5, 67.5, 92.75] {
            let rect = icon_rect(pos2(190.25, y), 16., scale);
            for pt in [rect.min, rect.max] {
                assert!((pt.to_vec2() * scale - (pt.to_vec2() * scale).round()).length() < 0.001);
            }
        }
    }
}
