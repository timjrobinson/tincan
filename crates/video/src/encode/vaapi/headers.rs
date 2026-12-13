//! The headers of an H.264 stream, written out bit by bit. A newer VA-API driver wants
//! them handed over ready made, and takes what it needs to know from them, so they have
//! to say exactly what the parameters given alongside say.

/// What the sequence, picture and slice headers are written from.
#[derive(Clone, Copy)]
pub struct Shape {
    /// `profile_idc`: 100 high, 77 main, 66 baseline.
    pub profile: u8,
    pub level: u8,
    /// The picture as sent, and as encoded: whole blocks of 16.
    pub width: usize,
    pub height: usize,
    pub blocks: (usize, usize),
    pub fps: u32,
}

/// Frame numbers are this many bits.
pub const FRAME_NUM_BITS: u32 = 16;
/// How long motion vectors may be, as a power of two, each way.
pub const MV_LENGTH: u32 = 15;

impl Shape {
    pub fn high(&self) -> bool {
        self.profile == 100
    }

    /// CABAC, which baseline does not have.
    pub fn arithmetic(&self) -> bool {
        self.profile != 66
    }

    /// What to cut off the right and the bottom, in the units the header counts in.
    pub fn crop(&self) -> (u32, u32) {
        (
            ((self.blocks.0 * 16 - self.width) / 2) as u32,
            ((self.blocks.1 * 16 - self.height) / 2) as u32,
        )
    }

    /// The sequence and picture parameter sets, one after the other.
    pub fn parameter_sets(&self) -> Vec<u8> {
        let mut out = self.sequence();
        out.extend(self.picture());
        out
    }

    fn sequence(&self) -> Vec<u8> {
        let mut bits = Bits::default();
        bits.put(self.profile as u32, 8);
        // Baseline here is constrained baseline, which a main profile decoder also reads.
        bits.put(if self.profile == 66 { 0b1100_0000 } else { 0 }, 8);
        bits.put(self.level as u32, 8);
        bits.ue(0); // seq_parameter_set_id
        if self.high() {
            bits.ue(1); // chroma_format_idc: 4:2:0
            bits.ue(0); // bit_depth_luma_minus8
            bits.ue(0); // bit_depth_chroma_minus8
            bits.put(0, 1); // qpprime_y_zero_transform_bypass_flag
            bits.put(0, 1); // seq_scaling_matrix_present_flag
        }
        bits.ue(FRAME_NUM_BITS - 4); // log2_max_frame_num_minus4
        bits.ue(2); // pic_order_cnt_type: shown in the order sent
        bits.ue(1); // max_num_ref_frames
        bits.put(0, 1); // gaps_in_frame_num_value_allowed_flag
        bits.ue(self.blocks.0 as u32 - 1);
        bits.ue(self.blocks.1 as u32 - 1);
        bits.put(1, 1); // frame_mbs_only_flag
        bits.put(1, 1); // direct_8x8_inference_flag
        let (right, bottom) = self.crop();
        if right > 0 || bottom > 0 {
            bits.put(1, 1);
            bits.ue(0);
            bits.ue(right);
            bits.ue(0);
            bits.ue(bottom);
        } else {
            bits.put(0, 1);
        }
        bits.put(1, 1); // vui_parameters_present_flag
        bits.put(0, 1); // aspect_ratio_info_present_flag
        bits.put(0, 1); // overscan_info_present_flag
        bits.put(1, 1); // video_signal_type_present_flag
        bits.put(5, 3); // video_format: unspecified
        bits.put(0, 1); // video_full_range_flag: limited, as `Converter` makes it
        bits.put(1, 1); // colour_description_present_flag
        bits.put(1, 8); // colour_primaries: BT.709
        bits.put(1, 8); // transfer_characteristics
        bits.put(1, 8); // matrix_coefficients
        bits.put(0, 1); // chroma_loc_info_present_flag
        bits.put(1, 1); // timing_info_present_flag
        bits.put(1, 32); // num_units_in_tick
        bits.put(self.fps * 2, 32); // time_scale
        bits.put(0, 1); // fixed_frame_rate_flag
        bits.put(0, 1); // nal_hrd_parameters_present_flag
        bits.put(0, 1); // vcl_hrd_parameters_present_flag
        bits.put(0, 1); // pic_struct_present_flag
        bits.put(1, 1); // bitstream_restriction_flag
        bits.put(1, 1); // motion_vectors_over_pic_boundaries_flag
        bits.ue(0); // max_bytes_per_pic_denom
        bits.ue(0); // max_bits_per_mb_denom
        bits.ue(MV_LENGTH);
        bits.ue(MV_LENGTH);
        // Nothing is held back to be shown later: without this a decoder may wait for
        // pictures that are never coming before showing one.
        bits.ue(0); // max_num_reorder_frames
        bits.ue(1); // max_dec_frame_buffering
        bits.unit(0x67, true)
    }

