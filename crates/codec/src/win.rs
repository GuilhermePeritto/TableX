//! Media Foundation encoder/decoder, tuned for latency.
//!
//! Encoder: the GPU vendor's hardware MFT (NVENC / Quick Sync / AMF) fed with
//! NV12 D3D11 textures straight from capture. Low-latency mode, CBR, no
//! B-frames, keyframes only on demand. Falls back to Microsoft's software
//! H.264 encoder when no hardware one exists.
//! Decoder: Microsoft's DXVA decoder MFT on the shared D3D11 device, low-latency
//! mode, output kept on the GPU for the presenter.
//!
//! Hardware MFTs are asynchronous (event driven); [`Mft`] wraps both kinds
//! behind one synchronous "frame in → frame out" call.

use std::mem::ManuallyDrop;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use tablex_capture::NativeSurface;
use windows::Win32::Foundation::{E_FAIL, VARIANT_FALSE, VARIANT_TRUE};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_UI4};
use windows::core::{GUID, IUnknown, Interface, PWSTR};

use super::*;

fn os(e: windows::core::Error) -> CodecError {
    CodecError::Os(e.to_string())
}

/// How long the first input request may take: hardware encoders (NVENC)
/// set up their session on the first frame, which can take well over the
/// per-frame wait.
const FIRST_INPUT_WAIT: Duration = Duration::from_secs(1);

/// COM (MTA) for the calling thread + Media Foundation, once per process.
fn startup() -> Result<(), CodecError> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    static MF: OnceLock<Result<(), String>> = OnceLock::new();
    MF.get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }.map_err(|e| e.to_string()))
        .clone()
        .map_err(CodecError::Os)
}

fn subtype(codec: VideoCodec) -> GUID {
    match codec {
        VideoCodec::H264 => MFVideoFormat_H264,
        VideoCodec::Hevc => MFVideoFormat_HEVC,
    }
}

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

fn var_u32(v: u32) -> VARIANT {
    let mut var = VARIANT::default();
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_UI4;
        inner.Anonymous.ulVal = v;
    }
    var
}

fn var_bool(v: bool) -> VARIANT {
    let mut var = VARIANT::default();
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_BOOL;
        inner.Anonymous.boolVal = if v { VARIANT_TRUE } else { VARIANT_FALSE };
    }
    var
}

/// Lists MFTs of `category` converting `input` → `output`, best first.
fn enum_mfts(
    category: GUID,
    flags: MFT_ENUM_FLAG,
    input: Option<GUID>,
    output: Option<GUID>,
) -> Vec<IMFActivate> {
    let info = |g: GUID| MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: g,
    };
    let (i, o) = (input.map(info), output.map(info));
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    let ok = unsafe {
        MFTEnumEx(
            category,
            flags | MFT_ENUM_FLAG_SORTANDFILTER,
            i.as_ref().map(|x| x as *const _),
            o.as_ref().map(|x| x as *const _),
            &mut list,
            &mut count,
        )
    };
    if ok.is_err() || list.is_null() {
        return Vec::new();
    }
    let found = unsafe { std::slice::from_raw_parts_mut(list, count as usize) }
        .iter_mut()
        .filter_map(Option::take)
        .collect();
    unsafe { CoTaskMemFree(Some(list as *const _)) };
    found
}

/// LUID of the adapter the shared D3D11 device runs on, as MF stores it.
fn our_adapter_luid() -> Option<u64> {
    let d3d = tablex_capture::d3d().ok()?;
    let luid = unsafe { d3d.adapter.GetDesc1() }.ok()?.AdapterLuid;
    Some(luid.LowPart as u64 | ((luid.HighPart as u32 as u64) << 32))
}

fn mft_adapter_luid(a: &IMFActivate) -> Option<u64> {
    unsafe {
        if let Ok(v) = a.GetUINT64(&MFT_ENUM_ADAPTER_LUID) {
            return Some(v);
        }
        let mut buf = [0u8; 8];
        let mut len = 0u32;
        a.GetBlob(&MFT_ENUM_ADAPTER_LUID, &mut buf, Some(&mut len))
            .ok()?;
        (len == 8).then(|| u64::from_le_bytes(buf))
    }
}

