//! VideoToolbox hardware encoder and decoder, configured for latency:
//! low-latency rate control, real-time, no frame reordering, zero frame delay,
//! infinite GOP with keyframes only on demand.

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::mpsc;
use std::time::Duration;

use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMSampleTimingInfo, CMTime, CMTimeFlags,
    CMVideoFormatDescriptionCreateFromH264ParameterSets,
    CMVideoFormatDescriptionCreateFromHEVCParameterSets,
    CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
    CMVideoFormatDescriptionGetHEVCParameterSetAtIndex, kCMSampleAttachmentKey_NotSync,
    kCMTimeInvalid, kCMVideoCodecType_H264, kCMVideoCodecType_HEVC,
};
use objc2_core_video::{
    CVImageBuffer, kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey,
};
use objc2_video_toolbox::{
    VTCompressionSession, VTDecodeFrameFlags, VTDecodeInfoFlags,
    VTDecompressionOutputCallbackRecord, VTDecompressionSession, VTEncodeInfoFlags,
    VTSessionSetProperty, kVTCompressionPropertyKey_AllowFrameReordering,
    kVTCompressionPropertyKey_AverageBitRate, kVTCompressionPropertyKey_ExpectedFrameRate,
    kVTCompressionPropertyKey_MaxFrameDelayCount, kVTCompressionPropertyKey_MaxKeyFrameInterval,
    kVTCompressionPropertyKey_MaximizePowerEfficiency,
    kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality,
    kVTCompressionPropertyKey_ProfileLevel, kVTCompressionPropertyKey_RealTime,
    kVTDecompressionPropertyKey_RealTime, kVTEncodeFrameOptionKey_ForceKeyFrame,
    kVTProfileLevel_H264_High_AutoLevel, kVTProfileLevel_HEVC_Main_AutoLevel,
    kVTVideoEncoderSpecification_EnableLowLatencyRateControl,
    kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
};

use super::annexb::{self, NalKind};
use super::*;
use tablex_capture::NativeSurface;

const NV12: i32 = i32::from_be_bytes(*b"420v");

fn check(status: i32, what: &str) -> Result<(), CodecError> {
    if status == 0 {
        Ok(())
    } else {
        Err(CodecError::Os(format!("{what} failed (OSStatus {status})")))
    }
}

fn cf<T: ?Sized + AsRef<CFType>>(r: &T) -> &CFType {
    r.as_ref()
}

fn us_to_cmtime(us: u64) -> CMTime {
    CMTime {
        value: us as i64,
        timescale: 1_000_000,
        flags: CMTimeFlags::Valid,
        epoch: 0,
    }
}

fn set_prop(session: &CFType, key: &CFString, value: &CFType) {
    let status = unsafe { VTSessionSetProperty(session, key, Some(value)) };
    if status != 0 {
        // -12900 = property not supported by this encoder (e.g. in low-latency mode).
        if status != -12900 {
            tracing::warn!("VideoToolbox property {key} rejected ({status})");
        }
    }
}

// ---------------------------------------------------------------- encoder

type EncodeResult = Result<Option<EncodedFrame>, CodecError>;

struct EncodeCtx {
    codec: VideoCodec,
    tx: mpsc::Sender<EncodeResult>,
}

pub struct VideoToolboxEncoder {
    session: CFRetained<VTCompressionSession>,
    ctx: Box<EncodeCtx>,
    rx: mpsc::Receiver<EncodeResult>,
    /// Capture times of submitted frames whose output has not arrived yet
    /// (VideoToolbox calls back once per frame, in order: no reordering).
    in_flight: std::collections::VecDeque<u64>,
}

// The session is used from one thread at a time (the encode thread).
unsafe impl Send for VideoToolboxEncoder {}

