//! Textures as the graphics chip of the GameCube and the Wii reads them. They
//! are stored in tiles and come in three files: BTI for a single one, TPL for
//! several and the banner of a disc.
use anyhow::{Context, Result, bail, ensure};

const TPL: &[u8] = b"\x00\x20\xaf\x30";

/// BTI has no signature.
pub fn detect(b: &[u8]) -> bool {
    b.starts_with(TPL) || b.starts_with(b"BNR1") || b.starts_with(b"BNR2")
}

/// Whether a file named so can be one.
pub fn bti(b: &[u8]) -> bool {
    let header = || {
        let (width, height) = (be16(b, 2)?, be16(b, 4)?);
        let sizes = 1..=1024;
        let sized = sizes.contains(&width) && sizes.contains(&height);
        Ok::<_, anyhow::Error>(sized && Kind::of(b[0].into()).is_ok() && be32(b, 28)? >= 32)
    };
    header().unwrap_or(false)
}

/// The width, the height and RGBA. Those of a TPL are below each other.
pub fn decode(data: &[u8], limit: u64) -> Result<(u32, u32, Vec<u8>)> {
    let mut textures = vec![];
    if data.starts_with(b"BNR") {
        textures.push(Texture {
            kind: Kind::Rgb5A3,
            width: 96,
            height: 32,
            at: 32,
            palette: None,
        });
    } else if data.starts_with(TPL) {
        let table = be32(data, 8)?;
        for i in 0..be32(data, 4)? as usize {
            let at = table + 8 * i;
            let (image, palette) = (be32(data, at)?, be32(data, at + 4)?);
            let palette = match palette {
                0 => None,
                at => Some((be32(data, at + 4)?, be32(data, at + 8)?)),
            };
            textures.push(Texture {
                kind: Kind::of(be32(data, image + 4)?)?,
                width: be16(data, image + 2)?,
                height: be16(data, image)?,
                at: be32(data, image + 8)?,
                palette,
            });
        }
    } else {
        let palette = match be16(data, 10)? {
            0 => None,
            _ => Some((data[9].into(), be32(data, 12)?)),
        };
        textures.push(Texture {
            kind: Kind::of(data[0].into())?,
            width: be16(data, 2)?,
            height: be16(data, 4)?,
            at: be32(data, 28)?,
            palette,
        });
    }
    let width = textures.iter().map(|t| t.width).max().unwrap_or_default();
    let height = textures.iter().map(|t| t.height).sum::<usize>();
    ensure!(
        (width * height) as u64 * 4 <= limit,
        "{width} × {height} pixels need more than {} MiB of memory",
        limit >> 20
    );
    let mut pixels = vec![[0; 4]; width * height];
    let mut top = 0;
    for texture in textures {
        texture.draw(data, &mut pixels[top * width..], width)?;
        top += texture.height;
    }
    Ok((width as u32, height as u32, pixels.into_flattened()))
}

fn be16(data: &[u8], at: usize) -> Result<usize> {
    let bytes = data.get(at..).and_then(<[u8]>::first_chunk);
    Ok(u16::from_be_bytes(*bytes.context("the end is missing")?).into())
}

fn be32(data: &[u8], at: usize) -> Result<usize> {
    let bytes = data.get(at..).and_then(<[u8]>::first_chunk);
    Ok(u32::from_be_bytes(*bytes.context("the end is missing")?) as usize)
}

/// How a pixel is stored. `I` is brightness and `C` a place in the palette.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    I4,
    I8,
    Ia4,
    Ia8,
    Rgb565,
    Rgb5A3,
    Rgba8,
    C4,
    C8,
    C14,
    Cmpr,
}

impl Kind {
    fn of(number: usize) -> Result<Self> {
        Ok(match number {
            0 => Self::I4,
            1 => Self::I8,
            2 => Self::Ia4,
            3 => Self::Ia8,
            4 => Self::Rgb565,
            5 => Self::Rgb5A3,
            6 => Self::Rgba8,
            8 => Self::C4,
            9 => Self::C8,
            10 => Self::C14,
            14 => Self::Cmpr,
            _ => bail!("Unknown texture format {number}"),
        })
    }

