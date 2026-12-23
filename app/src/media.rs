//! Video pipelines, identical on every OS (the platform work lives behind the
//! capture/codec/render traits).
//!
//! Sharing:  capture → encode → FEC shards → datagrams
//! Viewing:  datagrams → reassemble → decode → present
//!
//! Nothing is queued on the hot path: captured and decoded frames are handed
//! over through one-slot [`Mailbox`]es where the newest wins. A slow encoder or
//! screen skips frames, but never the last one: what the screen shows when it
//! stops changing always reaches the viewer.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use tablex_capture::{GpuFrame, Health, ScreenCapturer};
use tablex_net::DatagramHandle;
use tablex_net::fec::{FrameMeta, Output, Reassembler, Sharder};
use tablex_proto::clock::{ClockSync, now_us};
use tablex_proto::video::flags;
use tablex_proto::{Control, StreamParams};
use tablex_render::{Presenter, ViewControls};

use crate::latency::{self, FrameTiming, Hysteresis, Window};
use crate::rate::RateControl;
use crate::summary::SessionSummary;

/// Datagram payload size (fits a 1500-byte Ethernet MTU with QUIC overhead).
const DATAGRAM: usize = 1200;
const FEC_PERCENT: usize = 20;

/// Screen source: the real capturer, or the synthetic test pattern when
/// `TABLEX_SYNTHETIC=1` (development without screen-recording permission) or
/// `synthetic` (sessions of the self-test and the tests).
pub fn capture_source(synthetic: bool) -> anyhow::Result<Box<dyn ScreenCapturer>> {
    if synthetic || std::env::var_os("TABLEX_SYNTHETIC").is_some() {
        if let Some(c) = tablex_capture::test_pattern() {
            return Ok(c);
        }
    }
    Ok(tablex_capture::platform()?)
}

// ------------------------------------------------------------------ stats

#[derive(Default)]
struct StatsInner {
    /// capture → present, microseconds, last few seconds.
    latency: VecDeque<u32>,
    frames: VecDeque<(u64, usize)>, // (presented at, bytes)
    lost: u64,
    /// Where the time of the last 2 s of frames went.
    window: Window,
    indicator: Hysteresis,
    last_spike_log: Option<std::time::Instant>,
}

/// Viewer-side statistics, shown in the UI.
#[derive(Default)]
pub struct Stats(Mutex<StatsInner>);

#[derive(Debug, Clone, Copy, Default)]
pub struct Snapshot {
    pub p50_ms: f32,
    pub p95_ms: f32,
    pub fps: f32,
    pub mbps: f32,
    pub lost: u64,
    /// The connection is degraded (with hysteresis, for the toolbar).
    pub degraded: bool,
}

impl Stats {
    fn record(&self, latency_us: u64, bytes: usize) {
        let now = now_us();
        let mut s = self.0.lock().unwrap();
        s.latency.push_back(latency_us.min(u32::MAX as u64) as u32);
        if s.latency.len() > 600 {
            s.latency.pop_front();
        }
        s.frames.push_back((now, bytes));
        while s.frames.front().is_some_and(|(t, _)| now - t > 1_000_000) {
            s.frames.pop_front();
        }
    }

    fn lost(&self, n: u32) {
        let now = std::time::Instant::now();
        let mut s = self.0.lock().unwrap();
        s.lost += n as u64;
        let lost = FrameTiming {
            lost: true,
            ..Default::default()
        };
        for _ in 0..n.min(1000) {
            s.window.push(lost, now);
        }
    }

    /// Frames decoded but not shown (a newer one was ready): they arrived,
    /// so they count against the loss ratio.
    fn superseded(&self, n: usize) {
        let now = std::time::Instant::now();
        self.0.lock().unwrap().window.superseded(n, now);
    }

    /// Adds a presented frame's timing; logs a spike (at most once a second).
    fn timing(&self, t: FrameTiming) {
        let now = std::time::Instant::now();
        let mut s = self.0.lock().unwrap();
        let Some((total, cause)) = s.window.push(t, now) else {
            return;
        };
        if s.last_spike_log
            .is_none_or(|l| now.duration_since(l) >= std::time::Duration::from_secs(1))
        {
            s.last_spike_log = Some(now);
            drop(s);
            tracing::info!("{}", latency::spike_line(&t, total, cause));
        }
    }

    pub fn reset(&self) {
        *self.0.lock().unwrap() = StatsInner::default();
    }

    pub fn snapshot(&self) -> Snapshot {
        let mut s = self.0.lock().unwrap();
        let instant = std::time::Instant::now();
        s.window.expire(instant);
        let raw = s.window.degraded();
        let degraded = s.indicator.update(raw, instant);
        let mut v: Vec<u32> = s.latency.iter().copied().collect();
        v.sort_unstable();
        let pct = |p: f32| {
            v.get(((v.len().max(1) - 1) as f32 * p) as usize)
                .map_or(0.0, |&x| x as f32 / 1000.0)
        };
        let now = now_us();
        let recent: Vec<_> = s
            .frames
            .iter()
            .filter(|(t, _)| now - t <= 1_000_000)
            .collect();
        Snapshot {
            p50_ms: pct(0.5),
            p95_ms: pct(0.95),
            fps: recent.len() as f32,
            mbps: recent.iter().map(|(_, b)| *b as f32).sum::<f32>() * 8.0 / 1e6,
            lost: s.lost,
            degraded,
        }
    }
}

// ---------------------------------------------------------------- sharing

/// Called from media threads when a pipeline dies (shown to the user).
pub type OnError = Arc<dyn Fn(String) + Send + Sync>;

/// Above this many bytes waiting in the datagram send buffer, new frames are
/// skipped *before* encoding (so no reference is broken) instead of queued.
const MAX_SEND_BACKLOG: usize = 128 * 1024;

pub struct Sharing {
    stop: Arc<AtomicBool>,
    audio: Option<SharedAudio>,
    /// Reads the controller's datagrams (its microphone).
    receive: Option<tokio::task::JoinHandle<()>>,
    captures: Captures,
    threads: Vec<JoinHandle<()>>,
    keyframe: HashMap<u32, Arc<AtomicBool>>,
}

/// The sound capture, shared with the thread that restarts it.
type SharedAudio = Arc<Mutex<Box<dyn tablex_audio::SystemAudioCapture>>>;

/// The running captures, shared with the thread that restarts them.
type Captures = Arc<Mutex<Vec<Capture>>>;

/// One display being captured into the encoder's slot.
struct Capture {
    capturer: Box<dyn ScreenCapturer>,
    params: StreamParams,
    slot: Arc<Mailbox<GpuFrame>>,
    /// A restart failed: try again even though the capturer has nothing to say.
    down: bool,
}

impl Capture {
    fn start(&mut self) -> Result<(), tablex_capture::CaptureError> {
        let slot = self.slot.clone();
        self.capturer.start(
            &self.params,
            Box::new(move |frame| {
                slot.put(frame);
            }),
        )
    }

    /// Restarts a capture the system interrupted. `Err` when the person ended
    /// it from the system's own controls.
    fn check(&mut self) -> Result<(), ()> {
        match self.capturer.health() {
            Health::StoppedByUser => return Err(()),
            Health::Running if !self.down => return Ok(()),
            _ => {}
        }
        let id = self.params.display_id;
        match self.start() {
            Ok(()) => {
                self.down = false;
                tracing::info!("capture of display {id} restarted");
            }
            Err(e) => {
                if !std::mem::replace(&mut self.down, true) {
                    tracing::warn!("capture of display {id} could not restart: {e}");
                }
            }
        }
        Ok(())
    }
}

/// How often the captures are checked.
const CAPTURE_CHECK: Duration = Duration::from_millis(500);

/// Keeps `captures` running until `stop`: the screen sleeping or a display
/// change ends them, and the viewer would be left with a frozen picture.
fn watch_captures(captures: &Mutex<Vec<Capture>>, stop: &AtomicBool, on_error: &OnError) {
    let mut last = std::time::Instant::now();
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(50));
        if last.elapsed() < CAPTURE_CHECK {
            continue;
        }
        let mut list = captures.lock().unwrap();
        for c in list.iter_mut() {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            if c.check().is_err() {
                on_error("A captura da tela foi encerrada pelo sistema a pedido do usuário".into());
                return;
            }
        }
        drop(list);
        last = std::time::Instant::now();
    }
}

