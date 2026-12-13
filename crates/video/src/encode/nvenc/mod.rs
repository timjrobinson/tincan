//! H.264 on an NVIDIA graphics card (NVENC). Nothing is linked: the driver's two libraries
//! are looked for when an encoder is first wanted, and a computer without them, or with a
//! driver too old, simply gets an error and the software encoder.
//!
//! The pictures come from memory: either already scaled and in YUV (`Planes`), or, when
//! the screen is sent at its own size, as the screen's own BGRA, which the card converts
//! itself (to BT.709 limited range like `Converter`, going by what the stream is marked
//! as; a test holds it to that). The card is reached through a CUDA context, which is the
//! one way that is the same on Linux and Windows.
//!
//! This has run, on Linux (an RTX 4090, driver 12.0 interface). On Windows it has only
//! been type-checked.

// Without `codec` nothing uses this: it is then only being type-checked.
#![cfg_attr(not(feature = "codec"), allow(dead_code))]

mod sys;

use std::{
    ffi::{c_int, c_uint, c_void},
    ptr, slice,
    sync::{Mutex, OnceLock},
};

use anyhow::{anyhow, bail, Result};
use libloading::Library;

use super::{
    bitrate_for, level_for, loader, probe,
    select::{Passing, Problem},
    Backend, Input, Meta,
};
use crate::picture::copy_rows;

#[cfg(windows)]
const LIBRARIES_NAMED: (&str, &str) = ("nvEncodeAPI64.dll", "nvcuda.dll");
#[cfg(not(windows))]
const LIBRARIES_NAMED: (&str, &str) = ("libnvidia-encode.so.1", "libcuda.so.1");

const fn guid(a: u32, b: u16, c: u16, d: [u8; 8]) -> sys::GUID {
    sys::GUID {
        Data1: a,
        Data2: b,
        Data3: c,
        Data4: d,
    }
}
const H264: sys::GUID = guid(
    0x6bc82762,
    0x4e63,
    0x4ca4,
    [0xaa, 0x85, 0x1e, 0x50, 0xf3, 0x21, 0xf6, 0xbf],
);
const HIGH: sys::GUID = guid(
    0xe7cbc309,
    0x4f7a,
    0x4b89,
    [0xaf, 0x2a, 0xd5, 0x37, 0xc9, 0x2b, 0xe3, 0x10],
);
/// The middle of the presets: far faster than a screen needs on any card that has an
/// encoder, and it leaves the card to the game.
const PRESET: sys::GUID = guid(
    0x90a7b826,
    0xdf06,
    0x4862,
    [0xb9, 0xd2, 0xcd, 0x6d, 0x73, 0xa0, 0x86, 0x81],
);
const NO_KEY_FRAMES: u32 = 0xffff_ffff;

/// What the header's `NVENCAPI_STRUCT_VERSION` works out; `high` is the top bit some have.
const fn version(of: u32, high: bool) -> u32 {
    sys::NVENCAPI_VERSION | (of << 16) | (0x7 << 28) | if high { 1 << 31 } else { 0 }
}

type Context = *mut c_void;

struct Driver {
    api: sys::NV_ENCODE_API_FUNCTION_LIST,
    init: unsafe extern "C" fn(c_uint) -> c_int,
    device_get: unsafe extern "C" fn(*mut c_int, c_int) -> c_int,
    ctx_create: unsafe extern "C" fn(*mut Context, c_uint, c_int) -> c_int,
    ctx_push: unsafe extern "C" fn(Context) -> c_int,
    ctx_pop: unsafe extern "C" fn(*mut Context) -> c_int,
    ctx_destroy: unsafe extern "C" fn(Context) -> c_int,
}

// SAFETY: plain function pointers into libraries that are never unloaded; both interfaces
// may be called from any thread.
unsafe impl Send for Driver {}
unsafe impl Sync for Driver {}

