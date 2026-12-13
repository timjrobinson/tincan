//! H.264 on the graphics card through VA-API, which is how Linux reaches the encoders of
//! AMD cards (Mesa's `radeonsi`), and of Intel's. Nothing is linked: `libva` is looked for
//! when an encoder is first wanted.
//!
//! VA-API leaves the stream to its caller: every picture is described by parameters, and
//! the picture before is handed back as the one to predict from. Newer drivers also want
//! the stream's headers written for them (`headers`), older ones refuse them and write
//! their own; what a driver says it takes is what it is given, which is what FFmpeg does
//! and so what drivers are tried with.
//!
//! **Written without an AMD or Intel card to run it on.** So nothing here is trusted
//! until `available` has had it encode a few pictures and our own decoder has read them
//! back (`check`): a driver this goes wrong with gets the software encoder.

// Without `codec` nothing uses this: it is then only being type-checked.
#![cfg_attr(not(feature = "codec"), allow(dead_code))]

mod headers;
mod sys;

use std::{
    ffi::{c_char, c_int, c_uint, c_void},
    fs::File,
    mem::{size_of, zeroed},
    os::fd::AsRawFd,
    ptr, slice,
    sync::OnceLock,
};

use anyhow::{anyhow, bail, Result};
use libloading::Library;

use self::headers::{Shape, FRAME_NUM_BITS, MV_LENGTH};
use crate::{
    convert::Planes,
    encoded::{bitrate_for, level_for, Card, Encoded},
};

type Display = sys::VADisplay;
type Id = c_uint;
type Status = sys::VAStatus;
type Message = unsafe extern "C" fn(*mut c_void, *const c_char);

/// A key frame is made at least this often, asked for or not, so that no counter in the
/// stream or in a driver ever wraps: every nine minutes at 60 a second.
const KEY_EVERY: u32 = 1 << (FRAME_NUM_BITS - 1);
/// `VA_SURFACE_ATTRIB_SETTABLE` and `VA_LSB_FIRST`, which the header has as macros.
const SETTABLE: u32 = 2;
const LSB_FIRST: u32 = 1;
/// Profiles to try, best first, with what the stream calls them.
const PROFILES: [(sys::VAProfile, u8); 3] = [
    (sys::VAProfileH264High, 100),
    (sys::VAProfileH264Main, 77),
    (sys::VAProfileH264ConstrainedBaseline, 66),
];

/// The functions of `libva` used here, as `va.h` declares them.
struct Lib {
    get_display: unsafe extern "C" fn(c_int) -> Display,
    set_error_callback: unsafe extern "C" fn(Display, Option<Message>, *mut c_void) -> Option<Message>,
    set_info_callback: unsafe extern "C" fn(Display, Option<Message>, *mut c_void) -> Option<Message>,
    initialize: unsafe extern "C" fn(Display, *mut c_int, *mut c_int) -> Status,
    terminate: unsafe extern "C" fn(Display) -> Status,
    max_entrypoints: unsafe extern "C" fn(Display) -> c_int,
    query_entrypoints: unsafe extern "C" fn(Display, sys::VAProfile, *mut sys::VAEntrypoint, *mut c_int) -> Status,
    get_config_attributes:
        unsafe extern "C" fn(Display, sys::VAProfile, sys::VAEntrypoint, *mut sys::VAConfigAttrib, c_int) -> Status,
    create_config:
        unsafe extern "C" fn(Display, sys::VAProfile, sys::VAEntrypoint, *mut sys::VAConfigAttrib, c_int, *mut Id) -> Status,
    destroy_config: unsafe extern "C" fn(Display, Id) -> Status,
    create_surfaces:
        unsafe extern "C" fn(Display, c_uint, c_uint, c_uint, *mut Id, c_uint, *mut sys::VASurfaceAttrib, c_uint) -> Status,
    destroy_surfaces: unsafe extern "C" fn(Display, *mut Id, c_int) -> Status,
    create_context: unsafe extern "C" fn(Display, Id, c_int, c_int, c_int, *mut Id, c_int, *mut Id) -> Status,
    destroy_context: unsafe extern "C" fn(Display, Id) -> Status,
    create_buffer: unsafe extern "C" fn(Display, Id, sys::VABufferType, c_uint, c_uint, *mut c_void, *mut Id) -> Status,
    destroy_buffer: unsafe extern "C" fn(Display, Id) -> Status,
    map_buffer: unsafe extern "C" fn(Display, Id, *mut *mut c_void) -> Status,
    unmap_buffer: unsafe extern "C" fn(Display, Id) -> Status,
    begin_picture: unsafe extern "C" fn(Display, Id, Id) -> Status,
    render_picture: unsafe extern "C" fn(Display, Id, *mut Id, c_int) -> Status,
    end_picture: unsafe extern "C" fn(Display, Id) -> Status,
    sync_surface: unsafe extern "C" fn(Display, Id) -> Status,
    derive_image: unsafe extern "C" fn(Display, Id, *mut sys::VAImage) -> Status,
    create_image: unsafe extern "C" fn(Display, *mut sys::VAImageFormat, c_int, c_int, *mut sys::VAImage) -> Status,
    #[allow(clippy::type_complexity)]
    put_image: unsafe extern "C" fn(Display, Id, Id, c_int, c_int, c_uint, c_uint, c_int, c_int, c_uint, c_uint) -> Status,
    destroy_image: unsafe extern "C" fn(Display, Id) -> Status,
    /// Kept so the functions above stay loaded, for as long as the program runs.
    _libraries: (Library, Library),
}

