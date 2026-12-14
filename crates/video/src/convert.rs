//! From the screen's pixels to what the encoder takes: BGRA to planar YUV 4:2:0 (BT.709,
//! limited range), scaled down when the screen is larger than what is sent. The work is
//! done in bands, on a few threads that are kept from one picture to the next (`pool`).

use std::sync::Mutex;

use crate::{
    error::{Error, Result},
    picture::{Frame, Planes},
    pool::Pool,
};

/// The largest picture OpenH264 encodes.
const MAX_WIDTH: usize = 3840;
const MAX_HEIGHT: usize = 2160;

/// The size a screen of `width` by `height` is sent at when pictures may be `max_height`
/// tall at most: the same shape, never larger, both sides even.
pub fn fit(width: usize, height: usize, max_height: usize) -> (usize, usize) {
    let (width, height) = (width & !1, height & !1);
    let max_height = max_height.clamp(2, MAX_HEIGHT);
    let (mut w, mut h) = (width, height);
    if h > max_height {
        w = (width * max_height + height / 2) / height;
        h = max_height;
    }
    if w > MAX_WIDTH {
        h = (h * MAX_WIDTH + w / 2) / w;
        w = MAX_WIDTH;
    }
    ((w & !1).max(2), (h & !1).max(2))
}

/// Keeps its buffers, and its threads, from one frame to the next.
pub struct Converter {
    full: Planes,
    halved: Planes,
    out: Planes,
    pool: Pool,
}

impl Converter {
    /// `threads` is how many parts a picture is worked on in at once.
    pub fn new(threads: usize) -> Self {
        Self {
            full: Planes::empty(),
            halved: Planes::empty(),
            out: Planes::empty(),
            pool: Pool::new(threads.clamp(1, 16)),
        }
    }

    /// Converts one picture of the screen, scaled down to `max_height` lines if it has
    /// more. An odd last row or column is left off. Refuses a picture with fewer than
    /// two rows or columns: there is nothing of it to send.
    pub fn convert(&mut self, frame: &Frame, max_height: usize) -> Result<&Planes> {
        let (width, height) = (frame.width() & !1, frame.height() & !1);
        if width < 2 || height < 2 {
            return Err(Error::capture("the screen is too small to show"));
        }
        let (out_w, out_h) = fit(width, height, max_height);
        if (out_w, out_h) == (width, height) {
            self.out.resize(width, height);
            to_planes(frame, &mut self.out, &self.pool);
            return Ok(&self.out);
        }
        self.full.resize(width, height);
        to_planes(frame, &mut self.full, &self.pool);
        // Halving first, as often as it can be, is both quicker and cleaner than taking
        // two pixels in each direction out of many.
        let mut from = &mut self.full;
        let mut spare = &mut self.halved;
        while from.height() >= out_h * 2
            && from.width() >= out_w * 2
            && from.width().is_multiple_of(4)
            && from.height().is_multiple_of(4)
        {
            let (w, h) = (from.width(), from.height());
            spare.resize(w / 2, h / 2);
            let (y, u, v) = spare.planes_mut();
            halve(from.y(), w, y, &self.pool);
            halve(from.u(), w / 2, u, &self.pool);
            halve(from.v(), w / 2, v, &self.pool);
            std::mem::swap(&mut from, &mut spare);
        }
        if (from.width(), from.height()) == (out_w, out_h) {
            std::mem::swap(&mut self.out, from);
            return Ok(&self.out);
        }
        self.out.resize(out_w, out_h);
        let (w, h) = (from.width(), from.height());
        let (y, u, v) = self.out.planes_mut();
        scale(from.y(), w, h, y, out_w, out_h, &self.pool);
        scale(from.u(), w / 2, h / 2, u, out_w / 2, out_h / 2, &self.pool);
        scale(from.v(), w / 2, h / 2, v, out_w / 2, out_h / 2, &self.pool);
        Ok(&self.out)
    }
}