impl VideoToolboxEncoder {
    pub fn new(params: &StreamParams) -> Result<Self, CodecError> {
        // Unbounded: an output must never be dropped (it would break the
        // reference chain); in practice at most a couple are ever queued.
        let (tx, rx) = mpsc::channel();
        let ctx = Box::new(EncodeCtx {
            codec: params.codec,
            tx,
        });
        let codec_type = match params.codec {
            VideoCodec::H264 => kCMVideoCodecType_H264,
            VideoCodec::Hevc => kCMVideoCodecType_HEVC,
        };

        // Prefer the low-latency rate controller; fall back if this
        // codec/machine does not offer it.
        let mut session = None;
        for low_latency in [true, false] {
            let yes = CFBoolean::new(true);
            let spec = unsafe {
                if low_latency {
                    CFDictionary::<CFString, CFType>::from_slices(
                        &[
                            kVTVideoEncoderSpecification_EnableLowLatencyRateControl,
                            kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
                        ],
                        &[cf(yes), cf(yes)],
                    )
                } else {
                    CFDictionary::<CFString, CFType>::from_slices(
                        &[kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder],
                        &[cf(yes)],
                    )
                }
            };
            // Declaring the exact source format (NV12, IOSurface, Metal) lets
            // VideoToolbox skip its internal pixel transfer stage.
            let empty = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
            let source_attrs = unsafe {
                CFDictionary::<CFString, CFType>::from_slices(
                    &[
                        kCVPixelBufferPixelFormatTypeKey,
                        kCVPixelBufferIOSurfacePropertiesKey,
                        kCVPixelBufferMetalCompatibilityKey,
                        kCVPixelBufferWidthKey,
                        kCVPixelBufferHeightKey,
                    ],
                    &[
                        cf(&*CFNumber::new_i32(NV12)),
                        cf(&*empty),
                        cf(yes),
                        cf(&*CFNumber::new_i32(params.width as i32)),
                        cf(&*CFNumber::new_i32(params.height as i32)),
                    ],
                )
            };
            let mut out: *mut VTCompressionSession = ptr::null_mut();
            let status = unsafe {
                VTCompressionSession::create(
                    None,
                    params.width as i32,
                    params.height as i32,
                    codec_type,
                    Some(spec.as_opaque()),
                    Some(source_attrs.as_opaque()),
                    None,
                    Some(encode_callback),
                    &*ctx as *const EncodeCtx as *mut c_void,
                    NonNull::from(&mut out),
                )
            };
            if status == 0 && !out.is_null() {
                session = Some(unsafe { CFRetained::from_raw(NonNull::new_unchecked(out)) });
                break;
            }
            tracing::warn!("VTCompressionSessionCreate(low_latency={low_latency}) = {status}");
        }
        let session = session.ok_or(CodecError::NoHardware(params.codec))?;

        let s: &CFType = session.as_ref();
        let yes = CFBoolean::new(true);
        let no = CFBoolean::new(false);
        unsafe {
            set_prop(s, kVTCompressionPropertyKey_RealTime, cf(yes));
            set_prop(s, kVTCompressionPropertyKey_MaximizePowerEfficiency, cf(no));
            set_prop(s, kVTCompressionPropertyKey_AllowFrameReordering, cf(no));
            set_prop(
                s,
                kVTCompressionPropertyKey_MaxFrameDelayCount,
                &CFNumber::new_i32(0),
            );
            set_prop(
                s,
                kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality,
                cf(yes),
            );
            set_prop(
                s,
                kVTCompressionPropertyKey_MaxKeyFrameInterval,
                &CFNumber::new_i32(i32::MAX),
            );
            set_prop(
                s,
                kVTCompressionPropertyKey_ExpectedFrameRate,
                &CFNumber::new_i32(params.fps as i32),
            );
            set_prop(
                s,
                kVTCompressionPropertyKey_AverageBitRate,
                &CFNumber::new_i64(params.bitrate_kbps as i64 * 1000),
            );
            let profile = match params.codec {
                VideoCodec::H264 => kVTProfileLevel_H264_High_AutoLevel,
                VideoCodec::Hevc => kVTProfileLevel_HEVC_Main_AutoLevel,
            };
            set_prop(s, kVTCompressionPropertyKey_ProfileLevel, profile);
            session.prepare_to_encode_frames();
        }

        Ok(Self {
            session,
            ctx,
            rx,
            in_flight: Default::default(),
        })
    }
}