/// Hardware encoders that can read textures of *our* GPU (hybrid laptops
/// list the other GPU's encoder too; it could not open our textures).
fn hardware_encoders(codec: VideoCodec) -> Vec<IMFActivate> {
    let all = enum_mfts(
        MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG_HARDWARE,
        Some(MFVideoFormat_NV12),
        Some(subtype(codec)),
    );
    let Some(ours) = our_adapter_luid() else {
        return all;
    };
    all.into_iter()
        .filter(|a| mft_adapter_luid(a).is_none_or(|l| l == ours))
        .collect()
}

/// The MFT's display name ("NVIDIA H.264 Encoder MFT").
fn friendly_name(a: &IMFActivate) -> String {
    unsafe {
        let mut name = PWSTR::null();
        let mut len = 0u32;
        if a.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut name, &mut len)
            .is_ok()
            && !name.is_null()
        {
            let text = name.to_string().unwrap_or_default();
            CoTaskMemFree(Some(name.0 as *const _));
            if !text.is_empty() {
                return text;
            }
        }
    }
    "unnamed MFT".into()
}

/// An encoder MFT not yet activated. MF objects are free-threaded (MTA).
#[derive(Clone)]
pub(crate) struct Activate(IMFActivate);

unsafe impl Send for Activate {}
unsafe impl Sync for Activate {}

/// Hardware encoders of the desktop's GPU first, then software ones.
pub fn encoder_candidates(codec: VideoCodec) -> Vec<EncoderCandidate> {
    if let Err(e) = startup() {
        tracing::warn!("Media Foundation unavailable: {e}");
        return Vec::new();
    }
    let hardware = hardware_encoders(codec).into_iter().map(|a| (a, true));
    let software = software_encoders(codec).into_iter().map(|a| (a, false));
    hardware
        .chain(software)
        .map(|(a, hardware)| EncoderCandidate {
            name: friendly_name(&a),
            hardware,
            inner: CandidateInner::Mft(Activate(a)),
        })
        .collect()
}

fn software_encoders(codec: VideoCodec) -> Vec<IMFActivate> {
    enum_mfts(
        MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT,
        Some(MFVideoFormat_NV12),
        Some(subtype(codec)),
    )
}

fn decoders(codec: VideoCodec) -> Vec<IMFActivate> {
    enum_mfts(
        MFT_CATEGORY_VIDEO_DECODER,
        MFT_ENUM_FLAG_ALL,
        Some(subtype(codec)),
        Some(MFVideoFormat_NV12),
    )
}

/// HEVC needs a hardware encoder *and* a decoder (the latter ships with the
/// "HEVC Video Extensions" from the Store, not with every Windows install).
/// H.264 always works (Windows has software encoder/decoder built in).
pub fn supported_codecs() -> Vec<VideoCodec> {
    static CODECS: OnceLock<Vec<VideoCodec>> = OnceLock::new();
    CODECS
        .get_or_init(|| {
            if startup().is_err() {
                return vec![VideoCodec::H264];
            }
            let hevc = !hardware_encoders(VideoCodec::Hevc).is_empty()
                && !decoders(VideoCodec::Hevc).is_empty();
            if hevc {
                vec![VideoCodec::Hevc, VideoCodec::H264]
            } else {
                vec![VideoCodec::H264]
            }
        })
        .clone()
}

// ------------------------------------------------------------ MFT driver

/// One transform, sync or async, driven as "push one sample, get what's ready".
struct Mft {
    transform: IMFTransform,
    /// Friendly name, for error messages.
    name: String,
    /// No input sent yet: the first request may take [`FIRST_INPUT_WAIT`].
    first_input: bool,
    /// Present for asynchronous (hardware) MFTs.
    events: Option<IMFMediaEventGenerator>,
    /// Input requests received but not yet served.
    need_input: u32,
    /// Inputs whose output has not come out yet (async MFTs are 1:1 here).
    pending_out: u32,
    /// The MFT keeps frames back: do not wait for each output.
    pipelined: bool,
    /// Preferred output subtype when the MFT renegotiates its output.
    output_subtype: Option<GUID>,
}