/// The driver's two libraries, which stay loaded for as long as the program runs. A
/// computer without them has no NVIDIA card, or no driver for it, and that is known
/// from here without anything of the driver's having been called.
fn libraries() -> Result<&'static (Library, Library)> {
    static LIBRARIES: OnceLock<std::result::Result<(Library, Library), String>> = OnceLock::new();
    loader::once(&LIBRARIES, || {
        // SAFETY: these are the driver's own libraries, loaded by name from where the
        // system keeps them (`loader::open`).
        unsafe {
            let encode = loader::open(LIBRARIES_NAMED.0)
                .map_err(|_| anyhow!("no NVIDIA encoder on this computer"))?;
            let cuda =
                loader::open(LIBRARIES_NAMED.1).map_err(|_| anyhow!("no CUDA on this computer"))?;
            Ok((encode, cuda))
        }
    })
}

/// The driver, ready to make encoders. What can be wrong up to the point where CUDA is
/// started does not change while the program runs, and is found out once. CUDA not
/// starting can be for want of memory or because the card is taken, so that is tried
/// again whenever this is asked, until it has started or failed for good.
fn driver() -> Result<&'static Driver> {
    static DRIVER: OnceLock<std::result::Result<Driver, String>> = OnceLock::new();
    static STARTED: Mutex<Option<std::result::Result<(), String>>> = Mutex::new(None);
    let driver = loader::once(&DRIVER, load)?;
    let mut started = STARTED.lock().unwrap_or_else(|e| e.into_inner());
    match &*started {
        Some(Ok(())) => {}
        Some(Err(why)) => bail!("{why}"),
        None => {
            // SAFETY: `cuInit` takes flags, of which there are none, and may be called
            // again after it failed.
            match cuda(unsafe { (driver.init)(0) }, "CUDA would not start") {
                Ok(()) => *started = Some(Ok(())),
                Err(err) => {
                    if !Problem::of(&err).passing {
                        *started = Some(Err(format!("{err:#}")));
                    }
                    return Err(err);
                }
            }
        }
    }
    Ok(driver)
}

fn load() -> Result<Driver> {
    let (encode, cuda) = libraries()?;
    // SAFETY: the symbols have the signatures the libraries' headers give.
    unsafe {
        let max_version: unsafe extern "C" fn(*mut u32) -> sys::NVENCSTATUS =
            *encode.get(b"NvEncodeAPIGetMaxSupportedVersion\0")?;
        let create: unsafe extern "C" fn(
            *mut sys::NV_ENCODE_API_FUNCTION_LIST,
        ) -> sys::NVENCSTATUS = *encode.get(b"NvEncodeAPICreateInstance\0")?;
        let mut supported = 0u32;
        // The driver's answer has the major version above the minor's four bits.
        let wanted = (sys::NVENCAPI_MAJOR_VERSION << 4) | sys::NVENCAPI_MINOR_VERSION;
        if max_version(&mut supported) != sys::NV_ENC_SUCCESS || supported < wanted {
            bail!("the NVIDIA driver is too old for its encoder to be used");
        }
        let mut api = sys::NV_ENCODE_API_FUNCTION_LIST {
            version: version(2, false),
            ..Default::default()
        };
        if create(&mut api) != sys::NV_ENC_SUCCESS {
            bail!("the NVIDIA encoder would not start");
        }
        Ok(Driver {
            api,
            init: *cuda.get(b"cuInit\0")?,
            device_get: *cuda.get(b"cuDeviceGet\0")?,
            ctx_create: *cuda.get(b"cuCtxCreate_v2\0")?,
            ctx_push: *cuda.get(b"cuCtxPushCurrent_v2\0")?,
            ctx_pop: *cuda.get(b"cuCtxPopCurrent_v2\0")?,
            ctx_destroy: *cuda.get(b"cuCtxDestroy_v2\0")?,
        })
    }
}

/// Whether a failure of the encoder's is one that may be gone the next time, going by
/// the status it gave. The card out of memory, which is also what it says when all the
/// encoders it allows at once are taken (newer drivers say "incompatible client key"
/// for that); the encoder busy; and "generic", which is what is left when the driver
/// has no name for what went wrong, so nothing says it will go wrong again. Every other
/// status is about the card, the driver or what was asked of it, none of which change
/// while the program runs.
fn passing(status: sys::NVENCSTATUS) -> bool {
    matches!(
        status,
        sys::NV_ENC_ERR_OUT_OF_MEMORY
            | sys::NV_ENC_ERR_INCOMPATIBLE_CLIENT_KEY
            | sys::NV_ENC_ERR_ENCODER_BUSY
            | sys::NV_ENC_ERR_LOCK_BUSY
            | sys::NV_ENC_ERR_GENERIC
    )
}

