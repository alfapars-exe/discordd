//! Sizes and pixels: what a capture should look like, and the conversion on
//! the processor for computers whose graphics driver cannot do it.
use serde_json::Value;

use crate::validate;

const MAX_SIDE: f64 = 16_384.0;
const MAX_RATE: f64 = 240.0;
pub const DEFAULT_RATE: f64 = 30.0;

/// The page's wishes, already reduced to one box and one rate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wanted {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub rate: f64,
    pub cursor: bool,
}

impl Wanted {
    pub fn check(value: &Value) -> Result<Self, String> {
        let side = |name: &str| match &value[name] {
            Value::Null => Ok(None),
            side => {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let whole = |side: f64| Some(side.round() as u32);
                validate::finite_number(side, name, 1.0, MAX_SIDE).map(whole)
            }
        };
        Ok(Self {
            width: side("width")?,
            height: side("height")?,
            rate: match &value["frameRate"] {
                Value::Null => DEFAULT_RATE,
                rate => validate::finite_number(rate, "frameRate", 0.1, 1_000.0)?.min(MAX_RATE),
            },
            cursor: match &value["cursor"] {
                Value::Null => true,
                Value::Bool(shown) => *shown,
                _ => return Err("cursor must be a boolean".into()),
            },
        })
    }