// MF objects are free-threaded (MTA); each Mft is used by one thread at a time.
unsafe impl Send for Mft {}

impl Mft {
    fn activate(activate: &IMFActivate) -> windows::core::Result<Self> {
        unsafe {
            let transform: IMFTransform = activate.ActivateObject()?;
            let mut events = None;
            if let Ok(attrs) = transform.GetAttributes() {
                if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 1 {
                    attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                    events = Some(transform.cast::<IMFMediaEventGenerator>()?);
                }
            }
            Ok(Self {
                transform,
                name: friendly_name(activate),
                first_input: true,
                events,
                need_input: 0,
                pending_out: 0,
                pipelined: false,
                output_subtype: None,
            })
        }
    }

    /// Hands the shared D3D11 device to the MFT when it can use it.
    fn set_d3d(&self) -> Result<bool, CodecError> {
        unsafe {
            let aware = self
                .transform
                .GetAttributes()
                .map(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 1)
                .unwrap_or(false);
            if !aware {
                return Ok(false);
            }
            let d3d = tablex_capture::d3d().map_err(|e| CodecError::Os(e.to_string()))?;
            let mut token = 0u32;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager).map_err(os)?;
            let manager = manager.unwrap();
            manager.ResetDevice(&d3d.device, token).map_err(os)?;
            self.transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                .map_err(os)?;
            Ok(true)
        }
    }

    /// An error of this MFT, with its name.
    fn err(&self, e: impl std::fmt::Display) -> CodecError {
        CodecError::Os(format!("{}: {e}", self.name))
    }

    fn codec_api(&self) -> Option<ICodecAPI> {
        self.transform.cast().ok()
    }

    fn start_streaming(&self) -> windows::core::Result<()> {
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)?;
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
        }
    }

    /// Picks the output type again after `MF_E_TRANSFORM_STREAM_CHANGE`.
    fn renegotiate_output(&self) -> windows::core::Result<()> {
        unsafe {
            let mut i = 0;
            let mut first = None;
            while let Ok(t) = self.transform.GetOutputAvailableType(0, i) {
                let st = t.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
                if Some(st) == self.output_subtype || self.output_subtype.is_none() {
                    return self.transform.SetOutputType(0, &t, 0);
                }
                first.get_or_insert(t);
                i += 1;
            }
            match first {
                Some(t) => self.transform.SetOutputType(0, &t, 0),
                None => Err(MF_E_TRANSFORM_TYPE_NOT_SET.into()),
            }
        }
    }

    /// One `ProcessOutput`; `None` when nothing is ready.
    fn take_output(&self) -> windows::core::Result<Option<IMFSample>> {
        loop {
            unsafe {
                let info = self.transform.GetOutputStreamInfo(0)?;
                let provides = info.dwFlags
                    & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                        | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32
                    != 0;
                let sample = if provides {
                    None
                } else {
                    let s = MFCreateSample()?;
                    s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(4 << 20))?)?;
                    Some(s)
                };
                let mut out = MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(sample),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                };
                let mut status = 0u32;
                let result =
                    self.transform
                        .ProcessOutput(0, std::slice::from_mut(&mut out), &mut status);
                let sample = ManuallyDrop::take(&mut out.pSample);
                drop(ManuallyDrop::take(&mut out.pEvents));
                match result {
                    Ok(()) => return Ok(sample),
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        self.renegotiate_output()?
                    }
                    Err(e) => return Err(e),
                }
            }
        }
    }

    /// Handles one pending event of an async MFT. Returns `false` when no
    /// event was pending. Outputs are appended to `outs` (never dropped).
    fn poll_event(&mut self, outs: &mut Vec<IMFSample>) -> windows::core::Result<bool> {
        let events = self.events.as_ref().expect("async MFT");
        let ev = match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
            Ok(ev) => ev,
            Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(false),
            Err(e) => return Err(e),
        };
        let kind = unsafe { ev.GetType()? };
        if kind == METransformNeedInput.0 as u32 {
            self.need_input += 1;
        } else if kind == METransformHaveOutput.0 as u32 {
            // Async MFTs: exactly one ProcessOutput per HaveOutput event
            // (any other call returns E_UNEXPECTED).
            if let Some(sample) = self.take_output()? {
                outs.push(sample);
                self.pending_out = self.pending_out.saturating_sub(1);
            }
        } else if kind == MEError.0 as u32 {
            let status = unsafe { ev.GetStatus()? };
            let code = if status.is_err() { status } else { E_FAIL };
            return Err(windows::core::Error::new(code, "MFT sent MEError"));
        }
        Ok(true)
    }

    /// Short pause between event polls (high-resolution sleep on Windows).
    fn backoff(spins: &mut u32) {
        *spins += 1;
        if *spins < 100 {
            std::thread::yield_now();
        } else {
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    /// Feeds `sample` and returns every output that is ready, in order, as
    /// soon as the output for this input is out. Never blocks longer than
    /// `max_wait` (the first call: [`FIRST_INPUT_WAIT`]); a late output is
    /// returned by the next call (it is never lost and the pipeline does not
    /// stay a frame behind).
    fn process(
        &mut self,
        sample: &IMFSample,
        max_wait: Duration,
    ) -> windows::core::Result<Vec<IMFSample>> {
        let mut outs = Vec::new();
        if self.pipelined {
            self.pending_out = 0;
        }
        if self.events.is_none() {
            // Synchronous MFT.
            unsafe { self.transform.ProcessInput(0, sample, 0)? };
            while let Some(s) = self.take_output()? {
                outs.push(s);
            }
            return Ok(outs);
        }

        // The first frame's longer wait also covers its output: a slow
        // start must not make the MFT look like it holds frames back. The
        // decoder shares this driver, so its first frame gets the same 1 s
        // (intended: hardware decoders have the same cold start).
        let wait = if self.first_input {
            max_wait.max(FIRST_INPUT_WAIT)
        } else {
            max_wait
        };
        let deadline = Instant::now() + wait;
        let mut spins = 0;
        // Collect whatever is already pending (including late outputs).
        while self.poll_event(&mut outs)? {}
        // Wait until the MFT accepts input.
        while self.need_input == 0 {
            if !self.poll_event(&mut outs)? {
                if Instant::now() >= deadline {
                    return Err(windows::core::Error::new(
                        E_FAIL,
                        format!(
                            "no METransformNeedInput within {} ms{} (encoder/decoder stopped requesting input)",
                            wait.as_millis(),
                            if self.first_input {
                                " of the first frame"
                            } else {
                                ""
                            },
                        ),
                    ));
                }
                Self::backoff(&mut spins);
            }
        }
        unsafe { self.transform.ProcessInput(0, sample, 0)? };
        self.first_input = false;
        self.need_input -= 1;
        self.pending_out += 1;
        // Wait for the output of this input, unless this MFT has shown it
        // keeps frames back (then waiting would only add latency every frame).
        while self.pending_out > 0 && !self.pipelined {
            if !self.poll_event(&mut outs)? {
                if Instant::now() >= deadline {
                    // The MFT buffers more than expected: stop waiting for
                    // it; its outputs are collected as they come.
                    tracing::warn!(
                        "{} holds frames back; not waiting for its output",
                        self.name
                    );
                    self.pipelined = true;
                    break;
                }
                Self::backoff(&mut spins);
            }
        }
        Ok(outs)
    }
}

impl Drop for Mft {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            if let Some(attrs) = self
                .events
                .as_ref()
                .and_then(|e| e.cast::<IMFShutdown>().ok())
            {
                let _ = attrs.Shutdown();
            }
        }
    }
}

