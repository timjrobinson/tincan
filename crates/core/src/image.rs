//! Reading what an image file is from its first bytes, without decoding it. Everything
//! here is fed by peers.

use base64::{engine::general_purpose::STANDARD as BASE64, Engine};

use crate::event::{MAX_THUMB_BYTES, MAX_THUMB_EDGE};

/// The image formats the app shows. Decided from the bytes, never from what a peer claims.
pub fn image_mime(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if data.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if data.len() > 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// The width and height an image file says it has, read from its header without decoding it.
/// `None` if the header cannot be made sense of.
pub fn image_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    let be16 = |at: usize| Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?) as u32);
    let le16 = |at: usize| Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?) as u32);
    let le24 = |at: usize| {
        let b = data.get(at..at + 3)?;
        Some(u32::from_le_bytes([b[0], b[1], b[2], 0]))
    };
    match image_mime(data)? {
        "image/png" => {
            if data.get(12..16)? != b"IHDR" {
                return None;
            }
            let w = u32::from_be_bytes(data.get(16..20)?.try_into().ok()?);
            let h = u32::from_be_bytes(data.get(20..24)?.try_into().ok()?);
            Some((w, h))
        }
        "image/gif" => Some((le16(6)?, le16(8)?)),
        "image/jpeg" => {
            // Walk the segments to the frame header, which is where the size is.
            let mut at = 2;
            loop {
                if *data.get(at)? != 0xff {
                    return None;
                }
                let marker = *data.get(at + 1)?;
                match marker {
                    // Padding, and markers that stand alone.
                    0xff => at += 1,
                    0x01 | 0xd0..=0xd8 => at += 2,
                    0xc0..=0xcf if !matches!(marker, 0xc4 | 0xc8 | 0xcc) => {
                        return Some((be16(at + 7)?, be16(at + 5)?));
                    }
                    // The picture data starts: there was no frame header before it.
                    0xd9 | 0xda => return None,
                    _ => at += 2 + be16(at + 2)? as usize,
                }
            }
        }
        "image/webp" => match data.get(12..16)? {
            b"VP8X" => Some((le24(24)? + 1, le24(27)? + 1)),
            b"VP8 " => {
                if data.get(23..26)? != [0x9d, 0x01, 0x2a] {
                    return None;
                }
                Some((le16(26)? & 0x3fff, le16(28)? & 0x3fff))
            }
            b"VP8L" => {
                if *data.get(20)? != 0x2f {
                    return None;
                }
                let bits = u32::from_le_bytes(data.get(21..25)?.try_into().ok()?);
                Some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
            }
            _ => None,
        },
        _ => None,
    }
}

/// Whether an image is small enough, in pixels, to be decoded safely.
pub fn image_fits(data: &[u8], max_edge: u32, max_pixels: u64) -> bool {
    image_dimensions(data).is_some_and(|(w, h)| {
        w >= 1 && h >= 1 && w <= max_edge && h <= max_edge && w as u64 * h as u64 <= max_pixels
    })
}

/// A preview as the interface takes it, or nothing if it is not a small image.
pub fn thumb_url(thumb: &[u8]) -> Option<String> {
    if thumb.is_empty() || thumb.len() > MAX_THUMB_BYTES {
        return None;
    }
    let edge = MAX_THUMB_EDGE;
    if !image_fits(thumb, edge, edge as u64 * edge as u64) {
        return None;
    }
    Some(format!(
        "data:{};base64,{}",
        image_mime(thumb)?,
        BASE64.encode(thumb)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::MAX_IMAGE_PIXELS;

    #[test]
    fn image_sizes_are_read_from_headers() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend_from_slice(&[0, 0, 2, 128, 0, 0, 1, 224]);
        assert_eq!(image_dimensions(&png), Some((640, 480)));
        assert_eq!(image_dimensions(&png[..20]), None);

        let gif = b"GIF89a\x40\x01\xf0\x00rest";
        assert_eq!(image_dimensions(gif), Some((320, 240)));

        // An application segment, then a baseline frame header.
        let jpeg = [
            0xff, 0xd8, 0xff, 0xe0, 0, 4, 1, 2, 0xff, 0xc0, 0, 11, 8, 0x01, 0xe0, 0x02, 0x80, 3,
        ];
        assert_eq!(image_dimensions(&jpeg), Some((640, 480)));
        // Picture data with no frame header before it.
        assert_eq!(image_dimensions(&[0xff, 0xd8, 0xff, 0xda, 0, 2]), None);

        let mut webp = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0".to_vec();
        webp.extend_from_slice(&[0x7f, 0x02, 0, 0xdf, 0x01, 0]);
        assert_eq!(image_dimensions(&webp), Some((640, 480)));

        assert!(image_fits(&png, u32::MAX, MAX_IMAGE_PIXELS));
        assert!(!image_fits(&png, 256, MAX_IMAGE_PIXELS));
        assert!(thumb_url(&png).is_none());
    }
}
