//! Screen capture as data (DESIGN 9.1, M3): displays, capture options, RGBA
//! images, the capture errors, and a pure-Rust PNG writer and reader.
//!
//! The live platform captures with ScreenCaptureKit (fm-ax-live
//! `capture.rs`, the only file allowed to name it) and encodes through
//! AppKit; FakePlatform answers scripted images and encodes with
//! [`encode_png`], an uncompressed PNG (zlib stored blocks), so no image
//! crate is needed anywhere (DECISIONS provisional "M3 and M4 build
//! packages" item 2).

use serde::{Deserialize, Serialize};

use crate::Rect;

/// One display, as the platform sees it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Display {
    /// The system's id for the display (the Mac: `CGDirectDisplayID`),
    /// shown to agents as `display:<id>`.
    pub id: u32,
    /// The display's frame in global top-left points: (0, 0) is the top-left
    /// of the main display, and a display left of or above it has negative
    /// coordinates.
    pub frame: Rect,
    /// Backing pixels per point (2 on a Retina display).
    pub scale: f64,
    /// The main display (the one with the menu bar).
    pub main: bool,
}

/// How to capture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CaptureOpts {
    /// Only this part of the window or display, in its own points ((0, 0)
    /// at its top-left). `None`: all of it.
    pub region: Option<Rect>,
    /// Image pixels per point of the captured area. The image is the area's
    /// size times this, rounded (at least 1 px each way).
    pub px_per_pt: f64,
    /// The longest image edge allowed, in pixels; a larger result is scaled
    /// down to it.
    pub max_long_edge: u32,
    /// Leave the mouse cursor out of the image.
    pub hide_cursor: bool,
}

impl CaptureOpts {
    /// The image size for an area of `w` x `h` points: rounded, at least
    /// 1 px, and the long edge never over [`CaptureOpts::max_long_edge`].
    pub fn image_size(&self, w: f64, h: f64) -> (u32, u32) {
        let mut iw = (w * self.px_per_pt).round().max(1.0);
        let mut ih = (h * self.px_per_pt).round().max(1.0);
        let cap = self.max_long_edge.max(1) as f64;
        let long = iw.max(ih);
        if long > cap {
            iw = (iw * cap / long).round().max(1.0);
            ih = (ih * cap / long).round().max(1.0);
        }
        (iw as u32, ih as u32)
    }
}

/// An image: `width` x `height` pixels, 4 bytes each (red, green, blue,
/// alpha), row by row from the top.
#[derive(Clone, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Image({}x{})", self.width, self.height)
    }
}

impl Image {
    /// An image of one colour.
    pub fn filled(width: u32, height: u32, rgba: [u8; 4]) -> Image {
        let n = width as usize * height as usize;
        let mut data = Vec::with_capacity(n * 4);
        for _ in 0..n {
            data.extend_from_slice(&rgba);
        }
        Image {
            width,
            height,
            rgba: data,
        }
    }

    /// The pixel at `x`, `y` (`None` outside the image).
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let i = (y as usize * self.width as usize + x as usize) * 4;
        Some([
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ])
    }

    /// Sets the pixel at `x`, `y`; outside the image nothing happens.
    pub fn set_pixel(&mut self, x: i64, y: i64, rgba: [u8; 4]) {
        if x < 0 || y < 0 || x >= self.width as i64 || y >= self.height as i64 {
            return;
        }
        let i = (y as usize * self.width as usize + x as usize) * 4;
        self.rgba[i..i + 4].copy_from_slice(&rgba);
    }

    /// The part `x`, `y`, `w`, `h` (in pixels, clipped to the image).
    pub fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> Image {
        let x0 = x.min(self.width);
        let y0 = y.min(self.height);
        let w = w.min(self.width - x0).max(1).min(self.width.max(1));
        let h = h.min(self.height - y0).max(1).min(self.height.max(1));
        let mut out = Image::filled(w, h, [0, 0, 0, 0]);
        for yy in 0..h {
            for xx in 0..w {
                if let Some(p) = self.pixel(x0 + xx, y0 + yy) {
                    out.set_pixel(xx as i64, yy as i64, p);
                }
            }
        }
        out
    }

    /// This image scaled to `w` x `h` by nearest neighbour (fakes and
    /// tests; the live capture is scaled by the system).
    pub fn resized(&self, w: u32, h: u32) -> Image {
        let w = w.max(1);
        let h = h.max(1);
        let mut out = Image::filled(w, h, [0, 0, 0, 0]);
        if self.width == 0 || self.height == 0 {
            return out;
        }
        for y in 0..h {
            let sy = (y as u64 * self.height as u64 / h as u64) as u32;
            for x in 0..w {
                let sx = (x as u64 * self.width as u64 / w as u64) as u32;
                if let Some(p) = self.pixel(sx, sy) {
                    out.set_pixel(x as i64, y as i64, p);
                }
            }
        }
        out
    }
}

/// Why a capture did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureErr {
    /// This platform cannot capture (the default).
    NotImplemented,
    /// Screen Recording is not granted (the silent preflight said no).
    NotAllowed,
    /// The window or display is not there (closed, on another Space,
    /// disconnected).
    NotFound,
    /// The system did not answer in time.
    Timeout,
    /// Any other failure, described.
    Failed(String),
}

