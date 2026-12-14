//! The two forms a picture takes here, each only ever made through a constructor that
//! checks it, and the copies out of them into an encoder's memory. Every encoder that
//! writes through a pointer the driver gave it first makes a slice of exactly the bytes
//! it has been promised and then uses one of these: they cannot write outside it.

use crate::error::{Error, Result};

/// One picture of the screen as it is read: four bytes a pixel in the order blue, green,
/// red, unused, in rows `stride` bytes apart.
#[derive(Clone, Copy)]
pub struct Frame<'a> {
    data: &'a [u8],
    width: usize,
    height: usize,
    stride: usize,
}

impl<'a> Frame<'a> {
    /// Refuses a picture with no pixels, rows closer together than they are wide, or
    /// fewer bytes than its rows need (the last row need not be a whole stride).
    pub fn new(data: &'a [u8], width: usize, height: usize, stride: usize) -> Result<Self> {
        let needed = (|| {
            let row = width.checked_mul(4)?;
            if width == 0 || height == 0 || stride < row {
                return None;
            }
            stride.checked_mul(height - 1)?.checked_add(row)
        })();
        match needed {
            Some(needed) if data.len() >= needed => Ok(Self {
                data,
                width,
                height,
                stride,
            }),
            _ => Err(Error::capture(
                "the screen gave a picture that is not the size it says",
            )),
        }
    }

    pub fn data(&self) -> &'a [u8] {
        self.data
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn stride(&self) -> usize {
        self.stride
    }

    /// The pixels of row `y`, without whatever pads the row out to its stride.
    pub(crate) fn row(&self, y: usize) -> &'a [u8] {
        &self.data[y * self.stride..][..self.width * 4]
    }
}