fn lib() -> Result<&'static Lib> {
    static LIB: OnceLock<std::result::Result<Lib, String>> = OnceLock::new();
    LIB.get_or_init(|| load().map_err(|err| format!("{err:#}")))
        .as_ref()
        .map_err(|err| anyhow!("{err}"))
}

fn load() -> Result<Lib> {
    // SAFETY: the system's own libva, loaded by name from the library path, and the
    // symbols have the signatures its header gives.
    unsafe {
        let va = Library::new("libva.so.2").map_err(|_| anyhow!("no VA-API on this computer"))?;
        let drm = Library::new("libva-drm.so.2").map_err(|_| anyhow!("no VA-API on this computer"))?;
        Ok(Lib {
            get_display: *drm.get(b"vaGetDisplayDRM\0")?,
            set_error_callback: *va.get(b"vaSetErrorCallback\0")?,
            set_info_callback: *va.get(b"vaSetInfoCallback\0")?,
            initialize: *va.get(b"vaInitialize\0")?,
            terminate: *va.get(b"vaTerminate\0")?,
            max_entrypoints: *va.get(b"vaMaxNumEntrypoints\0")?,
            query_entrypoints: *va.get(b"vaQueryConfigEntrypoints\0")?,
            get_config_attributes: *va.get(b"vaGetConfigAttributes\0")?,
            create_config: *va.get(b"vaCreateConfig\0")?,
            destroy_config: *va.get(b"vaDestroyConfig\0")?,
            create_surfaces: *va.get(b"vaCreateSurfaces\0")?,
            destroy_surfaces: *va.get(b"vaDestroySurfaces\0")?,
            create_context: *va.get(b"vaCreateContext\0")?,
            destroy_context: *va.get(b"vaDestroyContext\0")?,
            create_buffer: *va.get(b"vaCreateBuffer\0")?,
            destroy_buffer: *va.get(b"vaDestroyBuffer\0")?,
            map_buffer: *va.get(b"vaMapBuffer\0")?,
            unmap_buffer: *va.get(b"vaUnmapBuffer\0")?,
            begin_picture: *va.get(b"vaBeginPicture\0")?,
            render_picture: *va.get(b"vaRenderPicture\0")?,
            end_picture: *va.get(b"vaEndPicture\0")?,
            sync_surface: *va.get(b"vaSyncSurface\0")?,
            derive_image: *va.get(b"vaDeriveImage\0")?,
            create_image: *va.get(b"vaCreateImage\0")?,
            put_image: *va.get(b"vaPutImage\0")?,
            destroy_image: *va.get(b"vaDestroyImage\0")?,
            _libraries: (va, drm),
        })
    }
}

/// libva writes what it is doing to the terminal unless given somewhere else to say it.
unsafe extern "C" fn quiet(_: *mut c_void, _: *const c_char) {}

/// What keeps this computer from encoding this way, if anything does: no such card or
/// driver, or one whose output our decoder cannot read. Found out by trying, the first
/// time this is asked.
pub fn problem() -> Option<&'static str> {
    static PROBLEM: OnceLock<Option<String>> = OnceLock::new();
    PROBLEM
        .get_or_init(|| crate::check::problem(Encoder::new))
        .as_deref()
}