impl Encoder for VideoToolboxEncoder {
    fn encode(
        &mut self,
        frame: GpuFrame,
        force_keyframe: bool,
    ) -> Result<Vec<EncodedFrame>, CodecError> {
        let NativeSurface::PixelBuffer(pb) = &frame.native else {
            return Err(CodecError::Os("VideoToolbox needs a CVPixelBuffer".into()));
        };
        let props = force_keyframe.then(|| unsafe {
            CFDictionary::<CFString, CFType>::from_slices(
                &[kVTEncodeFrameOptionKey_ForceKeyFrame],
                &[cf(CFBoolean::new(true))],
            )
        });
        let image: &CVImageBuffer = pb;
        let status = unsafe {
            self.session.encode_frame(
                image,
                us_to_cmtime(frame.capture_us),
                kCMTimeInvalid,
                props.as_deref().map(|d| d.as_opaque()),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        check(status, "VTCompressionSessionEncodeFrame")?;

        self.in_flight.push_back(frame.capture_us);

        // MaxFrameDelayCount = 0: the output arrives before the next frame is
        // submitted; wait for it here so encode is synchronous. A slow output
        // (GPU stall, display sleep) is not an error: it is returned by a
        // later call, tagged with its own capture time.
        // Outputs come in submission order, so this frame is out once nothing
        // is in flight.
        let mut frames = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_millis(50);
        while !self.in_flight.is_empty() {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let Ok(result) = self.rx.recv_timeout(left) else {
                break;
            };
            let capture_us = self.in_flight.pop_front().expect("not empty");
            if let Some(mut f) = result? {
                f.capture_us = capture_us;
                frames.push(f);
            }
        }
        if self.in_flight.len() > 8 {
            return Err(CodecError::Os("encoder stopped producing output".into()));
        }
        Ok(frames)
    }

    fn set_bitrate(&mut self, kbps: u32) {
        unsafe {
            set_prop(
                self.session.as_ref(),
                kVTCompressionPropertyKey_AverageBitRate,
                &CFNumber::new_i64(kbps as i64 * 1000),
            )
        };
    }
}

impl Drop for VideoToolboxEncoder {
    fn drop(&mut self) {
        unsafe { self.session.invalidate() };
        let _ = &self.ctx;
    }
}

unsafe extern "C-unwind" fn encode_callback(
    refcon: *mut c_void,
    _frame_refcon: *mut c_void,
    status: i32,
    _flags: VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    let ctx = unsafe { &*(refcon as *const EncodeCtx) };
    let result = if status != 0 {
        Err(CodecError::Os(format!("encode failed (OSStatus {status})")))
    } else {
        match unsafe { sample.as_ref() } {
            None => Ok(None), // dropped by rate control
            Some(sample) => unsafe { extract(ctx.codec, sample) }.map(Some),
        }
    };
    let _ = ctx.tx.send(result);
}

unsafe fn is_keyframe(sample: &CMSampleBuffer) -> bool {
    let Some(array) = (unsafe { sample.sample_attachments_array(false) }) else {
        return true;
    };
    if array.count() == 0 {
        return true;
    }
    let dict = unsafe { array.value_at_index(0) } as *const CFDictionary;
    let Some(dict) = (unsafe { dict.as_ref() }) else {
        return true;
    };
    let key: &CFString = unsafe { kCMSampleAttachmentKey_NotSync };
    let not_sync = unsafe { dict.value(key as *const CFString as *const c_void) };
    if not_sync.is_null() {
        return true;
    }
    let not_sync = unsafe { &*(not_sync as *const CFBoolean) };
    !not_sync.as_bool()
}

unsafe fn parameter_sets(codec: VideoCodec, fd: &CMFormatDescription, out: &mut Vec<u8>) {
    let mut count = 0usize;
    let get = |i: usize, p: &mut *const u8, len: &mut usize, count: &mut usize| unsafe {
        match codec {
            VideoCodec::H264 => CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                fd,
                i,
                p,
                len,
                count,
                ptr::null_mut(),
            ),
            VideoCodec::Hevc => CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                fd,
                i,
                p,
                len,
                count,
                ptr::null_mut(),
            ),
        }
    };
    let (mut p, mut len) = (ptr::null(), 0usize);
    if get(0, &mut p, &mut len, &mut count) != 0 {
        return;
    }
    for i in 0..count {
        if get(i, &mut p, &mut len, &mut 0) == 0 && !p.is_null() {
            annexb::push_nal(out, unsafe { std::slice::from_raw_parts(p, len) });
        }
    }
}

