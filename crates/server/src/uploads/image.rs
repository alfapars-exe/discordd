//! The image pipeline of handlers/image_resize.go, image_gif.go,
//! image_banner.go and image_expression.go: which inputs are accepted, the
//! pixel and frame budgets, the GIF structure scan, the crop and fit
//! geometry, PNG-or-JPEG by alpha, and animated GIF re-encoding.
//!
//! Go decodes with the standard library and scales with x/image/draw; this
//! port decodes, scales and encodes with the `image` crate. The output has
//! Go's format, dimensions, frame count, delays and loop count, but not its
//! bytes: the resampling kernels, the GIF quantizer and the encoders differ
//! (parity-notes/uploads.md).

use image::codecs::gif::{GifDecoder, GifEncoder, Repeat};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use image::{AnimationDecoder, Delay, DynamicImage, Frame, ImageEncoder, RgbaImage};
use std::io::Cursor;
use std::sync::LazyLock;
use std::time::Duration;
use tokio::sync::Semaphore;

const AVATAR_MAX_DIM: u32 = 256;
const MAX_AVATAR_DECODE_PIXELS: i64 = 25_000_000;
const MAX_FRAMES: usize = 100;
const MAX_SCREEN_PIXELS: i64 = 1_000_000;
const MAX_TOTAL_PIXELS: i64 = 40_000_000;
const ANIMATED_AVATAR_DIM: u32 = 128;
const MAX_ANIMATED_OUTPUT: usize = 2 << 20;
const ANIMATED_TIMEOUT: Duration = Duration::from_secs(10);
const JPEG_QUALITY: u8 = 85;
const BANNER_MAX_W: u32 = 1200;
const ANIMATED_BANNER_MAX_W: u32 = 600;

/// decodeSlots and animatedSlots.
static DECODE_SLOTS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(4));
static ANIMATED_SLOTS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(1));

#[derive(Debug)]
pub enum ImageError {
    /// ErrImageTooLarge with its detail.
    TooLarge(String),
    /// ErrTooManyFrames with its detail.
    TooManyFrames(String),
    AnimatedWebP,
    /// ErrAnimatedTooLarge with its detail.
    AnimatedTooLarge(String),
    Busy,
    /// Anything else: not an image Go would take.
    Invalid,
}

impl ImageError {
    /// err.Error().
    pub fn text(&self) -> String {
        match self {
            ImageError::TooLarge(d) => join("image dimensions too large", d),
            ImageError::TooManyFrames(d) => join("animated image has too many frames", d),
            ImageError::AnimatedWebP => "animated WebP is not supported; upload a GIF".into(),
            ImageError::AnimatedTooLarge(d) => {
                join("animated avatar is too large after processing", d)
            }
            ImageError::Busy => "image processing is busy, please retry".into(),
            ImageError::Invalid => "invalid image".into(),
        }
    }
}

fn join(base: &str, detail: &str) -> String {
    if detail.is_empty() {
        base.to_string()
    } else {
        format!("{base}: {detail}")
    }
}

#[derive(Clone, Copy)]
pub enum Profile {
    Emoji,
    Sticker,
}

impl Profile {
    fn dim(self) -> u32 {
        match self {
            Profile::Emoji => 128,
            Profile::Sticker => 320,
        }
    }
    fn max_decode_pixels(self) -> i64 {
        4_000_000
    }
    fn max_animated_output(self) -> usize {
        match self {
            Profile::Emoji => 512 << 10,
            Profile::Sticker => 1 << 20,
        }
    }
}

pub struct ExpressionImage {
    pub static_png: Vec<u8>,
    pub animated: Option<Vec<u8>>,
}

/// AvatarResult.
pub struct AvatarResult {
    pub static_bytes: Vec<u8>,
    /// ".png" or ".jpg".
    pub static_ext: &'static str,
    pub animated: Option<Vec<u8>>,
}

// ---------------------------------------------------------------- GIF scan

/// The scanned shape of a GIF: frames, logical screen, NETSCAPE loop count.
struct Scan {
    frames: usize,
    w: u32,
    h: u32,
    loop_count: i32,
    /// The first frame's rectangle: left, top, width, height.
    first: Option<(u32, u32, u32, u32)>,
}