/// Turns a failure into an error that says which call it was.
fn ok(status: Status, what: &str) -> Result<()> {
    if status == sys::VA_STATUS_SUCCESS as Status {
        Ok(())
    } else {
        Err(anyhow!("the graphics card's encoder failed ({what}: {status})"))
    }
}

/// A picture handed over whose result has not been collected.
struct Pending {
    slot: usize,
    ts: u64,
    key: bool,
}

pub struct Encoder {
    lib: &'static Lib,
    display: Display,
    /// The graphics card's device, open for as long as `display` is.
    _device: File,
    config: Id,
    context: Id,
    /// Where pictures are put for the encoder. Two, so that one can be filled while the
    /// one before is still being encoded (`set_overlapped`); each has its own `coded`.
    inputs: [Id; 2],
    coded: [Id; 2],
    /// The encoder's own copies of the last two pictures as a decoder will see them: it
    /// writes one while predicting from the other, by turns.
    rebuilt: [Id; 2],
    /// For a driver that will not let a surface be written to directly: the picture is
    /// put here and copied over.
    image: Option<sys::VAImage>,
    shape: Shape,
    bitrate: u32,
    /// Which headers the driver wants written for it (`VA_ENC_PACKED_HEADER_*`).
    packed: u32,
    /// Pictures since the last key frame, which is the picture's `frame_num`.
    count: u32,
    keys: u16,
    slot: usize,
    turn: usize,
    pending: Option<Pending>,
    overlapped: bool,
    out: Vec<u8>,
}

