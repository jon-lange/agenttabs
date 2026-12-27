use crate::{Error, Result};
use serde_json::{Value, json};

pub struct Image {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<u8>,
}

impl Image {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let bad = |e: png::DecodingError| Error::new("bad_image", e.to_string());
        let mut d = png::Decoder::new(std::io::Cursor::new(bytes));
        d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut r = d.read_info().map_err(bad)?;
        let mut buf = vec![0; r.output_buffer_size().ok_or_else(|| Error::new("bad_image", "image too large"))?];
        let info = r.next_frame(&mut buf).map_err(bad)?;
        let n = info.color_type.samples();
        let rgb = buf[..info.buffer_size()]
            .chunks_exact(n)
            .flat_map(|p| if n < 3 { [p[0]; 3] } else { [p[0], p[1], p[2]] })
            .collect();
        Ok(Self { width: info.width as usize, height: info.height as usize, rgb })
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut e = png::Encoder::new(&mut out, self.width as u32, self.height as u32);
        e.set_color(png::ColorType::Rgb);
        e.write_header()
            .and_then(|mut w| w.write_image_data(&self.rgb))
            .map_err(|e| Error::new("bad_image", e.to_string()))?;
        Ok(out)
    }

    pub fn crop(&self, area: &Value) -> Option<Self> {
        let n = |i: usize| area[i].as_f64();
        let (x0, y0, x1, y1) = self.bounds(n(0)?, n(1)?, n(2)?, n(3)?)?;
        let rgb = (y0..y1).flat_map(|y| (x0..x1).flat_map(move |x| self.at(x, y))).copied().collect();
        Some(Self { width: x1 - x0, height: y1 - y0, rgb })
    }

    fn at(&self, x: usize, y: usize) -> &[u8] {
        let i = (y * self.width + x) * 3;
        &self.rgb[i..i + 3]
    }

    fn bounds(&self, x: f64, y: f64, w: f64, h: f64) -> Option<(usize, usize, usize, usize)> {
        let lo = |v: f64, max: usize| (v.floor().max(0.) as usize).min(max);
        let hi = |v: f64, max: usize| (v.ceil().max(0.) as usize).min(max);
        let (x0, x1) = (lo(x, self.width), hi(x + w, self.width));
        let (y0, y1) = (lo(y, self.height), hi(y + h, self.height));
        (x0 < x1 && y0 < y1).then_some((x0, y0, x1, y1))
    }

    fn most_common_rgb(&self, (x0, y0, x1, y1): (usize, usize, usize, usize)) -> Option<&[u8]> {
        let mut counts = std::collections::HashMap::new();
        for y in y0..y1 {
            for x in x0..x1 {
                *counts.entry(self.at(x, y)).or_insert(0usize) += 1;
            }
        }
        counts.into_iter().max_by_key(|(_, n)| *n).map(|(rgb, _)| rgb)
    }

    fn busy(&self, x: f64, y: f64, w: f64, h: f64) -> bool {
        let Some(b @ (x0, y0, x1, y1)) = self.bounds(x, y, w, h) else { return false };
        let Some(bg) = self.most_common_rgb(b) else { return true };
        let top_and_bottom = [y0, y1 - 1].into_iter().flat_map(|y| (x0..x1).map(move |x| (x, y)));
        top_and_bottom.filter(|&(x, y)| differs(self.at(x, y), bg, 40)).count() * 10 > (x1 - x0) * 2
    }

    pub fn ink(&self, x: f64, y: f64, w: f64, h: f64) -> (f64, f64) {
        let Some(b @ (x0, y0, x1, y1)) = self.bounds(x, y, w, h) else { return (0., 0.) };
        let Some(bg) = self.most_common_rgb(b) else { return (0., 0.) };
        let (mut l, mut r, mut t, mut b) = (usize::MAX, 0, usize::MAX, 0);
        for y in y0..y1 {
            for x in x0..x1 {
                if differs(self.at(x, y), bg, 40) {
                    (l, r, t, b) = (l.min(x), r.max(x + 1), t.min(y), b.max(y + 1));
                }
            }
        }
        if r == 0 { (0., 0.) } else { ((r - l) as f64 / w, (b - t) as f64 / h) }
    }
}

