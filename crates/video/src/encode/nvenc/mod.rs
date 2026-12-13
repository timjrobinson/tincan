//! H.264 on an NVIDIA graphics card (NVENC). Nothing is linked: the driver's two libraries
//! are looked for when an encoder is first wanted, and a computer without them, or with a
//! driver too old, simply gets an error and the software encoder.
//!
//! The pictures come from memory: either already scaled and in YUV (`Planes`), or, when
//! the screen is sent at its own size, as the screen's own BGRA, which the card converts
//! itself (to BT.709 limited range like `Converter`, going by what the stream is marked
//! as; a test holds it to that). The card is reached through a CUDA context, which is the
//! one way that is the same on Linux and Windows.

// Without `codec` nothing uses this: it is then only being type-checked.
#![cfg_attr(not(feature = "codec"), allow(dead_code))]

mod sys;

use std::{
    ffi::{c_int, c_uint, c_void},
    ptr,
    sync::OnceLock,
};

use anyhow::{anyhow, bail, Result};
use libloading::Library;

use crate::{
    convert::Planes,
    encoded::{bitrate_for, Encoded},
};

#[cfg(windows)]
const LIBRARIES: (&str, &str) = ("nvEncodeAPI64.dll", "nvcuda.dll");
#[cfg(not(windows))]
const LIBRARIES: (&str, &str) = ("libnvidia-encode.so.1", "libcuda.so.1");

const fn guid(a: u32, b: u16, c: u16, d: [u8; 8]) -> sys::GUID {
    sys::GUID {
        Data1: a,
        Data2: b,
        Data3: c,
        Data4: d,
    }
}
const H264: sys::GUID = guid(0x6bc82762, 0x4e63, 0x4ca4, [0xaa, 0x85, 0x1e, 0x50, 0xf3, 0x21, 0xf6, 0xbf]);
const HIGH: sys::GUID = guid(0xe7cbc309, 0x4f7a, 0x4b89, [0xaf, 0x2a, 0xd5, 0x37, 0xc9, 0x2b, 0xe3, 0x10]);
/// The middle of the presets: far faster than a screen needs on any card that has an
/// encoder, and it leaves the card to the game.
const PRESET: sys::GUID = guid(0x90a7b826, 0xdf06, 0x4862, [0xb9, 0xd2, 0xcd, 0x6d, 0x73, 0xa0, 0x86, 0x81]);
const NO_KEY_FRAMES: u32 = 0xffff_ffff;
/// How many 16 by 16 blocks a second H.264's level 5.1 allows.
const LEVEL_51_BLOCKS: usize = 983_040;

/// What the header's `NVENCAPI_STRUCT_VERSION` works out; `high` is the top bit some have.
const fn version(of: u32, high: bool) -> u32 {
    sys::NVENCAPI_VERSION | (of << 16) | (0x7 << 28) | if high { 1 << 31 } else { 0 }
}

type Context = *mut c_void;

struct Driver {
    api: sys::NV_ENCODE_API_FUNCTION_LIST,
    device_get: unsafe extern "C" fn(*mut c_int, c_int) -> c_int,
    ctx_create: unsafe extern "C" fn(*mut Context, c_uint, c_int) -> c_int,
    ctx_push: unsafe extern "C" fn(Context) -> c_int,
    ctx_pop: unsafe extern "C" fn(*mut Context) -> c_int,
    ctx_destroy: unsafe extern "C" fn(Context) -> c_int,
    /// Kept so the functions above stay loaded, for as long as the program runs.
    _libraries: (Library, Library),
}

// SAFETY: plain function pointers into libraries that are never unloaded; both interfaces
// may be called from any thread.
unsafe impl Send for Driver {}
unsafe impl Sync for Driver {}

fn driver() -> Result<&'static Driver> {
    static DRIVER: OnceLock<std::result::Result<Driver, String>> = OnceLock::new();
    DRIVER
        .get_or_init(|| load().map_err(|err| format!("{err:#}")))
        .as_ref()
        .map_err(|err| anyhow!("{err}"))
}