impl Encoder {
    /// For pictures of one size, `fps` of them a second.
    pub fn new(width: usize, height: usize, fps: u32) -> Result<Self> {
        if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            bail!("the picture has an odd size");
        }
        let lib = lib()?;
        let (device, display, profile, entrypoint) = open(lib)?;
        let blocks = (width.div_ceil(16), height.div_ceil(16));
        let mut encoder = Self {
            lib,
            display,
            _device: device,
            config: sys::VA_INVALID_ID,
            context: sys::VA_INVALID_ID,
            inputs: [sys::VA_INVALID_ID; 2],
            coded: [sys::VA_INVALID_ID; 2],
            rebuilt: [sys::VA_INVALID_ID; 2],
            image: None,
            shape: Shape {
                profile: profile.1,
                level: level_for(width, height, fps),
                width,
                height,
                blocks,
                fps,
            },
            bitrate: bitrate_for(width, height, fps),
            packed: 0,
            count: 0,
            keys: 0,
            slot: 0,
            turn: 0,
            pending: None,
            overlapped: false,
            out: Vec::new(),
        };
        // From here `Drop` gives back whatever has been made.
        encoder.start(profile.0, entrypoint)?;
        Ok(encoder)
    }

    fn start(&mut self, profile: sys::VAProfile, entrypoint: sys::VAEntrypoint) -> Result<()> {
        let (lib, display) = (self.lib, self.display);
        let (wide, high) = ((self.shape.blocks.0 * 16) as c_uint, (self.shape.blocks.1 * 16) as c_uint);
        let attribute = |kind| sys::VAConfigAttrib { type_: kind, value: 0 };
        let mut asked = [
            attribute(sys::VAConfigAttribRTFormat),
            attribute(sys::VAConfigAttribRateControl),
            attribute(sys::VAConfigAttribEncPackedHeaders),
        ];
        // SAFETY (this and every call below): `display` is initialised and ours, the
        // identifiers are ones it gave us, and each pointer is to something of the type
        // and length the function is declared to take, alive for the call.
        ok(
            unsafe { (lib.get_config_attributes)(display, profile, entrypoint, asked.as_mut_ptr(), 3) },
            "vaGetConfigAttributes",
        )?;
        let has = |value: u32, bit: u32| value != sys::VA_ATTRIB_NOT_SUPPORTED && value & bit != 0;
        if !has(asked[0].value, sys::VA_RT_FORMAT_YUV420) || !has(asked[1].value, sys::VA_RC_CBR) {
            bail!("the graphics card's encoder cannot do what is wanted of it");
        }
        // Only what the driver says it takes: one that takes none refuses to start if
        // asked for any, and writes its own headers.
        if asked[2].value != sys::VA_ATTRIB_NOT_SUPPORTED {
            self.packed = asked[2].value & (sys::VA_ENC_PACKED_HEADER_SEQUENCE | sys::VA_ENC_PACKED_HEADER_SLICE);
        }
        let mut wanted = vec![
            sys::VAConfigAttrib {
                type_: sys::VAConfigAttribRTFormat,
                value: sys::VA_RT_FORMAT_YUV420,
            },
            sys::VAConfigAttrib {
                type_: sys::VAConfigAttribRateControl,
                value: sys::VA_RC_CBR,
            },
        ];
        if self.packed != 0 {
            wanted.push(sys::VAConfigAttrib {
                type_: sys::VAConfigAttribEncPackedHeaders,
                value: self.packed,
            });
        }
        ok(
            unsafe {
                (lib.create_config)(display, profile, entrypoint, wanted.as_mut_ptr(), wanted.len() as c_int, &mut self.config)
            },
            "vaCreateConfig",
        )?;
        let mut surfaces = [sys::VA_INVALID_ID; 4];
        let mut format: sys::VASurfaceAttrib = unsafe { zeroed() };
        format.type_ = sys::VASurfaceAttribPixelFormat;
        format.flags = SETTABLE;
        format.value.type_ = sys::VAGenericValueTypeInteger;
        format.value.value.i = sys::VA_FOURCC_NV12 as i32;
        ok(
            unsafe {
                (lib.create_surfaces)(display, sys::VA_RT_FORMAT_YUV420, wide, high, surfaces.as_mut_ptr(), 4, &mut format, 1)
            },
            "vaCreateSurfaces",
        )?;
        self.inputs = [surfaces[0], surfaces[1]];
        self.rebuilt = [surfaces[2], surfaces[3]];
        ok(
            unsafe {
                (lib.create_context)(
                    display,
                    self.config,
                    wide as c_int,
                    high as c_int,
                    sys::VA_PROGRESSIVE as c_int,
                    surfaces.as_mut_ptr(),
                    4,
                    &mut self.context,
                )
            },
            "vaCreateContext",
        )?;
        // Room for a picture that would not compress at all, as FFmpeg allows.
        let room = 3 * wide * high + (1 << 16);
        for coded in &mut self.coded {
            ok(
                unsafe {
                    (lib.create_buffer)(display, self.context, sys::VAEncCodedBufferType, room, 1, ptr::null_mut(), coded)
                },
                "vaCreateBuffer",
            )?;
        }
        Ok(())
    }

    /// From now on each call gives the result of the picture before, and what the caller
    /// does between calls runs alongside the encoding. Turning it off only takes effect
    /// while nothing is waiting to be collected.
    pub fn set_overlapped(&mut self, overlapped: bool) {
        self.overlapped = overlapped;
    }

    /// Encodes one picture taken `ts` microseconds after the first. `key` asks for one
    /// that can be decoded without those before it; the first always is.
    pub fn encode(&mut self, picture: &Planes, ts: u64, key: bool) -> Result<Option<Encoded<'_>>> {
        if (picture.width, picture.height) != (self.shape.width, self.shape.height) {
            bail!("the picture changed size");
        }
        let first = self.keys == 0;
        let key = key || first || self.count >= KEY_EVERY;
        let slot = self.slot;
        self.slot ^= 1;
        self.fill(self.inputs[slot], picture)?;
        self.submit(slot, key)?;
        let before = self.pending.replace(Pending { slot, ts, key });
        match before {
            Some(before) => self.collect(before),
            None if self.overlapped => Ok(None),
            None => {
                let now = self.pending.take().expect("just put there");
                self.collect(now)
            }
        }
    }

    /// Copies a picture into a surface, as NV12: the two colour planes woven into one.
    fn fill(&mut self, surface: Id, picture: &Planes) -> Result<()> {
        let (lib, display) = (self.lib, self.display);
        let (wide, high) = (self.shape.blocks.0 * 16, self.shape.blocks.1 * 16);
        let mut derived: sys::VAImage = unsafe { zeroed() };
        let image = match self.image {
            Some(image) => image,
            None => {
                if unsafe { (lib.derive_image)(display, surface, &mut derived) } == sys::VA_STATUS_SUCCESS as Status {
                    derived
                } else {
                    // Some drivers only let a surface be written to through an image of
                    // its own: made once and kept.
                    let mut format: sys::VAImageFormat = unsafe { zeroed() };
                    format.fourcc = sys::VA_FOURCC_NV12;
                    format.byte_order = LSB_FIRST;
                    format.bits_per_pixel = 12;
                    let mut image: sys::VAImage = unsafe { zeroed() };
                    ok(
                        unsafe { (lib.create_image)(display, &mut format, wide as c_int, high as c_int, &mut image) },
                        "vaCreateImage",
                    )?;
                    self.image = Some(image);
                    image
                }
            }
        };
        let kept = self.image.is_some();
        let release = |lib: &Lib| {
            if !kept {
                unsafe { (lib.destroy_image)(display, image.image_id) };
            }
        };
        let (rows, columns) = (image.height as usize, image.width as usize);
        let (pitches, offsets) = (image.pitches.map(|p| p as usize), image.offsets.map(|o| o as usize));
        let fits = image.format.fourcc == sys::VA_FOURCC_NV12
            && image.num_planes >= 2
            && columns >= picture.width
            && rows >= picture.height
            && pitches[0] >= columns
            && pitches[1] >= columns
            && offsets[0] + pitches[0] * rows <= image.data_size as usize
            && offsets[1] + pitches[1] * (rows / 2) <= image.data_size as usize;
        if !fits {
            release(lib);
            bail!("the graphics card wants its pictures in a form this cannot make");
        }
        let mut mapped = ptr::null_mut();
        if let Err(err) = ok(unsafe { (lib.map_buffer)(display, image.buf, &mut mapped) }, "vaMapBuffer") {
            release(lib);
            return Err(err);
        }
        // SAFETY: the driver has mapped `data_size` bytes there until `unmap_buffer`, and
        // the checks above keep every row written inside them.
        let data = unsafe { slice::from_raw_parts_mut(mapped.cast::<u8>(), image.data_size as usize) };
        let (w, h) = (picture.width, picture.height);
        // What lies beyond the picture, up to whole blocks, repeats its edge: it is
        // encoded too, and anything else there would cost bits.
        for row in 0..rows {
            let from = &picture.y[row.min(h - 1) * w..][..w];
            let to = &mut data[offsets[0] + row * pitches[0]..][..columns];
            to[..w].copy_from_slice(from);
            to[w..].fill(from[w - 1]);
        }
        for row in 0..rows / 2 {
            let at = row.min(h / 2 - 1) * (w / 2);
            let (u, v) = (&picture.u[at..][..w / 2], &picture.v[at..][..w / 2]);
            let to = &mut data[offsets[1] + row * pitches[1]..][..columns & !1];
            for (i, pair) in to.chunks_exact_mut(2).enumerate() {
                let x = i.min(w / 2 - 1);
                pair[0] = u[x];
                pair[1] = v[x];
            }
        }
        let unmapped = ok(unsafe { (lib.unmap_buffer)(display, image.buf) }, "vaUnmapBuffer");
        let put = if kept {
            let (wide, high) = (columns as c_uint, rows as c_uint);
            ok(
                unsafe { (lib.put_image)(display, surface, image.image_id, 0, 0, wide, high, 0, 0, wide, high) },
                "vaPutImage",
            )
        } else {
            Ok(())
        };
        release(lib);
        unmapped.and(put)
    }

    /// Hands the picture in `inputs[slot]` to the encoder with everything that describes
    /// it, and returns without waiting for the result.
    fn submit(&mut self, slot: usize, key: bool) -> Result<()> {
        if key {
            self.count = 0;
            self.keys = self.keys.wrapping_add(1).max(1);
        }
        let shape = self.shape;
        let frame_num = self.count;
        let (current, before) = (self.rebuilt[self.turn], self.rebuilt[self.turn ^ 1]);
        let nothing = sys::VAPictureH264 {
            picture_id: sys::VA_INVALID_ID,
            flags: sys::VA_PICTURE_H264_INVALID,
            ..Default::default()
        };
        // Pictures are numbered in the order they are shown, by twos.
        let reference = sys::VAPictureH264 {
            picture_id: before,
            frame_idx: frame_num.wrapping_sub(1),
            flags: sys::VA_PICTURE_H264_SHORT_TERM_REFERENCE,
            TopFieldOrderCnt: (frame_num as i32 - 1) * 2,
            BottomFieldOrderCnt: (frame_num as i32 - 1) * 2,
            ..Default::default()
        };
        let mut buffers = Buffers {
            lib: self.lib,
            display: self.display,
            context: self.context,
            made: Vec::new(),
        };

        if key {
            let mut sequence: sys::VAEncSequenceParameterBufferH264 = unsafe { zeroed() };
            sequence.level_idc = shape.level;
            // No key frames but the ones asked for: these only tell the driver how far
            // apart to expect them.
            sequence.intra_period = KEY_EVERY;
            sequence.intra_idr_period = KEY_EVERY;
            sequence.ip_period = 1;
            sequence.bits_per_second = self.bitrate;
            sequence.max_num_ref_frames = 1;
            sequence.picture_width_in_mbs = shape.blocks.0 as u16;
            sequence.picture_height_in_mbs = shape.blocks.1 as u16;
            // SAFETY: a union of a number and its bits: the bits are what is being set.
            unsafe {
                let fields = &mut sequence.seq_fields.bits;
                fields.set_chroma_format_idc(1);
                fields.set_frame_mbs_only_flag(1);
                fields.set_direct_8x8_inference_flag(1);
                fields.set_log2_max_frame_num_minus4(FRAME_NUM_BITS - 4);
                fields.set_pic_order_cnt_type(2);
            }
            let (right, bottom) = shape.crop();
            if right > 0 || bottom > 0 {
                sequence.frame_cropping_flag = 1;
                sequence.frame_crop_right_offset = right;
                sequence.frame_crop_bottom_offset = bottom;
            }
            sequence.vui_parameters_present_flag = 1;
            // SAFETY: as above.
            unsafe {
                let fields = &mut sequence.vui_fields.bits;
                fields.set_timing_info_present_flag(1);
                fields.set_bitstream_restriction_flag(1);
                fields.set_motion_vectors_over_pic_boundaries_flag(1);
                fields.set_log2_max_mv_length_horizontal(MV_LENGTH);
                fields.set_log2_max_mv_length_vertical(MV_LENGTH);
            }
            sequence.num_units_in_tick = 1;
            sequence.time_scale = shape.fps * 2;
            buffers.add(sys::VAEncSequenceParameterBufferType, &sequence)?;

            let mut rate: Misc<sys::VAEncMiscParameterRateControl> = unsafe { zeroed() };
            rate.kind = sys::VAEncMiscParameterTypeRateControl;
            rate.data.bits_per_second = self.bitrate;
            rate.data.target_percentage = 100;
            rate.data.window_size = 1000;
            // A screen that is not changing needs few bits: none are to be made up to
            // reach the rate, and no picture left out to keep to it.
            // SAFETY: as above.
            unsafe {
                rate.data.rc_flags.bits.set_disable_bit_stuffing(1);
                rate.data.rc_flags.bits.set_disable_frame_skip(1);
            }
            buffers.add(sys::VAEncMiscParameterBufferType, &rate)?;

            let mut cushion: Misc<sys::VAEncMiscParameterHRD> = unsafe { zeroed() };
            cushion.kind = sys::VAEncMiscParameterTypeHRD;
            cushion.data.buffer_size = self.bitrate / 2;
            cushion.data.initial_buffer_fullness = self.bitrate / 8 * 3;
            buffers.add(sys::VAEncMiscParameterBufferType, &cushion)?;

            let mut pace: Misc<sys::VAEncMiscParameterFrameRate> = unsafe { zeroed() };
            pace.kind = sys::VAEncMiscParameterTypeFrameRate;
            pace.data.framerate = shape.fps;
            buffers.add(sys::VAEncMiscParameterBufferType, &pace)?;
        }

        let mut picture: sys::VAEncPictureParameterBufferH264 = unsafe { zeroed() };
        picture.CurrPic = sys::VAPictureH264 {
            picture_id: current,
            frame_idx: frame_num,
            TopFieldOrderCnt: frame_num as i32 * 2,
            BottomFieldOrderCnt: frame_num as i32 * 2,
            ..Default::default()
        };
        picture.ReferenceFrames = [nothing; 16];
        if !key {
            picture.ReferenceFrames[0] = reference;
        }
        picture.coded_buf = self.coded[slot];
        picture.frame_num = frame_num as u16;
        picture.pic_init_qp = 26;
        // SAFETY: as above.
        unsafe {
            let fields = &mut picture.pic_fields.bits;
            fields.set_idr_pic_flag(key as u32);
            fields.set_reference_pic_flag(1);
            fields.set_entropy_coding_mode_flag(shape.arithmetic() as u32);
            fields.set_transform_8x8_mode_flag(shape.high() as u32);
            fields.set_deblocking_filter_control_present_flag(1);
        }
        buffers.add(sys::VAEncPictureParameterBufferType, &picture)?;

        if key && self.packed & sys::VA_ENC_PACKED_HEADER_SEQUENCE != 0 {
            let sets = shape.parameter_sets();
            buffers.header(sys::VAEncPackedHeaderSequence, &sets, sets.len() as u32 * 8)?;
        }
        if self.packed & sys::VA_ENC_PACKED_HEADER_SLICE != 0 {
            let (header, bits) = shape.slice(key, frame_num, self.keys as u32);
            buffers.header(sys::VAEncPackedHeaderSlice, &header, bits)?;
        }

        let mut slice: sys::VAEncSliceParameterBufferH264 = unsafe { zeroed() };
        slice.num_macroblocks = (shape.blocks.0 * shape.blocks.1) as u32;
        slice.macroblock_info = sys::VA_INVALID_ID;
        slice.slice_type = if key { 2 } else { 0 };
        slice.idr_pic_id = self.keys;
        slice.RefPicList0 = [nothing; 32];
        slice.RefPicList1 = [nothing; 32];
        if !key {
            slice.RefPicList0[0] = reference;
        }
        buffers.add(sys::VAEncSliceParameterBufferType, &slice)?;

        let (lib, display, context) = (self.lib, self.display, self.context);
        ok(unsafe { (lib.begin_picture)(display, context, self.inputs[slot]) }, "vaBeginPicture")?;
        let rendered = ok(
            unsafe { (lib.render_picture)(display, context, buffers.made.as_mut_ptr(), buffers.made.len() as c_int) },
            "vaRenderPicture",
        );
        // A picture begun has to be ended, whatever happened in between.
        let ended = ok(unsafe { (lib.end_picture)(display, context) }, "vaEndPicture");
        rendered.and(ended)?;
        self.count += 1;
        self.turn ^= 1;
        Ok(())
    }

    /// Waits for a picture handed over earlier and copies out what became of it.
    fn collect(&mut self, picture: Pending) -> Result<Option<Encoded<'_>>> {
        let (lib, display) = (self.lib, self.display);
        ok(unsafe { (lib.sync_surface)(display, self.inputs[picture.slot]) }, "vaSyncSurface")?;
        let coded = self.coded[picture.slot];
        let mut mapped = ptr::null_mut();
        ok(unsafe { (lib.map_buffer)(display, coded, &mut mapped) }, "vaMapBuffer")?;
        self.out.clear();
        let mut segment = mapped.cast::<sys::VACodedBufferSegment>();
        // SAFETY: mapped, a coded buffer is a chain of these, each saying where its bytes
        // are and how many, valid until it is unmapped.
        unsafe {
            while !segment.is_null() {
                let part = &*segment;
                if !part.buf.is_null() {
                    self.out.extend_from_slice(slice::from_raw_parts(part.buf.cast::<u8>(), part.size as usize));
                }
                segment = part.next.cast();
            }
        }
        ok(unsafe { (lib.unmap_buffer)(display, coded) }, "vaUnmapBuffer")?;
        if self.out.is_empty() {
            return Ok(None);
        }
        Ok(Some(Encoded {
            key: picture.key,
            ts: picture.ts,
            data: &self.out,
        }))
    }
}

