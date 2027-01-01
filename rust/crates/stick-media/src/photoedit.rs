//! Change a photo he sent: crop, turn, flip, resize, fit under a size, change
//! the format, brighten, add contrast, black and white, blur or pixelate a
//! box, and put several photos side by side or in a grid. Steps run in the
//! order given; one that can't be done is named and the rest still run.
//!
//! The camera's turn (EXIF orientation) is applied before anything else, and
//! the copy is written with no EXIF at all, so the place it was taken never
//! leaves with it. Only JPEG and PNG can be read and written here.

#![deny(unsafe_code)]

use image::codecs::jpeg::JpegEncoder;
use image::imageops::{self, FilterType};
use image::{DynamicImage, GenericImageView, ImageDecoder, ImageFormat, ImageReader, Limits, Rgb, RgbImage, Rgba};
use std::io::Cursor;

/// Bigger than any phone photo; a bigger picture is refused, not decoded.
const MAX_PIXELS: u64 = 60_000_000;
/// The longest side a combined picture may have.
const MAX_COMBINED_SIDE: u32 = 8000;
/// Space between photos put side by side, and round the edge of a grid.
pub const GAP: u32 = 8;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Format {
    Jpeg,
    Png,
}

impl Format {
    pub fn ext(self) -> &'static str {
        match self {
            Format::Jpeg => "jpg",
            Format::Png => "png",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Format::Jpeg => "JPG",
            Format::Png => "PNG",
        }
    }
}

/// A box on the picture: parts of its width and height (0.0 to 1.0), or pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Region {
    Fraction { x: f64, y: f64, w: f64, h: f64 },
    Pixels { x: u32, y: u32, w: u32, h: u32 },
}

impl Region {
    /// The box in pixels, clipped to the picture; `None` when nothing is left.
    pub fn to_pixels(self, width: u32, height: u32) -> Option<(u32, u32, u32, u32)> {
        let (x, y, w, h) = match self {
            Region::Fraction { x, y, w, h } => {
                let c = |v: f64| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
                let (x0, y0) = (c(x), c(y));
                let (x1, y1) = (c(x + w), c(y + h));
                let px = |v: f64, side: u32| (v * side as f64).round() as u32;
                let (ax, ay, bx, by) = (px(x0, width), px(y0, height), px(x1, width), px(y1, height));
                (ax, ay, bx.saturating_sub(ax), by.saturating_sub(ay))
            }
            Region::Pixels { x, y, w, h } => {
                let x = x.min(width);
                let y = y.min(height);
                (x, y, w.min(width - x), h.min(height - y))
            }
        };
        (w > 0 && h > 0).then_some((x, y, w, h))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Layout {
    Row,
    Column,
    Grid,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Crop(Region),
    /// Keep the middle at this width:height, e.g. 1:1 for a square.
    CropAspect(u32, u32),
    /// Degrees clockwise; only quarter turns can be done.
    Rotate(i32),
    Flip {
        horizontal: bool,
    },
    Resize {
        width: Option<u32>,
        height: Option<u32>,
        max_side: Option<u32>,
    },
    FitUnder(u64),
    Convert(Format),
    /// Percent, -100 to 100.
    Brightness(i32),
    /// Percent, -100 to 100.
    Contrast(f32),
    Grayscale,
    /// Strength 1 (light) to 3 (strong); the whole picture when no box.
    Blur {
        region: Option<Region>,
        strength: u8,
    },
    Pixelate(Region),
    /// Photos to go after this one, already read from their files.
    Combine {
        others: Vec<(String, Vec<u8>)>,
        layout: Layout,
    },
    /// A step asked for that this cannot do, with the plain reason.
    CannotDo(String),
}

#[derive(Debug, Default, Clone)]
pub struct Report {
    pub done: Vec<String>,
    pub missed: Vec<String>,
}

#[derive(Debug)]
pub struct Edited {
    pub bytes: Vec<u8>,
    pub format: Format,
    pub width: u32,
    pub height: u32,
    pub report: Report,
}

fn format_of(bytes: &[u8]) -> Result<Format, String> {
    match image::guess_format(bytes) {
        Ok(ImageFormat::Jpeg) => Ok(Format::Jpeg),
        Ok(ImageFormat::Png) => Ok(Format::Png),
        Ok(other) => Err(format!(
            "it is a {} picture, and only JPG and PNG photos can be changed here",
            other.extensions_str().first().copied().unwrap_or("different").to_ascii_uppercase()
        )),
        Err(_) => Err("it is not a picture that can be opened here (only JPG and PNG)".to_string()),
    }
}

/// Read a JPEG or PNG and turn it the way the camera meant it to be seen.
pub fn open_upright(bytes: &[u8]) -> Result<(DynamicImage, Format), String> {
    let format = format_of(bytes)?;
    let mut reader = ImageReader::new(Cursor::new(bytes));
    reader.set_format(match format {
        Format::Jpeg => ImageFormat::Jpeg,
        Format::Png => ImageFormat::Png,
    });
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_PIXELS * 4 + 64 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|e| format!("the picture could not be opened ({e})"))?;
    let (w, h) = decoder.dimensions();
    if u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(format!("the picture is too big to change here ({w}x{h})"));
    }
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| format!("the picture could not be opened ({e})"))?;
    img.apply_orientation(orientation);
    Ok((img, format))
}