unsafe fn extract(codec: VideoCodec, sample: &CMSampleBuffer) -> Result<EncodedFrame, CodecError> {
    let keyframe = unsafe { is_keyframe(sample) };
    let block = unsafe { sample.data_buffer() }.ok_or(CodecError::Os("no data buffer".into()))?;
    let len = unsafe { block.data_length() };
    let mut avcc = vec![0u8; len];
    let status =
        unsafe { block.copy_data_bytes(0, len, NonNull::new_unchecked(avcc.as_mut_ptr().cast())) };
    check(status, "CMBlockBufferCopyDataBytes")?;

    let mut data = Vec::with_capacity(len + 256);
    if keyframe {
        if let Some(fd) = unsafe { sample.format_description() } {
            unsafe { parameter_sets(codec, &fd, &mut data) };
        }
    }
    if !annexb::avcc_to_annexb(&avcc, &mut data) {
        return Err(CodecError::Os("malformed encoder output".into()));
    }
    Ok(EncodedFrame {
        data,
        keyframe,
        capture_us: 0,
    })
}

// ---------------------------------------------------------------- decoder

struct DecodeCtx {
    out: Option<CFRetained<CVImageBuffer>>,
    status: i32,
}

pub struct VideoToolboxDecoder {
    codec: VideoCodec,
    format: Option<CFRetained<CMFormatDescription>>,
    session: Option<CFRetained<VTDecompressionSession>>,
    param_sets: Vec<Vec<u8>>,
    ctx: Box<DecodeCtx>,
}

unsafe impl Send for VideoToolboxDecoder {}

impl VideoToolboxDecoder {
    pub fn new(params: &StreamParams) -> Result<Self, CodecError> {
        Ok(Self {
            codec: params.codec,
            format: None,
            session: None,
            param_sets: vec![],
            ctx: Box::new(DecodeCtx {
                out: None,
                status: 0,
            }),
        })
    }

    fn rebuild(&mut self, sets: Vec<Vec<u8>>) -> Result<(), CodecError> {
        if let Some(s) = self.session.take() {
            unsafe { s.invalidate() };
        }
        let ptrs: Vec<NonNull<u8>> = sets
            .iter()
            .map(|s| NonNull::new(s.as_ptr() as *mut u8).unwrap())
            .collect();
        let sizes: Vec<usize> = sets.iter().map(|s| s.len()).collect();
        let mut fd: *const CMFormatDescription = ptr::null();
        let status = unsafe {
            match self.codec {
                VideoCodec::H264 => CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    None,
                    sets.len(),
                    NonNull::new_unchecked(ptrs.as_ptr() as *mut _),
                    NonNull::new_unchecked(sizes.as_ptr() as *mut _),
                    4,
                    NonNull::from(&mut fd),
                ),
                VideoCodec::Hevc => CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                    None,
                    sets.len(),
                    NonNull::new_unchecked(ptrs.as_ptr() as *mut _),
                    NonNull::new_unchecked(sizes.as_ptr() as *mut _),
                    4,
                    None,
                    NonNull::from(&mut fd),
                ),
            }
        };
        check(status, "CMVideoFormatDescriptionCreateFromParameterSets")?;
        let format =
            unsafe { CFRetained::from_raw(NonNull::new_unchecked(fd as *mut CMFormatDescription)) };

        let yes = CFBoolean::new(true);
        let empty = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
        let attrs = unsafe {
            CFDictionary::<CFString, CFType>::from_slices(
                &[
                    kCVPixelBufferPixelFormatTypeKey,
                    kCVPixelBufferIOSurfacePropertiesKey,
                    kCVPixelBufferMetalCompatibilityKey,
                ],
                &[cf(&*CFNumber::new_i32(NV12)), cf(&*empty), cf(yes)],
            )
        };
        let record = VTDecompressionOutputCallbackRecord {
            decompressionOutputCallback: Some(decode_callback),
            decompressionOutputRefCon: &mut *self.ctx as *mut DecodeCtx as *mut c_void,
        };
        let mut out: *mut VTDecompressionSession = ptr::null_mut();
        let status = unsafe {
            VTDecompressionSession::create(
                None,
                &format,
                None,
                Some(attrs.as_opaque()),
                &record,
                NonNull::from(&mut out),
            )
        };
        check(status, "VTDecompressionSessionCreate")?;
        let session = unsafe { CFRetained::from_raw(NonNull::new_unchecked(out)) };
        unsafe {
            set_prop(
                session.as_ref(),
                kVTDecompressionPropertyKey_RealTime,
                cf(yes),
            )
        };

        self.format = Some(format);
        self.session = Some(session);
        self.param_sets = sets;
        Ok(())
    }
}