fn load() -> Result<Driver> {
    // SAFETY: these are the driver's own libraries, loaded by name from the system's
    // library path, and the symbols have the signatures their headers give.
    unsafe {
        let encode = Library::new(LIBRARIES.0).map_err(|_| anyhow!("no NVIDIA encoder on this computer"))?;
        let cuda = Library::new(LIBRARIES.1).map_err(|_| anyhow!("no CUDA on this computer"))?;
        let max_version: unsafe extern "C" fn(*mut u32) -> sys::NVENCSTATUS =
            *encode.get(b"NvEncodeAPIGetMaxSupportedVersion\0")?;
        let create: unsafe extern "C" fn(*mut sys::NV_ENCODE_API_FUNCTION_LIST) -> sys::NVENCSTATUS =
            *encode.get(b"NvEncodeAPICreateInstance\0")?;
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
        let init: unsafe extern "C" fn(c_uint) -> c_int = *cuda.get(b"cuInit\0")?;
        if init(0) != 0 {
            bail!("CUDA would not start");
        }
        Ok(Driver {
            api,
            device_get: *cuda.get(b"cuDeviceGet\0")?,
            ctx_create: *cuda.get(b"cuCtxCreate_v2\0")?,
            ctx_push: *cuda.get(b"cuCtxPushCurrent_v2\0")?,
            ctx_pop: *cuda.get(b"cuCtxPopCurrent_v2\0")?,
            ctx_destroy: *cuda.get(b"cuCtxDestroy_v2\0")?,
            _libraries: (encode, cuda),
        })
    }
}

/// Whether this computer has an encoder of this kind that works: one is started and
/// stopped to find out, the first time this is asked.
pub fn available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| Encoder::new(1280, 720, 60).is_ok())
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
    out: Vec<u8>,
    /// See `set_overlapped`.
    overlapped: bool,
    /// A picture has been handed over whose result has not been collected.
    pending: bool,
}