/// Hands each part of the work to the pool. A part is only ever taken by one thread, so
/// the locks are never waited on: they are what lets a part be written to from there.
fn in_parts<T: Send>(pool: &Pool, parts: Vec<T>, work: impl Fn(usize, &mut T) + Sync) {
    let parts: Vec<Mutex<T>> = parts.into_iter().map(Mutex::new).collect();
    pool.run(parts.len(), &|index| {
        let mut part = parts[index].lock().unwrap_or_else(|e| e.into_inner());
        work(index, &mut part);
    });
}

fn to_planes(frame: &Frame, out: &mut Planes, pool: &Pool) {
    let (w, h) = (out.width(), out.height());
    // In bands of whole pairs of rows, one band a thread.
    let pairs = (h / 2).div_ceil(pool.threads()).max(1);
    let (y, u, v) = out.planes_mut();
    let bands = y
        .chunks_mut(pairs * 2 * w)
        .zip(u.chunks_mut(pairs * (w / 2)))
        .zip(v.chunks_mut(pairs * (w / 2)))
        .collect();
    in_parts(pool, bands, |band, ((y, u), v)| {
        let first = band * pairs * 2;
        let rows = y
            .chunks_mut(2 * w)
            .zip(u.chunks_mut(w / 2))
            .zip(v.chunks_mut(w / 2));
        for (pair, ((y, u), v)) in rows.enumerate() {
            let top = &frame.row(first + pair * 2)[..w * 4];
            let bottom = &frame.row(first + pair * 2 + 1)[..w * 4];
            let (y_top, y_bottom) = y.split_at_mut(w);
            luma(top, y_top);
            luma(bottom, y_bottom);
            chroma(top, bottom, u, v);
        }
    });
}

fn luma(row: &[u8], out: &mut [u8]) {
    for (p, o) in row.as_chunks::<4>().0.iter().zip(out) {
        let (b, g, r) = (p[0] as u32, p[1] as u32, p[2] as u32);
        *o = ((47 * r + 157 * g + 16 * b + 128) >> 8) as u8 + 16;
    }
}

/// One `u` and one `v` for every two by two pixels, from their average.
fn chroma(top: &[u8], bottom: &[u8], u: &mut [u8], v: &mut [u8]) {
    let pairs = top
        .as_chunks::<8>()
        .0
        .iter()
        .zip(bottom.as_chunks::<8>().0.iter());
    for ((a, c), (u, v)) in pairs.zip(u.iter_mut().zip(v)) {
        let b = (a[0] as i32 + a[4] as i32 + c[0] as i32 + c[4] as i32 + 2) >> 2;
        let g = (a[1] as i32 + a[5] as i32 + c[1] as i32 + c[5] as i32 + 2) >> 2;
        let r = (a[2] as i32 + a[6] as i32 + c[2] as i32 + c[6] as i32 + 2) >> 2;
        *u = (((-25 * r - 87 * g + 112 * b + 128) >> 8) + 128) as u8;
        *v = (((112 * r - 102 * g - 10 * b + 128) >> 8) + 128) as u8;
    }
}

/// Half the size each way: every pixel the average of four.
fn halve(from: &[u8], width: usize, to: &mut [u8], pool: &Pool) {
    let rows = (to.len() / (width / 2)).div_ceil(pool.threads()).max(1);
    let bands = to.chunks_mut(rows * (width / 2)).collect();
    in_parts(pool, bands, |band, to: &mut &mut [u8]| {
        let from = &from[band * rows * width * 2..];
        for (pair, out) in from
            .chunks_exact(width * 2)
            .zip(to.chunks_exact_mut(width / 2))
        {
            let (top, bottom) = pair.split_at(width);
            for ((a, b), o) in top
                .as_chunks::<2>()
                .0
                .iter()
                .zip(bottom.as_chunks::<2>().0.iter())
                .zip(out)
            {
                *o = ((a[0] as u32 + a[1] as u32 + b[0] as u32 + b[1] as u32 + 2) >> 2) as u8;
            }
        }
    });
}

