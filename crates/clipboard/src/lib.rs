//! Clipboard sync. Each side watches its OS clipboard's change counter (cheap,
//! no read) and sends the new content when it changes; content received from
//! the other side is written locally and not echoed back.

use std::borrow::Cow;

use tablex_proto::ClipboardData;

#[derive(Debug, thiserror::Error)]
pub enum ClipboardError {
    #[error("clipboard: {0}")]
    Os(String),
    #[error("image: {0}")]
    Image(String),
}

/// Largest content synced (a PNG of a 4K screenshot is a few MB).
pub const MAX_BYTES: usize = 24 * 1024 * 1024;

/// Changes whenever anything (any app) writes to the clipboard.
pub fn change_count() -> u64 {
    #[cfg(target_os = "macos")]
    unsafe {
        use objc2::runtime::AnyObject;
        use objc2::{class, msg_send};
        let pb: *mut AnyObject = msg_send![class!(NSPasteboard), generalPasteboard];
        let n: isize = msg_send![pb, changeCount];
        return n as u64;
    }
    #[cfg(target_os = "windows")]
    return unsafe { ::windows::Win32::System::DataExchange::GetClipboardSequenceNumber() } as u64;
    #[allow(unreachable_code)]
    0
}

pub struct Clipboard {
    inner: arboard::Clipboard,
}

impl Clipboard {
    pub fn new() -> Result<Self, ClipboardError> {
        Ok(Self {
            inner: arboard::Clipboard::new().map_err(|e| ClipboardError::Os(e.to_string()))?,
        })
    }

    /// Current content (text preferred; images as PNG). `None` if empty,
    /// unsupported (files, rich formats only) or too large.
    pub fn read(&mut self) -> Option<ClipboardData> {
        if let Ok(text) = self.inner.get_text() {
            if !text.is_empty() && text.len() <= MAX_BYTES {
                return Some(ClipboardData::Text(text));
            }
        }
        let img = self.inner.get_image().ok()?;
        let png = encode_png(img.width as u32, img.height as u32, &img.bytes).ok()?;
        (png.len() <= MAX_BYTES).then_some(ClipboardData::Png(png))
    }

    pub fn write(&mut self, data: &ClipboardData) -> Result<(), ClipboardError> {
        let os = |e: arboard::Error| ClipboardError::Os(e.to_string());
        match data {
            ClipboardData::Text(t) => self.inner.set_text(t.clone()).map_err(os),
            ClipboardData::Png(png) => {
                let (width, height, rgba) = decode_png(png)?;
                self.inner
                    .set_image(arboard::ImageData {
                        width: width as usize,
                        height: height as usize,
                        bytes: Cow::Owned(rgba),
                    })
                    .map_err(os)
            }
        }
    }
}

pub fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, ClipboardError> {
    let err = |e: png::EncodingError| ClipboardError::Image(e.to_string());
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, width, height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    // Speed over size: this runs while the user waits to paste.
    enc.set_compression(png::Compression::Fast);
    let mut w = enc.write_header().map_err(err)?;
    w.write_image_data(rgba).map_err(err)?;
    w.finish().map_err(err)?;
    Ok(out)
}

/// PNG → (width, height, RGBA8). Dimensions are checked before allocating
/// (the PNG comes from the network).
pub fn decode_png(png_bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), ClipboardError> {
    let err = |e: png::DecodingError| ClipboardError::Image(e.to_string());
    let mut dec = png::Decoder::new(std::io::Cursor::new(png_bytes));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = dec.read_info().map_err(err)?;
    let (w, h) = (reader.info().width, reader.info().height);
    if w == 0 || h == 0 || w as u64 * h as u64 > 16384 * 16384 {
        return Err(ClipboardError::Image(format!("{w}x{h} is too large")));
    }
    let mut buf = vec![
        0u8;
        reader
            .output_buffer_size()
            .ok_or_else(|| ClipboardError::Image("size".into()))?
    ];
    let info = reader.next_frame(&mut buf).map_err(err)?;
    buf.truncate(info.buffer_size());
    let rgba = match (info.color_type, info.bit_depth) {
        (png::ColorType::Rgba, png::BitDepth::Eight) => buf,
        (png::ColorType::GrayscaleAlpha, png::BitDepth::Eight) => buf
            .chunks_exact(2)
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        (png::ColorType::Rgb, png::BitDepth::Eight) => buf
            .chunks_exact(3)
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        other => return Err(ClipboardError::Image(format!("unsupported PNG {other:?}"))),
    };
    Ok((w, h, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_round_trip() {
        let rgba: Vec<u8> = (0..4 * 7 * 3).map(|i| (i * 37) as u8).collect();
        let png = encode_png(7, 3, &rgba).unwrap();
        assert_eq!(decode_png(&png).unwrap(), (7, 3, rgba));
        assert!(decode_png(b"not a png").is_err());
    }
}