impl Decoder for VideoToolboxDecoder {
    fn decode(&mut self, data: &[u8], capture_us: u64) -> Result<Option<DecodedFrame>, CodecError> {
        let mut sets = vec![];
        let mut avcc = Vec::with_capacity(data.len() + 16);
        for nal in annexb::nal_units(data) {
            match annexb::nal_kind(self.codec, nal) {
                NalKind::Vps | NalKind::Sps | NalKind::Pps => sets.push(nal.to_vec()),
                _ => {
                    avcc.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                    avcc.extend_from_slice(nal);
                }
            }
        }
        if !sets.is_empty() && (sets != self.param_sets || self.session.is_none()) {
            self.rebuild(sets)?;
        }
        let (Some(session), Some(format)) = (&self.session, &self.format) else {
            return Err(CodecError::NeedKeyframe);
        };
        if avcc.is_empty() {
            return Ok(None);
        }

        let mut block: *mut CMBlockBuffer = ptr::null_mut();
        let status = unsafe {
            CMBlockBuffer::create_with_memory_block(
                None,
                ptr::null_mut(),
                avcc.len(),
                None,
                ptr::null(),
                0,
                avcc.len(),
                0,
                NonNull::from(&mut block),
            )
        };
        check(status, "CMBlockBufferCreateWithMemoryBlock")?;
        let block = unsafe { CFRetained::from_raw(NonNull::new_unchecked(block)) };
        let status = unsafe {
            CMBlockBuffer::replace_data_bytes(
                NonNull::new_unchecked(avcc.as_ptr() as *mut c_void),
                &block,
                0,
                avcc.len(),
            )
        };
        check(status, "CMBlockBufferReplaceDataBytes")?;

        let timing = CMSampleTimingInfo {
            duration: unsafe { kCMTimeInvalid },
            presentationTimeStamp: us_to_cmtime(capture_us),
            decodeTimeStamp: unsafe { kCMTimeInvalid },
        };
        let size = avcc.len();
        let mut sample: *mut CMSampleBuffer = ptr::null_mut();
        let status = unsafe {
            CMSampleBuffer::create_ready(
                None,
                Some(&block),
                Some(format),
                1,
                1,
                &timing,
                1,
                &size,
                NonNull::from(&mut sample),
            )
        };
        check(status, "CMSampleBufferCreateReady")?;
        let sample = unsafe { CFRetained::from_raw(NonNull::new_unchecked(sample)) };

        self.ctx.out = None;
        self.ctx.status = 0;
        // No asynchronous flag: the callback runs before this returns.
        let status = unsafe {
            session.decode_frame(
                &sample,
                VTDecodeFrameFlags(0),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        let decoded = check(status, "VTDecompressionSessionDecodeFrame")
            .and_then(|()| check(self.ctx.status, "decode"));
        if let Err(e) = decoded {
            // The session may be gone for good (sleep, GPU reset): the next
            // keyframe opens a new one instead of failing forever.
            if let Some(s) = self.session.take() {
                unsafe { s.invalidate() };
            }
            return Err(e);
        }
        let Some(image) = self.ctx.out.take() else {
            return Ok(None);
        };
        let width = objc2_core_video::CVPixelBufferGetWidth(&image) as u32;
        let height = objc2_core_video::CVPixelBufferGetHeight(&image) as u32;
        Ok(Some(DecodedFrame {
            width,
            height,
            capture_us,
            native: NativeSurface::PixelBuffer(image),
        }))
    }
}

impl Drop for VideoToolboxDecoder {
    fn drop(&mut self) {
        if let Some(s) = self.session.take() {
            unsafe { s.invalidate() };
        }
    }
}

unsafe extern "C-unwind" fn decode_callback(
    refcon: *mut c_void,
    _frame_refcon: *mut c_void,
    status: i32,
    _flags: VTDecodeInfoFlags,
    image: *mut CVImageBuffer,
    _pts: CMTime,
    _duration: CMTime,
) {
    let ctx = unsafe { &mut *(refcon as *mut DecodeCtx) };
    ctx.status = status;
    if let Some(image) = NonNull::new(image) {
        ctx.out = Some(unsafe { CFRetained::retain(image) });
    }
}