impl Card for Encoder {
    fn encode(&mut self, picture: &Planes, ts: u64, key: bool) -> Result<Option<Encoded<'_>>> {
        Encoder::encode(self, picture, ts, key)
    }

    fn set_overlapped(&mut self, overlapped: bool) {
        Encoder::set_overlapped(self, overlapped);
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        let (lib, display) = (self.lib, self.display);
        // SAFETY: each is something this encoder made and has not given back; the
        // display goes last, and takes with it anything a failed start left behind.
        unsafe {
            if let Some(pending) = self.pending.take() {
                (lib.sync_surface)(display, self.inputs[pending.slot]);
            }
            if let Some(image) = self.image.take() {
                (lib.destroy_image)(display, image.image_id);
            }
            for coded in self.coded {
                if coded != sys::VA_INVALID_ID {
                    (lib.destroy_buffer)(display, coded);
                }
            }
            if self.context != sys::VA_INVALID_ID {
                (lib.destroy_context)(display, self.context);
            }
            if self.inputs[0] != sys::VA_INVALID_ID {
                let mut surfaces = [self.inputs[0], self.inputs[1], self.rebuilt[0], self.rebuilt[1]];
                (lib.destroy_surfaces)(display, surfaces.as_mut_ptr(), 4);
            }
            if self.config != sys::VA_INVALID_ID {
                (lib.destroy_config)(display, self.config);
            }
            (lib.terminate)(display);
        }
    }
}