/// ScanGIF: walks the block structure without decoding pixels. Only the
/// frame cap is a client error; every other failure is "not an image".
fn scan_gif(b: &[u8], max_frames: usize) -> Result<Scan, ImageError> {
    let bad = || ImageError::Invalid;
    let mut p = 0usize;
    let take = |p: &mut usize, n: usize| -> Result<std::ops::Range<usize>, ImageError> {
        if *p + n > b.len() {
            return Err(ImageError::Invalid);
        }
        let r = *p..*p + n;
        *p += n;
        Ok(r)
    };
    let hdr = &b[take(&mut p, 13)?];
    if &hdr[..6] != b"GIF87a" && &hdr[..6] != b"GIF89a" {
        return Err(bad());
    }
    let w = u32::from(hdr[6]) | u32::from(hdr[7]) << 8;
    let h = u32::from(hdr[8]) | u32::from(hdr[9]) << 8;
    let packed = hdr[10];
    let table = |packed: u8| 3 * (1usize << (1 + (packed & 7)));
    if packed & 0x80 != 0 {
        take(&mut p, table(packed))?;
    }
    let sub_blocks = |p: &mut usize| -> Result<Vec<std::ops::Range<usize>>, ImageError> {
        let mut out = Vec::new();
        loop {
            let n = b[take(p, 1)?][0] as usize;
            if n == 0 {
                return Ok(out);
            }
            out.push(take(p, n)?);
        }
    };
    let mut frames = 0usize;
    let mut loop_count = -1i32;
    let mut first = None;
    loop {
        let c = b[take(&mut p, 1)?][0];
        match c {
            0x21 => {
                let label = b[take(&mut p, 1)?][0];
                match label {
                    0x01 => {
                        take(&mut p, 13)?;
                        sub_blocks(&mut p)?;
                    }
                    0xF9 => {
                        let gce = &b[take(&mut p, 6)?];
                        if gce[0] != 4 || gce[5] != 0 {
                            return Err(bad());
                        }
                    }
                    0xFE => {
                        sub_blocks(&mut p)?;
                    }
                    0xFF => {
                        let size = b[take(&mut p, 1)?][0] as usize;
                        let app = take(&mut p, size)?;
                        let blocks = sub_blocks(&mut p)?;
                        // image/gif: NETSCAPE2.0 with a loop sub-block.
                        if size == 11
                            && &b[app] == b"NETSCAPE2.0"
                            && let Some(first) = blocks.first()
                        {
                            let s = &b[first.clone()];
                            if s.len() == 3 && s[0] == 1 {
                                loop_count = i32::from(s[1]) | i32::from(s[2]) << 8;
                            }
                        }
                    }
                    _ => return Err(bad()),
                }
            }
            0x2C => {
                let d = &b[take(&mut p, 9)?];
                let left = u32::from(d[0]) | u32::from(d[1]) << 8;
                let top = u32::from(d[2]) | u32::from(d[3]) << 8;
                let fw = u32::from(d[4]) | u32::from(d[5]) << 8;
                let fh = u32::from(d[6]) | u32::from(d[7]) << 8;
                // image.Rectangle.In: an empty frame is always inside.
                let empty = fw == 0 || fh == 0;
                if !empty && (left + fw > w || top + fh > h) {
                    return Err(bad());
                }
                first.get_or_insert((left, top, fw, fh));
                if d[8] & 0x80 != 0 {
                    take(&mut p, table(d[8]))?;
                } else if packed & 0x80 == 0 {
                    return Err(bad());
                }
                let lit = b[take(&mut p, 1)?][0];
                if !(2..=8).contains(&lit) {
                    return Err(bad());
                }
                sub_blocks(&mut p)?;
                frames += 1;
                if frames > max_frames {
                    return Err(ImageError::TooManyFrames(format!("more than {max_frames}")));
                }
            }
            0x3B => {
                if frames == 0 {
                    return Err(bad());
                }
                return Ok(Scan {
                    frames,
                    w,
                    h,
                    loop_count,
                    first,
                });
            }
            _ => return Err(bad()),
        }
    }
}

/// IsAnimatedWebP over the first 32 bytes.
fn is_animated_webp(head: &[u8]) -> bool {
    head.len() >= 21
        && &head[0..4] == b"RIFF"
        && &head[8..12] == b"WEBP"
        && &head[12..16] == b"VP8X"
        && head[20] & 0x02 != 0
}

// ---------------------------------------------------------------- geometry