/// The error for a function of the encoder's that gave `status`, saying which.
fn failed(function: &str, status: sys::NVENCSTATUS) -> anyhow::Error {
    let what = format!("the NVIDIA encoder failed ({function}: {status})");
    if passing(status) {
        anyhow::Error::new(Passing(what))
    } else {
        anyhow!(what)
    }
}

/// CUDA's numbers for: out of memory, the card given over to another program alone
/// (or its one place taken), and a failure it has no name for, which is what a card
/// gives after the computer has slept until its driver is loaded again.
const CUDA_PASSING: [c_int; 3] = [2, 46, 999];

/// Turns what a function of CUDA's gave into an error that says `what` went wrong,
/// marked as one that may pass where the number is one of `CUDA_PASSING`.
fn cuda(code: c_int, what: &str) -> Result<()> {
    if code == 0 {
        return Ok(());
    }
    let what = format!("{what} (CUDA: {code})");
    if CUDA_PASSING.contains(&code) {
        Err(anyhow::Error::new(Passing(what)))
    } else {
        Err(anyhow!(what))
    }
}

/// The name this encoder's notes go under (`probe::noted`).
const NOTE: &str = "nvenc";

/// What keeps this computer from encoding this way, if anything does: one encoder is
/// started and stopped to find out, each time this is asked. `select` is what asks, and
/// keeps the answer: for good, unless the problem is one that may pass.
///
/// A computer without the driver's libraries is told so at once. Otherwise the driver is
/// called for the first time here, and one that takes the program down at that would
/// take it down at every start: so it is called between a note left on disk and its
/// removal, as the encoders that have never run are, and a note found there keeps this
/// encoder from being tried until the program is updated. That is one small file
/// written and removed (10 ms, measured) around something that takes close to half a
/// second, once each time the program runs on a computer where the encoder works.
pub fn problem() -> Option<Problem> {
    if let Err(err) = libraries() {
        return Some(Problem::of(&err));
    }
    tried(probe::noted(NOTE, || Encoder::new(1280, 720, 60).map(drop)))
}

/// What trying to start an encoder between notes came to.
fn tried(outcome: std::result::Result<Result<()>, String>) -> Option<Problem> {
    match outcome {
        Ok(Ok(())) => None,
        Ok(Err(err)) => Some(Problem::of(&err)),
        // Not something that passes: the note stays until the program is updated.
        Err(left_alone) => Some(Problem::lasting(left_alone)),
    }
}

/// Makes the context the thread's current one until dropped.
struct Current<'a>(&'a Driver);

impl<'a> Current<'a> {
    fn enter(driver: &'a Driver, context: Context) -> Result<Self> {
        // SAFETY: `context` is one we created and have not destroyed.
        if unsafe { (driver.ctx_push)(context) } != 0 {
            bail!("the graphics card could not be reached");
        }
        Ok(Self(driver))
    }
}

impl Drop for Current<'_> {
    fn drop(&mut self) {
        let mut popped = ptr::null_mut();
        // SAFETY: pops what `enter` pushed on this same thread.
        unsafe { (self.0.ctx_pop)(&mut popped) };
    }
}

pub struct Encoder {
    driver: &'static Driver,
    context: Context,
    session: *mut c_void,
    /// Where pictures are put for the encoder: one for YUV, one for BGRA, each made when
    /// first needed.
    inputs: [*mut c_void; 2],
    output: *mut c_void,
    size: (usize, usize),
}

const YUV: usize = 0;
const BGRA: usize = 1;
const FORMATS: [sys::NV_ENC_BUFFER_FORMAT; 2] = [
    sys::NV_ENC_BUFFER_FORMAT_IYUV,
    sys::NV_ENC_BUFFER_FORMAT_ARGB,
];