    /// The width, height and bytes of a tile.
    fn tile(self) -> (usize, usize, usize) {
        match self {
            Self::I4 | Self::C4 | Self::Cmpr => (8, 8, 32),
            Self::I8 | Self::Ia4 | Self::C8 => (8, 4, 32),
            Self::Ia8 | Self::Rgb565 | Self::Rgb5A3 | Self::C14 => (4, 4, 32),
            Self::Rgba8 => (4, 4, 64),
        }
    }
}

struct Texture {
    kind: Kind,
    width: usize,
    height: usize,
    at: usize,
    // The format of its colors and where they are.
    palette: Option<(usize, usize)>,
}

type Pixel = [u8; 4];

impl Texture {
    fn draw(&self, data: &[u8], out: &mut [Pixel], stride: usize) -> Result<()> {
        let (w, h, size) = self.kind.tile();
        let tiles = data.get(self.at..).unwrap_or_default().chunks_exact(size);
        let places = (0..self.height)
            .step_by(h)
            .flat_map(|y| (0..self.width).step_by(w).map(move |x| (x, y)));
        ensure!(
            tiles.len() >= self.width.div_ceil(w) * self.height.div_ceil(h),
            "the end is missing"
        );
        for ((left, top), tile) in places.zip(tiles) {
            for y in 0..h.min(self.height - top) {
                for x in 0..w.min(self.width - left) {
                    out[(top + y) * stride + left + x] = self.pixel(data, tile, x, y)?;
                }
            }
        }
        Ok(())
    }

    fn pixel(&self, data: &[u8], tile: &[u8], x: usize, y: usize) -> Result<Pixel> {
        let (width, ..) = self.kind.tile();
        let i = y * width + x;
        let half = |i: usize| tile[i / 2] >> (4 * (1 - i % 2)) & 15;
        let pair = |i: usize| [tile[2 * i], tile[2 * i + 1]];
        let gray = |v: u8, a: u8| [v, v, v, a];
        Ok(match self.kind {
            Kind::I4 => gray(half(i) * 17, 255),
            Kind::I8 => gray(tile[i], 255),
            Kind::Ia4 => gray((tile[i] & 15) * 17, (tile[i] >> 4) * 17),
            Kind::Ia8 => gray(pair(i)[1], pair(i)[0]),
            Kind::Rgb565 => rgb565(pair(i)),
            Kind::Rgb5A3 => rgb5a3(pair(i)),
            Kind::Rgba8 => {
                let ([a, r], [g, b]) = (pair(i), pair(i + 16));
                [r, g, b, a]
            }
            Kind::C4 => self.color(data, half(i).into())?,
            Kind::C8 => self.color(data, tile[i].into())?,
            Kind::C14 => self.color(data, be16(tile, 2 * i)? & 0x3fff)?,
            Kind::Cmpr => {
                let block = &tile[8 * (y / 4 * 2 + x / 4)..];
                let bits = block[4 + y % 4] >> (6 - 2 * (x % 4)) & 3;
                blend([block[0], block[1]], [block[2], block[3]], bits)
            }
        })
    }

    fn color(&self, data: &[u8], i: usize) -> Result<Pixel> {
        let (format, at) = self.palette.context("The palette is missing")?;
        let bytes = data.get(at + 2 * i..).and_then(<[u8]>::first_chunk);
        let bytes = *bytes.context("The palette is too short")?;
        Ok(match format {
            0 => [bytes[1], bytes[1], bytes[1], bytes[0]],
            1 => rgb565(bytes),
            2 => rgb5a3(bytes),
            _ => bail!("Unknown palette format {format}"),
        })
    }
}

// Spread fewer bits over the whole range.
fn scale(value: u16, bits: u32) -> u8 {
    let max = (1 << bits) - 1;
    ((u32::from(value) & max) * 255 / max) as u8
}

fn rgb565(bytes: [u8; 2]) -> Pixel {
    let v = u16::from_be_bytes(bytes);
    [scale(v >> 11, 5), scale(v >> 5, 6), scale(v, 5), 255]
}

// Either five bits for each color or four and three for how opaque it is.
fn rgb5a3(bytes: [u8; 2]) -> Pixel {
    let v = u16::from_be_bytes(bytes);
    if v >> 15 == 1 {
        [scale(v >> 10, 5), scale(v >> 5, 5), scale(v, 5), 255]
    } else {
        [
            scale(v >> 8, 4),
            scale(v >> 4, 4),
            scale(v, 4),
            scale(v >> 12, 3),
        ]
    }
}