#[derive(Clone, Copy)]
struct Rect {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

/// centerCropAspect.
fn center_crop(w: u32, h: u32, aw: u32, ah: u32) -> Rect {
    let (w64, h64) = (i64::from(w), i64::from(h));
    let (mut cw, mut ch) = (w64, h64);
    if w64 * i64::from(ah) > h64 * i64::from(aw) {
        cw = h64 * i64::from(aw) / i64::from(ah);
    } else {
        ch = w64 * i64::from(ah) / i64::from(aw);
    }
    let cw = cw.max(1);
    let ch = ch.max(1);
    Rect {
        x: ((w64 - cw) / 2) as u32,
        y: ((h64 - ch) / 2) as u32,
        w: cw as u32,
        h: ch as u32,
    }
}

/// The fitted size of cropScale (and scaleToFit, which never returns 0).
fn fit(w: u32, h: u32, max: u32) -> (u32, u32) {
    if w <= max && h <= max {
        return (w, h);
    }
    let (w, h, m) = (u64::from(w), u64::from(h), u64::from(max));
    if w >= h {
        (max, ((h * m + w / 2) / w).max(1) as u32)
    } else {
        (((w * m + h / 2) / h).max(1) as u32, max)
    }
}

/// cropScale: the crop of `src`, scaled to fit `max` when larger.
fn crop_scale(src: &RgbaImage, r: Rect, max: u32, filter: FilterType) -> RgbaImage {
    let cropped = image::imageops::crop_imm(src, r.x, r.y, r.w, r.h).to_image();
    let (dw, dh) = fit(r.w, r.h, max);
    if (dw, dh) == (r.w, r.h) {
        return cropped;
    }
    image::imageops::resize(&cropped, dw, dh, filter)
}

// ---------------------------------------------------------------- codecs

fn decoded_has_alpha(img: &DynamicImage) -> bool {
    if !img.color().has_alpha() {
        return false;
    }
    img.to_rgba16().pixels().any(|p| p.0[3] < 0xffff)
}

fn rgba_has_alpha(img: &RgbaImage) -> bool {
    img.pixels().any(|p| p.0[3] < 255)
}

fn encode_png(img: &RgbaImage) -> Result<Vec<u8>, ImageError> {
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|_| ImageError::Invalid)?;
    Ok(out)
}

/// encodeStatic: PNG when any pixel is not opaque, else JPEG at 85.
fn encode_static(img: &RgbaImage, has_alpha: bool) -> Result<(Vec<u8>, &'static str), ImageError> {
    if has_alpha {
        return Ok((encode_png(img)?, ".png"));
    }
    let rgb = DynamicImage::ImageRgba8(img.clone()).to_rgb8();
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY)
        .encode_image(&rgb)
        .map_err(|_| ImageError::Invalid)?;
    Ok((out, ".jpg"))
}

/// crc32 (IEEE), for the PNG header check.
fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
    }
    !c
}

/// image/png.DecodeConfig: the signature and a valid IHDR chunk are
/// enough; nothing after them is read.
fn png_config(b: &[u8]) -> Option<Option<(u32, u32)>> {
    if !b.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let ok = (|| {
        let len = u32::from_be_bytes(b.get(8..12)?.try_into().ok()?);
        if len != 13 || b.get(12..16)? != b"IHDR" {
            return None;
        }
        let data = b.get(16..29)?;
        let crc = u32::from_be_bytes(b.get(29..33)?.try_into().ok()?);
        if crc32(&b[12..29]) != crc {
            return None;
        }
        let w = u32::from_be_bytes(data[0..4].try_into().ok()?);
        let h = u32::from_be_bytes(data[4..8].try_into().ok()?);
        let (depth, color) = (data[8], data[9]);
        if data[10] != 0 || data[11] != 0 || data[12] > 1 {
            return None;
        }
        let valid = match color {
            0 => matches!(depth, 1 | 2 | 4 | 8 | 16),
            3 => matches!(depth, 1 | 2 | 4 | 8),
            2 | 4 | 6 => matches!(depth, 8 | 16),
            _ => false,
        };
        // A width or height that is not a positive int32 is refused.
        if !valid || w == 0 || h == 0 || w > 0x7fff_ffff || h > 0x7fff_ffff {
            return None;
        }
        Some((w, h))
    })();
    Some(ok)
}