/// Calls one of the encoder's functions, turning a failure into an error that says which.
macro_rules! call {
    ($driver:expr, $name:ident ( $($arg:expr),* )) => {{
        let function = $driver.api.$name.ok_or_else(|| anyhow!("the NVIDIA encoder is incomplete"))?;
        // SAFETY: the arguments are a session this encoder opened and structures of the
        // types and versions the function is declared to take.
        let status = unsafe { function($($arg),*) };
        if status == sys::NV_ENC_SUCCESS {
            Ok(())
        } else {
            Err(failed(stringify!($name), status))
        }
    }};
}

impl Encoder {
    /// For pictures of one size, `fps` of them a second.
    pub fn new(width: usize, height: usize, fps: u32) -> Result<Self> {
        if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            bail!("the picture has an odd size");
        }
        let driver = driver()?;
        let mut context = ptr::null_mut();
        let mut device = 0;
        // SAFETY: CUDA has been initialised; both calls fill in what they are pointed at.
        unsafe {
            cuda(
                (driver.device_get)(&mut device, 0),
                "there is no NVIDIA graphics card to reach",
            )?;
            cuda(
                (driver.ctx_create)(&mut context, 0, device),
                "the graphics card could not be reached",
            )?;
        }
        // Creating a context leaves it current: `Current` pops it when this function ends.
        let _current = Current(driver);
        // From here on dropping `encoder` lets go of whatever has been made so far.
        let mut encoder = Self {
            driver,
            context,
            session: ptr::null_mut(),
            inputs: [ptr::null_mut(); 2],
            output: ptr::null_mut(),
            size: (width, height),
        };

        let mut open = sys::NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS {
            version: version(1, false),
            deviceType: sys::NV_ENC_DEVICE_TYPE_CUDA,
            device: context,
            apiVersion: sys::NVENCAPI_VERSION,
            ..Default::default()
        };
        call!(
            driver,
            nvEncOpenEncodeSessionEx(&mut open, &mut encoder.session)
        )?;
        let session = encoder.session;

        // The card's own settings for a live picture, then ours on top.
        let tuning = sys::NV_ENC_TUNING_INFO_LOW_LATENCY;
        let mut preset = sys::NV_ENC_PRESET_CONFIG {
            version: version(4, true),
            ..Default::default()
        };
        preset.presetCfg.version = version(8, true);
        call!(
            driver,
            nvEncGetEncodePresetConfigEx(session, H264, PRESET, tuning, &mut preset)
        )?;
        let mut config = preset.presetCfg;
        config.version = version(8, true);
        config.profileGUID = HIGH;
        // No frame waits for a later one, and key frames only when asked for.
        config.gopLength = NO_KEY_FRAMES;
        config.frameIntervalP = 1;
        let bitrate = bitrate_for(width, height, fps);
        config.rcParams.rateControlMode = sys::NV_ENC_PARAMS_RC_CBR;
        config.rcParams.averageBitRate = bitrate;
        config.rcParams.maxBitRate = bitrate;
        // How far a moment may go over the rate: a quarter of a second's worth, which is
        // room for a key frame.
        config.rcParams.vbvBufferSize = bitrate / 4;
        config.rcParams.vbvInitialDelay = bitrate / 4;
        // SAFETY: the codec is H.264, so that is the member of the union the preset filled.
        let h264 = unsafe { &mut config.encodeCodecConfig.h264Config };
        h264.idrPeriod = NO_KEY_FRAMES;
        // Left to itself the card marks 4K at 60 as level 5.1, which stops at 30: a
        // decoder that goes by the mark would refuse it.
        if level_for(width, height, fps) > 51 {
            h264.level = 52;
        }
        // Every key frame carries what a viewer who has just arrived needs to decode it.
        h264.set_repeatSPSPPS(1);
        // A static screen is not padded out to the bit rate.
        h264.set_enableFillerDataInsertion(0);
        // What `Converter` makes: BT.709, limited range.
        let vui = &mut h264.h264VUIParameters;
        vui.videoSignalTypePresentFlag = 1;
        vui.videoFormat = 5;
        vui.videoFullRangeFlag = 0;
        vui.colourDescriptionPresentFlag = 1;
        vui.colourPrimaries = 1;
        vui.transferCharacteristics = 1;
        vui.colourMatrix = 1;