/// A picture as three planes (YUV 4:2:0): `y` at full size, `u` and `v` at half size each
/// way. Both sides are even and at least 2, and each plane is exactly as long as that
/// makes it: what the encoders rely on when they copy out of one.
pub struct Planes {
    width: usize,
    height: usize,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl Planes {
    pub fn new(width: usize, height: usize, y: Vec<u8>, u: Vec<u8>, v: Vec<u8>) -> Result<Self> {
        let sized =
            width >= 2 && height >= 2 && width.is_multiple_of(2) && height.is_multiple_of(2);
        let full = width.checked_mul(height);
        if !sized
            || full != Some(y.len())
            || full.map(|n| n / 4) != Some(u.len())
            || u.len() != v.len()
        {
            return Err(Error::encoder(
                false,
                "a picture's planes are not the size it says",
            ));
        }
        Ok(Self {
            width,
            height,
            y,
            u,
            v,
        })
    }

    /// No picture yet: what a buffer is before `resize` first gives it a size. It is
    /// never handed to an encoder, which would refuse it for its size.
    pub(crate) fn empty() -> Self {
        Self {
            width: 0,
            height: 0,
            y: Vec::new(),
            u: Vec::new(),
            v: Vec::new(),
        }
    }

    /// Makes it a picture of this size (even, at least 2 each way), keeping its memory.
    pub(crate) fn resize(&mut self, width: usize, height: usize) {
        debug_assert!(
            width >= 2 && height >= 2 && width.is_multiple_of(2) && height.is_multiple_of(2)
        );
        self.width = width;
        self.height = height;
        self.y.resize(width * height, 0);
        self.u.resize(width * height / 4, 0);
        self.v.resize(width * height / 4, 0);
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn y(&self) -> &[u8] {
        &self.y
    }

    pub fn u(&self) -> &[u8] {
        &self.u
    }

    pub fn v(&self) -> &[u8] {
        &self.v
    }

    /// All three, to be written to. The lengths cannot be changed through this.
    pub(crate) fn planes_mut(&mut self) -> (&mut [u8], &mut [u8], &mut [u8]) {
        (&mut self.y, &mut self.u, &mut self.v)
    }

    /// Writes the picture as NV12 (the two colour planes woven into one) into a surface
    /// of `columns` by `rows` pixels, which may be larger than the picture: what lies
    /// beyond it repeats its edge, since that is encoded too and anything else there
    /// would cost bits. `luma` and `chroma` are the surface's two planes, with rows
    /// `luma_pitch` and `chroma_pitch` bytes apart.
    #[cfg_attr(not(feature = "card"), allow(dead_code))]
    pub(crate) fn write_nv12(
        &self,
        luma: &mut [u8],
        luma_pitch: usize,
        chroma: &mut [u8],
        chroma_pitch: usize,
        columns: usize,
        rows: usize,
    ) -> Result<()> {
        let (w, h) = (self.width, self.height);
        let room = |pitch: usize, rows: usize| {
            pitch
                .checked_mul(rows.checked_sub(1)?)?
                .checked_add(columns)
        };
        let fits = w >= 2
            && h >= 2
            && columns >= w
            && rows >= h
            && columns.is_multiple_of(2)
            && rows.is_multiple_of(2)
            && luma_pitch >= columns
            && chroma_pitch >= columns
            && room(luma_pitch, rows).is_some_and(|n| luma.len() >= n)
            && room(chroma_pitch, rows / 2).is_some_and(|n| chroma.len() >= n);
        if !fits {
            return Err(Error::encoder(
                true,
                "the graphics card wants its pictures in a form this cannot make",
            ));
        }
        for row in 0..rows {
            let from = &self.y[row.min(h - 1) * w..][..w];
            let to = &mut luma[row * luma_pitch..][..columns];
            to[..w].copy_from_slice(from);
            to[w..].fill(from[w - 1]);
        }
        for row in 0..rows / 2 {
            let at = row.min(h / 2 - 1) * (w / 2);
            let (u, v) = (&self.u[at..][..w / 2], &self.v[at..][..w / 2]);
            let to = &mut chroma[row * chroma_pitch..][..columns];
            for (i, pair) in to.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let x = i.min(w / 2 - 1);
                pair[0] = u[x];
                pair[1] = v[x];
            }
        }
        Ok(())
    }

    /// How many bytes `write_i420` writes into at this pitch, if that can be said.
    #[cfg_attr(not(feature = "card"), allow(dead_code))]
    pub(crate) fn i420_len(&self, pitch: usize) -> Option<usize> {
        let (w, h) = (self.width, self.height);
        if w < 2 || h < 2 || pitch < w {
            return None;
        }
        let half = pitch.div_ceil(2);
        pitch
            .checked_mul(h)?
            .checked_add(half.checked_mul(h / 2)?)?
            .checked_add(half.checked_mul(h / 2 - 1)?)?
            .checked_add(w / 2)
    }

    /// Writes the three planes one after the other, each row `pitch` apart (half that,
    /// rounded up, for the two of colour): the layout NVIDIA's encoder calls IYUV. `to`
    /// has to be at least `i420_len(pitch)` long.
    #[cfg_attr(not(feature = "card"), allow(dead_code))]
    pub(crate) fn write_i420(&self, to: &mut [u8], pitch: usize) -> Result<()> {
        let (w, h) = (self.width, self.height);
        if self.i420_len(pitch).is_none_or(|needed| to.len() < needed) {
            return Err(Error::encoder(
                true,
                "the graphics card gave no room for the picture",
            ));
        }
        let half = pitch.div_ceil(2);
        let planes = [
            (&self.y, w, pitch, 0),
            (&self.u, w / 2, half, pitch * h),
            (&self.v, w / 2, half, pitch * h + half * (h / 2)),
        ];
        for (plane, width, pitch, offset) in planes {
            for (row, line) in plane.chunks_exact(width).enumerate() {
                to[offset + row * pitch..][..width].copy_from_slice(line);
            }
        }
        Ok(())
    }
}

/// Copies `rows` rows of `width` bytes from rows `from_stride` apart to rows `to_pitch`
/// apart. Refuses, writing nothing, unless both sides hold that many.
#[cfg_attr(not(feature = "card"), allow(dead_code))]
pub(crate) fn copy_rows(
    from: &[u8],
    from_stride: usize,
    to: &mut [u8],
    to_pitch: usize,
    width: usize,
    rows: usize,
) -> Result<()> {
    let room = |pitch: usize| pitch.checked_mul(rows.checked_sub(1)?)?.checked_add(width);
    let fits = from_stride >= width
        && to_pitch >= width
        && room(from_stride).is_some_and(|n| from.len() >= n)
        && room(to_pitch).is_some_and(|n| to.len() >= n);
    if !fits {
        return Err(Error::encoder(
            true,
            "the graphics card gave no room for the picture",
        ));
    }
    for row in 0..rows {
        to[row * to_pitch..][..width].copy_from_slice(&from[row * from_stride..][..width]);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture whose every sample says where it is.
    fn numbered(width: usize, height: usize) -> Planes {
        let y = (0..width * height).map(|i| (i % 251) as u8).collect();
        let u = (0..width * height / 4).map(|i| (i % 127) as u8).collect();
        let v = (0..width * height / 4)
            .map(|i| 128 + (i % 127) as u8)
            .collect();
        Planes::new(width, height, y, u, v).unwrap()
    }

    #[test]
    fn a_frame_has_to_hold_what_it_says() {
        let data = vec![0u8; 4 * 3 * 2];
        assert!(Frame::new(&data, 3, 2, 12).is_ok());
        // The last row may stop where its pixels do.
        assert!(Frame::new(&data[..23], 3, 2, 12).is_err());
        assert!(Frame::new(&[0u8; 16 + 12], 3, 2, 16).is_ok());
        assert!(
            Frame::new(&data, 3, 2, 8).is_err(),
            "rows narrower than the picture"
        );
        assert!(Frame::new(&data, 3, 3, 12).is_err(), "too few rows");
        assert!(Frame::new(&data, 0, 2, 12).is_err());
        assert!(Frame::new(&data, 3, 0, 12).is_err());
        assert!(
            Frame::new(&data, usize::MAX / 2, 2, usize::MAX).is_err(),
            "sizes that overflow"
        );
    }

    #[test]
    fn planes_have_to_be_the_size_they_say() {
        let plane = |n: usize| vec![0u8; n];
        assert!(Planes::new(4, 2, plane(8), plane(2), plane(2)).is_ok());
        assert!(
            Planes::new(4, 2, plane(9), plane(2), plane(2)).is_err(),
            "y too long"
        );
        assert!(
            Planes::new(4, 2, plane(8), plane(3), plane(2)).is_err(),
            "u too long"
        );
        assert!(
            Planes::new(4, 2, plane(8), plane(2), plane(1)).is_err(),
            "v too short"
        );
        assert!(
            Planes::new(3, 2, plane(6), plane(1), plane(1)).is_err(),
            "odd width"
        );
        assert!(
            Planes::new(4, 0, plane(0), plane(0), plane(0)).is_err(),
            "no rows"
        );
        assert!(
            Planes::new(usize::MAX - 1, 4, plane(8), plane(2), plane(2)).is_err(),
            "overflow"
        );
    }

    #[test]
    fn nv12_goes_where_the_pitches_say_and_no_further() {
        let picture = numbered(6, 4);
        // A surface of 8 by 8 with rows 11 and 13 apart, inside buffers with a guard
        // after them that must stay as it was.
        let (columns, rows, lp, cp) = (8, 8, 11, 13);
        let mut luma = vec![0xEE; lp * (rows - 1) + columns + 5];
        let mut chroma = vec![0xEE; cp * (rows / 2 - 1) + columns + 5];
        picture
            .write_nv12(&mut luma, lp, &mut chroma, cp, columns, rows)
            .unwrap();
        for row in 0..rows {
            let line = &luma[row * lp..][..columns];
            let from = &picture.y()[row.min(3) * 6..][..6];
            assert_eq!(&line[..6], from, "row {row}");
            assert_eq!(&line[6..], &[from[5]; 2], "the edge repeats on row {row}");
            if row + 1 < rows {
                assert!(
                    luma[row * lp + columns..(row + 1) * lp]
                        .iter()
                        .all(|&b| b == 0xEE),
                    "padding of row {row}"
                );
            }
        }
        for row in 0..rows / 2 {
            let line = &chroma[row * cp..][..columns];
            let at = row.min(1) * 3;
            for x in 0..columns / 2 {
                assert_eq!(line[x * 2], picture.u()[at + x.min(2)], "u at {x},{row}");
                assert_eq!(
                    line[x * 2 + 1],
                    picture.v()[at + x.min(2)],
                    "v at {x},{row}"
                );
            }
        }
        assert!(luma[lp * (rows - 1) + columns..].iter().all(|&b| b == 0xEE));
        assert!(chroma[cp * (rows / 2 - 1) + columns..]
            .iter()
            .all(|&b| b == 0xEE));
    }

    #[test]
    fn nv12_refuses_a_surface_too_small() {
        let picture = numbered(6, 4);
        let (mut luma, mut chroma) = (vec![0u8; 6 * 4], vec![0u8; 6 * 2]);
        picture
            .write_nv12(&mut luma, 6, &mut chroma, 6, 6, 4)
            .unwrap();
        // One byte short, a pitch narrower than a row, fewer columns than the picture.
        assert!(picture
            .write_nv12(&mut luma[..23], 6, &mut chroma, 6, 6, 4)
            .is_err());
        assert!(picture
            .write_nv12(&mut luma, 6, &mut chroma[..11], 6, 6, 4)
            .is_err());
        assert!(picture
            .write_nv12(&mut luma, 5, &mut chroma, 6, 6, 4)
            .is_err());
        assert!(picture
            .write_nv12(&mut luma, 6, &mut chroma, 6, 4, 4)
            .is_err());
        assert!(picture
            .write_nv12(&mut luma, 6, &mut chroma, 6, 6, 2)
            .is_err());
        assert!(picture
            .write_nv12(&mut luma, usize::MAX, &mut chroma, 6, 6, 4)
            .is_err());
    }

    #[test]
    fn i420_goes_where_the_pitch_says() {
        let picture = numbered(6, 4);
        let pitch = 10;
        let needed = picture.i420_len(pitch).unwrap();
        let mut to = vec![0xEE; needed + 3];
        picture.write_i420(&mut to, pitch).unwrap();
        for row in 0..4 {
            assert_eq!(&to[row * pitch..][..6], &picture.y()[row * 6..][..6]);
        }
        for row in 0..2 {
            assert_eq!(&to[40 + row * 5..][..3], &picture.u()[row * 3..][..3]);
            assert_eq!(&to[50 + row * 5..][..3], &picture.v()[row * 3..][..3]);
        }
        assert!(to[needed..].iter().all(|&b| b == 0xEE));
        assert!(picture.write_i420(&mut to[..needed - 1], pitch).is_err());
        assert!(picture.write_i420(&mut to, 5).is_err());
    }

    #[test]
    fn rows_are_copied_within_bounds() {
        let from: Vec<u8> = (0..30).collect();
        let mut to = vec![0xEE; 7 * 2 + 4 + 2];
        copy_rows(&from, 10, &mut to, 7, 4, 3).unwrap();
        assert_eq!(&to[..4], &[0, 1, 2, 3]);
        assert_eq!(&to[7..11], &[10, 11, 12, 13]);
        assert_eq!(&to[14..18], &[20, 21, 22, 23]);
        assert!(to[18..].iter().all(|&b| b == 0xEE));
        assert!(copy_rows(&from, 10, &mut to[..17], 7, 4, 3).is_err());
        assert!(copy_rows(&from[..23], 10, &mut to, 7, 4, 3).is_err());
        assert!(copy_rows(&from, 3, &mut to, 7, 4, 3).is_err());
    }
}
