//! From the screen's pixels to what the encoder takes: BGRA to planar YUV 4:2:0 (BT.709,
//! limited range), scaled down when the screen is larger than what is sent.

/// The largest picture OpenH264 encodes.
const MAX_WIDTH: usize = 3840;
const MAX_HEIGHT: usize = 2160;

/// A picture as three planes: `y` at full size, `u` and `v` at half size each way.
#[derive(Default)]
pub struct Planes {
    pub width: usize,
    pub height: usize,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

impl Planes {
    fn resize(&mut self, width: usize, height: usize) {
        self.width = width;
        self.height = height;
        self.y.resize(width * height, 0);
        self.u.resize(width * height / 4, 0);
        self.v.resize(width * height / 4, 0);
    }
}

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

/// Keeps its buffers from one frame to the next.
pub struct Converter {
    full: Planes,
    halved: Planes,
    out: Planes,
    threads: usize,
}

impl Converter {
    pub fn new(threads: usize) -> Self {
        Self {
            full: Planes::default(),
            halved: Planes::default(),
            out: Planes::default(),
            threads: threads.max(1),
        }
    }

    /// Converts one frame of `width` by `height` pixels, four bytes each in the order blue,
    /// green, red, unused, in rows `stride` bytes apart.
    pub fn convert(&mut self, bgra: &[u8], stride: usize, width: usize, height: usize, max_height: usize) -> &Planes {
        let (width, height) = (width & !1, height & !1);
        assert!(stride >= width * 4 && bgra.len() >= stride * (height.max(1) - 1) + width * 4);
        let (out_w, out_h) = fit(width, height, max_height);
        if (out_w, out_h) == (width, height) {
            self.out.resize(width, height);
            to_planes(bgra, stride, &mut self.out, self.threads);
            return &self.out;
        }
        self.full.resize(width, height);
        to_planes(bgra, stride, &mut self.full, self.threads);
        // Halving first, as often as it can be, is both quicker and cleaner than taking
        // two pixels in each direction out of many.
        let mut from = &mut self.full;
        let mut spare = &mut self.halved;
        while from.height >= out_h * 2 && from.width >= out_w * 2 && from.width.is_multiple_of(4) && from.height.is_multiple_of(4) {
            spare.resize(from.width / 2, from.height / 2);
            halve(&from.y, from.width, &mut spare.y);
            halve(&from.u, from.width / 2, &mut spare.u);
            halve(&from.v, from.width / 2, &mut spare.v);
            std::mem::swap(&mut from, &mut spare);
        }
        if (from.width, from.height) == (out_w, out_h) {
            std::mem::swap(&mut self.out, from);
            return &self.out;
        }
        self.out.resize(out_w, out_h);
        let (w, h, threads) = (from.width, from.height, self.threads);
        scale(&from.y, w, h, &mut self.out.y, out_w, out_h, threads);
        scale(&from.u, w / 2, h / 2, &mut self.out.u, out_w / 2, out_h / 2, threads);
        scale(&from.v, w / 2, h / 2, &mut self.out.v, out_w / 2, out_h / 2, threads);
        &self.out
    }
}

fn to_planes(bgra: &[u8], stride: usize, out: &mut Planes, threads: usize) {
    let (w, h) = (out.width, out.height);
    // In bands of whole pairs of rows, one band a thread.
    let pairs = (h / 2).div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        let bands = out
            .y
            .chunks_mut(pairs * 2 * w)
            .zip(out.u.chunks_mut(pairs * (w / 2)))
            .zip(out.v.chunks_mut(pairs * (w / 2)))
            .enumerate();
        for (band, ((y, u), v)) in bands {
            let first = band * pairs * 2;
            let mut work = move || {
                let rows = y.chunks_mut(2 * w).zip(u.chunks_mut(w / 2)).zip(v.chunks_mut(w / 2));
                for (pair, ((y, u), v)) in rows.enumerate() {
                    let top = &bgra[(first + pair * 2) * stride..][..w * 4];
                    let bottom = &bgra[(first + pair * 2 + 1) * stride..][..w * 4];
                    let (y_top, y_bottom) = y.split_at_mut(w);
                    luma(top, y_top);
                    luma(bottom, y_bottom);
                    chroma(top, bottom, u, v);
                }
            };
            if threads == 1 {
                work();
            } else {
                scope.spawn(work);
            }
        }
    });
}

fn luma(row: &[u8], out: &mut [u8]) {
    for (p, o) in row.chunks_exact(4).zip(out) {
        let (b, g, r) = (p[0] as u32, p[1] as u32, p[2] as u32);
        *o = ((47 * r + 157 * g + 16 * b + 128) >> 8) as u8 + 16;
    }
}

