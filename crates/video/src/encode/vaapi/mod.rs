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
//! until `problem` has had it encode a few pictures and our own decoder has read them
//! back (`probe`): a driver this goes wrong with gets the software encoder. A computer
//! can have more than one card (`/dev/dri/renderD*`): each is checked in turn, and the
//! first that passes is the one used.

// Without `codec` nothing uses this: it is then only being type-checked.
#![cfg_attr(not(feature = "codec"), allow(dead_code))]

mod headers;
mod sys;

use std::{
    collections::VecDeque,
    ffi::{c_char, c_int, c_uint, c_void},
    fs::File,
    mem::{size_of, zeroed},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    ptr, slice,
    sync::OnceLock,
};

use anyhow::{anyhow, bail, Result};
use libloading::Library;

use self::headers::{Shape, FRAME_NUM_BITS, MV_LENGTH};
use super::{bitrate_for, holds_key_frame, level_for, loader, probe, Backend, Input, Meta};
use crate::picture::Planes;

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
    set_error_callback:
        unsafe extern "C" fn(Display, Option<Message>, *mut c_void) -> Option<Message>,
    set_info_callback:
        unsafe extern "C" fn(Display, Option<Message>, *mut c_void) -> Option<Message>,
    initialize: unsafe extern "C" fn(Display, *mut c_int, *mut c_int) -> Status,
    terminate: unsafe extern "C" fn(Display) -> Status,
    max_entrypoints: unsafe extern "C" fn(Display) -> c_int,
    query_entrypoints:
        unsafe extern "C" fn(Display, sys::VAProfile, *mut sys::VAEntrypoint, *mut c_int) -> Status,
    get_config_attributes: unsafe extern "C" fn(
        Display,
        sys::VAProfile,
        sys::VAEntrypoint,
        *mut sys::VAConfigAttrib,
        c_int,
    ) -> Status,
    create_config: unsafe extern "C" fn(
        Display,
        sys::VAProfile,
        sys::VAEntrypoint,
        *mut sys::VAConfigAttrib,
        c_int,
        *mut Id,
    ) -> Status,
    destroy_config: unsafe extern "C" fn(Display, Id) -> Status,
    create_surfaces: unsafe extern "C" fn(
        Display,
        c_uint,
        c_uint,
        c_uint,
        *mut Id,
        c_uint,
        *mut sys::VASurfaceAttrib,
        c_uint,
    ) -> Status,
    destroy_surfaces: unsafe extern "C" fn(Display, *mut Id, c_int) -> Status,
    create_context:
        unsafe extern "C" fn(Display, Id, c_int, c_int, c_int, *mut Id, c_int, *mut Id) -> Status,
    destroy_context: unsafe extern "C" fn(Display, Id) -> Status,
    create_buffer: unsafe extern "C" fn(
        Display,
        Id,
        sys::VABufferType,
        c_uint,
        c_uint,
        *mut c_void,
        *mut Id,
    ) -> Status,
    destroy_buffer: unsafe extern "C" fn(Display, Id) -> Status,
    map_buffer: unsafe extern "C" fn(Display, Id, *mut *mut c_void) -> Status,
    unmap_buffer: unsafe extern "C" fn(Display, Id) -> Status,
    begin_picture: unsafe extern "C" fn(Display, Id, Id) -> Status,
    render_picture: unsafe extern "C" fn(Display, Id, *mut Id, c_int) -> Status,
    end_picture: unsafe extern "C" fn(Display, Id) -> Status,
    sync_surface: unsafe extern "C" fn(Display, Id) -> Status,
    derive_image: unsafe extern "C" fn(Display, Id, *mut sys::VAImage) -> Status,
    create_image: unsafe extern "C" fn(
        Display,
        *mut sys::VAImageFormat,
        c_int,
        c_int,
        *mut sys::VAImage,
    ) -> Status,
    #[allow(clippy::type_complexity)]
    put_image: unsafe extern "C" fn(
        Display,
        Id,
        Id,
        c_int,
        c_int,
        c_uint,
        c_uint,
        c_int,
        c_int,
        c_uint,
        c_uint,
    ) -> Status,
    destroy_image: unsafe extern "C" fn(Display, Id) -> Status,
    /// Kept so the functions above stay loaded, for as long as the program runs.
    _libraries: (Library, Library),
}

