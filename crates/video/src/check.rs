//! Proof that an encoder does what it says. The encoders for AMD's cards were written
//! without one to run them on, and what they talk to differs from driver to driver, so
//! each is made to encode a few moving pictures in every way the stream will use it, and
//! our own decoder has to get the same pictures back, before it is given a real one.

// Without `codec` there is no decoder to check with: it is then only being type-checked.
#![cfg_attr(not(feature = "codec"), allow(dead_code))]

use anyhow::{bail, Result};

use crate::{convert::Planes, encoded::Card};

/// The size of the pictures tried: small, and not a whole number of blocks high, so that
/// what is cut off the bottom is tried as well.
pub const SIZE: (usize, usize) = (640, 360);
const STEP: u64 = 16_667;
/// How many pictures, which one asks for a key frame, and from which on results are
/// collected a picture late.
const PICTURES: usize = 14;
const KEY_AT: usize = 4;
const OVERLAP_FROM: usize = 7;
/// How far a decoded picture may be from the one sent, on average, in levels of 255.
/// Wrong planes, sizes or headers come out many times this.
const CLOSE: f64 = 10.0;

/// How long an encoder gets to show what it can do.
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(10);

/// Makes an encoder with `make` and says what is wrong with it, if anything. On a thread
/// of its own, so that code never run before can hang or panic without taking the
/// program with it: either counts as a failure.
pub fn problem<E: Card + 'static>(make: fn(usize, usize, u32) -> Result<E>) -> Option<String> {
    let (answer, result) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let tried = make(SIZE.0, SIZE.1, 60).and_then(|mut encoder| proves(&mut encoder));
        let _ = answer.send(tried.err().map(|err| format!("{err:#}")));
    });
    result
        .recv_timeout(PATIENCE)
        .unwrap_or_else(|_| Some("the encoder did not get through its check".into()))
}

/// Something that moves over something that does not.
fn picture(step: usize) -> Planes {
    let (w, h) = SIZE;
    let mut planes = Planes {
        width: w,
        height: h,
        y: vec![0; w * h],
        u: vec![0; w * h / 4],
        v: vec![0; w * h / 4],
    };
    for (i, y) in planes.y.iter_mut().enumerate() {
        let (x, row) = (i % w, i / w);
        let inside = (x + w - step * 6) % w < 80 && (60..140).contains(&row);
        *y = if inside { 210 } else { 40 + (x / 8) as u8 + (row / 4) as u8 };
    }
    for (i, (u, v)) in planes.u.iter_mut().zip(&mut planes.v).enumerate() {
        let (x, row) = (i % (w / 2), i / (w / 2));
        *u = 90 + (x / 8) as u8;
        *v = 110 + (row / 4) as u8;
    }
    planes
}

/// What is wrong with the encoder, if anything.
#[cfg(feature = "codec")]
pub(crate) fn proves(encoder: &mut dyn Card) -> Result<()> {
    use openh264::{decoder::Decoder, formats::YUVSource};

    let (w, h) = SIZE;
    let pictures: Vec<Planes> = (0..PICTURES).map(picture).collect();
    let mut decoder = Decoder::new()?;
    let mut shown = 0;
    let mut next = 0;
    for (index, sent) in pictures.iter().enumerate() {
        if index == OVERLAP_FROM {
            encoder.set_overlapped(true);
        }
        let Some(encoded) = encoder.encode(sent, index as u64 * STEP, index == KEY_AT)? else {
            if index == OVERLAP_FROM {
                continue;
            }
            bail!("picture {index} was left out");
        };
        // Every picture comes out, in order, with the time it went in with.
        if encoded.ts != next as u64 * STEP {
            bail!("picture {next} came out as {}", encoded.ts / STEP);
        }
        if encoded.key != (next == 0 || next == KEY_AT) {
            bail!("picture {next} is {}a key frame", if encoded.key { "" } else { "not " });
        }
        if !encoded.data.starts_with(&[0, 0, 0, 1]) && !encoded.data.starts_with(&[0, 0, 1]) {
            bail!("picture {next} is not in the form expected");
        }
        let wanted = &pictures[next];
        next += 1;
        let Some(decoded) = decoder.decode(encoded.data)? else {
            continue;
        };
        if decoded.dimensions() != (w, h) {
            bail!("pictures come out {:?}", decoded.dimensions());
        }
        let off = |plane: &[u8], stride: usize, sent: &[u8], width: usize| {
            let mut error = 0u64;
            for (row, sent) in plane.chunks(stride).zip(sent.chunks(width)) {
                for (a, b) in row[..width].iter().zip(sent) {
                    error += (*a as i64 - *b as i64).unsigned_abs();
                }
            }
            error as f64 / sent.len() as f64
        };
        let (ys, us, vs) = decoded.strides();
        let worst = off(decoded.y(), ys, &wanted.y, w)
            .max(off(decoded.u(), us, &wanted.u, w / 2))
            .max(off(decoded.v(), vs, &wanted.v, w / 2));
        if worst > CLOSE {
            bail!("picture {} comes out wrong by {worst:.0}", next - 1);
        }
        shown += 1;
    }
    if shown < PICTURES - 4 {
        bail!("only {shown} of {PICTURES} pictures could be decoded");
    }
    Ok(())
}

/// Without a decoder to check with (a build that is only type-checked), it is taken on trust.
#[cfg(not(feature = "codec"))]
fn proves(encoder: &mut dyn Card) -> Result<()> {
    for index in 0..PICTURES {
        encoder.encode(&picture(index), index as u64 * STEP, index == KEY_AT)?;
    }
    bail!("nothing to check the encoder with")
}
