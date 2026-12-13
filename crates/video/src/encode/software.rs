//! H.264 in software, through OpenH264, with the work spread over a few threads. No
//! profile is asked for: OpenH264 then makes constrained baseline, which every decoder
//! reads. It keeps to its bit rate by leaving pictures out when it has to.

use anyhow::{anyhow, bail, Result};
use openh264::{
    encoder::{
        BitRate, Complexity, EncoderConfig, FrameRate, FrameType, RateControlMode, UsageType,
        VuiConfig,
    },
    formats::YUVSlices,
    OpenH264API, Timestamp,
};
use openh264_sys2::{SEncParamExt, ENCODER_OPTION_SVC_ENCODE_PARAM_EXT, SM_FIXEDSLCNUM_SLICE};

use super::{bitrate_for, Backend, Input, Meta};

pub(crate) struct Software {
    inner: openh264::encoder::Encoder,
    size: (usize, usize),
    threads: u16,
    /// Whether the encoder has been told to cut each picture into slices, one a thread.
    sliced: bool,
    out: Vec<u8>,
    /// What became of the picture last handed over: it is encoded as it is handed over.
    result: Option<Meta>,
}

impl Software {
    pub fn new(width: usize, height: usize, fps: u32, threads: usize) -> Result<Self> {
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate_for(width, height, fps)))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .usage_type(UsageType::CameraVideoRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .complexity(Complexity::Low)
            // Keeps to the bit rate when the picture changes faster than it allows for.
            .skip_frames(true)
            .vui(VuiConfig::bt709());
        let inner = openh264::encoder::Encoder::with_api_config(OpenH264API::from_source(), config)
            .map_err(|err| anyhow!("could not start the video encoder: {err}"))?;
        Ok(Self {
            inner,
            size: (width, height),
            threads: threads.clamp(1, 8) as u16,
            sliced: false,
            out: Vec::new(),
            result: None,
        })
    }

    fn encode(
        &mut self,
        picture: &crate::picture::Planes,
        ts: u64,
        key: bool,
    ) -> Result<Option<Meta>> {
        let (w, h) = self.size;
        let source = YUVSlices::new(
            (picture.y(), picture.u(), picture.v()),
            (w, h),
            (w, w / 2, w / 2),
        );
        let mut key = key;
        if !self.sliced {
            self.sliced = true;
            // The encoder only uses more than one thread on a picture cut into slices,
            // and can only be told to once it is running: so the first picture is encoded
            // once for nothing.
            if self.threads > 1 {
                self.inner.encode(&source).map_err(|err| anyhow!("{err}"))?;
                self.slice();
            }
            key = true;
        }
        if key {
            self.inner.force_intra_frame();
        }
        let stream = self
            .inner
            .encode_at(&source, Timestamp::from_millis(ts / 1000))
            .map_err(|err| anyhow!("could not encode: {err}"))?;
        let kind = stream.frame_type();
        self.out.clear();
        stream.write_vec(&mut self.out);
        if self.out.is_empty() || matches!(kind, FrameType::Skip | FrameType::Invalid) {
            return Ok(None);
        }
        Ok(Some(Meta {
            key: kind == FrameType::IDR,
            ts,
        }))
    }

    fn slice(&mut self) {
        let mut params = SEncParamExt::default();
        // SAFETY: the encoder is initialised (it has encoded a frame), and both options
        // take a pointer to exactly this structure.
        unsafe {
            let raw = self.inner.raw_api();
            if raw.get_option(
                ENCODER_OPTION_SVC_ENCODE_PARAM_EXT,
                (&raw mut params).cast(),
            ) != 0
            {
                return;
            }
            params.iMultipleThreadIdc = self.threads;
            params.sSpatialLayers[0].sSliceArgument.uiSliceMode = SM_FIXEDSLCNUM_SLICE;
            params.sSpatialLayers[0].sSliceArgument.uiSliceNum = self.threads as u32;
            // If it is refused the encoder carries on as it was, on one thread.
            raw.set_option(
                ENCODER_OPTION_SVC_ENCODE_PARAM_EXT,
                (&raw mut params).cast(),
            );
        }
    }
}

impl Backend for Software {
    fn name(&self) -> &'static str {
        "OpenH264"
    }

    fn hardware(&self) -> bool {
        false
    }

    fn submit(&mut self, picture: Input<'_>, ts: u64, key: bool) -> Result<()> {
        let Input::Planes(picture) = picture else {
            bail!("this encoder takes planes");
        };
        if (picture.width(), picture.height()) != self.size {
            bail!("the picture changed size");
        }
        self.result = self.encode(picture, ts, key)?;
        Ok(())
    }

    fn collect(&mut self, out: &mut Vec<u8>) -> Result<Option<Meta>> {
        std::mem::swap(out, &mut self.out);
        Ok(self.result.take())
    }
}