const YUV: usize = 0;
const BGRA: usize = 1;
const FORMATS: [sys::NV_ENC_BUFFER_FORMAT; 2] = [sys::NV_ENC_BUFFER_FORMAT_IYUV, sys::NV_ENC_BUFFER_FORMAT_ARGB];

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
            Err(anyhow!("the NVIDIA encoder failed ({}: {status})", stringify!($name)))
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
            if (driver.device_get)(&mut device, 0) != 0 || (driver.ctx_create)(&mut context, 0, device) != 0 {
                bail!("the graphics card could not be reached");
            }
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
            out: Vec::new(),
            overlapped: false,
            pending: false,
        };

        let mut open = sys::NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS {
            version: version(1, false),
            deviceType: sys::NV_ENC_DEVICE_TYPE_CUDA,
            device: context,
            apiVersion: sys::NVENCAPI_VERSION,
            ..Default::default()
        };
        call!(driver, nvEncOpenEncodeSessionEx(&mut open, &mut encoder.session))?;
        let session = encoder.session;

        // The card's own settings for a live picture, then ours on top.
        let tuning = sys::NV_ENC_TUNING_INFO_LOW_LATENCY;
        let mut preset = sys::NV_ENC_PRESET_CONFIG {
            version: version(4, true),
            ..Default::default()
        };
        preset.presetCfg.version = version(8, true);
        call!(driver, nvEncGetEncodePresetConfigEx(session, H264, PRESET, tuning, &mut preset))?;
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
        if (width / 16) * (height / 16) * fps as usize > LEVEL_51_BLOCKS {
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

    /// The card takes about 9 ms over a 4K picture, during which the thread that asked
    /// only waits. Overlapped, a call hands its picture over and returns the result of the
    /// one before, which has had until now to finish: whatever the caller does between
    /// calls (reading the screen) then runs alongside the encoding, at the price of each
    /// picture leaving one call late.
    pub fn set_overlapped(&mut self, overlapped: bool) {
        self.overlapped = overlapped;
    }

    /// As `codec::Encoder::encode`.
    pub fn encode(&mut self, picture: &Planes, ts: u64, key: bool) -> Result<Option<Encoded<'_>>> {
        if (picture.width, picture.height) != self.size {
            bail!("the picture changed size");
        }
        let (w, h) = self.size;
        self.submit(YUV, ts, key, |to, pitch| {
            // Three planes one after the other, each row `pitch` apart (half that for the
            // two of colour, which are half the size each way).
            let half = pitch.div_ceil(2);
            let planes = [
                (&picture.y, w, h, pitch, 0),
                (&picture.u, w / 2, h / 2, half, pitch * h),
                (&picture.v, w / 2, h / 2, half, pitch * h + half * (h / 2)),
            ];
            for (plane, width, height, pitch, offset) in planes {
                for (row, line) in plane.chunks_exact(width).take(height).enumerate() {
                    // SAFETY: the locked buffer holds a picture of this size and format
                    // at this pitch, so every row written lies inside it.
                    unsafe { ptr::copy_nonoverlapping(line.as_ptr(), to.add(offset + row * pitch), width) };
                }
            }
        })
    }

    /// As `codec::Encoder::encode_bgra`.
    pub fn encode_bgra(&mut self, bgra: &[u8], stride: usize, ts: u64, key: bool) -> Result<Option<Encoded<'_>>> {
        let (w, h) = self.size;
        if stride < w * 4 || bgra.len() < stride * (h - 1) + w * 4 {
            bail!("the picture changed size");
        }
        self.submit(BGRA, ts, key, |to, pitch| {
            for (row, line) in bgra.chunks(stride).take(h).enumerate() {
                // SAFETY: as above; `pitch` is in bytes and at least four a pixel.
                unsafe { ptr::copy_nonoverlapping(line.as_ptr(), to.add(row * pitch), w * 4) };
            }
        })
    }

    /// Has `fill` write a picture into the input of this `format` (given where it starts
    /// and how far apart its rows are, in bytes), encodes it and collects the result: its
    /// own, or overlapped, that of the picture before.
    fn submit(
        &mut self,
        format: usize,
        ts: u64,
        key: bool,
        fill: impl FnOnce(*mut u8, usize),
    ) -> Result<Option<Encoded<'_>>> {
        let (driver, session) = (self.driver, self.session);
        let (w, h) = self.size;
        let _current = Current::enter(driver, self.context)?;
        // The one before has to be out of the way first: there is one place for results,
        // and its picture may be in the input about to be written over.
        let before = if self.pending { self.collect()? } else { None };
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
        let needed = if format == BGRA { w * 4 } else { w };
        if lock.bufferDataPtr.is_null() || pitch < needed {
            call!(driver, nvEncUnlockInputBuffer(session, input))?;
            bail!("the NVIDIA encoder gave no room for the picture");
        }
        fill(lock.bufferDataPtr.cast(), pitch);
        call!(driver, nvEncUnlockInputBuffer(session, input))?;

        let mut params = sys::NV_ENC_PIC_PARAMS {
            version: version(6, true),
            inputWidth: w as u32,
            inputHeight: h as u32,
            // Counted in pixels for BGRA, where the lock counts bytes.
            inputPitch: if format == BGRA { (pitch / 4) as u32 } else { pitch as u32 },
            inputTimeStamp: ts,
            inputBuffer: input,
            outputBitstream: self.output,
            bufferFmt: FORMATS[format],
            pictureStruct: sys::NV_ENC_PIC_STRUCT_FRAME,
            ..Default::default()
        };
        if key {
            params.encodePicFlags = sys::NV_ENC_PIC_FLAG_FORCEIDR | sys::NV_ENC_PIC_FLAG_OUTPUT_SPSPPS;
        }
        call!(driver, nvEncEncodePicture(session, &mut params))?;
        self.pending = true;
        let (key, ts) = match if self.overlapped { before } else { self.collect()? } {
            Some(result) => result,
            None => return Ok(None),
        };
        Ok(Some(Encoded {
            key,
            ts,
            data: &self.out,
        }))
    }

    /// Waits for the picture handed over to be encoded and copies the result to `out`.
    /// Gives whether it is a key frame and the time it was handed over with. The context
    /// must be current.
    fn collect(&mut self) -> Result<Option<(bool, u64)>> {
        let (driver, session) = (self.driver, self.session);
        self.pending = false;
        let mut bits = sys::NV_ENC_LOCK_BITSTREAM {
            version: version(2, false),
            outputBitstream: self.output,
            ..Default::default()
        };
        call!(driver, nvEncLockBitstream(session, &mut bits))?;
        self.out.clear();
        if !bits.bitstreamBufferPtr.is_null() {
            // SAFETY: the encoder says this many bytes are at this address until unlocked.
            let encoded = unsafe {
                std::slice::from_raw_parts(bits.bitstreamBufferPtr.cast::<u8>(), bits.bitstreamSizeInBytes as usize)
            };
            self.out.extend_from_slice(encoded);
        }
        call!(driver, nvEncUnlockBitstream(session, self.output))?;
        if self.out.is_empty() {
            return Ok(None);
        }
        Ok(Some((bits.pictureType == sys::NV_ENC_PIC_TYPE_IDR, bits.outputTimeStamp)))
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        let api = &self.driver.api;
        // SAFETY: each thing is destroyed once, by the function that pairs with the one
        // that made it, the session last and the context after it.
        unsafe {
            if !self.session.is_null() {
                let current = Current::enter(self.driver, self.context);
                for input in self.inputs {
                    if let (false, Some(destroy)) = (input.is_null(), api.nvEncDestroyInputBuffer) {
                        destroy(self.session, input);
                    }
                }
                if let (false, Some(destroy)) = (self.output.is_null(), api.nvEncDestroyBitstreamBuffer) {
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
