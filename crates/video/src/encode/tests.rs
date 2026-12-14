//! The encoders there are on this computer, tried on real pictures against our own
//! decoder. The software one always; the graphics card's where it has one that works
//! (the tests pass saying so otherwise, as on CI).

use openh264::{decoder::Decoder, formats::YUVSource};

use super::*;
use crate::convert::Converter;

/// A picture with something in it that moves from frame to frame, in rows `stride`
/// bytes apart with rubbish between them.
fn picture(width: usize, height: usize, stride: usize, step: usize) -> Vec<u8> {
    let mut frame = vec![0xC3u8; stride * height];
    for (y, row) in frame.chunks_mut(stride).enumerate() {
        for (x, pixel) in row[..width * 4]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .enumerate()
        {
            let inside = (x + width - step * 4) % width < 64 && (40..104).contains(&y);
            let colour = if inside {
                [40, 200, 250]
            } else {
                [(x / 4) as u8, (y / 2) as u8, 90]
            };
            pixel[..3].copy_from_slice(&colour);
        }
    }
    frame
}

/// How far a decoded plane is from the one sent, on average, in levels of 255.
fn off(plane: &[u8], stride: usize, sent: &[u8], width: usize) -> f64 {
    let mut error = 0u64;
    for (row, sent) in plane.chunks(stride).zip(sent.chunks(width)) {
        for (a, b) in row[..width].iter().zip(sent) {
            error += (*a as i64 - *b as i64).unsigned_abs();
        }
    }
    error as f64 / sent.len() as f64
}

#[test]
fn what_is_encoded_decodes_to_the_same_picture() {
    let (w, h) = (640, 360);
    let mut encoders = vec![
        Encoder::software(w, h, 60, 1).unwrap(),
        Encoder::software(w, h, 60, 4).unwrap(),
    ];
    if hardware() {
        let encoder = Encoder::new(w, h, 60, 1).unwrap();
        // A card that was there a moment ago can be out of memory now (the other tests
        // are using it too): that is not what this test is about.
        if encoder.is_hardware() {
            encoders.push(encoder);
        } else {
            eprintln!("the card was passed over: {}", encoder.description());
        }
    } else {
        println!("no graphics card encoder here: only the software one was tried");
    }
    for mut encoder in encoders {
        let mut converter = Converter::new(2);
        let mut decoder = Decoder::new().unwrap();
        let mut keys = 0;
        let mut shown = 0;
        for step in 0..30 {
            let pixels = picture(w, h, w * 4, step);
            let planes = converter
                .convert(&Frame::new(&pixels, w, h, w * 4).unwrap(), 1440)
                .unwrap();
            // The first is a key frame without asking; another is asked for midway.
            let ts = step as u64 * 16_667;
            let Some(Encoded { key, ts: at, data }) =
                encoder.encode(planes, ts, step == 20).unwrap()
            else {
                continue;
            };
            assert_eq!(at, ts);
            assert_eq!(key, step == 0 || step == 20, "frame {step}");
            assert_eq!(&data[..4], &[0, 0, 0, 1], "not Annex B");
            assert_eq!(key, holds_key_frame(data), "frame {step}");
            keys += key as usize;
            let Some(decoded) = decoder.decode(data).unwrap() else {
                continue;
            };
            shown += 1;
            assert_eq!(decoded.dimensions(), (w, h));
            // Close to what went in: the luma of the picture as a whole, and the colour,
            // which would be wrong if the planes were misplaced.
            let (ys, us, vs) = decoded.strides();
            let mean = off(decoded.y(), ys, planes.y(), w);
            assert!(mean < 6.0, "frame {step} is off by {mean:.1} a pixel");
            let mean = off(decoded.u(), us, planes.u(), w / 2).max(off(
                decoded.v(),
                vs,
                planes.v(),
                w / 2,
            ));
            assert!(
                mean < 6.0,
                "frame {step} is off in colour by {mean:.1} a pixel"
            );
        }
        assert_eq!(keys, 2);
        assert!(shown >= 25, "only {shown} frames came out");
    }
}