// Two colors and what is between them. Their order tells whether the last one
// is transparent instead.
fn blend(first: [u8; 2], second: [u8; 2], which: u8) -> Pixel {
    let (a, b) = (rgb565(first), rgb565(second));
    let mix = |x: u16, y: u16| -> Pixel {
        let of = |i: usize| ((u16::from(a[i]) * x + u16::from(b[i]) * y) / (x + y)) as u8;
        [of(0), of(1), of(2), 255]
    };
    match which {
        0 => a,
        1 => b,
        2 if first > second => mix(5, 3),
        3 if first > second => mix(3, 5),
        2 => mix(1, 1),
        _ => [0; 4],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texture(kind: u8, palette: &[u8], pixels: &[u8]) -> Vec<u8> {
        let mut data = vec![0; 32];
        data[0] = kind;
        (data[3], data[5]) = (5, 2);
        (data[9], data[11]) = (1, palette.len() as u8 / 2);
        data[15] = 32;
        data[31] = 32 + palette.len() as u8;
        [&data, palette, pixels].concat()
    }

    fn rows(data: &[u8]) -> Result<Vec<Vec<Pixel>>> {
        let (width, height, pixels) = decode(data, 1 << 20)?;
        assert_eq!((width, height), (5, 2));
        let rows = pixels.as_chunks().0.chunks(width as usize);
        Ok(rows.map(<[_]>::to_vec).collect())
    }

    #[test]
    fn tiles_are_put_next_to_each_other() -> Result<()> {
        let (red, green) = ([255, 0, 0, 255], [0, 255, 0, 255]);
        // Tiles of four by four, of which the second is mostly outside.
        let mut pixels = [0xf8, 0].repeat(16);
        pixels.extend([0x07, 0xe0].repeat(16));
        let data = texture(4, &[], &pixels);
        assert!(bti(&data));
        assert_eq!(rows(&data)?, vec![[red, red, red, red, green]; 2]);
        assert!(rows(&data[..data.len() - 1]).is_err());

        let mut places = vec![0; 32];
        places[..3].copy_from_slice(&[0x01, 0x10, 0x10]);
        let data = texture(8, &[0xf8, 0, 0x07, 0xe0], &places);
        let first = vec![red, green, green, red, green];
        assert_eq!(rows(&data)?, [first, vec![red; 5]]);
        Ok(())
    }

    #[test]
    fn compressed_tiles_hold_four_blocks() -> Result<()> {
        let (red, green) = (&[0xf8, 0][..], &[0x07, 0xe0][..]);
        let block = |a, b| [a, b, &[0b00_01_10_11; 4][..]].concat();
        let pixels = [block(red, green), block(green, red), vec![0; 16]].concat();
        let row = rows(&texture(14, &[], &pixels))?.remove(1);
        let mixed = [[159, 95, 0, 255], [95, 159, 0, 255]];
        let (red, green) = ([255, 0, 0, 255], [0, 255, 0, 255]);
        assert_eq!(row, [red, green, mixed[0], mixed[1], green]);
        assert_eq!(blend([0x07, 0xe0], [0xf8, 0], 3), [0; 4]);
        Ok(())
    }

    #[test]
    fn all_textures_of_a_file_are_shown() -> Result<()> {
        let numbers = |n: &[u32]| -> Vec<u8> { n.iter().flat_map(|n| n.to_be_bytes()).collect() };
        let data = [
            TPL.to_vec(),
            numbers(&[2, 12, 28, 0, 40, 0]),
            numbers(&[4 << 16 | 8, 1, 52]),
            numbers(&[1 << 16 | 4, 1, 84]),
            vec![7; 32],
            vec![9; 32],
        ]
        .concat();
        let (width, height, pixels) = decode(&data, 1 << 20)?;
        assert_eq!((width, height), (8, 5));
        assert_eq!(pixels[..4], [7, 7, 7, 255]);
        assert_eq!(pixels[8 * 4 * 4..][..4], [9, 9, 9, 255]);
        assert_eq!(pixels[(8 * 4 + 4) * 4..], [0; 16]);
        Ok(())
    }
}
