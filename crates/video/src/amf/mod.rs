//! H.264 on an AMD graphics card on Windows, through AMD's Advanced Media Framework
//! (AMF), which comes with the card's driver. Nothing is linked: `amfrt64.dll` is looked
//! for when an encoder is first wanted. (On Linux the same cards are reached through
//! VA-API: `vaapi`.)
//!
//! AMF is a set of objects, each a pointer to a table of functions (`sys`), driven here
//! the way FFmpeg drives it: a context on Direct3D 11, the encoder component, pictures
//! put into surfaces in ordinary memory as NV12, results asked for until one is there.
//!
//! **Written on Linux and never run.** So nothing here is trusted until `problem` has
//! had it encode a few pictures and our own decoder has read them back (`check`): a
//! driver this goes wrong with gets the software encoder.

// Without `codec` nothing uses this: it is then only being type-checked.
#![cfg_attr(not(feature = "codec"), allow(dead_code))]

mod sys;

use std::{
    ffi::c_void,
    mem::zeroed,
    ptr, slice,
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Result};
use libloading::Library;

use crate::{
    convert::Planes,
    encoded::{bitrate_for, level_for, Card, Encoded},
};

const LIBRARY: &str = "amfrt64.dll";
/// The version of the interface this was written to, as `AMF_FULL_VERSION` works it out.
const VERSION: u64 = (sys::AMF_VERSION_MAJOR as u64) << 48
    | (sys::AMF_VERSION_MINOR as u64) << 32
    | (sys::AMF_VERSION_RELEASE as u64) << 16
    | sys::AMF_VERSION_BUILD_NUM as u64;
/// `IID_AMFBuffer`: what the encoder's results are.
const BUFFER: sys::AMFGuid = sys::AMFGuid {
    data1: 0xb04b_7248,
    data2: 0xb6f0,
    data3: 0x4321,
    data41: 0xb6,
    data42: 0x91,
    data43: 0xba,
    data44: 0xa4,
    data45: 0x74,
    data46: 0x0f,
    data47: 0x9f,
    data48: 0xcb,
};
/// `AMF_VIDEO_CONVERTER_COLOR_PROFILE_709`, and BT.709 as the stream's own headers
/// number it.
const PROFILE_709: i64 = 1;
const BT709: i64 = 1;
/// How long a picture may take before the encoder is given up on.
const PATIENCE: Duration = Duration::from_secs(2);
/// Above this many 16 by 16 blocks a second (1080p at 60) the encoder is told to favour
/// speed.
const FAST_ABOVE: usize = 522_240;

struct Lib {
    factory: *mut sys::AMFFactory,
    /// Kept so the factory stays loaded, for as long as the program runs.
    _library: Library,
}

// SAFETY: the factory is AMF's one global object, which may be used from any thread.
unsafe impl Send for Lib {}
unsafe impl Sync for Lib {}

fn lib() -> Result<&'static Lib> {
    static LIB: OnceLock<std::result::Result<Lib, String>> = OnceLock::new();
    LIB.get_or_init(|| load().map_err(|err| format!("{err:#}")))
        .as_ref()
        .map_err(|err| anyhow!("{err}"))
}

fn load() -> Result<Lib> {
    // SAFETY: the driver's own library, loaded by name from the system's library path,
    // and `AMFInit` has the signature its header gives.
    unsafe {
        let library = Library::new(LIBRARY).map_err(|_| anyhow!("no AMD encoder on this computer"))?;
        let init: unsafe extern "C" fn(u64, *mut *mut sys::AMFFactory) -> sys::AMF_RESULT = *library.get(b"AMFInit\0")?;
        let mut factory = ptr::null_mut();
        if init(VERSION, &mut factory) != sys::AMF_OK || factory.is_null() {
            bail!("the AMD encoder would not start");
        }
        Ok(Lib {
            factory,
            _library: library,
        })
    }
}