/// One of the settings that are handed over as a kind and then the setting itself.
#[repr(C)]
struct Misc<T> {
    kind: sys::VAEncMiscParameterType,
    data: T,
}

/// The parameters of one picture, as buffers the driver copies them into. They are only
/// needed until the picture has been handed over, and go when this does.
struct Buffers {
    lib: &'static Lib,
    display: Display,
    context: Id,
    made: Vec<Id>,
}

impl Buffers {
    fn add<T>(&mut self, kind: sys::VABufferType, value: &T) -> Result<()> {
        self.bytes(kind, ptr::from_ref(value).cast(), size_of::<T>())
    }

    /// A header written out in full: first what it is and how long, then its bytes.
    fn header(&mut self, kind: sys::VAEncPackedHeaderType, bytes: &[u8], bits: u32) -> Result<()> {
        let about = sys::VAEncPackedHeaderParameterBuffer {
            type_: kind,
            bit_length: bits,
            // Already kept from looking like a start code.
            has_emulation_bytes: 1,
            ..Default::default()
        };
        self.add(sys::VAEncPackedHeaderParameterBufferType, &about)?;
        self.bytes(sys::VAEncPackedHeaderDataBufferType, bytes.as_ptr().cast(), bytes.len())
    }

    fn bytes(&mut self, kind: sys::VABufferType, data: *const c_void, length: usize) -> Result<()> {
        let mut id = sys::VA_INVALID_ID;
        // SAFETY: `data` is `length` bytes, which the driver copies before returning.
        let status = unsafe {
            (self.lib.create_buffer)(self.display, self.context, kind, length as c_uint, 1, data.cast_mut(), &mut id)
        };
        ok(status, "vaCreateBuffer")?;
        self.made.push(id);
        Ok(())
    }
}