fn video_type(sub: GUID, params: &StreamParams) -> windows::core::Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &sub)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pack(params.width, params.height))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pack(params.fps.max(1), 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        Ok(t)
    }
}

// ------------------------------------------------------------ encoder

pub struct MediaFoundationEncoder {
    mft: Mft,
    api: Option<ICodecAPI>,
    params: StreamParams,
    param_sets: crate::annexb::ParamSets,
}

unsafe impl Send for MediaFoundationEncoder {}

impl MediaFoundationEncoder {
    /// Opens one candidate from [`encoder_candidates`]; errors carry `name`.
    pub(crate) fn open_named(
        activate: &Activate,
        name: &str,
        params: &StreamParams,
    ) -> Result<Self, CodecError> {
        startup()?;
        Self::open(&activate.0, params).map_err(|e| match e {
            CodecError::Os(e) => CodecError::Os(format!("{name}: {e}")),
            e => e,
        })
    }

    fn open(activate: &IMFActivate, params: &StreamParams) -> Result<Self, CodecError> {
        let mft = Mft::activate(activate).map_err(os)?;
        mft.set_d3d()?;
        let api = mft.codec_api();
        if let Some(api) = &api {
            // Each setting is best effort: drivers support different subsets.
            let set = |guid: &GUID, v: VARIANT| unsafe {
                let _ = api.SetValue(guid, &v);
            };
            set(&CODECAPI_AVLowLatencyMode, var_bool(true));
            set(
                &CODECAPI_AVEncCommonRateControlMode,
                var_u32(eAVEncCommonRateControlMode_CBR.0 as u32),
            );
            set(
                &CODECAPI_AVEncCommonMeanBitRate,
                var_u32(params.bitrate_kbps * 1000),
            );
            set(&CODECAPI_AVEncMPVDefaultBPictureCount, var_u32(0));
            // Keyframes only on request: one GOP per hour is "infinite" here.
            set(&CODECAPI_AVEncMPVGOPSize, var_u32(params.fps.max(1) * 3600));
            set(&CODECAPI_AVEncCommonQualityVsSpeed, var_u32(0));
        }
        unsafe {
            let out = video_type(subtype(params.codec), params).map_err(os)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, params.bitrate_kbps * 1000)
                .map_err(os)?;
            let profile = match params.codec {
                VideoCodec::H264 => eAVEncH264VProfile_High.0 as u32,
                VideoCodec::Hevc => eAVEncH265VProfile_Main_420_8.0 as u32,
            };
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, profile).map_err(os)?;
            mft.transform.SetOutputType(0, &out, 0).map_err(os)?;
            let input = video_type(MFVideoFormat_NV12, params).map_err(os)?;
            mft.transform.SetInputType(0, &input, 0).map_err(os)?;
        }
        mft.start_streaming().map_err(os)?;
        // Some encoders put SPS/PPS only in the media type: keep them to
        // prepend to every keyframe (a viewer can join at any keyframe).
        let mut param_sets = crate::annexb::ParamSets::default();
        if let Ok(t) = unsafe { mft.transform.GetOutputCurrentType(0) } {
            if let Ok(size) = unsafe { t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) } {
                let mut header = vec![0u8; size as usize];
                if unsafe { t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut header, None) }.is_ok() {
                    param_sets.set(params.codec, &header);
                }
            }
        }
        Ok(Self {
            mft,
            api,
            params: params.clone(),
            param_sets,
        })
    }
}