fn lib() -> Result<&'static Lib> {
    static LIB: OnceLock<std::result::Result<Lib, String>> = OnceLock::new();
    loader::once(&LIB, load)
}

fn load() -> Result<Lib> {
    // SAFETY: the system's own libva, loaded by name from the library path, and the
    // symbols have the signatures its header gives.
    unsafe {
        let va = loader::open("libva.so.2").map_err(|_| anyhow!("no VA-API on this computer"))?;
        let drm =
            loader::open("libva-drm.so.2").map_err(|_| anyhow!("no VA-API on this computer"))?;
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

/// The graphics cards there are to ask, as the devices programs render through.
fn nodes() -> Vec<PathBuf> {
    (128..136)
        .map(|number| PathBuf::from(format!("/dev/dri/renderD{number}")))
        .filter(|node| node.exists())
        .collect()
}

/// The card whose encoder passed its check, or what was wrong with each. Found out by
/// trying, the first time this is asked.
fn chosen() -> &'static std::result::Result<PathBuf, String> {
    static CHOSEN: OnceLock<std::result::Result<PathBuf, String>> = OnceLock::new();
    CHOSEN.get_or_init(|| {
        lib().map_err(|err| format!("{err:#}"))?;
        let mut problems = Vec::new();
        for node in nodes() {
            let name = format!("vaapi:{}", node.display());
            let on = node.clone();
            let make =
                move |w, h, fps| Ok(Box::new(Encoder::on(&on, w, h, fps)?) as Box<dyn Backend>);
            match probe::problem(&name, make) {
                None => return Ok(node),
                Some(problem) => problems.push(format!("{}: {problem}", node.display())),
            }
        }
        if problems.is_empty() {
            return Err("no graphics card here".into());
        }
        Err(problems.join("; "))
    })
}

/// What keeps this computer from encoding this way, if anything does: no such card or
/// driver, or none whose output our decoder can read.
pub fn problem() -> Option<String> {
    chosen().as_ref().err().cloned()
}

/// Turns a failure into an error that says which call it was.
fn ok(status: Status, what: &str) -> Result<()> {
    if status == sys::VA_STATUS_SUCCESS as Status {
        Ok(())
    } else {
        Err(anyhow!(
            "the graphics card's encoder failed ({what}: {status})"
        ))
    }
}

/// A picture handed over whose result has not been collected.
struct Pending {
    slot: usize,
    ts: u64,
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
    /// Oldest first. Never more than the two there are inputs for.
    pending: VecDeque<Pending>,
}

impl Encoder {
    /// For pictures of one size, `fps` of them a second, on the card that passed its
    /// check.
    pub fn new(width: usize, height: usize, fps: u32) -> Result<Self> {
        match chosen() {
            Ok(node) => Self::on(node, width, height, fps),
            Err(problem) => bail!("{problem}"),
        }
    }

    /// As `new`, on a card of the caller's choosing.
    fn on(node: &Path, width: usize, height: usize, fps: u32) -> Result<Self> {
        if width < 2 || height < 2 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            bail!("the picture has an odd size");
        }
        let lib = lib()?;
        let (device, display, profile, entrypoint) = open(lib, node)?;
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
            pending: VecDeque::new(),
        };
        // From here `Drop` gives back whatever has been made.
        encoder.start(profile.0, entrypoint)?;
        Ok(encoder)
    }

    fn start(&mut self, profile: sys::VAProfile, entrypoint: sys::VAEntrypoint) -> Result<()> {
        let (lib, display) = (self.lib, self.display);
        let (wide, high) = (
            (self.shape.blocks.0 * 16) as c_uint,
            (self.shape.blocks.1 * 16) as c_uint,
        );
        let attribute = |kind| sys::VAConfigAttrib {
            type_: kind,
            value: 0,
        };
        let mut asked = [
            attribute(sys::VAConfigAttribRTFormat),
            attribute(sys::VAConfigAttribRateControl),
            attribute(sys::VAConfigAttribEncPackedHeaders),
        ];
        // SAFETY (this and every call below): `display` is initialised and ours, the
        // identifiers are ones it gave us, and each pointer is to something of the type
        // and length the function is declared to take, alive for the call.
        ok(
            unsafe {
                (lib.get_config_attributes)(display, profile, entrypoint, asked.as_mut_ptr(), 3)
            },
            "vaGetConfigAttributes",
        )?;
        let has = |value: u32, bit: u32| value != sys::VA_ATTRIB_NOT_SUPPORTED && value & bit != 0;
        if !has(asked[0].value, sys::VA_RT_FORMAT_YUV420) || !has(asked[1].value, sys::VA_RC_CBR) {
            bail!("the graphics card's encoder cannot do what is wanted of it");
        }
        // Only what the driver says it takes: one that takes none refuses to start if
        // asked for any, and writes its own headers.
        if asked[2].value != sys::VA_ATTRIB_NOT_SUPPORTED {
            self.packed = asked[2].value
                & (sys::VA_ENC_PACKED_HEADER_SEQUENCE | sys::VA_ENC_PACKED_HEADER_SLICE);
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
                (lib.create_config)(
                    display,
                    profile,
                    entrypoint,
                    wanted.as_mut_ptr(),
                    wanted.len() as c_int,
                    &mut self.config,
                )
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
                (lib.create_surfaces)(
                    display,
                    sys::VA_RT_FORMAT_YUV420,
                    wide,
                    high,
                    surfaces.as_mut_ptr(),
                    4,
                    &mut format,
                    1,
                )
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
                    (lib.create_buffer)(
                        display,
                        self.context,
                        sys::VAEncCodedBufferType,
                        room,
                        1,
                        ptr::null_mut(),
                        coded,
                    )
                },
                "vaCreateBuffer",
            )?;
        }
        Ok(())
    }

    /// Copies a picture into a surface, as NV12: the two colour planes woven into one.
    fn fill(&mut self, surface: Id, picture: &Planes) -> Result<()> {
        let (lib, display) = (self.lib, self.display);
        let (wide, high) = (self.shape.blocks.0 * 16, self.shape.blocks.1 * 16);
        // The surface seen as an image, where the driver allows that; otherwise an
        // image of our own, made once and kept, that is copied over afterwards.
        let mut derived: sys::VAImage = unsafe { zeroed() };
        let (image, _borrowed) = match self.image {
            Some(image) => (image, None),
            None => {
                if unsafe { (lib.derive_image)(display, surface, &mut derived) }
                    == sys::VA_STATUS_SUCCESS as Status
                {
                    // Given back when this function ends, however it ends.
                    (derived, Some(Image(lib, display, derived.image_id)))
                } else {
                    let mut format: sys::VAImageFormat = unsafe { zeroed() };
                    format.fourcc = sys::VA_FOURCC_NV12;
                    format.byte_order = LSB_FIRST;
                    format.bits_per_pixel = 12;
                    let mut image: sys::VAImage = unsafe { zeroed() };
                    ok(
                        unsafe {
                            (lib.create_image)(
                                display,
                                &mut format,
                                wide as c_int,
                                high as c_int,
                                &mut image,
                            )
                        },
                        "vaCreateImage",
                    )?;
                    self.image = Some(image);
                    (image, None)
                }
            }
        };
        let kept = self.image.is_some();
        let (rows, columns) = (image.height as usize, image.width as usize);
        let (pitches, offsets) = (
            image.pitches.map(|p| p as usize),
            image.offsets.map(|o| o as usize),
        );
        let size = image.data_size as usize;
        // NV12 is the brightness, then the colour: the second plane starts after the
        // first, and both lie inside what the driver says the image holds. What each
        // plane has to hold is checked by `write_nv12` against the slices it is given.
        let laid_out = image.format.fourcc == sys::VA_FOURCC_NV12
            && image.num_planes >= 2
            && offsets[0] <= offsets[1]
            && offsets[1] <= size;
        if !laid_out {
            bail!("the graphics card wants its pictures in a form this cannot make");
        }
        let written = {
            let mut mapped = ptr::null_mut();
            ok(
                unsafe { (lib.map_buffer)(display, image.buf, &mut mapped) },
                "vaMapBuffer",
            )?;
            // Unmapped when this block ends, however it ends.
            let _mapped = Mapped(lib, display, image.buf);
            if mapped.is_null() {
                bail!("the graphics card gave no memory for the picture");
            }
            // SAFETY: the driver has mapped `data_size` bytes there until the buffer is
            // unmapped, which is after `data` is last used.
            let data = unsafe { slice::from_raw_parts_mut(mapped.cast::<u8>(), size) };
            let (luma, chroma) = data.split_at_mut(offsets[1]);
            picture.write_nv12(
                &mut luma[offsets[0]..],
                pitches[0],
                chroma,
                pitches[1],
                columns,
                rows,
            )
        };
        written?;
        if kept {
            let (wide, high) = (columns as c_uint, rows as c_uint);
            ok(
                unsafe {
                    (lib.put_image)(
                        display,
                        surface,
                        image.image_id,
                        0,
                        0,
                        wide,
                        high,
                        0,
                        0,
                        wide,
                        high,
                    )
                },
                "vaPutImage",
            )?;
        }
        Ok(())
    }

    /// Hands the picture in `inputs[slot]` to the encoder with everything that describes
    /// it, and returns without waiting for the result.
    fn hand_over(&mut self, slot: usize, key: bool) -> Result<()> {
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
        ok(
            unsafe { (lib.begin_picture)(display, context, self.inputs[slot]) },
            "vaBeginPicture",
        )?;
        let rendered = ok(
            unsafe {
                (lib.render_picture)(
                    display,
                    context,
                    buffers.made.as_mut_ptr(),
                    buffers.made.len() as c_int,
                )
            },
            "vaRenderPicture",
        );
        // A picture begun has to be ended, whatever happened in between.
        let ended = ok(
            unsafe { (lib.end_picture)(display, context) },
            "vaEndPicture",
        );
        rendered.and(ended)?;
        self.count += 1;
        self.turn ^= 1;
        Ok(())
    }
}