impl Drop for Buffers {
    fn drop(&mut self) {
        for &id in &self.made {
            // SAFETY: made by `bytes` and not yet given back.
            unsafe { (self.lib.destroy_buffer)(self.display, id) };
        }
    }
}

/// Looks through the computer's graphics cards for one whose driver encodes H.264, and
/// says with which profile and by which of the driver's two ways in.
fn open(lib: &'static Lib) -> Result<(File, Display, (sys::VAProfile, u8), sys::VAEntrypoint)> {
    for number in 128..136 {
        let Ok(device) = File::options().read(true).write(true).open(format!("/dev/dri/renderD{number}")) else {
            continue;
        };
        // SAFETY: the descriptor is open and stays so for as long as the display, which
        // is closed again here unless it is the one returned.
        unsafe {
            let display = (lib.get_display)(device.as_raw_fd());
            if display.is_null() {
                continue;
            }
            (lib.set_error_callback)(display, Some(quiet), ptr::null_mut());
            (lib.set_info_callback)(display, Some(quiet), ptr::null_mut());
            let (mut major, mut minor) = (0, 0);
            if (lib.initialize)(display, &mut major, &mut minor) == sys::VA_STATUS_SUCCESS as Status {
                let mut entrypoints = vec![0; (lib.max_entrypoints)(display).max(1) as usize];
                for profile in PROFILES {
                    let mut count = 0;
                    let status = (lib.query_entrypoints)(display, profile.0, entrypoints.as_mut_ptr(), &mut count);
                    if status != sys::VA_STATUS_SUCCESS as Status {
                        continue;
                    }
                    let offered = &entrypoints[..(count.max(0) as usize).min(entrypoints.len())];
                    for entrypoint in [sys::VAEntrypointEncSlice, sys::VAEntrypointEncSliceLP] {
                        if offered.contains(&entrypoint) {
                            return Ok((device, display, profile, entrypoint));
                        }
                    }
                }
            }
            (lib.terminate)(display);
        }
    }
    bail!("no graphics card here encodes H.264 through VA-API")
}