impl Encoder for MediaFoundationEncoder {
    fn encode(
        &mut self,
        frame: GpuFrame,
        force_keyframe: bool,
    ) -> Result<Vec<EncodedFrame>, CodecError> {
        let NativeSurface::D3D11 {
            texture,
            subresource,
            ..
        } = &frame.native
        else {
            return Err(CodecError::Os("expected a D3D11 texture".into()));
        };
        unsafe {
            let buffer =
                MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, *subresource, false)
                    .map_err(os)?;
            if let Ok(b2) = buffer.cast::<IMF2DBuffer>() {
                if let Ok(len) = b2.GetContiguousLength() {
                    let _ = buffer.SetCurrentLength(len);
                }
            }
            let sample = MFCreateSample().map_err(os)?;
            sample.AddBuffer(&buffer).map_err(os)?;
            sample
                .SetSampleTime(frame.capture_us as i64 * 10)
                .map_err(os)?;
            sample
                .SetSampleDuration(10_000_000 / self.params.fps.max(1) as i64)
                .map_err(os)?;
            if force_keyframe {
                if let Some(api) = &self.api {
                    let _ = api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &var_u32(1));
                }
            }
            let outputs = self
                .mft
                .process(&sample, Duration::from_millis(50))
                .map_err(|e| self.mft.err(e))?;
            let mut frames = Vec::with_capacity(outputs.len());
            for out in outputs {
                let keyframe = out.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) == 1;
                let capture_us =
                    (out.GetSampleTime().unwrap_or(frame.capture_us as i64 * 10) / 10) as u64;
                let buffer = out.ConvertToContiguousBuffer().map_err(os)?;
                let mut ptr = std::ptr::null_mut();
                let mut len = 0u32;
                buffer.Lock(&mut ptr, None, Some(&mut len)).map_err(os)?;
                let mut data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
                let _ = buffer.Unlock();
                if keyframe {
                    data = self.param_sets.fix_keyframe(self.params.codec, data);
                }
                frames.push(EncodedFrame {
                    data,
                    keyframe,
                    capture_us,
                });
            }
            Ok(frames)
        }
    }

    fn set_bitrate(&mut self, kbps: u32) {
        self.params.bitrate_kbps = kbps;
        if let Some(api) = &self.api {
            unsafe {
                let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &var_u32(kbps * 1000));
            }
        }
    }
}