impl std::fmt::Display for CaptureErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CaptureErr::NotImplemented => f.write_str("screen capture is not available"),
            CaptureErr::NotAllowed => f.write_str("Screen Recording is not granted"),
            CaptureErr::NotFound => f.write_str("the window or display could not be captured"),
            CaptureErr::Timeout => f.write_str("the capture did not finish in time"),
            CaptureErr::Failed(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for CaptureErr {}

/// An image file format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Encoding {
    Png,
    /// JPEG at this quality (1 to 100).
    Jpeg(u8),
}

impl Encoding {
    /// The MIME type of the format.
    pub fn mime(self) -> &'static str {
        match self {
            Encoding::Png => "image/png",
            Encoding::Jpeg(_) => "image/jpeg",
        }
    }

    /// The file extension, without a dot.
    pub fn extension(self) -> &'static str {
        match self {
            Encoding::Png => "png",
            Encoding::Jpeg(_) => "jpg",
        }
    }
}

/// The text of [`crate::Platform::encode`]'s default for JPEG.
pub const NO_JPEG: &str = "JPEG encoding is not available";

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &x in chunk {
            a += x as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// An uncompressed PNG of `img` (8-bit RGBA, zlib stored blocks, no
/// filtering). Larger than a compressed PNG but exact, dependency free and
/// readable by every decoder.
pub fn encode_png(img: &Image) -> Vec<u8> {
    let (w, h) = (img.width as usize, img.height as usize);
    let mut raw = Vec::with_capacity(h * (w * 4 + 1));
    for y in 0..h {
        raw.push(0); // filter: none
        raw.extend_from_slice(&img.rgba[y * w * 4..(y + 1) * w * 4]);
    }
    let mut z = vec![0x78, 0x01];
    let mut blocks = raw.chunks(65_535).peekable();
    if blocks.peek().is_none() {
        z.extend_from_slice(&[1, 0, 0, 0xFF, 0xFF]);
    }
    while let Some(b) = blocks.next() {
        let last = blocks.peek().is_none();
        z.push(u8::from(last));
        let len = b.len() as u16;
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&(!len).to_le_bytes());
        z.extend_from_slice(b);
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&img.width.to_be_bytes());
    ihdr.extend_from_slice(&img.height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut out = PNG_SIGNATURE.to_vec();
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

/// Reads a PNG that [`encode_png`] wrote (8-bit RGBA, stored blocks, no
/// filter), checking every CRC and the Adler checksum. `None` for anything
/// else. For tests and fakes; not a general decoder.
pub fn decode_png(bytes: &[u8]) -> Option<Image> {
    let rest = bytes.strip_prefix(&PNG_SIGNATURE[..])?;
    let mut i = 0;
    let (mut w, mut h) = (0u32, 0u32);
    let mut idat = Vec::new();
    while i + 8 <= rest.len() {
        let len = u32::from_be_bytes(rest[i..i + 4].try_into().ok()?) as usize;
        let kind = &rest[i + 4..i + 8];
        let data = rest.get(i + 8..i + 8 + len)?;
        let crc = u32::from_be_bytes(rest.get(i + 8 + len..i + 12 + len)?.try_into().ok()?);
        if crc32(&rest[i + 4..i + 8 + len]) != crc {
            return None;
        }
        match kind {
            b"IHDR" => {
                w = u32::from_be_bytes(data.get(0..4)?.try_into().ok()?);
                h = u32::from_be_bytes(data.get(4..8)?.try_into().ok()?);
                if data.get(8..13)? != [8, 6, 0, 0, 0] {
                    return None;
                }
            }
            b"IDAT" => idat.extend_from_slice(data),
            b"IEND" => break,
            _ => {}
        }
        i += 12 + len;
    }
    let mut j = 2;
    let mut raw = Vec::new();
    loop {
        let last = *idat.get(j)? & 1 == 1;
        if idat[j] >> 1 != 0 {
            return None;
        }
        let len = u16::from_le_bytes(idat.get(j + 1..j + 3)?.try_into().ok()?) as usize;
        raw.extend_from_slice(idat.get(j + 5..j + 5 + len)?);
        j += 5 + len;
        if last {
            break;
        }
    }
    let adler = u32::from_be_bytes(idat.get(j..j + 4)?.try_into().ok()?);
    if adler != adler32(&raw) {
        return None;
    }
    let row = w as usize * 4 + 1;
    if raw.len() != row * h as usize {
        return None;
    }
    let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
    for r in raw.chunks(row) {
        if r[0] != 0 {
            return None;
        }
        rgba.extend_from_slice(&r[1..]);
    }
    Some(Image {
        width: w,
        height: h,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_and_adler_match_known_values() {
        assert_eq!(crc32(b"IEND"), 0xAE42_6082);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    }

    #[test]
    fn image_size_rounds_and_caps() {
        let o = CaptureOpts {
            region: None,
            px_per_pt: 1.0,
            max_long_edge: 1568,
            hide_cursor: true,
        };
        assert_eq!(o.image_size(900.0, 700.0), (900, 700));
        assert_eq!(o.image_size(1800.0, 1100.0), (1568, 958));
        assert_eq!(o.image_size(0.2, 0.2), (1, 1));
    }
}