        let mut init = sys::NV_ENC_INITIALIZE_PARAMS {
            version: version(5, true),
            encodeGUID: H264,
            presetGUID: PRESET,
            encodeWidth: width as u32,
            encodeHeight: height as u32,
            darWidth: width as u32,
            darHeight: height as u32,
            frameRateNum: fps,
            frameRateDen: 1,
            enableEncodeAsync: 0,
            // The encoder decides the kind of each picture itself.
            enablePTD: 1,
            encodeConfig: &mut config,
            maxEncodeWidth: width as u32,
            maxEncodeHeight: height as u32,
            tuningInfo: tuning,
            ..Default::default()
        };
        call!(driver, nvEncInitializeEncoder(session, &mut init))?;

        let mut output = sys::NV_ENC_CREATE_BITSTREAM_BUFFER {
            version: version(1, false),
            ..Default::default()
        };
        call!(driver, nvEncCreateBitstreamBuffer(session, &mut output))?;
        encoder.output = output.bitstreamBuffer;
        Ok(encoder)
    }

    /// Has `fill` write a picture into the input of this `format` (given the memory the
    /// card has for it and how far apart its rows are, in bytes), and hands it to the
    /// card, which starts on it and returns.
    fn hand_over(
        &mut self,
        format: usize,
        ts: u64,
        key: bool,
        fill: impl FnOnce(&mut [u8], usize) -> Result<()>,
    ) -> Result<()> {
        let (driver, session) = (self.driver, self.session);
        let (w, h) = self.size;
        let _current = Current::enter(driver, self.context)?;
        if self.inputs[format].is_null() {
            let mut input = sys::NV_ENC_CREATE_INPUT_BUFFER {
                version: version(1, false),
                width: w as u32,
                height: h as u32,
                bufferFmt: FORMATS[format],
                ..Default::default()
            };
            call!(driver, nvEncCreateInputBuffer(session, &mut input))?;
            self.inputs[format] = input.inputBuffer;
        }
        let input = self.inputs[format];

        let mut lock = sys::NV_ENC_LOCK_INPUT_BUFFER {
            version: version(1, false),
            inputBuffer: input,
            ..Default::default()
        };
        call!(driver, nvEncLockInputBuffer(session, &mut lock))?;
        let pitch = lock.pitch as usize;
        // What the card has room for at this pitch: `h` rows of four bytes a pixel, or
        // of one with the two half-size planes of colour after them. No more than that
        // is ever claimed, and the copies refuse to write outside it.
        let room = if format == BGRA {
            (pitch >= w * 4).then(|| pitch * (h - 1) + w * 4)
        } else {
            let half = pitch.div_ceil(2);
            (pitch >= w).then(|| pitch * h + half * (h / 2) + half * (h / 2 - 1) + w / 2)
        };
        let filled = match (lock.bufferDataPtr.is_null(), room) {
            (false, Some(room)) => {
                // SAFETY: locked, the input buffer is a picture of this size and format
                // with rows `pitch` bytes apart, which is at least `room` bytes, ours
                // alone until it is unlocked below.
                fill(
                    unsafe { slice::from_raw_parts_mut(lock.bufferDataPtr.cast::<u8>(), room) },
                    pitch,
                )
            }
            _ => Err(anyhow!("the NVIDIA encoder gave no room for the picture")),
        };
        let unlocked = call!(driver, nvEncUnlockInputBuffer(session, input));
        filled?;
        unlocked?;

        let mut params = sys::NV_ENC_PIC_PARAMS {
            version: version(6, true),
            inputWidth: w as u32,
            inputHeight: h as u32,
            // Counted in pixels for BGRA, where the lock counts bytes.
            inputPitch: if format == BGRA {
                (pitch / 4) as u32
            } else {
                pitch as u32
            },
            inputTimeStamp: ts,
            inputBuffer: input,
            outputBitstream: self.output,
            bufferFmt: FORMATS[format],
            pictureStruct: sys::NV_ENC_PIC_STRUCT_FRAME,
            ..Default::default()
        };
        if key {
            params.encodePicFlags =
                sys::NV_ENC_PIC_FLAG_FORCEIDR | sys::NV_ENC_PIC_FLAG_OUTPUT_SPSPPS;
        }
        call!(driver, nvEncEncodePicture(session, &mut params))
    }
}