/// What keeps this computer from encoding this way, if anything does: no such card or
/// driver, or one whose output our decoder cannot read. Found out by trying, the first
/// time this is asked.
pub fn problem() -> Option<&'static str> {
    static PROBLEM: OnceLock<Option<String>> = OnceLock::new();
    PROBLEM
        .get_or_init(|| crate::check::problem(Encoder::new))
        .as_deref()
}

/// Calls a function of one of AMF's objects through its table.
macro_rules! call {
    ($object:expr, $name:ident ( $($arg:expr),* )) => {{
        let object = $object;
        // SAFETY: `object` is a live AMF object of the type whose table this is, and the
        // arguments are of the types the function is declared to take.
        unsafe {
            match (*(*object).pVtbl).$name {
                Some(function) => function(object $(, $arg)*),
                None => unreachable!("AMF's tables have every function"),
            }
        }
    }};
}

/// Turns a failure into an error that says which call it was.
fn ok(result: sys::AMF_RESULT, what: &str) -> Result<()> {
    if result == sys::AMF_OK {
        Ok(())
    } else {
        Err(anyhow!("the AMD encoder failed ({what}: {result})"))
    }
}

/// A name as AMF takes them: UTF-16, ended by a zero.
fn wide(name: &str) -> Vec<sys::wchar_t> {
    name.encode_utf16().chain([0]).collect()
}

fn int(value: i64) -> sys::AMFVariantStruct {
    // SAFETY: all zeroes is an empty variant.
    let mut variant: sys::AMFVariantStruct = unsafe { zeroed() };
    variant.type_ = sys::AMF_VARIANT_INT64;
    variant.__bindgen_anon_1.int64Value = value;
    variant
}

fn flag(value: bool) -> sys::AMFVariantStruct {
    // SAFETY: as above.
    let mut variant: sys::AMFVariantStruct = unsafe { zeroed() };
    variant.type_ = sys::AMF_VARIANT_BOOL;
    variant.__bindgen_anon_1.boolValue = value as sys::amf_bool;
    variant
}

pub struct Encoder {
    context: *mut sys::AMFContext,
    encoder: *mut sys::AMFComponent,
    size: (usize, usize),
    /// How many pictures have been handed over whose results have not been collected.
    pending: usize,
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
        let mut encoder = Self {
            context: ptr::null_mut(),
            encoder: ptr::null_mut(),
            size: (width, height),
            pending: 0,
            overlapped: false,
            out: Vec::new(),
        };
        // From here `Drop` gives back whatever has been made.
        ok(call!(lib.factory, CreateContext(&mut encoder.context)), "CreateContext")?;
        ok(call!(encoder.context, InitDX11(ptr::null_mut(), sys::AMF_DX11_0)), "InitDX11")?;
        let name = wide("AMFVideoEncoderVCE_AVC");
        ok(
            call!(lib.factory, CreateComponent(encoder.context, name.as_ptr(), &mut encoder.encoder)),
            "CreateComponent",
        )?;