    fn picture(&self) -> Vec<u8> {
        let mut bits = Bits::default();
        bits.ue(0); // pic_parameter_set_id
        bits.ue(0); // seq_parameter_set_id
        bits.put(self.arithmetic() as u32, 1); // entropy_coding_mode_flag
        bits.put(0, 1); // bottom_field_pic_order_in_frame_present_flag
        bits.ue(0); // num_slice_groups_minus1
        bits.ue(0); // num_ref_idx_l0_default_active_minus1
        bits.ue(0); // num_ref_idx_l1_default_active_minus1
        bits.put(0, 1); // weighted_pred_flag
        bits.put(0, 2); // weighted_bipred_idc
        bits.se(0); // pic_init_qp_minus26
        bits.se(0); // pic_init_qs_minus26
        bits.se(0); // chroma_qp_index_offset
        bits.put(1, 1); // deblocking_filter_control_present_flag
        bits.put(0, 1); // constrained_intra_pred_flag
        bits.put(0, 1); // redundant_pic_cnt_present_flag
        if self.high() {
            bits.put(1, 1); // transform_8x8_mode_flag
            bits.put(0, 1); // pic_scaling_matrix_present_flag
            bits.se(0); // second_chroma_qp_index_offset
        }
        bits.unit(0x68, true)
    }

    /// The header of a picture's one slice, and how many bits of the bytes are it: what
    /// the encoder writes follows from the next bit.
    pub fn slice(&self, key: bool, frame_num: u32, key_id: u32) -> (Vec<u8>, u32) {
        let mut bits = Bits::default();
        bits.ue(0); // first_mb_in_slice
        bits.ue(if key { 7 } else { 5 }); // slice_type: I or P, as every slice of the picture
        bits.ue(0); // pic_parameter_set_id
        bits.put(frame_num, FRAME_NUM_BITS);
        if key {
            bits.ue(key_id); // idr_pic_id
        } else {
            bits.put(0, 1); // num_ref_idx_active_override_flag
            bits.put(0, 1); // ref_pic_list_modification_flag_l0
        }
        if key {
            bits.put(0, 1); // no_output_of_prior_pics_flag
            bits.put(0, 1); // long_term_reference_flag
        } else {
            bits.put(0, 1); // adaptive_ref_pic_marking_mode_flag
        }
        if self.arithmetic() && !key {
            bits.ue(0); // cabac_init_idc
        }
        bits.se(0); // slice_qp_delta
        bits.ue(0); // disable_deblocking_filter_idc
        bits.se(0); // slice_alpha_c0_offset_div2
        bits.se(0); // slice_beta_offset_div2
        let count = bits.count;
        let out = bits.unit(if key { 0x65 } else { 0x41 }, false);
        let length = bits_of(&out, count);
        (out, length)
    }
}

/// The length in bits of a unit whose payload was `count` bits before escaping.
fn bits_of(unit: &[u8], count: usize) -> u32 {
    let payload = count.div_ceil(8);
    let escapes = unit.len() - 5 - payload;
    ((5 + escapes) * 8 + count) as u32
}

#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    /// How many bits have been written.
    count: usize,
}

impl Bits {
    fn put(&mut self, value: u32, bits: u32) {
        for bit in (0..bits).rev() {
            if self.count.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if value >> bit & 1 == 1 {
                *self.bytes.last_mut().unwrap() |= 0x80 >> (self.count % 8);
            }
            self.count += 1;
        }
    }