impl Backend for Encoder {
    fn name(&self) -> &'static str {
        "VA-API: AMD or Intel"
    }

    /// Returns once the card has the picture, without waiting for it to be encoded.
    fn submit(&mut self, picture: Input<'_>, ts: u64, key: bool) -> Result<()> {
        let Input::Planes(picture) = picture else {
            bail!("this encoder takes planes");
        };
        if (picture.width(), picture.height()) != (self.shape.width, self.shape.height) {
            bail!("the picture changed size");
        }
        if self.pending.len() >= self.inputs.len() {
            bail!("the graphics card's encoder was handed more than it has room for");
        }
        let key = key || self.keys == 0 || self.count >= KEY_EVERY;
        let slot = self.slot;
        self.slot ^= 1;
        self.fill(self.inputs[slot], picture)?;
        self.hand_over(slot, key)?;
        self.pending.push_back(Pending { slot, ts });
        Ok(())
    }

    /// Waits for the oldest picture handed over and copies out what became of it.
    fn collect(&mut self, out: &mut Vec<u8>) -> Result<Option<Meta>> {
        let (lib, display) = (self.lib, self.display);
        let picture = self
            .pending
            .pop_front()
            .ok_or_else(|| anyhow!("nothing was handed over"))?;
        ok(
            unsafe { (lib.sync_surface)(display, self.inputs[picture.slot]) },
            "vaSyncSurface",
        )?;
        let coded = self.coded[picture.slot];
        out.clear();
        {
            let mut mapped = ptr::null_mut();
            ok(
                unsafe { (lib.map_buffer)(display, coded, &mut mapped) },
                "vaMapBuffer",
            )?;
            // Unmapped when this block ends.
            let _mapped = Mapped(lib, display, coded);
            let mut segment = mapped.cast::<sys::VACodedBufferSegment>();
            // SAFETY: mapped, a coded buffer is a chain of these, each saying where its
            // bytes are and how many, valid until it is unmapped.
            unsafe {
                while !segment.is_null() {
                    let part = &*segment;
                    if !part.buf.is_null() {
                        out.extend_from_slice(slice::from_raw_parts(
                            part.buf.cast::<u8>(),
                            part.size as usize,
                        ));
                    }
                    segment = part.next.cast();
                }
            }
        }
        if out.is_empty() {
            return Ok(None);
        }
        // Going by what came out, not by what was asked for: a driver that makes
        // something else than it was told is then found out by its check.
        Ok(Some(Meta {
            key: holds_key_frame(out),
            ts: picture.ts,
        }))
    }
}

