//! Pixels of image files. The image crate reads the common formats. The local
//! FFmpeg reads the others.
use super::{texture, video};
use crate::{pages::Source, process};
use anyhow::{Context, Result, bail, ensure};
use eframe::egui::{Vec2, vec2};
use image::{
    AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits,
    codecs::{gif::GifDecoder, png::PngDecoder, pnm::PnmDecoder, webp::WebPDecoder},
};
use std::{
    io::{self, BufReader, Cursor, Read, Seek, SeekFrom},
    sync::LazyLock,
};

// What decoding one image may take, before it's reduced.
const MEMORY: u64 = 1 << 30;
// A larger texture would crowd out everything else on a small GPU.
const TEXELS: u64 = 1 << 27;

/// An image in this format, without the program that reads it.
#[derive(Debug)]
pub struct Unreadable(&'static str);

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} images need FFmpeg", self.0)
    }
}

/// A format that only FFmpeg reads.
struct Foreign {
    name: &'static str,
    demuxer: &'static str,
}

fn foreign(b: &[u8]) -> Option<Foreign> {
    let is = |name, demuxer| Some(Foreign { name, demuxer });
    if b.get(4..8) == Some(b"ftyp") {
        // The generic brands leave it to the following ones.
        let size = u32::from_be_bytes(b[..4].try_into().unwrap()) as usize;
        let brands = &b[8..size.clamp(8, b.len().min(256))];
        return brands.as_chunks().0.iter().find_map(|brand| match brand {
            b"avif" | b"avis" => is("AVIF", "mov"),
            b"heic" | b"heix" | b"heim" | b"heis" | b"hevc" | b"hevx" => is("HEIC", "mov"),
            _ => None,
        });
    }
    match b {
        [0x76, 0x2f, 0x31, 0x01, ..] => is("OpenEXR", "exr_pipe"),
        [b'D', b'D', b'S', b' ', ..] => is("DDS", "dds_pipe"),
        [b'8', b'B', b'P', b'S', ..] => is("PSD", "psd_pipe"),
        [0xff, 0x0a, ..] | [0, 0, 0, 12, b'J', b'X', b'L', b' ', ..] => {
            is("JPEG XL", "jpegxl_pipe")
        }
        [0xff, 0x4f, 0xff, 0x51, ..] | [0, 0, 0, 12, b'j', b'P', b' ', b' ', ..] => {
            is("JPEG 2000", "j2k_pipe")
        }
        _ => None,
    }
}

fn native(b: &[u8]) -> Option<ImageFormat> {
    let format = image::guess_format(b).ok()?;
    // These start with so little of their own that others do as well.
    let header = match format {
        ImageFormat::Ico => icon(b),
        ImageFormat::Bmp => matches!(
            b.get(14..18),
            Some([12 | 16 | 40 | 52 | 56 | 64 | 108 | 124, 0, 0, 0])
        ),
        ImageFormat::Pnm => PnmDecoder::new(b).is_ok(),
        _ => true,
    };
    (header && format.reading_enabled()).then_some(format)
}

// The first picture comes after the list of all.
fn icon(b: &[u8]) -> bool {
    let &[
        _,
        _,
        _,
        _,
        a,
        b,
        _,
        _,
        _,
        _,
        _,
        _,
        _,
        _,
        c,
        d,
        e,
        f,
        g,
        h,
        i,
        j,
        ..,
    ] = b
    else {
        return false;
    };
    let (count, size) = (u16::from_le_bytes([a, b]), u32::from_le_bytes([c, d, e, f]));
    count > 0 && size > 0 && u32::from_le_bytes([g, h, i, j]) >= 6 + 16 * u32::from(count)
}

pub fn detect(b: &[u8]) -> bool {
    native(b).is_some() || foreign(b).is_some() || texture::detect(b)
}

/// The pixels of a binary PPM can all be letters. Its header can't be text.
pub fn pnm(b: &[u8]) -> bool {
    matches!(b, [b'P', b'5'..=b'7', ..]) && PnmDecoder::new(b).is_ok()
}

/// These formats have no signature. This only tells whether a file with such a
/// name can be one.
pub fn named(extension: &str, b: &[u8]) -> bool {
    match extension {
        "tga" => tga(b),
        "bti" => texture::bti(b),
        _ => false,
    }
}

fn tga(b: &[u8]) -> bool {
    matches!(b, [_, 0 | 1, 1..=3 | 9..=11, _, _, _, _, _, _, _, _, _, w, x, h, y, 8 | 15 | 16 | 24 | 32, ..]
        if [w, x] != [&0; 2] && [h, y] != [&0; 2])
}