    /// An unsigned number in the Exp-Golomb code.
    fn ue(&mut self, value: u32) {
        let coded = value + 1;
        let length = 32 - coded.leading_zeros();
        self.put(0, length - 1);
        self.put(coded, length);
    }

    /// A signed one.
    fn se(&mut self, value: i32) {
        self.ue(if value > 0 {
            value as u32 * 2 - 1
        } else {
            value.unsigned_abs() * 2
        });
    }

    /// What was written as a unit of the stream: a start code, the byte saying what it
    /// is, then the bits, with a byte of 3 put in wherever they would look like a start
    /// code. `whole` ends it as a unit that is complete.
    fn unit(&mut self, kind: u8, whole: bool) -> Vec<u8> {
        if whole {
            self.put(1, 1);
            while !self.count.is_multiple_of(8) {
                self.put(0, 1);
            }
        }
        let mut out = vec![0, 0, 0, 1, kind];
        let mut zeros = 0;
        for &byte in &self.bytes {
            if zeros >= 2 && byte <= 3 {
                out.push(3);
                zeros = 0;
            }
            out.push(byte);
            zeros = if byte == 0 { zeros + 1 } else { 0 };
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_coded_as_the_standard_has_them() {
        let mut bits = Bits::default();
        // 0 is "1", 1 is "010", 2 is "011", 3 is "00100"; -1 is "011", 2 is "00100".
        for value in 0..4 {
            bits.ue(value);
        }
        bits.se(-1);
        bits.se(2);
        // 1 010 011 00100 011 00100
        assert_eq!(bits.count, 20);
        assert_eq!(bits.bytes, [0b1010_0110, 0b0100_0110, 0b0100_0000]);
    }

    #[test]
    fn nothing_in_a_unit_looks_like_a_start_code() {
        let mut bits = Bits::default();
        bits.put(0, 24);
        bits.put(1, 8);
        assert_eq!(bits.unit(0x67, false), [0, 0, 0, 1, 0x67, 0, 0, 3, 0, 1]);
        assert_eq!(bits_of(&[0, 0, 0, 1, 0x67, 0, 0, 3, 0, 1], 32), 80);
    }

    fn shape(width: usize, height: usize) -> Shape {
        Shape {
            profile: 100,
            level: 42,
            width,
            height,
            blocks: (width.div_ceil(16), height.div_ceil(16)),
            fps: 60,
        }
    }

    /// Our own decoder reads the size and the cropping back out of them.
    #[cfg(feature = "codec")]
    #[test]
    fn the_parameter_sets_are_ones_a_decoder_takes() {
        use openh264::decoder::Decoder;
        for (width, height) in [(1920, 1080), (1280, 720), (854, 480)] {
            let sets = shape(width & !1, height).parameter_sets();
            let mut decoder = Decoder::new().unwrap();
            // No picture comes of headers alone, and no complaint either.
            assert!(
                decoder.decode(&sets).unwrap().is_none(),
                "{width} by {height}"
            );
        }
    }

    #[test]
    fn a_slice_header_ends_where_it_says() {
        let shape = shape(1920, 1080);
        let (bytes, length) = shape.slice(true, 0, 3);
        assert_eq!(&bytes[..5], &[0, 0, 0, 1, 0x65]);
        assert!(length as usize <= bytes.len() * 8 && length as usize > (bytes.len() - 1) * 8);
        let (bytes, length) = shape.slice(false, 7, 0);
        assert_eq!(&bytes[..5], &[0, 0, 0, 1, 0x41]);
        assert!(length as usize <= bytes.len() * 8 && length as usize > (bytes.len() - 1) * 8);
    }

    /// Reads bits back the way a decoder does: the bytes put in to keep start codes out
    /// are taken out again first.
    struct Reader {
        bytes: Vec<u8>,
        at: usize,
        /// How many bytes were taken out before each position.
        escapes: Vec<usize>,
    }

    impl Reader {
        fn new(unit: &[u8]) -> Self {
            let (mut bytes, mut escapes, mut zeros, mut taken) = (Vec::new(), Vec::new(), 0, 0);
            for &byte in &unit[5..] {
                if zeros >= 2 && byte == 3 {
                    zeros = 0;
                    taken += 1;
                    continue;
                }
                zeros = if byte == 0 { zeros + 1 } else { 0 };
                bytes.push(byte);
                escapes.push(taken);
            }
            Self {
                bytes,
                at: 0,
                escapes,
            }
        }

        fn bits(&mut self, count: u32) -> u32 {
            (0..count).fold(0, |value, _| {
                let bit = self.bytes[self.at / 8] >> (7 - self.at % 8) & 1;
                self.at += 1;
                value << 1 | bit as u32
            })
        }

        fn ue(&mut self) -> u32 {
            let mut zeros = 0;
            while self.bits(1) == 0 {
                zeros += 1;
            }
            (1 << zeros) - 1 + self.bits(zeros)
        }

        fn se(&mut self) -> i32 {
            let code = self.ue();
            if code % 2 == 1 {
                code.div_ceil(2) as i32
            } else {
                -((code / 2) as i32)
            }
        }

        /// Where the reader is, counted in bits of the unit as it was written.
        fn place(&self) -> u32 {
            let before = if self.at == 0 {
                0
            } else {
                self.escapes[(self.at - 1) / 8]
            };
            ((5 + before) * 8 + self.at) as u32
        }
    }

    /// The slice header read back field by field, as the standard lays it out for the
    /// parameter sets we write (7.3.3, with picture order type 2 and one reference), has
    /// what went in and ends at the bit we tell the driver it ends at. Frame numbers
    /// with runs of zero bytes in them are the ones that need bytes put in.
    #[test]
    fn a_slice_header_reads_back_as_it_was_written() {
        for profile in [66, 77, 100] {
            let shape = Shape {
                profile,
                ..shape(1920, 1080)
            };
            for key in [true, false] {
                for (frame_num, key_id) in [
                    (0, 0),
                    (1, 5),
                    (0x0100, 1),
                    (0x8000, 65535),
                    (0xFFFF, 2),
                    (0x0003, 0),
                ] {
                    let (unit, length) = shape.slice(key, frame_num, key_id);
                    let what = format!("profile {profile}, key {key}, frame {frame_num}");
                    assert_eq!(unit[4], if key { 0x65 } else { 0x41 }, "{what}");
                    let mut read = Reader::new(&unit);
                    assert_eq!(read.ue(), 0, "first_mb_in_slice, {what}");
                    assert_eq!(read.ue(), if key { 7 } else { 5 }, "slice_type, {what}");
                    assert_eq!(read.ue(), 0, "pic_parameter_set_id, {what}");
                    assert_eq!(read.bits(FRAME_NUM_BITS), frame_num, "frame_num, {what}");
                    if key {
                        assert_eq!(read.ue(), key_id, "idr_pic_id, {what}");
                    } else {
                        assert_eq!(read.bits(1), 0, "num_ref_idx_active_override_flag, {what}");
                        assert_eq!(read.bits(1), 0, "ref_pic_list_modification_flag_l0, {what}");
                    }
                    // dec_ref_pic_marking: two flags on a key frame, one otherwise.
                    assert_eq!(read.bits(if key { 2 } else { 1 }), 0, "marking, {what}");
                    if shape.arithmetic() && !key {
                        assert_eq!(read.ue(), 0, "cabac_init_idc, {what}");
                    }
                    assert_eq!(read.se(), 0, "slice_qp_delta, {what}");
                    assert_eq!(read.ue(), 0, "disable_deblocking_filter_idc, {what}");
                    assert_eq!(read.se(), 0, "slice_alpha_c0_offset_div2, {what}");
                    assert_eq!(read.se(), 0, "slice_beta_offset_div2, {what}");
                    assert_eq!(read.place(), length, "where it ends, {what}");
                    // And nothing in it could be taken for the start of another unit.
                    assert!(
                        !unit[4..]
                            .windows(3)
                            .any(|w| w == [0, 0, 0] || w == [0, 0, 1]),
                        "{what}"
                    );
                }
            }
        }
    }
}