        let bitrate = bitrate_for(width, height, fps) as i64;
        let blocks = width.div_ceil(16) * height.div_ceil(16) * fps as usize;
        let mut picture: sys::AMFVariantStruct = unsafe { zeroed() };
        picture.type_ = sys::AMF_VARIANT_SIZE;
        picture.__bindgen_anon_1.sizeValue = sys::AMFSize {
            width: width as i32,
            height: height as i32,
        };
        let mut pace: sys::AMFVariantStruct = unsafe { zeroed() };
        pace.type_ = sys::AMF_VARIANT_RATE;
        pace.__bindgen_anon_1.rateValue = sys::AMFRate { num: fps, den: 1 };
        // The usage comes first: it sets everything else to what suits it. Without these
        // the stream would not be the one wanted, so a refusal ends it.
        let needed = [
            ("Usage", int(sys::AMF_VIDEO_ENCODER_USAGE_LOW_LATENCY as i64)),
            ("FrameSize", picture),
            ("FrameRate", pace),
            ("RateControlMethod", int(sys::AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD_CBR as i64)),
            ("TargetBitrate", int(bitrate)),
            // No key frames but the ones asked for, which is also what lets them be
            // asked for.
            ("IDRPeriod", int(0)),
        ];
        // And these it may not know, or not on this card: it does without.
        let preset = if blocks > FAST_ABOVE {
            sys::AMF_VIDEO_ENCODER_QUALITY_PRESET_SPEED
        } else {
            sys::AMF_VIDEO_ENCODER_QUALITY_PRESET_BALANCED
        };
        let wished = [
            // Nothing held back to be shown later. (A card that cannot do that anyway may
            // not know the setting.)
            ("BPicturesPattern", int(0)),
            ("Profile", int(sys::AMF_VIDEO_ENCODER_PROFILE_HIGH as i64)),
            ("ProfileLevel", int(level_for(width, height, fps) as i64)),
            ("PeakBitrate", int(bitrate)),
            ("VBVBufferSize", int(bitrate / 2)),
            ("QualityPreset", int(preset as i64)),
            ("MaxNumRefFrames", int(1)),
            ("LowLatencyInternal", flag(true)),
            // A screen that is not changing needs few bits: none are to be made up to
            // reach the rate, and no picture left out to keep to it.
            ("FillerDataEnable", flag(false)),
            ("RateControlSkipFrameEnable", flag(false)),
            // The pictures are BT.709 in limited range, as `Converter` makes them.
            ("FullRangeColor", flag(false)),
            ("InColorProfile", int(PROFILE_709)),
            ("OutColorProfile", int(PROFILE_709)),
            ("OutColorPrimaries", int(BT709)),
            ("OutColorTransferChar", int(BT709)),
            // Lets asking for a result wait for it instead of being asked again.
            ("QueryTimeout", int(50)),
        ];
        for (name, value) in needed {
            let property = wide(name);
            ok(call!(encoder.encoder, SetProperty(property.as_ptr(), value)), name)?;
        }
        for (name, value) in wished {
            let property = wide(name);
            call!(encoder.encoder, SetProperty(property.as_ptr(), value));
        }
        ok(
            call!(encoder.encoder, Init(sys::AMF_SURFACE_NV12, width as i32, height as i32)),
            "Init",
        )?;
        Ok(encoder)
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
        if (picture.width, picture.height) != self.size {
            bail!("the picture changed size");
        }
        let (w, h) = self.size;
        let mut surface: *mut sys::AMFSurface = ptr::null_mut();
        ok(
            call!(
                self.context,
                AllocSurface(sys::AMF_MEMORY_HOST, sys::AMF_SURFACE_NV12, w as i32, h as i32, &mut surface)
            ),
            "AllocSurface",
        )?;
        let handed = self.hand_over(surface, picture, ts, key);
        // The encoder keeps its own hold on a surface it has taken.
        call!(surface, Release());
        handed?;
        self.pending += 1;
        if self.overlapped && self.pending == 1 {
            return Ok(None);
        }
        self.collect()
    }

    /// Copies the picture into the surface, as NV12, and gives it to the encoder.
    fn hand_over(&mut self, surface: *mut sys::AMFSurface, picture: &Planes, ts: u64, key: bool) -> Result<()> {
        let (w, h) = self.size;
        let (luma, chroma) = (call!(surface, GetPlaneAt(0)), call!(surface, GetPlaneAt(1)));
        if luma.is_null() || chroma.is_null() {
            bail!("the AMD encoder gave a surface without its planes");
        }
        let shape = |plane: *mut sys::AMFPlane| {
            (
                call!(plane, GetNative()).cast::<u8>(),
                call!(plane, GetHPitch()) as usize,
                call!(plane, GetWidth()) as usize,
                call!(plane, GetHeight()) as usize,
            )
        };
        let (y, y_pitch, y_wide, y_high) = shape(luma);
        let (uv, uv_pitch, uv_wide, uv_high) = shape(chroma);
        if y.is_null() || uv.is_null() || y_pitch < w || uv_pitch < w || y_wide < w || y_high < h || uv_wide < w / 2 || uv_high < h / 2 {
            bail!("the AMD encoder wants its pictures in a form this cannot make");
        }
        // SAFETY: each plane is at least its height in rows, `pitch` bytes apart and at
        // least as wide as what is written, as just checked.
        unsafe {
            for (row, from) in picture.y.chunks_exact(w).enumerate() {
                slice::from_raw_parts_mut(y.add(row * y_pitch), w).copy_from_slice(from);
            }
            let rows = picture.u.chunks_exact(w / 2).zip(picture.v.chunks_exact(w / 2));
            for (row, (u, v)) in rows.enumerate() {
                let to = slice::from_raw_parts_mut(uv.add(row * uv_pitch), w);
                for ((pair, u), v) in to.chunks_exact_mut(2).zip(u).zip(v) {
                    pair[0] = *u;
                    pair[1] = *v;
                }
            }
        }
        call!(surface, SetPts(ts as i64));
        if key {
            let kind = int(sys::AMF_VIDEO_ENCODER_PICTURE_TYPE_IDR as i64);
            for (name, value) in [("ForcePictureType", kind), ("InsertSPS", flag(true)), ("InsertPPS", flag(true))] {
                let property = wide(name);
                ok(call!(surface, SetProperty(property.as_ptr(), value)), name)?;
            }
        }
        let started = Instant::now();
        loop {
            let result = call!(self.encoder, SubmitInput(surface.cast()));
            // Full means it wants results collected first, which only happens if it is
            // further behind than this ever lets it get: wait for it.
            if result != sys::AMF_INPUT_FULL || started.elapsed() > PATIENCE {
                return ok(result, "SubmitInput");
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Waits for the oldest picture handed over and copies out what became of it.
    fn collect(&mut self) -> Result<Option<Encoded<'_>>> {
        let started = Instant::now();
        let mut data: *mut sys::AMFData = ptr::null_mut();
        loop {
            let result = call!(self.encoder, QueryOutput(&mut data));
            if !data.is_null() {
                break;
            }
            if result != sys::AMF_OK && result != sys::AMF_REPEAT {
                return ok(result, "QueryOutput").map(|()| None);
            }
            if started.elapsed() > PATIENCE {
                bail!("the AMD encoder stopped answering");
            }
            thread::sleep(Duration::from_millis(1));
        }
        self.pending -= 1;
        let mut buffer: *mut sys::AMFBuffer = ptr::null_mut();
        let result = call!(data, QueryInterface(&BUFFER, ptr::from_mut(&mut buffer).cast::<*mut c_void>()));
        call!(data, Release());
        ok(result, "QueryInterface")?;
        if buffer.is_null() {
            bail!("the AMD encoder gave a result with nothing in it");
        }
        let (bytes, length) = (call!(buffer, GetNative()).cast::<u8>(), call!(buffer, GetSize()));
        self.out.clear();
        if !bytes.is_null() {
            // SAFETY: the buffer holds `length` bytes there until it is released.
            self.out.extend_from_slice(unsafe { slice::from_raw_parts(bytes, length) });
        }
        let ts = call!(buffer, GetPts()) as u64;
        let name = wide("OutputDataType");
        let mut kind = int(-1);
        call!(buffer, GetProperty(name.as_ptr(), &mut kind));
        call!(buffer, Release());
        if self.out.is_empty() {
            return Ok(None);
        }
        // SAFETY: a number was put there, and a number is what the encoder puts there.
        let key = unsafe { kind.__bindgen_anon_1.int64Value } == sys::AMF_VIDEO_ENCODER_OUTPUT_DATA_TYPE_IDR as i64;
        Ok(Some(Encoded {
            key,
            ts,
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
        if !self.encoder.is_null() {
            call!(self.encoder, Terminate());
            call!(self.encoder, Release());
        }
        if !self.context.is_null() {
            call!(self.context, Terminate());
            call!(self.context, Release());
        }
    }
}