/// The graphics card, given the screen as it is, has to make the colours `Converter`
/// would have: a flat green tells BT.709 from BT.601 by some thirty levels of luma.
#[test]
fn the_card_converts_colours_as_we_do() {
    let (w, h) = (640, 360);
    if !Encoder::new(w, h, 60, 1).unwrap().takes_bgra() {
        println!("no graphics card here that converts colours: nothing was tried");
        return;
    }
    for colour in [
        [0u8, 255, 0, 255],
        [255, 0, 0, 255],
        [30, 60, 220, 255],
        [255, 255, 255, 255],
    ] {
        let pixels: Vec<u8> = colour.iter().copied().cycle().take(w * h * 4).collect();
        let frame = Frame::new(&pixels, w, h, w * 4).unwrap();
        let mut converter = Converter::new(1);
        let planes = converter.convert(&frame, 1440).unwrap();
        let mut encoder = Encoder::new(w, h, 60, 1).unwrap();
        let mut decoder = Decoder::new().unwrap();
        let mut decoded = None;
        for step in 0..5 {
            let encoded = encoder
                .encode_bgra(frame, step * 16_667, false)
                .unwrap()
                .unwrap();
            if let Some(picture) = decoder.decode(encoded.data).unwrap() {
                let middle = |plane: &[u8], stride: usize, w: usize, h: usize| {
                    plane[stride * (h / 2) + w / 2] as i32
                };
                let (ys, us, vs) = picture.strides();
                decoded = Some([
                    middle(picture.y(), ys, w, h),
                    middle(picture.u(), us, w / 2, h / 2),
                    middle(picture.v(), vs, w / 2, h / 2),
                ]);
            }
        }
        let got = decoded.expect("nothing decoded");
        let want = [
            planes.y()[0] as i32,
            planes.u()[0] as i32,
            planes.v()[0] as i32,
        ];
        for (got, want) in got.iter().zip(want) {
            assert!(
                (got - want).abs() <= 3,
                "{colour:?} came out {got:?}, not {want:?}"
            );
        }
    }
}

/// The same, with a picture that differs in every row and column, in rows wider than
/// the picture and of an odd size: a pitch, a row or a column taken wrongly on the way
/// into the card shows, which a flat colour would hide.
#[test]
fn the_card_takes_the_screen_row_for_row() {
    let (w, h, stride) = (642, 363, 642 * 4 + 20);
    let size = (w & !1, h & !1);
    if !Encoder::new(size.0, size.1, 60, 1).unwrap().takes_bgra() {
        println!("no graphics card here that takes the screen as it is: nothing was tried");
        return;
    }
    let mut converter = Converter::new(2);
    let mut encoder = Encoder::new(size.0, size.1, 60, 1).unwrap();
    let mut decoder = Decoder::new().unwrap();
    let mut shown = 0;
    for step in 0..12 {
        let pixels = picture(w, h, stride, step);
        let frame = Frame::new(&pixels, w, h, stride).unwrap();
        let planes = converter.convert(&frame, 1440).unwrap();
        let encoded = encoder
            .encode_bgra(frame, step as u64 * 16_667, false)
            .unwrap()
            .unwrap();
        let Some(decoded) = decoder.decode(encoded.data).unwrap() else {
            continue;
        };
        shown += 1;
        assert_eq!(decoded.dimensions(), size);
        let (ys, us, vs) = decoded.strides();
        let mean = off(decoded.y(), ys, planes.y(), size.0);
        assert!(mean < 6.0, "frame {step} is off by {mean:.1} a pixel");
        let mean = off(decoded.u(), us, planes.u(), size.0 / 2).max(off(
            decoded.v(),
            vs,
            planes.v(),
            size.0 / 2,
        ));
        assert!(
            mean < 6.0,
            "frame {step} is off in colour by {mean:.1} a pixel"
        );
    }
    assert!(shown >= 10, "only {shown} frames came out");
}

/// Overlapped on the card itself, each call gives the picture before, with that
/// picture's own time and kind, nothing is lost or reordered, and the last comes out
/// when overlapping ends.
#[test]
fn overlapped_pictures_come_one_call_late_on_the_card() {
    if !hardware() {
        println!("no graphics card encoder here: nothing was tried");
        return;
    }
    let (w, h) = (640, 360);
    let mut converter = Converter::new(1);
    let mut encoder = Encoder::new(w, h, 60, 1).unwrap();
    assert!(encoder.set_overlapped(true).unwrap().is_none());
    let mut decoder = Decoder::new().unwrap();
    let mut shown = 0;
    for step in 0..30u64 {
        let pixels = picture(w, h, w * 4, step as usize);
        let planes = converter
            .convert(&Frame::new(&pixels, w, h, w * 4).unwrap(), 1440)
            .unwrap();
        let encoded = encoder.encode(planes, step * 1000, step == 10).unwrap();
        if step == 0 {
            assert!(encoded.is_none());
            continue;
        }
        let encoded = encoded.expect("nothing for the picture before");
        assert_eq!(encoded.ts, (step - 1) * 1000);
        assert_eq!(encoded.key, step == 1 || step == 11, "call {step}");
        shown += decoder.decode(encoded.data).unwrap().is_some() as usize;
    }
    let last = encoder
        .set_overlapped(false)
        .unwrap()
        .expect("the last picture");
    assert_eq!(last.ts, 29_000);
    shown += decoder.decode(last.data).unwrap().is_some() as usize;
    assert!(shown >= 28, "only {shown} decoded");
}