/// Whether saving a picture in this format changes it.
pub fn lossy(data: &[u8]) -> bool {
    match native(data) {
        Some(ImageFormat::Jpeg) => true,
        Some(ImageFormat::WebP) => {
            let mut names = data.windows(4);
            // Whichever comes first holds the picture.
            names.find(|name| matches!(name, [b'V', b'P', b'8', b' ' | b'L'])) != Some(b"VP8L")
        }
        _ => foreign(data).is_some(),
    }
}

/// Whether a GIF, PNG or WebP image has more than one frame.
pub fn animated(data: &[u8]) -> bool {
    let input = Cursor::new(data);
    let animated = || -> Result<bool> {
        Ok(match native(data) {
            Some(ImageFormat::Gif) => {
                let mut limits = Limits::no_limits();
                limits.max_alloc = Some(MEMORY);
                let mut decoder = GifDecoder::new(input)?;
                decoder.set_limits(limits)?;
                decoder.into_frames().nth(1).transpose()?.is_some()
            }
            Some(ImageFormat::Png) => PngDecoder::new(input)?.is_apng()?,
            Some(ImageFormat::WebP) => WebPDecoder::new(input)?.has_animation(),
            _ => false,
        })
    };
    animated().unwrap_or(false)
}

/// Whether the video player can take over from here.
pub fn playable(sources: &mut [Option<Source>; 2]) -> Result<bool> {
    let mut playable = false;
    for source in sources.iter_mut().flatten() {
        if native(source.sample()) != Some(ImageFormat::Gif) {
            return Ok(false);
        }
        source.buffer()?;
        playable |= animated(&source.prefix);
    }
    Ok(playable)
}

pub struct Raster {
    /// What the file contains.
    pub size: Vec2,
    pub width: u32,
    pub height: u32,
    /// RGBA in sRGB, with straight alpha.
    pub pixels: Vec<u8>,
}

/// Decode an image and reduce it if a side exceeds the limit.
///
/// What is secret must not reach the disk.
pub fn decode(data: &[u8], secret: bool, limit: u32, cancel: impl Fn() -> bool) -> Result<Raster> {
    let (width, height, pixels) = match foreign(data) {
        Some(format) => ffmpeg(data, secret, &format, cancel)?,
        None if texture::detect(data) => texture::decode(data, MEMORY)?,
        None if native(data).is_none() && !tga(data) && texture::bti(data) => {
            texture::decode(data, MEMORY)?
        }
        None => {
            let format = native(data).or_else(|| tga(data).then_some(ImageFormat::Tga));
            builtin(data, format.context("This isn't an image")?, cancel)?
        }
    };
    ensure!(width > 0 && height > 0, "The image is empty");
    let raster = Raster {
        size: vec2(width as f32, height as f32),
        width,
        height,
        pixels,
    };
    let fits = |by: u32| {
        let (w, h) = (width.div_ceil(by), height.div_ceil(by));
        w.max(h) <= limit && u64::from(w) * u64::from(h) <= TEXELS
    };
    Ok(match (1..).find(|&by| fits(by)).unwrap() {
        1 => raster,
        by => reduce(raster, by),
    })
}

type Pixels = (u32, u32, Vec<u8>);

// A large image takes seconds. Stop reading once nobody waits for it.
struct Input<'a, F>(Cursor<&'a [u8]>, F);

impl<F: Fn() -> bool> Read for Input<'_, F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if (self.1)() {
            return Err(io::Error::other("Cancelled"));
        }
        self.0.read(buf)
    }
}

impl<F> Seek for Input<'_, F> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.0.seek(to)
    }
}

fn builtin(data: &[u8], format: ImageFormat, cancel: impl Fn() -> bool) -> Result<Pixels> {
    let input = BufReader::new(Input(Cursor::new(data), cancel));
    let mut reader = ImageReader::with_format(input, format);
    let mut limits = Limits::no_limits();
    limits.max_alloc = Some(MEMORY);
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let (w, h) = decoder.dimensions();
    ensure!(
        decoder.total_bytes().max(u64::from(w) * u64::from(h) * 4) <= MEMORY,
        "{w} × {h} pixels need more than 1 GiB of memory"
    );
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    let (w, h) = (image.width(), image.height());
    let pixels = match image {
        DynamicImage::ImageRgb32F(_) | DynamicImage::ImageRgba32F(_) => {
            let samples = image.into_rgba32f().into_raw();
            samples
                .as_chunks()
                .0
                .iter()
                .flat_map(|&v| srgb(v))
                .collect()
        }
        _ => image.into_rgba8().into_raw(),
    };
    Ok((w, h, pixels))
}