    /// The source, made smaller to fit into the box. Never larger, never
    /// another shape, and even as NV12 needs it.
    pub fn fit(&self, source: (u32, u32)) -> (u32, u32) {
        let (width, height) = (f64::from(source.0.max(1)), f64::from(source.1.max(1)));
        let limit = |side: Option<u32>, own: f64| side.map_or(1.0, |side| f64::from(side) / own);
        let scale = limit(self.width, width)
            .min(limit(self.height, height))
            .min(1.0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let even = |side: f64| ((side * scale / 2.0).round() as u32 * 2).max(2);
        (even(width), even(height))
    }

    /// Microseconds between two frames.
    pub fn period(&self) -> f64 {
        1_000_000.0 / self.rate
    }
}

pub fn nv12_len((width, height): (u32, u32)) -> usize {
    width as usize * height as usize * 3 / 2
}

/// BGRA rows as Windows gives them.
#[derive(Clone, Copy)]
pub struct Bgra<'a> {
    pub data: &'a [u8],
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

/// At most this many samples per output pixel and direction.
const SAMPLES: usize = 4;

/// Scales by averaging; the result is BGR0 without padding.
pub fn scale(from: Bgra, (width, height): (u32, u32)) -> Vec<u8> {
    let (width, height) = (width as usize, height as usize);
    // For each output column or row, the source positions to average.
    let spots = |own: usize, out: usize| -> Vec<Vec<usize>> {
        (0..out)
            .map(|at| {
                let start = at * own / out;
                let end = ((at + 1) * own / out).clamp(start + 1, own);
                let count = (end - start).min(SAMPLES);
                (0..count)
                    .map(|n| start + (end - start) * (2 * n + 1) / (2 * count))
                    .collect()
            })
            .collect()
    };
    let columns = spots(from.width, width);
    let mut out = Vec::with_capacity(width * height * 4);
    for rows in spots(from.height, height) {
        for columns in &columns {
            let mut sum = [0u32; 3];
            for row in &rows {
                for column in columns {
                    let pixel = &from.data[row * from.stride + column * 4..][..3];
                    for (sum, value) in sum.iter_mut().zip(pixel) {
                        *sum += u32::from(*value);
                    }
                }
            }
            let count = (rows.len() * columns.len()) as u32;
            out.extend(sum.map(|sum| ((sum + count / 2) / count) as u8));
            out.push(0);
        }
    }
    out
}

/// BT.709, limited range, as the page declares it. Even sizes only.
pub fn to_nv12(bgra: &[u8], (width, height): (u32, u32), out: &mut [u8]) {
    let (width, height) = (width as usize, height as usize);
    let (luma, chroma) = out[..width * height * 3 / 2].split_at_mut(width * height);
    let pixel = |x: usize, y: usize| {
        let at = (y * width + x) * 4;
        [bgra[at + 2], bgra[at + 1], bgra[at]].map(i32::from)
    };
    for y in 0..height {
        for x in 0..width {
            let [r, g, b] = pixel(x, y);
            // 0.2126, 0.7152, 0.0722 times 219/255, in 1/65536.
            luma[y * width + x] =
                (16 + ((11_966 * r + 40_254 * g + 4_064 * b + 32_768) >> 16)) as u8;
        }
    }
    for y in (0..height).step_by(2) {
        for x in (0..width).step_by(2) {
            // Sited on the left column, as the video processor does it.
            let (top, bottom) = (pixel(x, y), pixel(x, y + 1));
            let [r, g, b] = [0, 1, 2].map(|i| top[i] + bottom[i]);
            let u = (-6_596 * r - 22_188 * g + 28_784 * b + 65_536) >> 17;
            let v = (28_784 * r - 26_145 * g - 2_639 * b + 65_536) >> 17;
            chroma[y / 2 * width + x] = (128 + u).clamp(16, 240) as u8;
            chroma[y / 2 * width + x + 1] = (128 + v).clamp(16, 240) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn wanted(width: Option<u32>, height: Option<u32>) -> Wanted {
        Wanted {
            width,
            height,
            rate: 30.0,
            cursor: true,
        }
    }

    #[test]
    fn the_shape_is_kept_and_nothing_grows() {
        let hd = wanted(Some(1280), Some(720));
        for (source, size) in [
            ((1920, 1080), (1280, 720)),
            ((1280, 720), (1280, 720)),
            ((640, 480), (640, 480)),
            ((3440, 1440), (1280, 536)),
            ((1000, 2000), (360, 720)),
            ((801, 601), (802, 602)),
            ((1, 1), (2, 2)),
            ((10_000, 1), (1280, 2)),
        ] {
            assert_eq!(hd.fit(source), size, "{source:?}");
        }
        assert_eq!(wanted(None, None).fit((2560, 1440)), (2560, 1440));
        assert_eq!(wanted(None, Some(1080)).fit((3840, 2160)), (1920, 1080));
        assert_eq!(wanted(Some(640), None).fit((1920, 1080)), (640, 360));
    }

    #[test]
    fn wishes_are_checked() {
        let good = json!({ "width": 1920, "height": 1080.4, "frameRate": 60, "cursor": false });
        let wanted = Wanted::check(&good).expect("valid");
        assert_eq!((wanted.width, wanted.height), (Some(1920), Some(1080)));
        assert_eq!((wanted.rate, wanted.cursor), (60.0, false));
        assert!((wanted.period() - 16_666.66).abs() < 0.01);
        let plain = Wanted::check(&json!({})).expect("valid");
        assert_eq!((plain.rate, plain.cursor), (DEFAULT_RATE, true));
        assert_eq!(
            Wanted::check(&json!({ "frameRate": 500 })).map(|w| w.rate),
            Ok(240.0)
        );
        for bad in [
            json!({ "width": 0 }),
            json!({ "width": "1" }),
            json!({ "height": 100_000 }),
            json!({ "frameRate": 0 }),
            json!({ "frameRate": -5 }),
            json!({ "cursor": "never" }),
        ] {
            assert!(Wanted::check(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn known_colours() {
        for (rgb, yuv) in [
            ([0, 0, 0], [16, 128, 128]),
            ([255, 255, 255], [235, 128, 128]),
            ([255, 0, 0], [63, 102, 240]),
            ([0, 255, 0], [173, 42, 26]),
            ([0, 0, 255], [32, 240, 118]),
        ] {
            let pixel: [u8; 4] = [rgb[2], rgb[1], rgb[0], 0];
            let mut out = [0; 6];
            to_nv12(&pixel.repeat(4), (2, 2), &mut out);
            let near = |a: u8, b: i32| (i32::from(a) - b).abs() <= 1;
            assert!(out[..4].iter().all(|y| near(*y, yuv[0])), "{rgb:?} {out:?}");
            assert!(
                near(out[4], yuv[1]) && near(out[5], yuv[2]),
                "{rgb:?} {out:?}"
            );
        }
    }

    #[test]
    fn scaling_averages_and_ignores_the_padding() {
        // 4x2, black and white columns, with rows padded by nonsense.
        let row = [[0u8; 4], [200; 4], [0; 4], [200; 4], [77; 4]].concat();
        let data = row.repeat(2);
        let from = Bgra {
            data: &data,
            stride: 20,
            width: 4,
            height: 2,
        };
        assert_eq!(scale(from, (2, 1)), [100, 100, 100, 0].repeat(2));
        let same = scale(from, (4, 2));
        assert_eq!(same[..8], [0, 0, 0, 0, 200, 200, 200, 0]);
        // Larger than the source must not read outside it.
        assert_eq!(scale(from, (8, 6)).len(), 8 * 6 * 4);
    }
}