fn differs(a: &[u8], b: &[u8], tolerance: u8) -> bool {
    a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > tolerance)
}

pub fn missing_words(img: &Image, origin: (f64, f64), scale: f64, words: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for w in words.as_array().into_iter().flatten() {
        let text = w[0].as_str().unwrap_or("");
        let punctuation_only = !text.chars().any(char::is_alphanumeric);
        if punctuation_only {
            continue;
        }
        let n = |i: usize| w[i].as_f64().unwrap_or(0.);
        let (x, y) = ((n(1) - origin.0) * scale, (n(2) - origin.1) * scale);
        let (wide, tall) = img.ink(x, y, n(3) * scale, n(4) * scale);
        if wide < 0.6 && !(text.chars().count() <= 2 && wide > 0.15) || tall < 0.2 {
            out.push(text.to_owned());
        }
    }
    out
}

pub fn busy_background(img: &Image, origin: (f64, f64), words: &Value) -> bool {
    words.as_array().into_iter().flatten().any(|w| {
        let n = |i: usize| w[i].as_f64().unwrap_or(0.);
        img.busy(n(1) - origin.0, n(2) - origin.1, n(3), n(4))
    })
}

pub fn compare(want: &Image, got: &Image) -> (Value, Option<Image>) {
    if (want.width, want.height) != (got.width, got.height) {
        return (json!({"size": [want.width, want.height], "now": [got.width, got.height], "changed": 1.0}), None);
    }
    let (mut n, mut l, mut t, mut r, mut b) = (0usize, usize::MAX, usize::MAX, 0, 0);
    let mut rgb = Vec::with_capacity(got.rgb.len());
    for (i, (a, c)) in want.rgb.as_chunks::<3>().0.iter().zip(got.rgb.as_chunks::<3>().0).enumerate() {
        if differs(a, c, 16) {
            let (x, y) = (i % got.width, i / got.width);
            (n, l, t, r, b) = (n + 1, l.min(x), t.min(y), r.max(x + 1), b.max(y + 1));
            let changed_red = [230, 0, 0];
            rgb.extend(changed_red);
        } else {
            rgb.extend(c.iter().map(|v| 191 + v / 4));
        }
    }
    if n == 0 {
        return (json!({"changed": 0.0}), None);
    }
    let share = n as f64 / (got.width * got.height) as f64;
    (
        json!({"changed": share, "pixels": n, "box": [l, t, r - l, b - t]}),
        Some(Image { width: got.width, height: got.height, rgb }),
    )
}

pub fn from_base64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes().take_while(|c| *c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(ink: impl Fn(usize, usize) -> bool) -> Image {
        let rgb = (0..40 * 20).flat_map(|i| if ink(i % 40, i / 40) { [0; 3] } else { [255; 3] }).collect();
        Image { width: 40, height: 20, rgb }
    }

    #[test]
    fn a_word_needs_ink_across_its_box() {
        let words = json!([["saved", 0, 0, 40, 20]]);
        let striped = |x: usize, y: usize| (5..15).contains(&y) && x.is_multiple_of(3);
        assert!(missing_words(&page(striped), (0., 0.), 1., &words).is_empty());
        assert_eq!(missing_words(&page(|_, _| false), (0., 0.), 1., &words), ["saved"]);
        assert_eq!(missing_words(&page(|x, y| striped(x, y) && x < 15), (0., 0.), 1., &words), ["saved"]);
        assert_eq!(missing_words(&page(|x, y| striped(x, y) && y < 7), (0., 0.), 1., &words), ["saved"]);
    }

    #[test]
    fn png_round_trip_and_diff_box() {
        let a = page(|x, _| x < 10);
        let b = Image::decode(&page(|x, y| x < 10 || (x, y) == (20, 3)).encode().unwrap()).unwrap();
        let (info, diff) = compare(&a, &b);
        assert_eq!((info["pixels"].as_u64(), &info["box"]), (Some(1), &json!([20, 3, 1, 1])));
        assert!(diff.is_some() && compare(&a, &a).1.is_none());
        assert_eq!(from_base64("c2F2ZWQ=").unwrap(), b"saved");
    }
}