/// Where an output pixel falls in the input along one side: the pixel before it, the one
/// after, and how far it is towards that one, out of 256.
fn taps(from: usize, to: usize) -> Vec<(u32, u32, u32)> {
    (0..to)
        .map(|i| {
            // The centre of output pixel `i`, in input pixels, times 256.
            let at = (((2 * i + 1) * from * 128) / to).saturating_sub(128);
            let first = (at >> 8).min(from - 1);
            (
                first as u32,
                (first + 1).min(from - 1) as u32,
                (at & 255) as u32,
            )
        })
        .collect()
}

/// Bilinear: good for making a picture up to twice smaller.
fn scale(from: &[u8], w: usize, h: usize, to: &mut [u8], out_w: usize, out_h: usize, pool: &Pool) {
    let across = taps(w, out_w);
    let down = taps(h, out_h);
    let rows = out_h.div_ceil(pool.threads()).max(1);
    let bands = to.chunks_mut(rows * out_w).collect();
    in_parts(pool, bands, |band, out: &mut &mut [u8]| {
        for (row, out) in out.chunks_mut(out_w).enumerate() {
            let (y0, y1, fy) = down[band * rows + row];
            let top = &from[y0 as usize * w..][..w];
            let bottom = &from[y1 as usize * w..][..w];
            for (o, &(x0, x1, fx)) in out.iter_mut().zip(&across) {
                let (x0, x1) = (x0 as usize, x1 as usize);
                let a = top[x0] as u32 * (256 - fx) + top[x1] as u32 * fx;
                let b = bottom[x0] as u32 * (256 - fx) + bottom[x1] as u32 * fx;
                *o = ((a * (256 - fy) + b * fy + 32768) >> 16) as u8;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(width: usize, height: usize, bgr: [u8; 3]) -> Vec<u8> {
        [bgr[0], bgr[1], bgr[2], 255].repeat(width * height)
    }

    #[test]
    fn fits_within_the_limit() {
        assert_eq!(fit(1920, 1080, 1440), (1920, 1080));
        assert_eq!(fit(3840, 2160, 1440), (2560, 1440));
        assert_eq!(fit(3840, 2160, 1080), (1920, 1080));
        assert_eq!(fit(3440, 1440, 1080), (2580, 1080));
        assert_eq!(fit(1367, 769, 1440), (1366, 768));
        // Nothing wider than the encoder takes.
        assert_eq!(fit(5120, 1440, 2160), (3840, 1080));
    }

    fn convert<'a>(
        converter: &'a mut Converter,
        data: &[u8],
        stride: usize,
        w: usize,
        h: usize,
        max: usize,
    ) -> &'a Planes {
        converter
            .convert(&Frame::new(data, w, h, stride).unwrap(), max)
            .unwrap()
    }

    #[test]
    fn colours_come_out_right() {
        // White, black, and the three primaries, against BT.709 limited range.
        let cases = [
            ([255, 255, 255], (235, 128, 128)),
            ([0, 0, 0], (16, 128, 128)),
            ([0, 0, 255], (63, 102, 240)),
            ([0, 255, 0], (173, 42, 26)),
            ([255, 0, 0], (32, 240, 118)),
        ];
        for threads in [1, 3] {
            let mut converter = Converter::new(threads);
            for (bgr, (y, u, v)) in cases {
                let planes = convert(&mut converter, &solid(64, 36, bgr), 64 * 4, 64, 36, 1440);
                let near = |got: u8, want: i32| (got as i32 - want).abs() <= 2;
                assert!(
                    planes.y().iter().all(|&p| near(p, y)),
                    "y of {bgr:?}: {}",
                    planes.y()[0]
                );
                assert!(
                    planes.u().iter().all(|&p| near(p, u)),
                    "u of {bgr:?}: {}",
                    planes.u()[0]
                );
                assert!(
                    planes.v().iter().all(|&p| near(p, v)),
                    "v of {bgr:?}: {}",
                    planes.v()[0]
                );
            }
        }
    }

    #[test]
    fn scales_down_keeping_the_picture() {
        // Left half black, right half white, with rows wider than the picture.
        let (w, h, stride) = (480, 270, 480 * 4 + 16);
        let mut frame = vec![0u8; stride * h];
        for row in frame.chunks_mut(stride) {
            row[w * 2..w * 4].fill(255);
        }
        for (max, size) in [
            (270, (480, 270)),
            (180, (320, 180)),
            (134, (238, 134)),
            (90, (160, 90)),
            (66, (116, 66)),
        ] {
            for threads in [1, 2, 4] {
                let mut converter = Converter::new(threads);
                let planes = convert(&mut converter, &frame, stride, w, h, max);
                assert_eq!((planes.width(), planes.height()), size);
                assert_eq!(planes.y().len(), size.0 * size.1);
                assert_eq!(planes.u().len(), size.0 * size.1 / 4);
                for row in planes.y().chunks(size.0) {
                    assert!(row[..size.0 / 2 - 2].iter().all(|&p| p == 16));
                    assert!(row[size.0 / 2 + 2..].iter().all(|&p| p == 235));
                }
                assert!(planes.u().iter().chain(planes.v()).all(|&p| p == 128));
            }
        }
    }

    /// A picture that differs in every row and column, in rows wider than the picture:
    /// a row or a stride taken wrongly shows, which flat colours would hide. Every size
    /// comes out the same however many threads did it.
    #[test]
    fn a_gradient_comes_out_where_it_went_in() {
        let (w, h, stride) = (96, 54, 96 * 4 + 12);
        let mut frame = vec![0xAAu8; stride * h];
        for (y, row) in frame.chunks_mut(stride).enumerate() {
            for (x, pixel) in row[..w * 4].as_chunks_mut::<4>().0.iter_mut().enumerate() {
                // Grey, brighter to the right and down.
                let grey = (x * 2 + y) as u8;
                pixel.copy_from_slice(&[grey, grey, grey, 255]);
            }
        }
        let mut one = Converter::new(1);
        let whole = convert(&mut one, &frame, stride, w, h, 1440);
        for y in 0..h {
            for x in 0..w {
                let grey = (x * 2 + y) as i32;
                let want = ((220 * grey + 128) >> 8) + 16;
                let got = whole.y()[y * w + x] as i32;
                assert!((got - want).abs() <= 1, "at {x},{y}: {got}, not {want}");
            }
        }
        assert!(whole.u().iter().chain(whole.v()).all(|&p| p == 128));
        for max in [54, 40, 27, 20] {
            let mut one = Converter::new(1);
            let alone = convert(&mut one, &frame, stride, w, h, max);
            let (y, u, v) = (alone.y().to_vec(), alone.u().to_vec(), alone.v().to_vec());
            for threads in [2, 3, 4] {
                let mut many = Converter::new(threads);
                let planes = convert(&mut many, &frame, stride, w, h, max);
                assert!(
                    planes.y() == y && planes.u() == u && planes.v() == v,
                    "{threads} threads at {max} lines"
                );
            }
            // Still brighter to the right and down.
            let (ow, oh) = (alone.width(), alone.height());
            assert!(y[ow - 1] > y[0] && y[(oh - 1) * ow] > y[0]);
        }
    }

    #[test]
    fn a_picture_too_small_is_refused_not_a_panic() {
        let mut converter = Converter::new(2);
        let data = vec![0u8; 64];
        for (w, h) in [(1, 1), (1, 4), (4, 1), (3, 1)] {
            let frame = Frame::new(&data, w, h, w * 4).unwrap();
            assert!(converter.convert(&frame, 1080).is_err(), "{w} by {h}");
        }
        // An odd row and column are left off.
        let frame = Frame::new(&data, 3, 3, 12).unwrap();
        let planes = converter.convert(&frame, 1080).unwrap();
        assert_eq!((planes.width(), planes.height()), (2, 2));
    }
}