/// image.DecodeConfig's size: None when Go would not take the input.
fn dimensions(data: &[u8]) -> Option<(u32, u32)> {
    if let Some(png) = png_config(data) {
        return png;
    }
    image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

fn check_pixels(data: &[u8], max: i64) -> Result<(), ImageError> {
    let (w, h) = dimensions(data).ok_or(ImageError::Invalid)?;
    if w == 0 || h == 0 || i64::from(w) * i64::from(h) > max {
        return Err(ImageError::TooLarge(format!(
            "{w}x{h} exceeds {max} pixels"
        )));
    }
    Ok(())
}

/// image.Decode under decodeSlots, off the async workers.
/// The first frame's rectangle of a GIF the scan takes.
fn gif_first_rect(data: &[u8]) -> Option<(u32, u32, u32, u32)> {
    if !data.starts_with(b"GIF8") {
        return None;
    }
    scan_gif(data, usize::MAX).ok()?.first
}

async fn decode<T: Send + 'static>(
    data: Vec<u8>,
    then: impl FnOnce(DynamicImage) -> Result<T, ImageError> + Send + 'static,
) -> Result<T, ImageError> {
    let _slot = DECODE_SLOTS.acquire().await.map_err(|_| ImageError::Busy)?;
    tokio::task::spawn_blocking(move || {
        let img = image::load_from_memory(&data).map_err(|_| ImageError::Invalid)?;
        // image.Decode of a GIF is its first frame alone, with the frame's
        // own bounds, not the logical screen.
        let img = match gif_first_rect(&data) {
            Some((x, y, w, h)) if (x, y, w, h) != (0, 0, img.width(), img.height()) => {
                img.crop_imm(x, y, w, h)
            }
            _ => img,
        };
        then(img)
    })
    .await
    .map_err(|_| ImageError::Invalid)?
}

/// The composited frames of a GIF the scan accepted, as image/gif and the
/// handlers' disposal loop build them, with their delays (1/100 s).
fn decode_frames(data: &[u8]) -> Result<Vec<(RgbaImage, u32)>, ImageError> {
    let decoder = GifDecoder::new(Cursor::new(data)).map_err(|_| ImageError::Invalid)?;
    let frames = decoder
        .into_frames()
        .collect_frames()
        .map_err(|_| ImageError::Invalid)?;
    Ok(frames
        .into_iter()
        .map(|f| {
            let (num, den) = f.delay().numer_denom_ms();
            let cs = num.checked_div(den).unwrap_or(0) / 10;
            (f.into_buffer(), cs)
        })
        .collect())
}