// Files with floating point samples store light. Clip what is brighter than
// white.
fn srgb([r, g, b, a]: [f32; 4]) -> [u8; 4] {
    [encode(r), encode(g), encode(b), (a * 255.).round() as u8]
}

fn encode(light: f32) -> u8 {
    static CURVE: LazyLock<Vec<u8>> = LazyLock::new(|| {
        (0..=u16::MAX)
            .map(|v| {
                let v = f32::from(v) / 65535.;
                let v = if v <= 0.0031308 {
                    12.92 * v
                } else {
                    1.055 * v.powf(1. / 2.4) - 0.055
                };
                (v * 255.).round() as u8
            })
            .collect()
    });
    CURVE[usize::from((light * 65535.).round() as u16)]
}

fn ffmpeg(
    data: &[u8],
    secret: bool,
    format: &Foreign,
    cancel: impl Fn() -> bool,
) -> Result<Pixels> {
    let name = format.name;
    let program = process::on_path("ffmpeg")
        .context("Install it with ffmpeg on PATH")
        .context(Unreadable(name))?;
    // FFmpeg needs a file it can seek in.
    let mut file = crate::pages::unnamed(data, secret)?;
    let head = &data[..data.len().min(1 << 16)];
    let contains = |text: &[u8]| head.windows(text.len()).any(|w| w == text);
    let grid = format.demuxer == "mov" && contains(b"infe\x02\0\0\0") && contains(b"grid");
    let light = name == "OpenEXR";
    let mut cmd = video::read(&program, &mut file, format.demuxer, MEMORY)?;
    cmd.args(["-nostdin", "-i", "fd:"]);
    // The transparency of an AVIF or HEIC image is a second picture.
    if !grid && (contains(b"auxiliary:alpha\0") || contains(b"hevc:2015:auxid:1\0")) {
        cmd.args(["-filter_complex", "[0:v:0][0:v:1]alphamerge"]);
    }
    cmd.args(["-frames:v", "1", "-sws_flags"])
        .arg("bicubic+accurate_rnd+full_chroma_int")
        .args(["-pix_fmt", if light { "rgba64be" } else { "rgba" }])
        .args(["-c:v", "pam", "-f", "image2pipe", "pipe:1"]);
    let output = process::collect(&mut cmd, None, MEMORY, cancel)?;
    if !output.status.success() || output.stdout.is_empty() {
        return Err(video::failed(&output.stderr));
    }
    let mut pixels = output.stdout;
    let (start, [w, h]) = pam(&pixels).context("FFmpeg returned no image")?;
    pixels.drain(..start);
    let samples = w as usize * h as usize * 4;
    ensure!(
        pixels.len() == samples << u8::from(light),
        "FFmpeg returned an incomplete image"
    );
    if grid && u64::from(w) * u64::from(h) * 2 < extent(head) {
        bail!("Update FFmpeg. This version shows only one tile of the image.");
    }
    if light {
        // OpenEXR multiplies the light by its alpha.
        let pixel = |v: &[u8; 8]| {
            let [r, g, b, a] =
                [0, 2, 4, 6].map(|i| f32::from(u16::from_be_bytes([v[i], v[i + 1]])) / 65535.);
            let part = a.max(1e-6);
            srgb([r / part, g / part, b / part, a])
        };
        pixels = pixels.as_chunks().0.iter().flat_map(pixel).collect();
    }
    Ok((w, h, pixels))
}

// Where the pixels start and how many there are.
fn pam(b: &[u8]) -> Option<(usize, [u32; 2])> {
    const END: &[u8] = b"ENDHDR\n";
    let end = b.windows(END.len()).take(256).position(|w| w == END)?;
    let text = std::str::from_utf8(&b[..end]).ok()?;
    let field = |name| {
        let mut lines = text.lines();
        lines.find_map(|line| line.strip_prefix(name)?.trim().parse().ok())
    };
    Some((end + END.len(), [field("WIDTH")?, field("HEIGHT")?]))
}

// The pixels of the whole image in an AVIF or HEIC file. Its tiles, thumbnails
// and other parts are smaller.
fn extent(head: &[u8]) -> u64 {
    head.windows(16)
        .filter(|w| w.starts_with(b"ispe"))
        .map(|w| {
            let side = |at| u64::from(u32::from_be_bytes(w[at..at + 4].try_into().unwrap()));
            side(8) * side(12)
        })
        .max()
        .unwrap_or_default()
}