impl Sharing {
    /// `synthetic`: share the test pattern and a tone instead of this
    /// machine's screen and sound.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        streams: &[StreamParams],
        out: DatagramHandle,
        on_error: OnError,
        control: Arc<dyn Fn(Control) + Send + Sync>,
        share_audio: Arc<AtomicBool>,
        summary: Option<Arc<SessionSummary>>,
        on_audio_stalled: Arc<dyn Fn(bool) + Send + Sync>,
        synthetic: bool,
    ) -> anyhow::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let mut sharing = Sharing {
            audio: None,
            receive: None,
            stop: stop.clone(),
            captures: Default::default(),
            threads: vec![],
            keyframe: HashMap::new(),
        };
        // Every display may fall back to software: tell the user once.
        let told = Arc::new(AtomicBool::new(false));
        let software_notice: Arc<dyn Fn(Control) + Send + Sync> = {
            let control = control.clone();
            Arc::new(move |c| {
                if !told.swap(true, Ordering::Relaxed) {
                    control(c);
                }
            })
        };
        for (index, params) in streams.iter().enumerate() {
            let force_key = Arc::new(AtomicBool::new(true));
            sharing
                .keyframe
                .insert(params.display_id, force_key.clone());

            let slot = Arc::new(Mailbox::<GpuFrame>::default());
            let frames = slot.clone();
            let mut capture = Capture {
                capturer: capture_source(synthetic)?,
                params: params.clone(),
                slot,
                down: false,
            };
            let params_enc = params.clone();
            let out = out.clone();
            let on_error = on_error.clone();
            let notice = software_notice.clone();
            let stop = stop.clone();
            let thread = std::thread::Builder::new()
                .name(format!("tablex-encode-{index}"))
                .spawn(move || {
                    let encoders = encoder_slots(&params_enc);
                    let next_frame = |wait| match frames.take_wait(wait) {
                        Some(f) => NextFrame::Frame(f),
                        None if frames.is_closed() => NextFrame::Closed,
                        None => NextFrame::Nothing,
                    };
                    let result = encode_loop(
                        index as u8,
                        encoders,
                        params_enc.bitrate_kbps,
                        next_frame,
                        &out,
                        force_key,
                        &stop,
                        &*notice,
                    );
                    if let Err(e) = result {
                        if !out.is_closed() {
                            tracing::error!(
                                "encoder for display {} stopped: {e}",
                                params_enc.display_id
                            );
                            on_error(format!("O envio de vídeo parou: {e}"));
                        }
                    }
                })?;
            sharing.threads.push(thread);
            capture.start()?;
            sharing.captures.lock().unwrap().push(capture);
        }
        let (captures, stop_watch) = (sharing.captures.clone(), stop.clone());
        sharing.threads.push(
            std::thread::Builder::new()
                .name("tablex-capture-watch".into())
                .spawn(move || watch_captures(&captures, &stop_watch, &on_error))?,
        );
        sharing.receive = mic_input(out.clone(), &control, summary.clone());
        sharing.audio = start_audio(
            out.clone(),
            share_audio,
            &control,
            summary,
            on_audio_stalled,
            stop.clone(),
            &mut sharing.threads,
            synthetic,
        );
        // Pointer shape for the viewer's local cursor (sent only on change).
        let stop_cursor = stop.clone();
        sharing.threads.push(
            std::thread::Builder::new()
                .name("tablex-cursor".into())
                .spawn(move || {
                    let mut watcher = tablex_capture::cursor::CursorWatcher::default();
                    while !stop_cursor.load(Ordering::Relaxed) {
                        if let Some(c) = watcher.poll() {
                            control(Control::CursorShape {
                                width: c.width,
                                height: c.height,
                                hot_x: c.hot_x,
                                hot_y: c.hot_y,
                                scale: c.scale,
                                rgba: c.rgba,
                            });
                        }
                        std::thread::sleep(std::time::Duration::from_millis(40));
                    }
                })?,
        );
        Ok(sharing)
    }

    /// The system sound capture is running (it may fail alone, with a notice).
    pub fn audio_started(&self) -> bool {
        self.audio.is_some()
    }

    pub fn request_keyframe(&self, display_id: u32) {
        if let Some(flag) = self.keyframe.get(&display_id) {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

impl Drop for Sharing {
    /// Blocks until the capture and encode threads end (bounded: every wait in
    /// them has a timeout). Drop it off the async runtime ([`drop_blocking`]).
    fn drop(&mut self) {
        // Encode loops poll `stop`, even if a capturer keeps its sender alive.
        self.stop.store(true, Ordering::Relaxed);
        if let Some(r) = self.receive.take() {
            r.abort();
        }
        if let Some(a) = self.audio.take() {
            a.lock().unwrap().stop();
        }
        let mut captures = self.captures.lock().unwrap();
        for c in captures.iter_mut() {
            c.capturer.stop();
        }
        captures.clear();
        drop(captures);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// How often the sound counters are logged (and a silent capture noticed).
const AUDIO_REPORT: std::time::Duration = std::time::Duration::from_secs(10);

/// Sends this machine's sound (while `share` is on) as 5 ms PCM datagrams.
/// Failure only costs the sound: the controller is told why. Adds to
/// `threads` one that logs what was captured and sent every [`AUDIO_REPORT`]
/// (even when nothing arrives) and ends with `stop`; `on_stalled` is called
/// with `true` when a whole report window passes without any captured sound,
/// and with `false` once it is back.
#[allow(clippy::too_many_arguments)]
fn start_audio(
    out: DatagramHandle,
    share: Arc<AtomicBool>,
    control: &Arc<dyn Fn(Control) + Send + Sync>,
    summary: Option<Arc<SessionSummary>>,
    on_stalled: Arc<dyn Fn(bool) + Send + Sync>,
    stop: Arc<AtomicBool>,
    threads: &mut Vec<JoinHandle<()>>,
    synthetic: bool,
) -> Option<SharedAudio> {
    let chunks = Arc::new(AtomicU64::new(0));
    let sent = Arc::new(AtomicU64::new(0));
    let source = if synthetic {
        Ok(tablex_audio::synthetic_capture())
    } else {
        tablex_audio::system_capture()
    };
    let started = source.and_then(|mut cap| {
        let mut framer = tablex_audio::Framer::new();
        let (chunks, sent) = (chunks.clone(), sent.clone());
        cap.start(Box::new(move |chunk| {
            chunks.fetch_add(1, Ordering::Relaxed);
            if !share.load(Ordering::Relaxed) {
                return;
            }
            framer.push(
                chunk.channels,
                chunk.rate,
                &chunk.samples,
                chunk.capture_us,
                |packet| {
                    if out.send(bytes::Bytes::from(packet.encode())).is_ok() {
                        sent.fetch_add(1, Ordering::Relaxed);
                        if let Some(s) = &summary {
                            s.audio_sent.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                },
            );
        }))?;
        Ok(cap)
    });
    let cap = match started {
        Ok(cap) => Arc::new(Mutex::new(cap)),
        Err(e) => {
            tracing::warn!("audio capture unavailable: {e}");
            control(Control::Notice {
                text: format!("O som do outro computador não está disponível: {e}"),
            });
            return None;
        }
    };
    let control = control.clone();
    let recovering = cap.clone();
    let timer = std::thread::Builder::new()
        .name("tablex-audio-report".into())
        .spawn(move || {
            let mut since = std::time::Instant::now();
            let mut checked = since;
            let mut told = false;
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(200));
                if checked.elapsed() >= Duration::from_secs(2) {
                    let mut cap = recovering.lock().unwrap();
                    if !stop.load(Ordering::Relaxed) {
                        cap.recover();
                    }
                    checked = std::time::Instant::now();
                }
                if since.elapsed() < AUDIO_REPORT {
                    continue;
                }
                since = std::time::Instant::now();
                let (c, s) = (
                    chunks.swap(0, Ordering::Relaxed),
                    sent.swap(0, Ordering::Relaxed),
                );
                tracing::info!("audio: capture delivered {c} chunks, sent {s} packets in 10 s");
                // ScreenCaptureKit delivers silence too, so nothing at all
                // means the capture is broken. (WASAPI loopback delivers
                // nothing while nothing plays: no notice on Windows.)
                if c == 0 && cfg!(target_os = "macos") && !told {
                    told = true;
                    tracing::warn!(
                        "audio: capture delivered nothing: {}",
                        tablex_audio::capture_notes()
                    );
                    control(Control::Notice {
                        text: "O som do Mac não está chegando ao TableX".into(),
                    });
                    on_stalled(true);
                } else if c > 0 && std::mem::take(&mut told) {
                    tracing::info!("audio: the capture is delivering again");
                    control(Control::Notice {
                        text: "O som do Mac voltou".into(),
                    });
                    on_stalled(false);
                }
            }
        });
    match timer {
        Ok(timer) => threads.push(timer),
        Err(e) => tracing::warn!("audio report thread: {e}"),
    }
    Some(cap)
}

/// Plays the remote's sound on its own thread (opening the device can take
/// a moment; the receive task must not wait for it).
fn audio_receiver(
    play: Arc<AtomicBool>,
    summary: Option<Arc<SessionSummary>>,
) -> Option<mpsc::Sender<bytes::Bytes>> {
    let (tx, rx) = mpsc::channel::<bytes::Bytes>();
    std::thread::Builder::new()
        .name("tablex-audio-in".into())
        .spawn(move || {
            let mut player: Option<tablex_audio::Player> = None;
            let mut tried: Option<std::time::Instant> = None;
            let mut told = false;
            let (mut received, mut since) = (0u64, std::time::Instant::now());
            let mut last_seq: Option<u16> = None;
            let mut gaps = 0u64;
            while let Ok(d) = rx.recv() {
                let Some(packet) = tablex_proto::audio::AudioPacket::decode(&d)
                    .filter(|p| p.kind == tablex_proto::audio::Kind::System)
                else {
                    continue;
                };
                received += 1;
                if let Some(s) = &summary {
                    s.audio_received.fetch_add(1, Ordering::Relaxed);
                }
                if let Some(prev) = last_seq {
                    gaps += seq_gap(prev, packet.seq);
                }
                last_seq = Some(packet.seq);
                if !play.load(Ordering::Relaxed) {
                    if let Some(p) = &player {
                        p.clear();
                    }
                    continue;
                }
                // Headset unplugged, or another output picked: move there.
                if player.as_ref().is_some_and(|p| !p.healthy()) {
                    tracing::info!("audio output changed or stopped; opening it again");
                    player = None;
                    retry_now(&mut tried);
                }
                if player.is_none() && tried.is_none_or(|t| t.elapsed() >= DEVICE_RETRY) {
                    match tablex_audio::Player::start() {
                        Ok(p) => {
                            player = Some(p);
                            told = false;
                        }
                        Err(e) if !std::mem::replace(&mut told, true) => {
                            tracing::warn!("audio output unavailable: {e}");
                        }
                        Err(_) => {}
                    }
                    tried = Some(std::time::Instant::now());
                }
                if let Some(p) = &player {
                    p.push(&packet);
                }
                if since.elapsed() >= std::time::Duration::from_secs(10) {
                    let (level, underruns) = player.as_ref().map_or((0.0, 0), |p| p.level());
                    tracing::info!(
                        "audio: received {received} packets ({gaps} lost) in 10 s; buffer {level:.0} ms; underruns {underruns}"
                    );
                    (received, gaps, since) = (0, 0, std::time::Instant::now());
                }
            }
        })
        .ok()?;
    Some(tx)
}

// ------------------------------------------------------------- microphone

/// Output devices the controller's microphone is played into, in order: the
/// TableX driver, or BlackHole meanwhile (plan B). Meeting apps on the Mac
/// pick the matching input as their microphone.
const MIC_OUTPUTS: [&str; 2] = [tablex_audio::driver::DEVICE_NAME, "BlackHole 2ch"];
/// A missing sound device is looked for again this often (a headset plugged
/// in, or the microphone driver installed, during the session).
const DEVICE_RETRY: std::time::Duration = std::time::Duration::from_secs(5);

/// A device just failed: opens it again right away, unless it was opened
/// moments ago (one that keeps failing would be reopened without a pause).
fn retry_now(tried: &mut Option<std::time::Instant>) {
    if tried.is_some_and(|t| t.elapsed() >= DEVICE_RETRY) {
        *tried = None;
    }
}

/// The sharer's receive loop (same pattern as [`Viewing::start`]'s): the
/// controller's microphone packets go to [`mic_receiver`]. `None` off a
/// tokio runtime (nothing to receive then).
fn mic_input(
    input: DatagramHandle,
    control: &Arc<dyn Fn(Control) + Send + Sync>,
    summary: Option<Arc<SessionSummary>>,
) -> Option<tokio::task::JoinHandle<()>> {
    let runtime = tokio::runtime::Handle::try_current().ok()?;
    let mic = mic_receiver(control.clone(), summary)?;
    Some(runtime.spawn(async move {
        while let Ok(d) = input.recv().await {
            if d.first() == Some(&tablex_proto::audio::MIC_TAG) {
                let _ = mic.send(d);
            }
        }
    }))
}

/// Plays the controller's microphone into the first of [`MIC_OUTPUTS`] there
/// is, on its own thread (ends when the receive loop drops its sender). If
/// none is there the controller is told once, and they are looked for again
/// every [`DEVICE_RETRY`].
fn mic_receiver(
    control: Arc<dyn Fn(Control) + Send + Sync>,
    summary: Option<Arc<SessionSummary>>,
) -> Option<mpsc::Sender<bytes::Bytes>> {
    let (tx, rx) = mpsc::channel::<bytes::Bytes>();
    std::thread::Builder::new()
        .name("tablex-mic-in".into())
        .spawn(move || {
            let mut player: Option<tablex_audio::Player> = None;
            let mut tried: Option<std::time::Instant> = None;
            let mut told = false;
            let (mut received, mut since) = (0u64, std::time::Instant::now());
            let mut last_seq: Option<u16> = None;
            let mut gaps = 0u64;
            while let Ok(d) = rx.recv() {
                let Some(packet) = tablex_proto::audio::AudioPacket::decode(&d) else {
                    continue;
                };
                received += 1;
                if let Some(s) = &summary {
                    s.mic_received.fetch_add(1, Ordering::Relaxed);
                }
                if let Some(prev) = last_seq {
                    gaps += seq_gap(prev, packet.seq);
                }
                last_seq = Some(packet.seq);
                if player.as_ref().is_some_and(|p| !p.healthy()) {
                    player = None; // the driver was reinstalled or restarted
                }
                if player.is_none() && tried.is_none_or(|t| t.elapsed() >= DEVICE_RETRY) {
                    tried = Some(std::time::Instant::now());
                    // Only the first attempt is logged in detail.
                    player = open_mic_output(!told);
                    if player.is_none() && !std::mem::replace(&mut told, true) {
                        control(Control::Notice {
                            text: "O microfone não chega ao Mac: o microfone TableX não está disponível lá."
                                .into(),
                        });
                    }
                }
                if let Some(p) = &player {
                    p.push(&packet);
                }
                if since.elapsed() >= std::time::Duration::from_secs(10) {
                    let (level, underruns) = player.as_ref().map_or((0.0, 0), |p| p.level());
                    let device = player.as_ref().map_or("nenhum".into(), |p| p.device_name());
                    tracing::info!(
                        "mic: received {received} packets ({gaps} lost) in 10 s; into {device}; buffer {level:.0} ms; underruns {underruns}"
                    );
                    (received, gaps, since) = (0, 0, std::time::Instant::now());
                }
            }
            if received > 0 {
                tracing::info!("mic: received {received} packets ({gaps} lost) at the end");
            }
        })
        .ok()?;
    Some(tx)
}

/// Packets lost between `prev` and `seq`. A big jump means the sender
/// restarted its count, or a late packet (not 5 minutes of loss): nothing
/// counted.
fn seq_gap(prev: u16, seq: u16) -> u64 {
    let missing = seq.wrapping_sub(prev).saturating_sub(1);
    if missing < 1000 {
        u64::from(missing)
    } else {
        0
    }
}

fn open_mic_output(log: bool) -> Option<tablex_audio::Player> {
    for name in MIC_OUTPUTS {
        match tablex_audio::Player::start_with(
            Some(name),
            tablex_audio::MIC_TARGET_MS,
            tablex_audio::MIC_MAX_MS,
        ) {
            Ok(p) => {
                tracing::info!("mic: playing the controller's microphone into {name}");
                return Some(p);
            }
            Err(e) if log => tracing::info!("mic: output {name} unavailable: {e}"),
            Err(_) => {}
        }
    }
    if log {
        tracing::warn!(
            "mic: no microphone output (TableX or BlackHole 2ch) on this Mac; looking again every {} s",
            DEVICE_RETRY.as_secs()
        );
    }
    None
}

/// Whether the controller sends its microphone: only to a Mac (where the
/// TableX device turns it into a microphone), and not while muted.
pub fn wants_mic(remote: Option<tablex_proto::Os>, muted: bool) -> bool {
    remote == Some(tablex_proto::Os::MacOs) && !muted
}

/// What the person at the controller is told when the microphone does not
/// open. Nothing when there is no microphone at all (nothing to fix there).
fn mic_notice(e: &tablex_audio::AudioError, windows: bool) -> Option<String> {
    match e {
        tablex_audio::AudioError::NoDevice => None,
        _ if windows => Some(
            "O Windows bloqueou o microfone para o TableX (Configurações › Privacidade › Microfone)"
                .into(),
        ),
        e => Some(format!("O microfone deste computador não abriu: {e}")),
    }
}

/// Sends this machine's microphone to the shared Mac while `set_mic(true)`.
/// Runs on its own thread, which owns the capture: it starts and stops it as
/// told, and stops it when the sender is dropped (the `Viewing` ends).
fn mic_sender(
    out: DatagramHandle,
    on: bool,
    summary: Option<Arc<SessionSummary>>,
    on_notice: Arc<dyn Fn(String) + Send + Sync>,
) -> Option<(mpsc::Sender<bool>, JoinHandle<()>)> {
    let (tx, rx) = mpsc::channel::<bool>();
    let thread = std::thread::Builder::new()
        .name("tablex-mic-out".into())
        .spawn(move || {
            let sent = Arc::new(AtomicU64::new(0));
            let mut capture: Option<tablex_audio::MicCapture> = None;
            let mut told = false;
            let mut want = on;
            let mut tried: Option<std::time::Instant> = None;
            let mut reported = std::time::Instant::now();
            // One framer for the session: its seq keeps counting across
            // mute/unmute, so the Mac does not take the restart for losses.
            let framer = Arc::new(Mutex::new(tablex_audio::Framer::with_kind(
                tablex_proto::audio::Kind::Mic,
            )));
            loop {
                if capture.as_ref().is_some_and(|c| !c.healthy()) {
                    tracing::info!("mic: device changed or stopped; opening it again");
                    if let Some(mut c) = capture.take() {
                        c.stop();
                    }
                    retry_now(&mut tried);
                }
                let due = tried.is_none_or(|t| t.elapsed() >= DEVICE_RETRY);
                if want && capture.is_none() && due {
                    tried = Some(std::time::Instant::now());
                    let framer = framer.clone();
                    let (out, sent, summary) = (out.clone(), sent.clone(), summary.clone());
                    match tablex_audio::MicCapture::start(Box::new(move |chunk| {
                        framer.lock().unwrap().push(
                            chunk.channels,
                            chunk.rate,
                            &chunk.samples,
                            chunk.capture_us,
                            |packet| {
                                if out.send(bytes::Bytes::from(packet.encode())).is_ok() {
                                    sent.fetch_add(1, Ordering::Relaxed);
                                    if let Some(s) = &summary {
                                        s.mic_sent.fetch_add(1, Ordering::Relaxed);
                                    }
                                }
                            },
                        );
                    })) {
                        Ok(c) => {
                            tracing::info!("mic: sending {}", c.device_name());
                            capture = Some(c);
                        }
                        Err(e) => {
                            if !std::mem::replace(&mut told, true) {
                                tracing::warn!("mic: capture unavailable: {e}");
                                if let Some(text) = mic_notice(&e, cfg!(target_os = "windows")) {
                                    on_notice(text);
                                }
                            }
                        }
                    }
                } else if !want && let Some(mut c) = capture.take() {
                    c.stop();
                    tracing::info!("mic: muted");
                }
                match rx.recv_timeout(Duration::from_secs(1)) {
                    Ok(w) => {
                        want = w;
                        tried = None; // turned on by hand: try right away
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if reported.elapsed() >= AUDIO_REPORT {
                            reported = std::time::Instant::now();
                            let n = sent.swap(0, Ordering::Relaxed);
                            if capture.is_some() {
                                tracing::info!("mic: sent {n} packets in 10 s");
                            }
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            if let Some(mut c) = capture.take() {
                c.stop();
                tracing::info!("mic: stopped (session over)");
            }
        })
        .ok()?;
    Some((tx, thread))
}

/// Drops `value` on a blocking thread so joining media threads never stalls
/// the network task.
pub fn drop_blocking<T: Send + 'static>(value: T) -> tokio::task::JoinHandle<()> {
    tokio::task::spawn_blocking(move || drop(value))
}

/// Where encoded video goes: the session's datagrams (a collector in tests).
trait VideoOut {
    fn send(&self, datagram: bytes::Bytes) -> anyhow::Result<()>;
    /// The connection ended (normal end of a session, not an error).
    fn is_closed(&self) -> bool;
    /// Bytes not yet allowed on the wire (see [`DatagramHandle::backlog`]).
    fn backlog(&self) -> usize;
}

impl VideoOut for DatagramHandle {
    fn send(&self, datagram: bytes::Bytes) -> anyhow::Result<()> {
        Ok(DatagramHandle::send(self, datagram)?)
    }
    fn is_closed(&self) -> bool {
        DatagramHandle::is_closed(self)
    }
    fn backlog(&self) -> usize {
        DatagramHandle::backlog(self)
    }
}

type OpenEncoder =
    Box<dyn FnMut() -> Result<Box<dyn tablex_codec::Encoder>, tablex_codec::CodecError>>;

/// One encoder the loop may use, best first (see [`encoder_slots`]).
struct EncoderSlot {
    name: String,
    hardware: bool,
    open: OpenEncoder,
    /// An encoder that worked for this long before failing is opened again
    /// before giving up on it (the GPU was reset, the computer slept).
    steady: Duration,
}

const STEADY: Duration = Duration::from_secs(5);

const SOFTWARE_NOTICE: &str = "Vídeo em modo alternativo (software): pode perder fluidez";

/// This machine's encoders for `params`, in the order the codec crate gives
/// them (hardware of the desktop's GPU first, then software).
fn encoder_slots(params: &StreamParams) -> Vec<EncoderSlot> {
    tablex_codec::encoder_candidates(params)
        .into_iter()
        .map(|candidate| {
            let params = params.clone();
            let (name, hardware) = (candidate.name.clone(), candidate.hardware);
            let mut first = Some(candidate);
            EncoderSlot {
                name: name.clone(),
                hardware,
                // A candidate opens only once: list them again after that.
                open: Box::new(move || {
                    let candidate = first
                        .take()
                        .or_else(|| {
                            tablex_codec::encoder_candidates(&params)
                                .into_iter()
                                .find(|c| c.name == name && c.hardware == hardware)
                        })
                        .ok_or(tablex_codec::CodecError::NoHardware(params.codec))?;
                    tablex_codec::open_candidate(&candidate, &params)
                }),
                steady: STEADY,
            }
        })
        .collect()
}

/// Opens the next encoder that works, starting at `*next`. Falling back
/// from hardware to software is told to the user once.
fn open_next(
    encoders: &mut [EncoderSlot],
    next: &mut usize,
    mut last_err: Option<anyhow::Error>,
    control: &dyn Fn(Control),
    told_software: &mut bool,
) -> anyhow::Result<(Box<dyn tablex_codec::Encoder>, usize)> {
    while *next < encoders.len() {
        let i = *next;
        *next += 1;
        match (encoders[i].open)() {
            Ok(encoder) => {
                let fell_back = encoders[..i].iter().any(|e| e.hardware);
                if !encoders[i].hardware && fell_back && !*told_software {
                    *told_software = true;
                    control(Control::Notice {
                        text: SOFTWARE_NOTICE.into(),
                    });
                }
                return Ok((encoder, i));
            }
            Err(e) => {
                tracing::warn!("encoder {} did not open: {e}", encoders[i].name);
                last_err = Some(e.into());
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("no video encoder on this computer")))
}

/// Capture → sent on this computer (capture delivery and encoding), in the
/// header's units of 10 µs, saturated.
fn encode_10us(capture_us: u64, now_us: u64) -> u16 {
    (now_us.saturating_sub(capture_us) / 10).min(u16::MAX as u64) as u16
}

/// What [`encode_loop`] gets when it asks for a frame.
enum NextFrame {
    Frame(GpuFrame),
    /// None within the wait.
    Nothing,
    /// No more frames will come.
    Closed,
}

/// Encodes captured frames and sends them as FEC-protected datagrams. An
/// encoder that fails mid-session is opened again if it had been working, or
/// replaced by the next one in `encoders` (its first frame is a keyframe, so
/// the viewer recovers by itself); only running out of encoders ends the loop
/// with an error.
#[allow(clippy::too_many_arguments)]
fn encode_loop(
    stream_id: u8,
    mut encoders: Vec<EncoderSlot>,
    bitrate_kbps: u32,
    mut next_frame: impl FnMut(Duration) -> NextFrame,
    out: &dyn VideoOut,
    force_key: Arc<AtomicBool>,
    stop: &AtomicBool,
    control: &dyn Fn(Control),
) -> anyhow::Result<()> {
    let mut next = 0;
    let mut told_software = false;
    let (mut encoder, mut current) =
        open_next(&mut encoders, &mut next, None, control, &mut told_software)?;
    let mut opened = std::time::Instant::now();
    let mut rate = RateControl::new(bitrate_kbps, now_us());
    let mut sharder = Sharder::new(DATAGRAM, FEC_PERCENT);
    // Start from the clock (ms), not 0: datagrams of a previous session still
    // in flight carry lower ids and are discarded as old by the viewer.
    let mut frame_id = (now_us() / 1000) as u32;
    // Capturers only deliver frames when the screen changes, so the last
    // image is kept: it answers a keyframe request while the screen is
    // static, and it still goes out if the network was busy when it came.
    let mut last: Option<GpuFrame> = None;
    // `last` was not sent yet.
    let mut pending = false;
    // This encoder's next frame must be a keyframe (nobody asked: it is new).
    let mut fresh = true;
    loop {
        if stop.load(Ordering::Relaxed) || out.is_closed() {
            return Ok(());
        }
        let wait = Duration::from_millis(if pending { 2 } else { 20 });
        match next_frame(wait) {
            NextFrame::Frame(f) => {
                last = Some(f);
                pending = true;
            }
            NextFrame::Closed if !pending => return Ok(()),
            NextFrame::Closed | NextFrame::Nothing => {}
        }
        if !pending && !fresh && !force_key.load(Ordering::Relaxed) {
            continue;
        }
        let Some(mut frame) = last.clone() else {
            continue;
        };
        // The network has not drained the previous frames yet: sending more
        // would only queue stale video. Hold this one (nothing references it)
        // until there is room or a newer one replaces it.
        if out.backlog() > MAX_SEND_BACKLOG {
            if let Some(kbps) = rate.blocked(now_us()) {
                tracing::info!("video: network busy, bitrate down to {kbps} kbit/s");
                encoder.set_bitrate(kbps);
            }
            continue;
        }
        if !pending {
            frame.capture_us = now_us(); // unchanged image, shown now
        }
        pending = false;
        // Read and cleared in one step: a request arriving now is not lost.
        let asked = force_key.swap(false, Ordering::Relaxed);
        let change = if asked && !fresh {
            rate.lost(now_us()) // a viewer already watching lost frames
        } else {
            rate.sent(now_us())
        };
        if let Some(kbps) = change {
            tracing::info!("video: bitrate now {kbps} kbit/s");
            encoder.set_bitrate(kbps);
        }
        let encoded = match encoder.encode(frame, asked || fresh) {
            Ok(encoded) => encoded,
            Err(e) => {
                let failed = encoders[current].name.clone();
                drop(encoder);
                if opened.elapsed() >= encoders[current].steady {
                    tracing::warn!("encoder {failed} falhou: {e}; abrindo de novo");
                    next = current;
                } else {
                    let following = encoders.get(next).map_or("nenhum", |e| e.name.as_str());
                    tracing::warn!("encoder {failed} falhou: {e}; trocando para {following}");
                }
                (encoder, current) = open_next(
                    &mut encoders,
                    &mut next,
                    Some(e.into()),
                    control,
                    &mut told_software,
                )?;
                opened = std::time::Instant::now();
                if rate.kbps() != bitrate_kbps {
                    encoder.set_bitrate(rate.kbps());
                }
                // The new encoder knows nothing of the old references, and
                // the image that failed was not sent.
                fresh = true;
                pending = true;
                continue;
            }
        };
        if !encoded.is_empty() {
            fresh = false;
        }
        for encoded in encoded {
            let meta = FrameMeta {
                stream_id,
                flags: if encoded.keyframe { flags::KEYFRAME } else { 0 },
                frame_id,
                capture_us: encoded.capture_us,
                encode_us: encode_10us(encoded.capture_us, now_us()),
            };
            frame_id = frame_id.wrapping_add(1);
            for d in sharder.shard(&meta, &encoded.data) {
                if let Err(e) = out.send(d) {
                    if out.is_closed() {
                        return Ok(()); // session ended
                    }
                    return Err(e);
                }
            }
        }
    }
}

// ---------------------------------------------------------------- viewing

/// One-slot hand-off where the newest value wins: [`Mailbox::put`] never
/// waits, and replaces a value nobody took yet.
struct Mailbox<T> {
    slot: Mutex<(Option<T>, bool)>, // (value, closed)
    ready: Condvar,
}

impl<T> Default for Mailbox<T> {
    fn default() -> Self {
        Self {
            slot: Mutex::new((None, false)),
            ready: Condvar::new(),
        }
    }
}

impl<T> Mailbox<T> {
    /// Stores `v`; returns the value it replaced (never taken).
    fn put(&self, v: T) -> Option<T> {
        let old = self.slot.lock().unwrap().0.replace(v);
        self.ready.notify_one();
        old
    }

    /// The value, waiting up to `timeout` for one. `None` on timeout or once
    /// closed.
    fn take_wait(&self, timeout: Duration) -> Option<T> {
        let slot = self.slot.lock().unwrap();
        let (mut slot, _) = self
            .ready
            .wait_timeout_while(slot, timeout, |(v, closed)| v.is_none() && !*closed)
            .unwrap();
        if slot.1 { None } else { slot.0.take() }
    }

    /// Wakes the taker; every later take returns `None`.
    fn close(&self) {
        self.slot.lock().unwrap().1 = true;
        self.ready.notify_all();
    }

    fn is_closed(&self) -> bool {
        self.slot.lock().unwrap().1
    }
}

pub struct Viewing {
    stop: Arc<AtomicBool>,
    receive: tokio::task::JoinHandle<()>,
    /// Decode and present threads, one of each per display.
    threads: Vec<JoinHandle<()>>,
    /// Turns this machine's microphone on/off ([`mic_sender`]).
    mic: Option<mpsc::Sender<bool>>,
    mic_thread: Option<JoinHandle<()>>,
}

enum Received {
    Frame {
        data: Vec<u8>,
        keyframe: bool,
        capture_us: u64,
        /// Capture → sent on the sharer, µs.
        encode_us: u64,
        /// When its last shard arrived (local clock).
        arrived_us: u64,
    },
    /// Frames were lost: the reference chain is broken until a keyframe.
    Lost,
}

/// The frame a decoder hands to its present thread, with when each step
/// finished.
struct Newest {
    frame: tablex_codec::DecodedFrame,
    capture_us: u64,
    encode_us: u64,
    arrived_us: u64,
    /// Taken from the receive channel by the decoder.
    dequeued_us: u64,
    decoded_us: u64,
    bytes: usize,
}

/// Asks the sharer for a keyframe, at most once per few RTTs (a keyframe is
/// big; asking again before the last one could arrive only adds load).
struct KeyframeRequests {
    display_id: u32,
    last_us: std::sync::atomic::AtomicU64,
    clock: Arc<Mutex<ClockSync>>,
    send: Arc<dyn Fn(Control) + Send + Sync>,
}

impl KeyframeRequests {
    fn request(&self) {
        let now = now_us();
        let rtt = self.clock.lock().unwrap().rtt_us().unwrap_or(20_000);
        let min_gap = (rtt * 4).max(150_000);
        let last = self.last_us.load(Ordering::Relaxed);
        if last == 0 || now.saturating_sub(last) >= min_gap {
            self.last_us.store(now, Ordering::Relaxed);
            (self.send)(Control::RequestKeyframe {
                display_id: self.display_id,
            });
        }
    }

    /// A keyframe arrived: the next loss may ask again right away.
    fn satisfied(&self) {
        self.last_us.store(0, Ordering::Relaxed);
    }
}

/// Draws the newest frame of `mailbox` (thread `tablex-present-<id>`, which
/// owns the presenter), so a screen that is slow to give a drawable never
/// holds back decoding. Exits once the mailbox is closed or `stop` is set.
#[allow(clippy::too_many_arguments)]
fn present_thread(
    display_id: u32,
    mut presenter: Box<dyn Presenter>,
    controls: Arc<ViewControls>,
    mailbox: Arc<Mailbox<Newest>>,
    clock: Arc<Mutex<ClockSync>>,
    stats: Arc<Stats>,
    stop: Arc<AtomicBool>,
    summary: Option<Arc<SessionSummary>>,
) -> std::io::Result<JoinHandle<()>> {
    std::thread::Builder::new()
        .name(format!("tablex-present-{display_id}"))
        .spawn(move || {
            loop {
                // Timeout so a stop request is seen even with no frames.
                let Some(n) = mailbox.take_wait(Duration::from_millis(30)) else {
                    if mailbox.is_closed() || stop.load(Ordering::Relaxed) {
                        break;
                    }
                    // Zoom or window size changed while the screen is static.
                    if controls.take_dirty() {
                        let _ = presenter.redraw();
                    }
                    continue;
                };
                let taken_us = now_us();
                controls.take_dirty();
                if let Err(e) = presenter.present(n.frame) {
                    tracing::warn!("present: {e}");
                }
                let presented_us = now_us();
                // Latency is only meaningful once the clocks are synced.
                let local_capture = {
                    let clock = clock.lock().unwrap();
                    clock.rtt_us().map(|_| clock.to_local(n.capture_us))
                };
                let Some(local_capture) = local_capture else {
                    continue;
                };
                let total = presented_us.saturating_sub(local_capture);
                stats.record(total, n.bytes);
                stats.timing(FrameTiming {
                    encode_us: n.encode_us,
                    network_us: n
                        .arrived_us
                        .saturating_sub(local_capture)
                        .saturating_sub(n.encode_us),
                    queue_us: n.dequeued_us.saturating_sub(n.arrived_us)
                        + taken_us.saturating_sub(n.decoded_us),
                    decode_us: n.decoded_us.saturating_sub(n.dequeued_us),
                    present_us: presented_us.saturating_sub(taken_us),
                    lost: false,
                });
                if let Some(s) = &summary {
                    s.latency(total);
                }
            }
        })
}

impl Viewing {
    /// `request_keyframe` sends a control message to the sharer. `mic`: send
    /// this machine's microphone from the start ([`Viewing::set_mic`]);
    /// `on_notice` tells the person here why it could not open.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        streams: &[StreamParams],
        viewers: Vec<(Box<dyn Presenter>, Arc<ViewControls>)>,
        input: DatagramHandle,
        clock: Arc<Mutex<ClockSync>>,
        stats: Arc<Stats>,
        request_keyframe: impl Fn(Control) + Send + Sync + 'static,
        on_error: OnError,
        play_audio: Arc<AtomicBool>,
        summary: Option<Arc<SessionSummary>>,
        mic: bool,
        on_notice: Arc<dyn Fn(String) + Send + Sync>,
    ) -> anyhow::Result<Self> {
        let (mic, mic_thread) = match mic_sender(input.clone(), mic, summary.clone(), on_notice) {
            Some((tx, t)) => (Some(tx), Some(t)),
            None => (None, None),
        };
        let audio = audio_receiver(play_audio, summary.clone());
        stats.reset();
        let stop = Arc::new(AtomicBool::new(false));
        let request_keyframe: Arc<dyn Fn(Control) + Send + Sync> = Arc::new(request_keyframe);
        let mut senders = Vec::new();
        let mut requesters = Vec::new();
        let mut threads = Vec::new();

        for (params, (presenter, controls)) in streams.iter().cloned().zip(viewers) {
            let (tx, rx) = mpsc::channel::<Received>();
            senders.push(tx);
            let kf = Arc::new(KeyframeRequests {
                display_id: params.display_id,
                last_us: Default::default(),
                clock: clock.clone(),
                send: request_keyframe.clone(),
            });
            // The first keyframe may have been sent before this viewer was
            // listening: ask for one now.
            kf.request();
            requesters.push(kf.clone());
            let mailbox = Arc::new(Mailbox::default());
            let present = present_thread(
                params.display_id,
                presenter,
                controls,
                mailbox.clone(),
                clock.clone(),
                stats.clone(),
                stop.clone(),
                summary.clone(),
            )?;
            let (stats, stop) = (stats.clone(), stop.clone());
            let on_error = on_error.clone();
            let closer = mailbox.clone();
            threads.push(
                std::thread::Builder::new()
                    .name(format!("tablex-decode-{}", params.display_id))
                    .spawn(move || {
                        let mut decoder = match tablex_codec::decoder(&params) {
                            Ok(d) => d,
                            Err(e) => {
                                tracing::error!("decoder: {e}");
                                mailbox.close();
                                return on_error(format!(
                                    "Não foi possível decodificar o vídeo: {e}"
                                ));
                            }
                        };
                        let mut waiting_key = true;
                        loop {
                            // Timeout so a stop request is seen even with no traffic.
                            let first = match rx.recv_timeout(std::time::Duration::from_millis(30))
                            {
                                Ok(f) => f,
                                Err(mpsc::RecvTimeoutError::Timeout)
                                    if !stop.load(Ordering::Relaxed) =>
                                {
                                    if waiting_key {
                                        kf.request();
                                    }
                                    continue;
                                }
                                Err(_) => break,
                            };
                            if stop.load(Ordering::Relaxed) {
                                break;
                            }
                            // Everything that queued up while we were busy:
                            // decode all of it (references), show only the newest.
                            let mut batch = vec![first];
                            batch.extend(rx.try_iter());
                            let dequeued_us = now_us();
                            let mut newest = None;
                            let mut decoded = 0;
                            for item in batch {
                                let (data, keyframe, capture_us, encode_us, arrived_us) = match item
                                {
                                    Received::Lost => {
                                        waiting_key = true;
                                        continue;
                                    }
                                    Received::Frame {
                                        data,
                                        keyframe,
                                        capture_us,
                                        encode_us,
                                        arrived_us,
                                    } => (data, keyframe, capture_us, encode_us, arrived_us),
                                };
                                if waiting_key && !keyframe {
                                    kf.request();
                                    continue;
                                }
                                waiting_key = false;
                                match decoder.decode(&data, capture_us) {
                                    Ok(Some(frame)) => {
                                        decoded += 1;
                                        newest = Some(Newest {
                                            frame,
                                            capture_us,
                                            encode_us,
                                            arrived_us,
                                            dequeued_us,
                                            decoded_us: now_us(),
                                            bytes: data.len(),
                                        })
                                    }
                                    Ok(None) => {}
                                    Err(e) => {
                                        tracing::warn!("decode: {e}");
                                        waiting_key = true;
                                        kf.request();
                                    }
                                }
                            }
                            let Some(n) = newest else {
                                continue;
                            };
                            // Decoded but never shown: the older ones of this
                            // batch, and a frame the screen did not take in time.
                            let replaced = usize::from(mailbox.put(n).is_some());
                            if decoded - 1 + replaced > 0 {
                                stats.superseded(decoded - 1 + replaced);
                            }
                        }
                        mailbox.close();
                    })
                    // The present thread only ends once its mailbox closes.
                    .inspect_err(|_| closer.close())?,
            );
            threads.push(present);
        }

        let stop_rx = stop.clone();
        let receive = tokio::spawn(async move {
            // One per viewer that opened (never more streams than windows).
            let mut reasm: Vec<Reassembler> =
                senders.iter().map(|_| Reassembler::default()).collect();
            let lost = |i: usize, frames: u32, senders: &[mpsc::Sender<Received>]| {
                stats.lost(frames);
                if let Some(s) = &summary {
                    s.frames_lost.fetch_add(frames as u64, Ordering::Relaxed);
                }
                let _ = senders[i].send(Received::Lost);
                requesters[i].request();
            };
            while !stop_rx.load(Ordering::Relaxed) {
                // Wake up regularly to give up on frames that stopped arriving.
                let recv =
                    tokio::time::timeout(std::time::Duration::from_millis(20), input.recv()).await;
                let rtt = clock.lock().unwrap().rtt_us().unwrap_or(10_000);
                let max_age = (rtt * 2).max(40_000);
                let now = now_us();
                for (i, r) in reasm.iter_mut().enumerate() {
                    if let Some(Output::Lost { frames }) = r.expire(now, max_age) {
                        lost(i, frames, &senders);
                    }
                }
                let d = match recv {
                    Ok(Ok(d)) => d,
                    Ok(Err(_)) => break, // connection closed
                    Err(_) => continue,  // timeout
                };
                if tablex_proto::audio::is_audio(&d) {
                    if let Some(a) = &audio {
                        let _ = a.send(d);
                    }
                    continue;
                }
                let Some(&stream) = d.first() else { continue };
                let i = stream as usize;
                if i >= reasm.len() {
                    continue; // not a video shard
                }
                for out in reasm[i].push(&d) {
                    match out {
                        Output::Lost { frames } => lost(i, frames, &senders),
                        Output::Frame(f) => {
                            if f.keyframe {
                                requesters[i].satisfied();
                            }
                            let _ = senders[i].send(Received::Frame {
                                data: f.data,
                                keyframe: f.keyframe,
                                capture_us: f.capture_us,
                                encode_us: f.encode_us as u64 * 10,
                                arrived_us: now_us(),
                            });
                        }
                    }
                }
            }
        });
        Ok(Self {
            stop,
            receive,
            threads,
            mic,
            mic_thread,
        })
    }

    /// Starts or stops sending this machine's microphone.
    pub fn set_mic(&self, on: bool) {
        if let Some(m) = &self.mic {
            let _ = m.send(on);
        }
    }
}

impl Drop for Viewing {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.receive.abort();
        // The microphone thread stops its capture once the sender is gone.
        self.mic = None;
        if let Some(t) = self.mic_thread.take() {
            let _ = t.join();
        }
        // Decode and present threads poll `stop`, so joining cannot hang on
        // the receive task.
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mailbox_keeps_only_newest() {
        let m = Mailbox::default();
        assert_eq!(m.put(1), None);
        assert_eq!(m.put(2), Some(1));
        assert_eq!(m.take_wait(Duration::from_millis(10)), Some(2));
        assert_eq!(m.take_wait(Duration::from_millis(10)), None);
    }

    #[test]
    fn mailbox_close_wakes_waiter() {
        let m = Arc::new(Mailbox::<u32>::default());
        let waiter = {
            let m = m.clone();
            std::thread::spawn(move || m.take_wait(Duration::from_secs(1)))
        };
        std::thread::sleep(Duration::from_millis(50));
        let closed = std::time::Instant::now();
        m.close();
        assert_eq!(waiter.join().unwrap(), None);
        assert!(closed.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn encode_time_in_10us_saturated() {
        assert_eq!(encode_10us(1_000, 4_567), 356);
        assert_eq!(encode_10us(5_000, 4_000), 0); // clock went back
        assert_eq!(encode_10us(0, 10_000_000), u16::MAX);
    }

    #[test]
    fn mic_goes_only_to_a_mac_and_not_while_muted() {
        use tablex_proto::Os;
        assert!(wants_mic(Some(Os::MacOs), false));
        assert!(!wants_mic(Some(Os::MacOs), true));
        assert!(!wants_mic(Some(Os::Windows), false));
        assert!(!wants_mic(None, false));
    }

    #[test]
    fn sequence_gaps_ignore_a_restarted_count() {
        assert_eq!(seq_gap(10, 11), 0);
        assert_eq!(seq_gap(10, 14), 3);
        assert_eq!(seq_gap(u16::MAX, 1), 1);
        // Sender restarted at 0 after seq 30 000: not 35 000 losses.
        assert_eq!(seq_gap(30_000, 0), 0);
    }

    #[test]
    fn no_mic_notice_without_a_microphone() {
        use tablex_audio::AudioError;
        // A PC with no microphone: nothing to fix, nothing said.
        assert_eq!(mic_notice(&AudioError::NoDevice, true), None);
        assert_eq!(mic_notice(&AudioError::NoDevice, false), None);
        // Windows privacy settings blocking it.
        let blocked = mic_notice(&AudioError::Os("0x80070005".into()), true).unwrap();
        assert!(blocked.contains("Privacidade › Microfone"), "{blocked}");
        let other = mic_notice(&AudioError::Os("x".into()), false).unwrap();
        assert!(other.contains("não abriu: x"), "{other}");
    }
    use tablex_capture::NativeSurface;
    use tablex_codec::{CodecError, EncodedFrame, Encoder};

    /// Collects what the encode loop sends instead of a network connection.
    #[derive(Default)]
    struct Collector {
        sent: Mutex<Vec<bytes::Bytes>>,
        /// The network refuses this many frames before it drains.
        busy: std::sync::atomic::AtomicUsize,
    }

    impl VideoOut for Collector {
        fn send(&self, d: bytes::Bytes) -> anyhow::Result<()> {
            self.sent.lock().unwrap().push(d);
            Ok(())
        }
        fn is_closed(&self) -> bool {
            false
        }
        fn backlog(&self) -> usize {
            let left = self.busy.load(Ordering::Relaxed);
            self.busy.store(left.saturating_sub(1), Ordering::Relaxed);
            if left > 0 { MAX_SEND_BACKLOG + 1 } else { 0 }
        }
    }

    /// Encodes every frame to a small access unit; fails on call `fail_on`.
    struct FakeEncoder {
        calls: u32,
        fail_on: Option<u32>,
    }

    impl Encoder for FakeEncoder {
        fn encode(
            &mut self,
            frame: GpuFrame,
            force_keyframe: bool,
        ) -> Result<Vec<EncodedFrame>, CodecError> {
            self.calls += 1;
            if Some(self.calls) == self.fail_on {
                return Err(CodecError::Os(
                    "encoder/decoder stopped requesting input".into(),
                ));
            }
            Ok(vec![EncodedFrame {
                data: vec![7; 100],
                keyframe: force_keyframe,
                capture_us: frame.capture_us,
            }])
        }
        fn set_bitrate(&mut self, _: u32) {}
    }

    fn slot(name: &str, hardware: bool, fail_on: Option<u32>) -> EncoderSlot {
        EncoderSlot {
            name: name.into(),
            hardware,
            open: Box::new(move || {
                Ok(Box::new(FakeEncoder { calls: 0, fail_on }) as Box<dyn Encoder>)
            }),
            steady: STEADY,
        }
    }

    fn frame(capture_us: u64) -> GpuFrame {
        GpuFrame {
            display_id: 0,
            width: 16,
            height: 16,
            capture_us,
            native: NativeSurface::Nv12(vec![]),
        }
    }

    /// Runs the loop over `count` queued frames; returns the frames the
    /// viewer would reassemble as (capture time, keyframe), the notices and
    /// the loop's result.
    fn run(
        encoders: Vec<EncoderSlot>,
        count: u64,
    ) -> (Vec<(u64, bool)>, Vec<String>, anyhow::Result<()>) {
        run_on(Collector::default(), encoders, count)
    }

    /// Frames from a queue, for loops fed by the tests.
    fn queued(rx: mpsc::Receiver<GpuFrame>) -> impl FnMut(Duration) -> NextFrame {
        move |wait| match rx.recv_timeout(wait) {
            Ok(f) => NextFrame::Frame(f),
            Err(mpsc::RecvTimeoutError::Timeout) => NextFrame::Nothing,
            Err(mpsc::RecvTimeoutError::Disconnected) => NextFrame::Closed,
        }
    }

    fn run_on(
        out: Collector,
        encoders: Vec<EncoderSlot>,
        count: u64,
    ) -> (Vec<(u64, bool)>, Vec<String>, anyhow::Result<()>) {
        let (tx, rx) = mpsc::sync_channel(count as usize);
        for t in 1..=count {
            tx.send(frame(t)).unwrap();
        }
        drop(tx);
        let notices = Mutex::new(Vec::new());
        let result = encode_loop(
            0,
            encoders,
            50_000,
            queued(rx),
            &out,
            Arc::new(AtomicBool::new(true)),
            &AtomicBool::new(false),
            &|c| {
                if let Control::Notice { text } = c {
                    notices.lock().unwrap().push(text);
                }
            },
        );
        let mut reasm = Reassembler::default();
        let frames = out
            .sent
            .lock()
            .unwrap()
            .iter()
            .flat_map(|d| reasm.push(d))
            .filter_map(|o| match o {
                Output::Frame(f) => Some((f.capture_us, f.keyframe)),
                Output::Lost { .. } => None,
            })
            .collect();
        (frames, notices.into_inner().unwrap(), result)
    }

    #[test]
    fn encoder_failure_switches_to_next() {
        let (frames, notices, result) = run(
            vec![
                slot("falso-hw", true, Some(2)),
                slot("falso-sw", false, None),
            ],
            4,
        );
        result.unwrap();
        // Frame 2 died with the first encoder; frame 3 is the new one's
        // first output and must be a keyframe so the viewer recovers.
        assert_eq!(frames, [(1, true), (3, true), (4, false)]);
        assert_eq!(
            notices,
            ["Vídeo em modo alternativo (software): pode perder fluidez"]
        );
    }

    #[test]
    fn hardware_fallback_needs_no_notice_and_last_failure_is_an_error() {
        let (frames, notices, result) = run(
            vec![slot("hw-1", true, Some(1)), slot("hw-2", true, Some(2))],
            3,
        );
        assert_eq!(frames, [(2, true)]);
        assert!(notices.is_empty(), "{notices:?}");
        let err = result.unwrap_err().to_string();
        assert!(err.contains("stopped requesting input"), "{err}");
    }

    #[test]
    fn encoder_that_does_not_open_is_skipped() {
        let broken = EncoderSlot {
            name: "quebrado".into(),
            hardware: true,
            open: Box::new(|| Err(CodecError::Os("no device".into()))),
            steady: STEADY,
        };
        let (frames, notices, result) = run(vec![broken, slot("sw", false, None)], 2);
        result.unwrap();
        assert_eq!(frames, [(1, true), (2, false)]);
        assert_eq!(notices.len(), 1);
    }

    /// The network was busy when the last image came: it must still go out,
    /// or the viewer shows an old screen until something changes again.
    #[test]
    fn the_last_frame_survives_a_busy_network() {
        let out = Collector {
            busy: 5.into(),
            ..Default::default()
        };
        let (frames, _, result) = run_on(out, vec![slot("sw", false, None)], 3);
        result.unwrap();
        assert_eq!(frames, [(3, true)], "only the newest, and never lost");
    }

    /// Same for the image an encoder died on, with a static screen after it.
    #[test]
    fn the_frame_an_encoder_died_on_is_sent_by_the_next() {
        let (frames, _, result) = run(vec![slot("hw", true, Some(1)), slot("sw", false, None)], 1);
        result.unwrap();
        assert_eq!(frames, [(1, true)]);
    }

    /// The Mac has a single encoder: after sleep its session is invalid and
    /// must be opened again instead of ending the sharing.
    #[test]
    fn an_encoder_that_was_working_is_opened_again() {
        let mut only = slot("VideoToolbox", true, Some(3));
        only.steady = Duration::ZERO;
        let (frames, notices, result) = run(vec![only], 5);
        result.unwrap();
        assert_eq!(frames, [(1, true), (2, false), (4, true), (5, false)]);
        assert!(notices.is_empty(), "{notices:?}");
    }

    /// Always in the state the test puts it in; counts its starts.
    struct FakeCapturer {
        health: Arc<Mutex<Health>>,
        starts: Arc<AtomicU64>,
        fail: Arc<AtomicBool>,
    }

    impl ScreenCapturer for FakeCapturer {
        fn displays(&self) -> Result<Vec<tablex_proto::DisplayInfo>, tablex_capture::CaptureError> {
            Ok(vec![])
        }
        fn start(
            &mut self,
            _: &StreamParams,
            mut on_frame: Box<dyn FnMut(GpuFrame) + Send>,
        ) -> Result<(), tablex_capture::CaptureError> {
            self.starts.fetch_add(1, Ordering::Relaxed);
            *self.health.lock().unwrap() = Health::Running;
            if self.fail.load(Ordering::Relaxed) {
                return Err(tablex_capture::CaptureError::NoSuchDisplay(1));
            }
            on_frame(frame(7));
            Ok(())
        }
        fn stop(&mut self) {}
        fn health(&self) -> Health {
            *self.health.lock().unwrap()
        }
    }

    #[test]
    fn an_interrupted_capture_comes_back() {
        let health = Arc::new(Mutex::new(Health::Running));
        let starts = Arc::new(AtomicU64::new(0));
        let fail = Arc::new(AtomicBool::new(true));
        let mut c = Capture {
            capturer: Box::new(FakeCapturer {
                health: health.clone(),
                starts: starts.clone(),
                fail: fail.clone(),
            }),
            params: StreamParams {
                display_id: 1,
                codec: tablex_proto::VideoCodec::H264,
                width: 16,
                height: 16,
                fps: 60,
                bitrate_kbps: 1_000,
                local_monitor: None,
                area: None,
            },
            slot: Arc::default(),
            down: false,
        };
        let started = || starts.load(Ordering::Relaxed);
        assert!(c.check().is_ok());
        assert_eq!(started(), 0, "running: left alone");
        // The screen slept; the first restarts fail (display still gone).
        *health.lock().unwrap() = Health::Interrupted;
        assert!(c.check().is_ok() && c.check().is_ok());
        assert_eq!(started(), 2, "keeps trying");
        fail.store(false, Ordering::Relaxed);
        assert!(c.check().is_ok() && c.check().is_ok());
        assert_eq!(started(), 3, "back, and left alone again");
        assert!(c.slot.take_wait(Duration::ZERO).is_some());
        // Ended from the menu bar: respected.
        *health.lock().unwrap() = Health::StoppedByUser;
        assert!(c.check().is_err());
        assert_eq!(started(), 3);
    }
}