/// How the first frame becomes the still: PNG or JPEG, or always PNG.
type Poster = fn(&RgbaImage) -> Result<(Vec<u8>, &'static str), ImageError>;

/// The shared animated path: budgets, the single slot, decode, then the
/// poster and the re-encoded GIF. `deadline` covers the wait for the slot and
/// the work: it is looked at before each frame.
#[allow(clippy::too_many_arguments)]
async fn animated(
    deadline: tokio::time::Instant,
    data: Vec<u8>,
    scan: Scan,
    crop: impl Fn(u32, u32) -> Rect + Send + 'static,
    poster_max: u32,
    frame_max: u32,
    max_output: usize,
    poster: Poster,
    bare_errors: bool,
) -> Result<(Vec<u8>, &'static str, Vec<u8>), ImageError> {
    let screen = i64::from(scan.w) * i64::from(scan.h);
    if scan.w == 0 || scan.h == 0 || screen > MAX_SCREEN_PIXELS {
        return Err(ImageError::TooLarge(if bare_errors {
            String::new()
        } else {
            format!(
                "animated {}x{} exceeds {MAX_SCREEN_PIXELS} pixels",
                scan.w, scan.h
            )
        }));
    }
    if scan.frames as i64 * screen > MAX_TOTAL_PIXELS {
        return Err(ImageError::TooLarge(if bare_errors {
            String::new()
        } else {
            format!(
                "{} frames of {}x{} exceed {MAX_TOTAL_PIXELS} total pixels",
                scan.frames, scan.w, scan.h
            )
        }));
    }
    let slot = tokio::time::timeout_at(deadline, ANIMATED_SLOTS.acquire())
        .await
        .map_err(|_| ImageError::Busy)?
        .map_err(|_| ImageError::Busy)?;
    let out = tokio::task::spawn_blocking(move || {
        let frames = decode_frames(&data)?;
        if frames.len() != scan.frames || frames.len() > MAX_FRAMES {
            return Err(ImageError::TooManyFrames(if bare_errors {
                String::new()
            } else {
                format!(
                    "decoder saw {} frames, scan saw {}",
                    frames.len(),
                    scan.frames
                )
            }));
        }
        let r = crop(scan.w, scan.h);
        let mut gif = Vec::new();
        let mut poster_out = (Vec::new(), ".png");
        {
            let mut enc = GifEncoder::new_with_speed(&mut gif, 10);
            // image/gif writes the loop extension whenever LoopCount >= 0;
            // 0 is "forever".
            let repeat = match scan.loop_count {
                n if n < 0 => None,
                0 => Some(Repeat::Infinite),
                n => Some(Repeat::Finite(n as u16)),
            };
            if let Some(r) = repeat {
                enc.set_repeat(r).map_err(|_| ImageError::Invalid)?;
            }
            for (i, (canvas, delay)) in frames.into_iter().enumerate() {
                if tokio::time::Instant::now() >= deadline {
                    return Err(ImageError::Busy);
                }
                if i == 0 {
                    poster_out =
                        poster(&crop_scale(&canvas, r, poster_max, FilterType::CatmullRom))?;
                }
                let scaled = crop_scale(&canvas, r, frame_max, FilterType::Triangle);
                let frame =
                    Frame::from_parts(scaled, 0, 0, Delay::from_numer_denom_ms(delay * 10, 1));
                enc.encode_frame(frame).map_err(|_| ImageError::Invalid)?;
            }
        }
        if gif.len() > max_output {
            return Err(ImageError::AnimatedTooLarge(format!(
                "{} bytes exceeds {max_output}",
                gif.len()
            )));
        }
        Ok((poster_out.0, poster_out.1, gif))
    })
    .await
    .map_err(|_| ImageError::Invalid)?;
    drop(slot);
    out
}

fn poster_static(img: &RgbaImage) -> Result<(Vec<u8>, &'static str), ImageError> {
    encode_static(img, rgba_has_alpha(img))
}

fn poster_png(img: &RgbaImage) -> Result<(Vec<u8>, &'static str), ImageError> {
    Ok((encode_png(img)?, ".png"))
}

fn head(data: &[u8]) -> &[u8] {
    &data[..data.len().min(32)]
}

/// A multi-frame GIF's scan, None for anything else; the scan's own errors
/// come back as they are.
fn animated_scan(data: &[u8]) -> Result<Option<Scan>, ImageError> {
    if is_animated_webp(head(data)) {
        return Err(ImageError::AnimatedWebP);
    }
    if data.starts_with(b"GIF8") {
        let scan = scan_gif(data, MAX_FRAMES)?;
        if scan.frames >= 2 {
            return Ok(Some(scan));
        }
    }
    Ok(None)
}

/// ResizeAvatarBytes: fit within 256, PNG or JPEG.
pub async fn resize_avatar_bytes(data: Vec<u8>) -> Result<(Vec<u8>, &'static str), ImageError> {
    check_pixels(&data, MAX_AVATAR_DECODE_PIXELS)?;
    decode(data, |img| {
        let alpha = decoded_has_alpha(&img);
        let rgba = img.to_rgba8();
        let (w, h) = fit(rgba.width(), rgba.height(), AVATAR_MAX_DIM);
        let out = if (w, h) == (rgba.width(), rgba.height()) {
            rgba
        } else {
            image::imageops::resize(&rgba, w, h, FilterType::CatmullRom)
        };
        encode_static(&out, alpha)
    })
    .await
}

/// ProcessAvatar.
pub async fn process_avatar(data: Vec<u8>) -> Result<AvatarResult, ImageError> {
    if let Some(scan) = animated_scan(&data)? {
        let (s, ext, a) = animated(
            tokio::time::Instant::now() + ANIMATED_TIMEOUT,
            data,
            scan,
            |w, h| center_crop(w, h, 1, 1),
            AVATAR_MAX_DIM,
            ANIMATED_AVATAR_DIM,
            MAX_ANIMATED_OUTPUT,
            poster_static,
            false,
        )
        .await?;
        return Ok(AvatarResult {
            static_bytes: s,
            static_ext: ext,
            animated: Some(a),
        });
    }
    let (s, ext) = resize_avatar_bytes(data).await?;
    Ok(AvatarResult {
        static_bytes: s,
        static_ext: ext,
        animated: None,
    })
}

/// ProcessBanner: a 5:2 centre crop, 1200 wide (600 when animated).
pub async fn process_banner(data: Vec<u8>) -> Result<AvatarResult, ImageError> {
    if let Some(scan) = animated_scan(&data)? {
        let (s, ext, a) = animated(
            tokio::time::Instant::now() + ANIMATED_TIMEOUT,
            data,
            scan,
            |w, h| center_crop(w, h, 5, 2),
            BANNER_MAX_W,
            ANIMATED_BANNER_MAX_W,
            MAX_ANIMATED_OUTPUT,
            poster_static,
            true,
        )
        .await?;
        return Ok(AvatarResult {
            static_bytes: s,
            static_ext: ext,
            animated: Some(a),
        });
    }
    // ResizeBannerBytes re-checks the head, then the config.
    check_pixels(&data, MAX_AVATAR_DECODE_PIXELS)?;
    let (s, ext) = decode(data, |img| {
        let rgba = img.to_rgba8();
        let r = center_crop(rgba.width(), rgba.height(), 5, 2);
        let out = crop_scale(&rgba, r, BANNER_MAX_W, FilterType::CatmullRom);
        // cropScale paints onto a fresh RGBA: the alpha scan reads the result.
        let alpha = rgba_has_alpha(&out);
        encode_static(&out, alpha)
    })
    .await?;
    Ok(AvatarResult {
        static_bytes: s,
        static_ext: ext,
        animated: None,
    })
}

/// ProcessExpressionImage: a PNG fitted to the profile, plus a re-encoded
/// GIF for animated input.
pub async fn process_expression(data: Vec<u8>, p: Profile) -> Result<ExpressionImage, ImageError> {
    if let Some(scan) = animated_scan(&data)? {
        let dim = p.dim();
        let (s, _, a) = animated(
            tokio::time::Instant::now() + ANIMATED_TIMEOUT,
            data,
            scan,
            |w, h| Rect { x: 0, y: 0, w, h },
            dim,
            dim,
            p.max_animated_output(),
            poster_png,
            false,
        )
        .await?;
        return Ok(ExpressionImage {
            static_png: s,
            animated: Some(a),
        });
    }
    check_pixels(&data, p.max_decode_pixels())?;
    let dim = p.dim();
    let s = decode(data, move |img| {
        let rgba = img.to_rgba8();
        let (w, h) = fit(rgba.width(), rgba.height(), dim);
        let out = if (w, h) == (rgba.width(), rgba.height()) {
            rgba
        } else {
            image::imageops::resize(&rgba, w, h, FilterType::CatmullRom)
        };
        encode_png(&out)
    })
    .await?;
    Ok(ExpressionImage {
        static_png: s,
        animated: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_matches_go() {
        assert_eq!(fit(1000, 500, 256), (256, 128));
        assert_eq!(fit(3, 1000, 256), (1, 256));
        assert_eq!(fit(100, 50, 256), (100, 50));
        let r = center_crop(1000, 1000, 5, 2);
        assert_eq!((r.x, r.y, r.w, r.h), (0, 300, 1000, 400));
        let r = center_crop(300, 100, 1, 1);
        assert_eq!((r.x, r.y, r.w, r.h), (100, 0, 100, 100));
    }

    /// A 2x2 GIF89a, global table of 2 colours, two 1-pixel frames.
    fn two_frames() -> Vec<u8> {
        let mut g = b"GIF89a\x02\x00\x02\x00\x80\x00\x00".to_vec();
        g.extend_from_slice(&[0, 0, 0, 255, 255, 255]);
        g.extend_from_slice(b"\x21\xff\x0bNETSCAPE2.0\x03\x01\x05\x00\x00");
        for _ in 0..2 {
            g.extend_from_slice(b"\x21\xf9\x04\x00\x0a\x00\x00\x00");
            g.extend_from_slice(b"\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00");
        }
        g.push(0x3b);
        g
    }

    /// The ten seconds cover the frames, not only the wait for the slot.
    #[tokio::test]
    async fn the_frames_are_under_the_deadline() {
        let run = |deadline| {
            let g = two_frames();
            let scan = scan_gif(&g, 100).ok().unwrap();
            let crop = |w, h| Rect { x: 0, y: 0, w, h };
            animated(deadline, g, scan, crop, 2, 2, 10_000, poster_png, false)
        };
        let now = tokio::time::Instant::now();
        assert!(run(now + ANIMATED_TIMEOUT).await.is_ok());
        assert!(matches!(run(now).await, Err(ImageError::Busy)));
    }

    #[test]
    fn scans_gifs() {
        let g = two_frames();
        let s = scan_gif(&g, 100).ok().unwrap();
        assert_eq!((s.frames, s.w, s.h, s.loop_count), (2, 2, 2, 5));
        assert!(matches!(scan_gif(&g, 1), Err(ImageError::TooManyFrames(_))));
        assert!(matches!(scan_gif(&g[..20], 100), Err(ImageError::Invalid)));
    }
}