// ------------------------------------------------------------ decoder

pub struct MediaFoundationDecoder {
    mft: Mft,
    params: StreamParams,
}

unsafe impl Send for MediaFoundationDecoder {}

impl MediaFoundationDecoder {
    pub fn new(params: &StreamParams) -> Result<Self, CodecError> {
        startup()?;
        let mut last_err = CodecError::NoHardware(params.codec);
        for activate in decoders(params.codec) {
            match Self::open(&activate, params) {
                Ok(dec) => return Ok(dec),
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }

    fn open(activate: &IMFActivate, params: &StreamParams) -> Result<Self, CodecError> {
        let mut mft = Mft::activate(activate).map_err(os)?;
        mft.output_subtype = Some(MFVideoFormat_NV12);
        unsafe {
            if let Ok(attrs) = mft.transform.GetAttributes() {
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            }
        }
        if let Some(api) = mft.codec_api() {
            unsafe {
                let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &var_bool(true));
            }
        }
        // Frames must stay on the GPU: no D3D11 support, no deal.
        if !mft.set_d3d()? {
            return Err(CodecError::NoHardware(params.codec));
        }
        unsafe {
            let input = video_type(subtype(params.codec), params).map_err(os)?;
            mft.transform.SetInputType(0, &input, 0).map_err(os)?;
        }
        mft.renegotiate_output().map_err(os)?;
        mft.start_streaming().map_err(os)?;
        Ok(Self {
            mft,
            params: params.clone(),
        })
    }
}

impl Decoder for MediaFoundationDecoder {
    fn decode(&mut self, data: &[u8], capture_us: u64) -> Result<Option<DecodedFrame>, CodecError> {
        unsafe {
            let buffer = MFCreateMemoryBuffer(data.len() as u32).map_err(os)?;
            let mut ptr = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None).map_err(os)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
            let _ = buffer.Unlock();
            buffer.SetCurrentLength(data.len() as u32).map_err(os)?;
            let sample = MFCreateSample().map_err(os)?;
            sample.AddBuffer(&buffer).map_err(os)?;
            sample.SetSampleTime(capture_us as i64 * 10).map_err(os)?;

            // Decoded but older outputs are simply superseded (the decoder
            // keeps its own references): only the newest is shown.
            let Some(out) = self
                .mft
                .process(&sample, Duration::from_millis(30))
                .map_err(|e| self.mft.err(e))?
                .pop()
            else {
                return Ok(None);
            };
            let capture_us = (out.GetSampleTime().unwrap_or(capture_us as i64 * 10) / 10) as u64;
            let dxgi: IMFDXGIBuffer = out.GetBufferByIndex(0).map_err(os)?.cast().map_err(os)?;
            let mut raw = std::ptr::null_mut();
            dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw)
                .map_err(os)?;
            let texture = ID3D11Texture2D::from_raw(raw);
            let subresource = dxgi.GetSubresourceIndex().map_err(os)?;
            Ok(Some(DecodedFrame {
                width: self.params.width,
                height: self.params.height,
                capture_us,
                native: NativeSurface::D3D11 {
                    texture,
                    subresource,
                    keepalive: Some(out.cast::<IUnknown>().map_err(os)?),
                },
            }))
        }
    }
}