/// JPEG has no see-through parts: those go white, not black.
fn flatten(img: &DynamicImage) -> RgbImage {
    if !img.color().has_alpha() {
        return img.to_rgb8();
    }
    let rgba = img.to_rgba8();
    let mut out = RgbImage::new(rgba.width(), rgba.height());
    for (x, y, p) in rgba.enumerate_pixels() {
        let a = u16::from(p[3]);
        let mix = |c: u8| ((u16::from(c) * a + 255 * (255 - a)) / 255) as u8;
        out.put_pixel(x, y, Rgb([mix(p[0]), mix(p[1]), mix(p[2])]));
    }
    out
}

pub fn encode(img: &DynamicImage, format: Format, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    match format {
        Format::Jpeg => {
            let rgb = flatten(img);
            JpegEncoder::new_with_quality(&mut out, quality)
                .encode_image(&rgb)
                .map_err(|e| format!("the JPG could not be written ({e})"))?;
        }
        Format::Png => {
            img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
                .map_err(|e| format!("the PNG could not be written ({e})"))?;
        }
    }
    Ok(out)
}

pub fn size_words(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

/// The smallest file at or under `limit`: JPEG quality first, then the size.
fn fit_under(img: &DynamicImage, limit: u64) -> Result<(Vec<u8>, DynamicImage, u8), String> {
    let mut current = img.clone();
    loop {
        for q in [90u8, 80, 70, 60, 50, 40] {
            let bytes = encode(&current, Format::Jpeg, q)?;
            if bytes.len() as u64 <= limit {
                return Ok((bytes, current, q));
            }
        }
        let (w, h) = current.dimensions();
        if w.max(h) <= 64 {
            return Err(format!("it could not be made as small as {}", size_words(limit)));
        }
        let nw = ((w as f64) * 0.8).round().max(1.0) as u32;
        let nh = ((h as f64) * 0.8).round().max(1.0) as u32;
        current = current.resize_exact(nw, nh, FilterType::Triangle);
    }
}

fn blur_sigma(w: u32, h: u32, strength: u8) -> f32 {
    let side = w.max(h) as f32;
    let part = match strength {
        0 | 1 => 0.006,
        2 => 0.012,
        _ => 0.025,
    };
    (side * part).max(1.5)
}

fn paste(into: &mut DynamicImage, piece: &DynamicImage, x: u32, y: u32) {
    imageops::replace(into, piece, i64::from(x), i64::from(y));
}

fn pixelate(img: &mut DynamicImage, x: u32, y: u32, w: u32, h: u32) -> u32 {
    let block = (w.min(h) / 6).clamp(4, 64);
    let mut rgba = img.to_rgba8();
    let mut by = y;
    while by < y + h {
        let bh = block.min(y + h - by);
        let mut bx = x;
        while bx < x + w {
            let bw = block.min(x + w - bx);
            let mut sum = [0u64; 4];
            for yy in by..by + bh {
                for xx in bx..bx + bw {
                    let p = rgba.get_pixel(xx, yy);
                    for (s, c) in sum.iter_mut().zip(p.0) {
                        *s += u64::from(c);
                    }
                }
            }
            let n = u64::from(bw * bh);
            let avg = Rgba([(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8, (sum[3] / n) as u8]);
            for yy in by..by + bh {
                for xx in bx..bx + bw {
                    rgba.put_pixel(xx, yy, avg);
                }
            }
            bx += bw;
        }
        by += bh;
    }
    *img = match img {
        DynamicImage::ImageRgb8(_) | DynamicImage::ImageLuma8(_) => DynamicImage::ImageRgba8(rgba).to_rgb8().into(),
        _ => DynamicImage::ImageRgba8(rgba),
    };
    block
}

/// The size a grid cell or a row gets: every photo scaled to one height.
fn scaled_to_height(img: &DynamicImage, height: u32) -> DynamicImage {
    let (w, h) = img.dimensions();
    let nw = ((w as f64) * height as f64 / h as f64).round().max(1.0) as u32;
    img.resize_exact(nw, height, FilterType::Triangle)
}

fn scaled_to_width(img: &DynamicImage, width: u32) -> DynamicImage {
    let (w, h) = img.dimensions();
    let nh = ((h as f64) * width as f64 / w as f64).round().max(1.0) as u32;
    img.resize_exact(width, nh, FilterType::Triangle)
}

/// Photos side by side (row), one under another (column) or in a grid, on
/// white with a small gap. Row photos share the smallest height, column
/// photos the smallest width; grid cells are the smallest height squared off
/// to the photos' average shape, each photo fitted inside and centred.
pub fn combine(images: &[DynamicImage], layout: Layout) -> DynamicImage {
    let white = Rgb([255u8, 255, 255]);
    let n = images.len() as u32;
    let sheet = match layout {
        Layout::Row => {
            let h = images.iter().map(|i| i.height()).min().unwrap_or(1).min(MAX_COMBINED_SIDE);
            let parts: Vec<DynamicImage> = images.iter().map(|i| scaled_to_height(i, h)).collect();
            let w = parts.iter().map(|p| p.width()).sum::<u32>() + GAP * (n - 1);
            let mut out = DynamicImage::ImageRgb8(RgbImage::from_pixel(w, h, white));
            let mut x = 0;
            for p in &parts {
                paste(&mut out, &DynamicImage::ImageRgb8(flatten(p)), x, 0);
                x += p.width() + GAP;
            }
            out
        }
        Layout::Column => {
            let w = images.iter().map(|i| i.width()).min().unwrap_or(1).min(MAX_COMBINED_SIDE);
            let parts: Vec<DynamicImage> = images.iter().map(|i| scaled_to_width(i, w)).collect();
            let h = parts.iter().map(|p| p.height()).sum::<u32>() + GAP * (n - 1);
            let mut out = DynamicImage::ImageRgb8(RgbImage::from_pixel(w, h, white));
            let mut y = 0;
            for p in &parts {
                paste(&mut out, &DynamicImage::ImageRgb8(flatten(p)), 0, y);
                y += p.height() + GAP;
            }
            out
        }
        Layout::Grid => {
            let cols = (n as f64).sqrt().ceil().max(1.0) as u32;
            let rows = n.div_ceil(cols);
            let ch = images.iter().map(|i| i.height()).min().unwrap_or(1).min(2000);
            let aspect = images.iter().map(|i| i.width() as f64 / i.height() as f64).sum::<f64>() / n as f64;
            let cw = ((ch as f64) * aspect).round().max(1.0) as u32;
            let w = cols * cw + GAP * (cols + 1);
            let h = rows * ch + GAP * (rows + 1);
            let mut out = DynamicImage::ImageRgb8(RgbImage::from_pixel(w, h, white));
            for (i, img) in images.iter().enumerate() {
                let (c, r) = (i as u32 % cols, i as u32 / cols);
                let fitted = img.resize(cw, ch, FilterType::Triangle);
                let x = GAP + c * (cw + GAP) + (cw - fitted.width()) / 2;
                let y = GAP + r * (ch + GAP) + (ch - fitted.height()) / 2;
                paste(&mut out, &DynamicImage::ImageRgb8(flatten(&fitted)), x, y);
            }
            out
        }
    };
    let (w, h) = sheet.dimensions();
    if w.max(h) > MAX_COMBINED_SIDE {
        sheet.resize(MAX_COMBINED_SIDE, MAX_COMBINED_SIDE, FilterType::Triangle)
    } else {
        sheet
    }
}

fn region_words(r: Region) -> String {
    match r {
        Region::Fraction { x, y, w, h } => format!(
            "the box from {:.0}%,{:.0}% to {:.0}%,{:.0}% of the picture",
            x * 100.0,
            y * 100.0,
            (x + w) * 100.0,
            (y + h) * 100.0
        ),
        Region::Pixels { x, y, w, h } => format!("the {w}x{h} box at {x},{y}"),
    }
}

/// Run the steps in order on the photo in `bytes` and write the copy.
pub fn edit(bytes: &[u8], steps: &[Step]) -> Result<Edited, String> {
    let (mut img, mut format) = open_upright(bytes)?;
    let mut rep = Report::default();
    let mut limit: Option<u64> = None;
    for step in steps {
        let (w, h) = img.dimensions();
        match step {
            Step::Crop(r) => match r.to_pixels(w, h) {
                Some((x, y, cw, ch)) if (cw, ch) != (w, h) => {
                    img = img.crop_imm(x, y, cw, ch);
                    rep.done.push(format!("cropped to {cw}x{ch}"));
                }
                Some(_) => rep.missed.push("the crop box was the whole picture, so nothing was cut".to_string()),
                None => rep.missed.push(format!("{} is outside the picture, so it was not cropped", region_words(*r))),
            },
            Step::CropAspect(aw, ah) if *aw > 0 && *ah > 0 => {
                let want = *aw as f64 / *ah as f64;
                let (cw, ch) = if (w as f64 / h as f64) > want {
                    (((h as f64) * want).round() as u32, h)
                } else {
                    (w, ((w as f64) / want).round() as u32)
                };
                let (cw, ch) = (cw.clamp(1, w), ch.clamp(1, h));
                img = img.crop_imm((w - cw) / 2, (h - ch) / 2, cw, ch);
                rep.done.push(format!("cropped the middle to {aw}:{ah} ({cw}x{ch})"));
            }
            Step::CropAspect(..) => rep.missed.push("that shape can't be cropped to".to_string()),
            Step::Rotate(deg) => match deg.rem_euclid(360) {
                0 => rep.missed.push("a full turn leaves the photo as it was".to_string()),
                90 => {
                    img = img.rotate90();
                    rep.done.push("turned a quarter turn clockwise".to_string());
                }
                180 => {
                    img = img.rotate180();
                    rep.done.push("turned upside down".to_string());
                }
                270 => {
                    img = img.rotate270();
                    rep.done.push("turned a quarter turn anticlockwise".to_string());
                }
                other => rep
                    .missed
                    .push(format!("turning by {other} degrees: only quarter turns (90, 180, 270) can be done here")),
            },
            Step::Flip { horizontal } => {
                if *horizontal {
                    img = img.fliph();
                    rep.done.push("flipped left to right".to_string());
                } else {
                    img = img.flipv();
                    rep.done.push("flipped top to bottom".to_string());
                }
            }
            Step::Resize { width, height, max_side } => {
                let (nw, nh) = match (width, height, max_side) {
                    (Some(nw), Some(nh), _) => (*nw, *nh),
                    (Some(nw), None, _) => (*nw, ((h as f64) * *nw as f64 / w as f64).round() as u32),
                    (None, Some(nh), _) => (((w as f64) * *nh as f64 / h as f64).round() as u32, *nh),
                    (None, None, Some(m)) if w.max(h) > *m => {
                        let s = *m as f64 / w.max(h) as f64;
                        (((w as f64) * s).round() as u32, ((h as f64) * s).round() as u32)
                    }
                    (None, None, Some(m)) => {
                        rep.missed.push(format!("it is already {w}x{h}, within {m} on its longest side"));
                        continue;
                    }
                    (None, None, None) => {
                        rep.missed.push("resize needs a width, a height or a longest side".to_string());
                        continue;
                    }
                };
                let (nw, nh) = (nw.max(1), nh.max(1));
                if u64::from(nw) * u64::from(nh) > MAX_PIXELS {
                    rep.missed.push(format!("{nw}x{nh} is too big to make here"));
                    continue;
                }
                img = if width.is_some() && height.is_some() {
                    img.resize_exact(nw, nh, FilterType::Lanczos3)
                } else {
                    img.resize(nw, nh, FilterType::Lanczos3)
                };
                rep.done.push(format!("resized to {}x{}", img.width(), img.height()));
            }
            Step::FitUnder(n) => {
                limit = Some(limit.map_or(*n, |l| l.min(*n)));
            }
            Step::Convert(f) => {
                format = *f;
                rep.done.push(format!("saved as {}", f.name()));
            }
            Step::Brightness(p) => {
                let p = (*p).clamp(-100, 100);
                img = img.brighten(p * 255 / 100);
                rep.done.push(if p >= 0 { format!("{p}% brighter") } else { format!("{}% darker", -p) });
            }
            Step::Contrast(c) => {
                let c = c.clamp(-100.0, 100.0);
                img = img.adjust_contrast(c);
                rep.done.push(if c >= 0.0 {
                    format!("{c:.0}% more contrast")
                } else {
                    format!("{:.0}% less contrast", -c)
                });
            }
            Step::Grayscale => {
                img = if img.color().has_alpha() {
                    DynamicImage::ImageLumaA8(img.to_luma_alpha8())
                } else {
                    DynamicImage::ImageLuma8(img.to_luma8())
                };
                rep.done.push("made black and white".to_string());
            }
            Step::Blur { region: None, strength } => {
                img = img.fast_blur(blur_sigma(w, h, *strength));
                rep.done.push("blurred the whole photo".to_string());
            }
            Step::Blur { region: Some(r), strength } => match r.to_pixels(w, h) {
                Some((x, y, bw, bh)) => {
                    let piece = img.crop_imm(x, y, bw, bh).fast_blur(blur_sigma(bw, bh, (*strength).max(2)));
                    paste(&mut img, &piece, x, y);
                    rep.done.push(format!("blurred {}", region_words(*r)));
                }
                None => rep.missed.push(format!("{} is outside the picture, so nothing was blurred", region_words(*r))),
            },
            Step::Pixelate(r) => match r.to_pixels(w, h) {
                Some((x, y, bw, bh)) => {
                    pixelate(&mut img, x, y, bw, bh);
                    rep.done.push(format!("pixelated {}", region_words(*r)));
                }
                None => {
                    rep.missed.push(format!("{} is outside the picture, so nothing was pixelated", region_words(*r)))
                }
            },
            Step::Combine { others, layout } => {
                let mut all = vec![img.clone()];
                let mut names = Vec::new();
                for (name, b) in others {
                    match open_upright(b) {
                        Ok((o, _)) => {
                            all.push(o);
                            names.push(name.clone());
                        }
                        Err(why) => rep.missed.push(format!("{name} was left out: {why}")),
                    }
                }
                if all.len() < 2 {
                    rep.missed.push("there was no other photo to put with this one".to_string());
                    continue;
                }
                img = combine(&all, *layout);
                let how = match layout {
                    Layout::Row => "side by side",
                    Layout::Column => "one under another",
                    Layout::Grid => "in a grid",
                };
                rep.done.push(format!(
                    "put {} photos {how} ({}x{}), with {}",
                    all.len(),
                    img.width(),
                    img.height(),
                    names.join(", ")
                ));
            }
            Step::CannotDo(why) => rep.missed.push(why.clone()),
        }
    }
    let mut out = encode(&img, format, 90)?;
    if let Some(limit) = limit {
        if out.len() as u64 > limit {
            let was = format;
            let (bytes, small, q) = fit_under(&img, limit)?;
            format = Format::Jpeg;
            let shrunk = small.dimensions() != img.dimensions();
            img = small;
            out = bytes;
            let mut line = format!("brought down to {} (JPG quality {q}", size_words(out.len() as u64));
            if shrunk {
                line.push_str(&format!(", made {}x{}", img.width(), img.height()));
            }
            line.push(')');
            if was != Format::Jpeg {
                line.push_str(&format!("; it is a JPG now, since a {} can't be made that small", was.name()));
            }
            rep.done.push(line);
        } else {
            rep.done.push(format!("already under {} ({})", size_words(limit), size_words(out.len() as u64)));
        }
    }
    Ok(Edited { width: img.width(), height: img.height(), bytes: out, format, report: rep })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Luma};

    fn png(img: &DynamicImage) -> Vec<u8> {
        encode(img, Format::Png, 90).unwrap()
    }

    fn halves(w: u32, h: u32) -> DynamicImage {
        // left half red, right half blue
        DynamicImage::ImageRgb8(RgbImage::from_fn(
            w,
            h,
            |x, _| {
                if x < w / 2 {
                    Rgb([200, 0, 0])
                } else {
                    Rgb([0, 0, 200])
                }
            },
        ))
    }

    fn checker(w: u32, h: u32) -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_fn(w, h, |x, y| {
            if (x / 2 + y / 2) % 2 == 0 {
                Rgb([0, 0, 0])
            } else {
                Rgb([255, 255, 255])
            }
        }))
    }

    fn back(e: &Edited) -> DynamicImage {
        image::load_from_memory(&e.bytes).unwrap()
    }

    #[test]
    fn crops_turns_flips_and_resizes_come_out_the_right_size() {
        let src = png(&halves(200, 100));
        let sq = edit(&src, &[Step::CropAspect(1, 1)]).unwrap();
        assert_eq!((sq.width, sq.height), (100, 100));
        assert_eq!(sq.format, Format::Png);
        // the middle square holds both halves
        let pic = back(&sq).to_rgb8();
        assert_eq!(pic.get_pixel(10, 50).0, [200, 0, 0]);
        assert_eq!(pic.get_pixel(90, 50).0, [0, 0, 200]);

        // "crop out the left side": keep the right 60%
        let right = edit(&src, &[Step::Crop(Region::Fraction { x: 0.4, y: 0.0, w: 0.6, h: 1.0 })]).unwrap();
        assert_eq!((right.width, right.height), (120, 100));
        let px = edit(&src, &[Step::Crop(Region::Pixels { x: 150, y: 50, w: 500, h: 500 })]).unwrap();
        assert_eq!((px.width, px.height), (50, 50), "a box running off the edge is clipped to it");
        let off = edit(&src, &[Step::Crop(Region::Fraction { x: 1.2, y: 0.0, w: 0.5, h: 1.0 })]).unwrap();
        assert_eq!((off.width, off.height), (200, 100));
        assert!(off.report.missed[0].contains("outside the picture"), "{:?}", off.report);

        let turned = edit(&src, &[Step::Rotate(90)]).unwrap();
        assert_eq!((turned.width, turned.height), (100, 200));
        // clockwise: the red left side is now on top
        let t = back(&turned).to_rgb8();
        assert_eq!(t.get_pixel(50, 10).0, [200, 0, 0]);
        assert_eq!(t.get_pixel(50, 190).0, [0, 0, 200]);
        let odd = edit(&src, &[Step::Rotate(45)]).unwrap();
        assert!(odd.report.missed[0].contains("only quarter turns"), "{:?}", odd.report);
        assert_eq!((odd.width, odd.height), (200, 100));

        let flipped = back(&edit(&src, &[Step::Flip { horizontal: true }]).unwrap()).to_rgb8();
        assert_eq!(flipped.get_pixel(10, 50).0, [0, 0, 200]);

        let wide = edit(&src, &[Step::Resize { width: Some(1080), height: None, max_side: None }]).unwrap();
        assert_eq!((wide.width, wide.height), (1080, 540));
        let small = edit(&src, &[Step::Resize { width: None, height: None, max_side: Some(50) }]).unwrap();
        assert_eq!((small.width, small.height), (50, 25));
        let exact = edit(&src, &[Step::Resize { width: Some(30), height: Some(30), max_side: None }]).unwrap();
        assert_eq!((exact.width, exact.height), (30, 30));
    }

    #[test]
    fn a_blurred_or_pixelated_box_changes_and_the_rest_does_not() {
        let src = png(&checker(100, 100));
        let before = checker(100, 100).to_rgb8();
        let boxed = Region::Fraction { x: 0.5, y: 0.5, w: 0.5, h: 0.5 };
        for step in [Step::Blur { region: Some(boxed), strength: 2 }, Step::Pixelate(boxed)] {
            let out = back(&edit(&src, std::slice::from_ref(&step)).unwrap()).to_rgb8();
            let mut changed = 0;
            for y in 0..100 {
                for x in 0..100 {
                    let same = out.get_pixel(x, y) == before.get_pixel(x, y);
                    if x < 50 || y < 50 {
                        assert!(same, "{step:?} changed {x},{y} outside the box");
                    } else if !same {
                        changed += 1;
                    }
                }
            }
            assert!(changed > 1500, "{step:?} changed only {changed} of 2500 pixels in the box");
        }
        // pixelated blocks are one flat colour each
        let out = back(&edit(&src, &[Step::Pixelate(boxed)]).unwrap()).to_rgb8();
        let block = (50u32 / 6).clamp(4, 64);
        let first = *out.get_pixel(50, 50);
        for y in 50..50 + block {
            for x in 50..50 + block {
                assert_eq!(*out.get_pixel(x, y), first);
            }
        }
        // the whole photo blurred: no pure black or white left in the middle
        let all = back(&edit(&src, &[Step::Blur { region: None, strength: 3 }]).unwrap()).to_rgb8();
        let p = all.get_pixel(50, 50).0;
        assert!(p[0] > 40 && p[0] < 215, "{p:?}");
    }

    #[test]
    fn grayscale_brightness_and_contrast_change_the_colours() {
        let src = png(&DynamicImage::ImageRgb8(RgbImage::from_pixel(10, 10, Rgb([200, 60, 30]))));
        let grey = back(&edit(&src, &[Step::Grayscale]).unwrap()).to_rgb8();
        for p in grey.pixels() {
            assert!(p[0] == p[1] && p[1] == p[2], "{p:?}");
        }
        let bright = back(&edit(&src, &[Step::Brightness(20)]).unwrap()).to_rgb8();
        assert_eq!(bright.get_pixel(0, 0).0, [251, 111, 81]);
        let dark = back(&edit(&src, &[Step::Brightness(-20)]).unwrap()).to_rgb8();
        assert_eq!(dark.get_pixel(0, 0).0, [149, 9, 0]);
        let mid =
            png(&DynamicImage::ImageLuma8(ImageBuffer::from_fn(2, 1, |x, _| Luma([if x == 0 { 100 } else { 160 }]))));
        let more = back(&edit(&mid, &[Step::Contrast(50.0)]).unwrap()).to_luma8();
        let (a, b) = (more.get_pixel(0, 0)[0], more.get_pixel(1, 0)[0]);
        assert!(a < 100 && b > 160, "{a} {b}");
    }

    #[test]
    fn a_big_photo_is_brought_under_the_size_asked_for() {
        // noise compresses badly, so quality alone is not enough
        let mut seed = 7u32;
        let noisy = DynamicImage::ImageRgb8(RgbImage::from_fn(900, 700, |_, _| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let b = (seed >> 16) as u8;
            Rgb([b, b.wrapping_mul(3), b.wrapping_add(90)])
        }));
        let src = png(&noisy);
        assert!(src.len() > 300_000);
        let limit = 100 * 1024;
        let out = edit(&src, &[Step::FitUnder(limit)]).unwrap();
        assert!(out.bytes.len() as u64 <= limit, "{}", out.bytes.len());
        assert_eq!(out.format, Format::Jpeg);
        assert!(out.width < 900, "the size had to come down too");
        assert!(out.report.done[0].contains("it is a JPG now"), "{:?}", out.report);
        // already small enough: kept as it is
        let tiny = png(&halves(20, 10));
        let kept = edit(&tiny, &[Step::FitUnder(1024 * 1024)]).unwrap();
        assert_eq!(kept.format, Format::Png);
        assert!(kept.report.done[0].starts_with("already under 1.0 MB"), "{:?}", kept.report);
    }

    #[test]
    fn combining_puts_the_photos_side_by_side_or_in_a_grid() {
        let a = png(&halves(200, 100));
        let b = png(&halves(100, 100));
        let c = png(&halves(300, 200));
        let others = vec![("b.png".to_string(), b), ("c.png".to_string(), c)];
        let row = edit(&a, &[Step::Combine { others: others.clone(), layout: Layout::Row }]).unwrap();
        // all at the smallest height, 100: 200 + 100 + 150 wide, two gaps
        assert_eq!((row.width, row.height), (200 + 100 + 150 + 2 * GAP, 100));
        let col = edit(&a, &[Step::Combine { others: others.clone(), layout: Layout::Column }]).unwrap();
        // all at the smallest width, 100: 50 + 100 + 67 high
        assert_eq!((col.width, col.height), (100, 50 + 100 + 67 + 2 * GAP));
        let grid = edit(&a, &[Step::Combine { others, layout: Layout::Grid }]).unwrap();
        // 3 photos: 2 columns, 2 rows; cell 100 high and (2+1+1.5)/3 = 1.5 times as wide
        assert_eq!((grid.width, grid.height), (2 * 150 + 3 * GAP, 2 * 100 + 3 * GAP));
        let bad = edit(&a, &[Step::Combine { others: vec![("x.txt".into(), b"hello".to_vec())], layout: Layout::Row }])
            .unwrap();
        assert_eq!((bad.width, bad.height), (200, 100));
        assert!(bad.report.missed.iter().any(|m| m.contains("x.txt was left out")), "{:?}", bad.report);
    }

    /// A JPEG with an EXIF block: the camera's turn (6 = a quarter turn
    /// clockwise to show it) and a GPS block holding a made-up place.
    fn jpeg_with_exif(img: &DynamicImage, orientation: u16) -> Vec<u8> {
        let plain = encode(img, Format::Jpeg, 95).unwrap();
        // TIFF, little-endian: IFD0 at 8 with Orientation and a GPS pointer
        let mut t: Vec<u8> = b"II*\0".to_vec();
        t.extend(8u32.to_le_bytes());
        t.extend(2u16.to_le_bytes());
        // Orientation, SHORT, 1
        t.extend(0x0112u16.to_le_bytes());
        t.extend(3u16.to_le_bytes());
        t.extend(1u32.to_le_bytes());
        t.extend(u32::from(orientation).to_le_bytes());
        // GPSInfo, LONG, 1, offset of the GPS IFD
        let gps_at = 8 + 2 + 2 * 12 + 4;
        t.extend(0x8825u16.to_le_bytes());
        t.extend(4u16.to_le_bytes());
        t.extend(1u32.to_le_bytes());
        t.extend((gps_at as u32).to_le_bytes());
        t.extend(0u32.to_le_bytes());
        // GPS IFD: GPSLatitudeRef "N"
        t.extend(1u16.to_le_bytes());
        t.extend(0x0001u16.to_le_bytes());
        t.extend(2u16.to_le_bytes());
        t.extend(2u32.to_le_bytes());
        t.extend(*b"N\0\0\0");
        t.extend(0u32.to_le_bytes());
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend(t);
        let mut out = vec![0xff, 0xd8, 0xff, 0xe1];
        out.extend(((app1.len() + 2) as u16).to_be_bytes());
        out.extend(app1);
        out.extend(&plain[2..]);
        out
    }

    #[test]
    fn a_camera_turned_photo_comes_out_upright_and_without_its_place() {
        // stored sideways: 100 wide, 50 high, red on the left
        let stored = halves(100, 50);
        let src = jpeg_with_exif(&stored, 6);
        let mut dec = ImageReader::new(Cursor::new(&src)).with_guessed_format().unwrap().into_decoder().unwrap();
        assert!(dec.exif_metadata().unwrap().is_some(), "the test photo carries EXIF");
        let out = edit(&src, &[Step::Brightness(0)]).unwrap();
        assert_eq!((out.width, out.height), (50, 100), "shown upright, as the camera meant");
        let pic = back(&out).to_rgb8();
        let top = pic.get_pixel(25, 10).0;
        assert!(top[0] > 150 && top[2] < 60, "the red side is on top: {top:?}");
        assert!(!out.bytes.windows(6).any(|w| w == b"Exif\0\0"), "no EXIF in the copy");
        let mut dec = ImageReader::new(Cursor::new(&out.bytes)).with_guessed_format().unwrap().into_decoder().unwrap();
        assert!(dec.exif_metadata().unwrap().is_none());
    }

    #[test]
    fn what_cannot_be_opened_or_done_is_said_plainly() {
        assert!(edit(b"GIF89a....", &[]).unwrap_err().contains("only JPG and PNG"));
        assert!(edit(b"hello", &[]).unwrap_err().contains("only JPG and PNG"));
        let src = png(&halves(20, 10));
        let out = edit(&src, &[Step::CannotDo("adding words to a photo can't be done here".into())]).unwrap();
        assert_eq!(out.report.missed, ["adding words to a photo can't be done here"]);
    }
}