/// A buffer mapped into memory, unmapped again when this goes.
struct Mapped(&'static Lib, Display, Id);

impl Drop for Mapped {
    fn drop(&mut self) {
        // SAFETY: mapped by whoever made this, and not used after.
        unsafe { (self.0.unmap_buffer)(self.1, self.2) };
    }
}

/// An image the driver lent for one picture, given back when this goes.
struct Image(&'static Lib, Display, Id);

impl Drop for Image {
    fn drop(&mut self) {
        // SAFETY: derived by whoever made this, and not used after.
        unsafe { (self.0.destroy_image)(self.1, self.2) };
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        let (lib, display) = (self.lib, self.display);
        // SAFETY: each is something this encoder made and has not given back; the
        // display goes last, and takes with it anything a failed start left behind.
        unsafe {
            for pending in self.pending.drain(..) {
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
                let mut surfaces = [
                    self.inputs[0],
                    self.inputs[1],
                    self.rebuilt[0],
                    self.rebuilt[1],
                ];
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
        self.bytes(
            sys::VAEncPackedHeaderDataBufferType,
            bytes.as_ptr().cast(),
            bytes.len(),
        )
    }

    fn bytes(&mut self, kind: sys::VABufferType, data: *const c_void, length: usize) -> Result<()> {
        let mut id = sys::VA_INVALID_ID;
        // SAFETY: `data` is `length` bytes, which the driver copies before returning.
        let status = unsafe {
            (self.lib.create_buffer)(
                self.display,
                self.context,
                kind,
                length as c_uint,
                1,
                data.cast_mut(),
                &mut id,
            )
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

/// Opens one graphics card and says with which profile, and by which of the driver's
/// two ways in, it encodes H.264.
fn open(
    lib: &'static Lib,
    node: &Path,
) -> Result<(File, Display, (sys::VAProfile, u8), sys::VAEntrypoint)> {
    let device = File::options()
        .read(true)
        .write(true)
        .open(node)
        .map_err(|err| anyhow!("the graphics card could not be opened: {err}"))?;
    // SAFETY: the descriptor is open and stays so for as long as the display, which
    // is closed again here unless it is the one returned.
    unsafe {
        let display = (lib.get_display)(device.as_raw_fd());
        if display.is_null() {
            bail!("the graphics card has no VA-API");
        }
        (lib.set_error_callback)(display, Some(quiet), ptr::null_mut());
        (lib.set_info_callback)(display, Some(quiet), ptr::null_mut());
        let (mut major, mut minor) = (0, 0);
        if (lib.initialize)(display, &mut major, &mut minor) == sys::VA_STATUS_SUCCESS as Status {
            let mut entrypoints = vec![0; (lib.max_entrypoints)(display).max(1) as usize];
            for profile in PROFILES {
                let mut count = 0;
                let status = (lib.query_entrypoints)(
                    display,
                    profile.0,
                    entrypoints.as_mut_ptr(),
                    &mut count,
                );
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
    bail!("the graphics card does not encode H.264 through VA-API")
}