/// One `u` and one `v` for every two by two pixels, from their average.
fn chroma(top: &[u8], bottom: &[u8], u: &mut [u8], v: &mut [u8]) {
    let pairs = top.chunks_exact(8).zip(bottom.chunks_exact(8));
    for ((a, c), (u, v)) in pairs.zip(u.iter_mut().zip(v)) {
        let b = (a[0] as i32 + a[4] as i32 + c[0] as i32 + c[4] as i32 + 2) >> 2;
        let g = (a[1] as i32 + a[5] as i32 + c[1] as i32 + c[5] as i32 + 2) >> 2;
        let r = (a[2] as i32 + a[6] as i32 + c[2] as i32 + c[6] as i32 + 2) >> 2;
        *u = (((-25 * r - 87 * g + 112 * b + 128) >> 8) + 128) as u8;
        *v = (((112 * r - 102 * g - 10 * b + 128) >> 8) + 128) as u8;
    }
}

/// Half the size each way: every pixel the average of four.
fn halve(from: &[u8], width: usize, to: &mut [u8]) {
    for (pair, out) in from.chunks_exact(width * 2).zip(to.chunks_exact_mut(width / 2)) {
        let (top, bottom) = pair.split_at(width);
        for ((a, b), o) in top.chunks_exact(2).zip(bottom.chunks_exact(2)).zip(out) {
            *o = ((a[0] as u32 + a[1] as u32 + b[0] as u32 + b[1] as u32 + 2) >> 2) as u8;
        }
    }
}

/// Where an output pixel falls in the input along one side: the pixel before it, the one
/// after, and how far it is towards that one, out of 256.
fn taps(from: usize, to: usize) -> Vec<(u32, u32, u32)> {
    (0..to)
        .map(|i| {
            // The centre of output pixel `i`, in input pixels, times 256.
            let at = (((2 * i + 1) * from * 128) / to).saturating_sub(128);
            let first = (at >> 8).min(from - 1);
            (first as u32, (first + 1).min(from - 1) as u32, (at & 255) as u32)
        })
        .collect()
}

/// Bilinear: good for making a picture up to twice smaller.
fn scale(from: &[u8], w: usize, h: usize, to: &mut [u8], out_w: usize, out_h: usize, threads: usize) {
    let across = taps(w, out_w);
    let down = taps(h, out_h);
    let rows = out_h.div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        for (band, out) in to.chunks_mut(rows * out_w).enumerate() {
            let (across, down) = (&across, &down);
            let mut work = move || {
                for (row, out) in out.chunks_mut(out_w).enumerate() {
                    let (y0, y1, fy) = down[band * rows + row];
                    let top = &from[y0 as usize * w..][..w];
                    let bottom = &from[y1 as usize * w..][..w];
                    for (o, &(x0, x1, fx)) in out.iter_mut().zip(across) {
                        let (x0, x1) = (x0 as usize, x1 as usize);
                        let a = top[x0] as u32 * (256 - fx) + top[x1] as u32 * fx;
                        let b = bottom[x0] as u32 * (256 - fx) + bottom[x1] as u32 * fx;
                        *o = ((a * (256 - fy) + b * fy + 32768) >> 16) as u8;
                    }
                }
            };
            if threads == 1 {
                work();
            } else {
                scope.spawn(work);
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
                let planes = converter.convert(&solid(64, 36, bgr), 64 * 4, 64, 36, 1440);
                let near = |got: u8, want: i32| (got as i32 - want).abs() <= 2;
                assert!(planes.y.iter().all(|&p| near(p, y)), "y of {bgr:?}: {}", planes.y[0]);
                assert!(planes.u.iter().all(|&p| near(p, u)), "u of {bgr:?}: {}", planes.u[0]);
                assert!(planes.v.iter().all(|&p| near(p, v)), "v of {bgr:?}: {}", planes.v[0]);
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
        for (max, size) in [(270, (480, 270)), (180, (320, 180)), (134, (238, 134)), (90, (160, 90)), (66, (116, 66))] {
            let mut converter = Converter::new(2);
            let planes = converter.convert(&frame, stride, w, h, max);
            assert_eq!((planes.width, planes.height), size);
            assert_eq!(planes.y.len(), size.0 * size.1);
            assert_eq!(planes.u.len(), size.0 * size.1 / 4);
            for row in planes.y.chunks(size.0) {
                assert!(row[..size.0 / 2 - 2].iter().all(|&p| p == 16));
                assert!(row[size.0 / 2 + 2..].iter().all(|&p| p == 235));
            }
            assert!(planes.u.iter().chain(&planes.v).all(|&p| p == 128));
        }
    }
}