// Average the light of every square of pixels, as the display does.
fn reduce(from: Raster, by: u32) -> Raster {
    let (width, height) = (from.width.div_ceil(by), from.height.div_ceil(by));
    let mut pixels = vec![0; width as usize * height as usize * 4];
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    let rows = height.div_ceil(threads.min(8) as u32) as usize;
    let by = by as usize;
    let source = from.pixels.chunks(from.width as usize * 4 * by * rows);
    let target = pixels.chunks_mut(width as usize * 4 * rows);
    std::thread::scope(|scope| {
        for (source, target) in source.zip(target) {
            scope.spawn(move || average(source, target, from.width as usize, by));
        }
    });
    Raster {
        width,
        height,
        pixels,
        ..from
    }
}

fn average(source: &[u8], target: &mut [u8], width: usize, by: usize) {
    static LIGHT: LazyLock<[f32; 256]> = LazyLock::new(|| {
        std::array::from_fn(|v| {
            let v = v as f32 / 255.;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        })
    });
    let light = &*LIGHT;
    let columns = width.div_ceil(by);
    let mut sums = vec![[0f32; 4]; columns];
    for (rows, target) in source
        .chunks(width * 4 * by)
        .zip(target.chunks_mut(columns * 4))
    {
        sums.fill([0.; 4]);
        for row in rows.chunks(width * 4) {
            for (sum, run) in sums.iter_mut().zip(row.chunks(by * 4)) {
                for &[r, g, b, a] in run.as_chunks().0 {
                    let weight = f32::from(a);
                    sum[0] += light[usize::from(r)] * weight;
                    sum[1] += light[usize::from(g)] * weight;
                    sum[2] += light[usize::from(b)] * weight;
                    sum[3] += weight;
                }
            }
        }
        let count = rows.len() / (width * 4);
        for (i, (&[r, g, b, a], pixel)) in sums.iter().zip(target.as_chunks_mut().0).enumerate() {
            let covered = by.min(width - i * by) * count;
            let part = a.max(1e-6);
            let alpha = a / 255. / covered as f32;
            *pixel = srgb([r / part, g / part, b / part, alpha]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::ImageEncoder;

    #[test]
    fn a_photo_is_turned_the_way_it_was_taken() -> Result<()> {
        let mut file = vec![];
        let mut encoder = image::codecs::png::PngEncoder::new(&mut file);
        encoder.set_exif_metadata(
            b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec(),
        )?;
        encoder.write_image(&[10, 20], 2, 1, image::ExtendedColorType::L8)?;
        let photo = decode(&file, false, 8192, || false)?;
        assert_eq!((photo.width, photo.height), (1, 2));
        assert_eq!(photo.pixels, [10, 10, 10, 255, 20, 20, 20, 255]);
        Ok(())
    }

    #[test]
    fn a_large_image_keeps_its_size_and_light() -> Result<()> {
        // Black and white columns, and a last one that no other shares.
        let mut file = vec![];
        image::codecs::png::PngEncoder::new(&mut file).write_image(
            &[0, 255, 0, 255, 7].repeat(3),
            5,
            3,
            image::ExtendedColorType::L8,
        )?;
        let image = decode(&file, false, 3, || false)?;
        assert_eq!(image.size, vec2(5., 3.));
        assert_eq!((image.width, image.height), (3, 2));
        let row = [[188, 188, 188, 255], [188, 188, 188, 255], [7, 7, 7, 255]];
        assert_eq!(image.pixels, row.repeat(2).as_flattened());
        assert!(decode(&file, false, 3, || true).is_err());
        Ok(())
    }

    #[test]
    fn transparent_pixels_do_not_darken_their_neighbors() {
        let mut target = [0; 4];
        average(&[255, 0, 0, 255, 0, 0, 0, 0], &mut target, 2, 2);
        assert_eq!(target, [255, 0, 0, 128]);
    }

    #[test]
    fn a_short_signature_needs_the_rest_of_its_header() {
        // A program for the GameCube begins with where its first section is.
        let sections: Vec<u8> = [0x100, 0x2520, 0, 0, 0, 0, 0, 0x3a_5840, 0x3b_1580]
            .iter()
            .flat_map(|n: &u32| n.to_be_bytes())
            .collect();
        assert!(!detect(&sections));
        assert!(!detect(b"BM\0\x01\x02\x03\0\0\0\0\0\0\0\0\0\0\0\0\0\0"));
        assert!(!detect(b"P4\0\x01\x02\x03\xff\xfe\0\0"));
        assert!(detect(include_bytes!("../../../assets/icon/tercet.ico")));
        for format in [ImageFormat::Bmp, ImageFormat::Ico, ImageFormat::Pnm] {
            let mut file = Cursor::new(vec![]);
            let image = DynamicImage::new_rgb8(3, 2);
            image.write_to(&mut file, format).unwrap();
            assert!(detect(file.get_ref()), "{format:?}");
        }
    }
}