impl Backend for Encoder {
    fn name(&self) -> &'static str {
        "NVIDIA"
    }

    fn accepts_bgra(&self) -> bool {
        true
    }

    /// The card takes about 9 ms over a 4K picture. This returns as soon as the card
    /// has the picture; `collect` is what waits.
    fn submit(&mut self, picture: Input<'_>, ts: u64, key: bool) -> Result<()> {
        let (w, h) = self.size;
        match picture {
            Input::Planes(picture) => {
                if (picture.width(), picture.height()) != self.size {
                    bail!("the picture changed size");
                }
                self.hand_over(YUV, ts, key, |to, pitch| Ok(picture.write_i420(to, pitch)?))
            }
            Input::Bgra(frame) => {
                if frame.width() < w || frame.height() < h {
                    bail!("the picture changed size");
                }
                self.hand_over(BGRA, ts, key, |to, pitch| {
                    Ok(copy_rows(
                        frame.data(),
                        frame.stride(),
                        to,
                        pitch,
                        w * 4,
                        h,
                    )?)
                })
            }
        }
    }

    /// Waits for the picture handed over to be encoded and copies the result to `out`.
    fn collect(&mut self, out: &mut Vec<u8>) -> Result<Option<Meta>> {
        let (driver, session) = (self.driver, self.session);
        let _current = Current::enter(driver, self.context)?;
        let mut bits = sys::NV_ENC_LOCK_BITSTREAM {
            version: version(2, false),
            outputBitstream: self.output,
            ..Default::default()
        };
        call!(driver, nvEncLockBitstream(session, &mut bits))?;
        out.clear();
        if !bits.bitstreamBufferPtr.is_null() {
            // SAFETY: the encoder says this many bytes are at this address until unlocked.
            let encoded = unsafe {
                slice::from_raw_parts(
                    bits.bitstreamBufferPtr.cast::<u8>(),
                    bits.bitstreamSizeInBytes as usize,
                )
            };
            out.extend_from_slice(encoded);
        }
        call!(driver, nvEncUnlockBitstream(session, self.output))?;
        if out.is_empty() {
            return Ok(None);
        }
        Ok(Some(Meta {
            key: bits.pictureType == sys::NV_ENC_PIC_TYPE_IDR,
            ts: bits.outputTimeStamp,
        }))
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        let api = &self.driver.api;
        // SAFETY: each thing is destroyed once, by the function that pairs with the one
        // that made it, the session last and the context after it.
        unsafe {
            // Without the context there is no reaching the session: what it holds then
            // goes with the context, rather than being given back through nothing.
            if let (false, Ok(current)) = (
                self.session.is_null(),
                Current::enter(self.driver, self.context),
            ) {
                for input in self.inputs {
                    if let (false, Some(destroy)) = (input.is_null(), api.nvEncDestroyInputBuffer) {
                        destroy(self.session, input);
                    }
                }
                if let (false, Some(destroy)) =
                    (self.output.is_null(), api.nvEncDestroyBitstreamBuffer)
                {
                    destroy(self.session, self.output);
                }
                if let Some(destroy) = api.nvEncDestroyEncoder {
                    destroy(self.session);
                }
                drop(current);
            }
            (self.driver.ctx_destroy)(self.context);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// Which failures are worth another try goes by what the driver says went wrong.
    #[test]
    fn a_card_that_is_busy_or_full_may_pass_and_one_that_is_missing_does_not() {
        for status in [
            sys::NV_ENC_ERR_OUT_OF_MEMORY,
            sys::NV_ENC_ERR_INCOMPATIBLE_CLIENT_KEY,
            sys::NV_ENC_ERR_ENCODER_BUSY,
            sys::NV_ENC_ERR_LOCK_BUSY,
            sys::NV_ENC_ERR_GENERIC,
        ] {
            let problem = Problem::of(&failed("nvEncOpenEncodeSessionEx", status));
            assert!(problem.passing, "{status}");
            assert_eq!(
                problem.why,
                format!("the NVIDIA encoder failed (nvEncOpenEncodeSessionEx: {status})")
            );
        }
        for status in [
            sys::NV_ENC_ERR_NO_ENCODE_DEVICE,
            sys::NV_ENC_ERR_UNSUPPORTED_DEVICE,
            sys::NV_ENC_ERR_INVALID_ENCODERDEVICE,
            sys::NV_ENC_ERR_INVALID_DEVICE,
            sys::NV_ENC_ERR_DEVICE_NOT_EXIST,
            sys::NV_ENC_ERR_INVALID_PARAM,
            sys::NV_ENC_ERR_UNSUPPORTED_PARAM,
            sys::NV_ENC_ERR_INVALID_VERSION,
            sys::NV_ENC_ERR_UNIMPLEMENTED,
        ] {
            let problem = Problem::of(&failed("nvEncOpenEncodeSessionEx", status));
            assert!(!problem.passing, "{status}");
            assert!(problem.why.contains(&status.to_string()));
        }
        assert!(cuda(0, "nothing").is_ok());
        for (code, passes) in [
            (2, true),
            (46, true),
            (999, true),
            (100, false),
            (101, false),
            (803, false),
        ] {
            let problem = Problem::of(&cuda(code, "CUDA would not start").unwrap_err());
            assert_eq!(problem.passing, passes, "{code}");
            assert_eq!(problem.why, format!("CUDA would not start (CUDA: {code})"));
        }
    }

    /// The driver is first called between a note and its removal, whatever comes of it,
    /// and a note left by a start that never came back keeps it from being called.
    #[test]
    fn a_driver_that_took_the_program_down_is_not_called_again() {
        let dir =
            std::env::temp_dir().join(format!("tincan-video-nvenc-notes-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let notes = (dir.clone(), "1.0".to_string());
        let path = dir.join("encoder-check");
        let noted = || fs::read_to_string(&path).unwrap_or_default();
        // It works, or fails in a way that returns: the note is there meanwhile only,
        // and a failure is as passing or lasting as it would be without one.
        let works = tried(probe::noted_in(Some(&notes), NOTE, || {
            assert_eq!(noted(), "1.0 nvenc\n");
            Ok(())
        }));
        assert_eq!(works, None);
        assert!(!path.exists());
        let busy = tried(probe::noted_in(Some(&notes), NOTE, || {
            Err(failed(
                "nvEncOpenEncodeSessionEx",
                sys::NV_ENC_ERR_OUT_OF_MEMORY,
            ))
        }));
        assert!(busy.is_some_and(|problem| problem.passing));
        let unfit = tried(probe::noted_in(Some(&notes), NOTE, || {
            Err(anyhow!("the NVIDIA driver is too old"))
        }));
        assert_eq!(
            unfit,
            Some(Problem::lasting("the NVIDIA driver is too old"))
        );
        assert!(!path.exists());
        // The program went down in the middle: the note was never removed.
        fs::write(&path, "1.0 nvenc\n").unwrap();
        let mut called = false;
        let left = tried(probe::noted_in(Some(&notes), NOTE, || {
            called = true;
            Ok(())
        }));
        assert!(!called);
        // Not to be tried again in a minute either.
        assert_eq!(left, Some(Problem::lasting(probe::LEFT_ALONE)));
        assert_eq!(noted(), "1.0 nvenc\n");
        // The next version tries again, and tidies the old note away.
        let next = (dir.clone(), "1.1".to_string());
        assert_eq!(tried(probe::noted_in(Some(&next), NOTE, || Ok(()))), None);
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// On a computer with the card, the real thing: it starts, and leaves no problem.
    #[test]
    fn the_card_here_starts_or_says_why_not() {
        match problem() {
            None => println!("NVENC works here"),
            Some(problem) => {
                assert!(!problem.why.is_empty());
                println!("NVENC: {} (passing: {})", problem.why, problem.passing);
            }
        }
    }
}
