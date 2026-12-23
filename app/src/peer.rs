//! Background networking task. The UI talks to it through channels so the UI
//! thread never blocks on the network.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

use anyhow::Context;
use tablex_capture::virtual_display::VirtualDisplay;
use tablex_net::discovery::Discovery;
use tablex_net::{Identity, Link, NetError, Peer};
use tablex_proto::clock::{ClockSync, now_us};
use tablex_proto::{Control, Os, PROTOCOL_VERSION, PeerInfo, RejectReason, StreamParams};
use tablex_render::{Presenter, ViewControls};
use tablex_session::{Action, Policy, Session, StreamRequest};
use tokio::sync::mpsc as tmpsc;

use crate::media::{Sharing, Stats, Viewing, drop_blocking};
use crate::remote::{ClipboardSync, Injection};
use crate::settings::Quality;
use crate::summary::{Role, SessionSummary};

pub enum Command {
    /// Connect (if needed) and ask to control the remote machine.
    /// `expect`: the device code the user picked (from discovery); the
    /// connection is refused if the remote's identity does not match it.
    Control {
        addr: SocketAddr,
        access_code: Option<String>,
        expect: Option<String>,
    },
    /// Abort a connection attempt / pending request.
    CancelConnect,
    StopControl,
    /// End the session in which this machine is being viewed.
    StopSharing,
    /// Answer to `Event::IncomingRequest`.
    Answer(bool),
    SetPolicy(Policy),
    SetQuality(Quality),
    /// Sync the clipboard with the other machine during sessions.
    SetClipboardSync(bool),
    /// Send this machine's sound when shared / play the remote's sound.
    SetAudio {
        share: bool,
        play: bool,
    },
    /// Mute / unmute this machine's microphone while it controls a Mac.
    SetMic {
        muted: bool,
    },
    /// "Agora não" to `Event::OfferMicDriver`: not asked again this session.
    DeclineMicDriver,
    /// The app is quitting: end the sessions, tell the other side, then
    /// signal `done`.
    Shutdown(mpsc::Sender<()>),
    /// Next control requests ask for extra screens on these monitors.
    SetExtend(Option<tablex_proto::ExtendRequest>),
    /// The UI opened the viewer windows for the streams it was given.
    AttachViewers(Vec<(Box<dyn Presenter>, Arc<ViewControls>)>),
    /// Internal: a control message produced off the network task.
    SendControl(Control),
    /// Internal: the shared sound capture delivers nothing (or is back).
    AudioStalled(bool),
    /// Internal: a media pipeline died (`viewing`: the receiving side).
    MediaError {
        viewing: bool,
        msg: String,
    },
}

#[derive(Debug, Clone)]
pub enum Event {
    Connected {
        info: PeerInfo,
        addr: SocketAddr,
        /// The remote's device code (certificate fingerprint), verified by TLS.
        code: String,
    },
    Disconnected,
    /// Open one viewer window per stream, then send `Command::AttachViewers`.
    Controlling(Vec<StreamParams>),
    Sharing {
        with: String,
    },
    StoppedViewing,
    StoppedSharing,
    /// Someone asks to control this machine; answer with `Command::Answer`.
    IncomingRequest {
        from: String,
        code: String,
    },
    DismissRequest,
    Rejected(RejectReason),
    Error(String),
    /// Informational message (not an error), e.g. the remote cannot be controlled.
    Notice(String),
    /// The remote pointer changed shape.
    Cursor(tablex_render::Cursor),
    /// A Windows PC controls this Mac and the "TableX" microphone driver is
    /// missing or outdated: offer to install it (at most once per session).
    OfferMicDriver,
}

type Repaint = Arc<OnceLock<Box<dyn Fn() + Send + Sync>>>;

pub struct PeerHandle {
    pub name: String,
    pub os: Os,
    pub listen: SocketAddr,
    pub lan_ip: Option<Ipv4Addr>,
    /// Short fingerprint: this device's code.
    pub code: String,
    pub commands: tmpsc::UnboundedSender<Command>,
    pub events: mpsc::Receiver<Event>,
    pub stats: Arc<Stats>,
    pub rtt_us: Arc<Mutex<Option<u64>>>,
    pub discovery: Option<Discovery>,
    /// Set by the UI so the background task can wake it up.
    pub repaint: Repaint,
}

impl PeerHandle {
    pub fn send(&self, cmd: Command) {
        let _ = self.commands.send(cmd);
    }
}

pub fn os_label(os: Os) -> &'static str {
    match os {
        Os::MacOs => "macOS",
        Os::Windows => "Windows",
        Os::Other => "Outro",
    }
}

pub fn spawn(
    name: String,
    policy: Policy,
    quality: Quality,
    identity: Identity,
) -> anyhow::Result<PeerHandle> {
    spawn_with(name, policy, quality, identity, false)
}

/// `synthetic`: a peer for [`crate::loopback`]. It is reachable only from this
/// computer, shares the test pattern and a tone, and touches neither the
/// keyboard and mouse nor the clipboard nor the microphone.
pub fn spawn_with(
    name: String,
    policy: Policy,
    quality: Quality,
    identity: Identity,
    synthetic: bool,
) -> anyhow::Result<PeerHandle> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("tablex-net")
        .build()?;

    let peer = rt
        .block_on(async {
            if synthetic {
                return Peer::bind(SocketAddr::from(([127, 0, 0, 1], 0)), &identity);
            }
            let default = SocketAddr::from(([0, 0, 0, 0], tablex_proto::DEFAULT_PORT));
            match Peer::bind(default, &identity) {
                Ok(p) => Ok(p),
                Err(e) => {
                    tracing::warn!(
                        "port {} busy ({e}), using a random port",
                        tablex_proto::DEFAULT_PORT
                    );
                    Peer::bind(SocketAddr::from(([0, 0, 0, 0], 0)), &identity)
                }
            }
        })
        .context("binding UDP socket")?;

    let listen = peer.local_addr()?;
    let code = peer.fingerprint().short();
    let (cmd_tx, cmd_rx) = tmpsc::unbounded_channel();
    let (ev_tx, ev_rx) = mpsc::channel();
    let repaint: Repaint = Default::default();
    let stats = Arc::new(Stats::default());
    let rtt_us = Arc::new(Mutex::new(None));
    let discovery = if synthetic {
        None
    } else {
        Discovery::start(&name, os_label(Os::current()), listen.port(), &code)
            .map_err(|e| tracing::warn!("LAN discovery unavailable: {e}"))
            .ok()
    };

    let local = PeerInfo {
        version: PROTOCOL_VERSION,
        name: name.clone(),
        os: Os::current(),
        allow_control: true,
        displays: local_displays(synthetic),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
    };
    let ctx = Ctx {
        notify: Notifier {
            tx: ev_tx,
            repaint: repaint.clone(),
        },
        commands: cmd_tx.clone(),
        stats: stats.clone(),
        rtt_us: rtt_us.clone(),
        synthetic,
    };
    std::thread::Builder::new()
        .name("tablex-runtime".into())
        .spawn(move || {
            rt.block_on(run(peer, Session::new(local, policy), quality, cmd_rx, ctx));
        })?;

    Ok(PeerHandle {
        name,
        os: Os::current(),
        listen,
        lan_ip: lan_ip(),
        code,
        commands: cmd_tx,
        events: ev_rx,
        stats,
        rtt_us,
        discovery,
        repaint,
    })
}

fn local_displays(synthetic: bool) -> Vec<tablex_proto::DisplayInfo> {
    crate::media::capture_source(synthetic)
        .ok()
        .and_then(|c| c.displays().ok())
        .unwrap_or_default()
}

/// Our Hello with the monitors connected right now: they may have changed
/// since the app started (laptop docked, TV turned on).
async fn current_hello(hello: Control, synthetic: bool) -> Control {
    let Control::Hello(mut info) = hello else {
        return hello;
    };
    let listing = tokio::task::spawn_blocking(move || local_displays(synthetic));
    match tokio::time::timeout(Duration::from_secs(1), listing).await {
        Ok(Ok(displays)) if !displays.is_empty() => info.displays = displays,
        _ => tracing::warn!("could not list the monitors again; using the last list"),
    }
    Control::Hello(info)
}

/// Keeps the clock in sync. Polled only while connected, so ticks missed in
/// between (hours, or a suspended computer) must not come out all at once.
fn ping_timer() -> tokio::time::Interval {
    let mut timer = tokio::time::interval(Duration::from_millis(500));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    timer
}

/// Both sides asked to control each other at the same moment: the request of
/// the lower device code stands (both reach the same answer on their own).
fn our_request_stands(ours: &str, theirs: &str) -> bool {
    ours < theirs
}

#[derive(Clone)]
struct Notifier {
    tx: mpsc::Sender<Event>,
    repaint: Repaint,
}

impl Notifier {
    fn send(&self, ev: Event) {
        let _ = self.tx.send(ev);
        if let Some(r) = self.repaint.get() {
            r();
        }
    }
}

struct Ctx {
    notify: Notifier,
    commands: tmpsc::UnboundedSender<Command>,
    stats: Arc<Stats>,
    rtt_us: Arc<Mutex<Option<u64>>>,
    /// See [`spawn_with`].
    synthetic: bool,
}

/// Picks the LAN address the OS would route through. `connect` on UDP sends
/// no packet; the address is a reserved documentation address.
fn lan_ip() -> Option<Ipv4Addr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    match s.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

/// One extra screen per monitor of the controller (at most 4), placed on the
/// side it asked for.
fn create_extra_screens(
    extend: &tablex_proto::ExtendRequest,
) -> Result<Vec<VirtualDisplay>, tablex_capture::CaptureError> {
    let mut list = Vec::new();
    for (i, spec) in extend.monitors.iter().take(4).enumerate() {
        list.push(VirtualDisplay::create(spec, i as u32 + 1)?);
    }
    if list.is_empty() {
        return Err(tablex_capture::CaptureError::NoSuchDisplay(0));
    }
    if let Err(e) = VirtualDisplay::arrange(&list, extend.side) {
        tracing::warn!("could not arrange the extra screens: {e}");
    }
    Ok(list)
}

/// Builds the streams this machine shares for an accepted control request.
fn choose_streams(
    quality: Quality,
    request: &StreamRequest,
    virtuals: &Mutex<Vec<VirtualDisplay>>,
    synthetic: bool,
) -> Result<Vec<StreamParams>, String> {
    let codecs = &request.codecs;
    // "Use my monitors as extra screens": create them and show only those
    // (this machine's own screen is right in front of its user). If that
    // fails, show the existing screens as usual.
    let mut displays = request.displays.clone();
    let mut extended = false;
    if let Some(extend) = &request.extend {
        match create_extra_screens(extend) {
            Ok(list) => {
                displays = list.iter().map(|d| d.id).collect();
                *virtuals.lock().unwrap() = list;
                extended = true;
            }
            Err(e) => tracing::warn!("extra screens unavailable: {e}"),
        }
    }
    let displays = &displays[..];
    let ours = tablex_codec::supported_codecs();
    let codec = codecs
        .iter()
        .find(|c| ours.contains(c))
        .copied()
        .ok_or("no common video codec")?;
    let capturer = crate::media::capture_source(synthetic).map_err(|e| e.to_string())?;
    let available = capturer
        .displays()
        .map_err(|e| format!("screen capture: {e}"))?;
    // The monitors changed since the other side got our list: none of the ones
    // it knows is left, so show what there is instead of refusing.
    let stale = !extended && !available.iter().any(|d| displays.contains(&d.id));
    let streams: Vec<_> = available
        .iter()
        .filter(|d| stale || displays.contains(&d.id))
        .map(|d| {
            let longest = d.width.max(d.height);
            let scale = quality
                .max_side()
                .map_or(1.0, |m| (m as f32 / longest as f32).min(1.0));
            let even = |v: u32| ((v as f32 * scale) as u32) & !1;
            StreamParams {
                display_id: d.id,
                codec,
                width: even(d.width),
                height: even(d.height),
                // High-refresh screens: more fps = less latency, but past
                // 120 the encoder (and H.264 levels) may not keep up and
                // fall back to software.
                fps: (d.refresh_hz.round() as u32).clamp(30, 120),
                bitrate_kbps: quality.bitrate_kbps(),
                // Extra screen i belongs on the controller's monitor i.
                local_monitor: extended
                    .then(|| displays.iter().position(|&id| id == d.id))
                    .flatten()
                    .map(|i| i as u32),
                area: Some([
                    d.x,
                    d.y,
                    (d.width as f32 / d.scale.max(1.0)).round() as i32,
                    (d.height as f32 / d.scale.max(1.0)).round() as i32,
                ]),
            }
        })
        .collect();
    if streams.is_empty() && extended {
        // Extra screens created but not capturable: show the usual ones.
        tracing::warn!("extra screens cannot be captured; showing the existing screens");
        virtuals.lock().unwrap().clear();
        let plain = StreamRequest {
            extend: None,
            ..request.clone()
        };
        return choose_streams(quality, &plain, virtuals, synthetic);
    }
    if streams.is_empty() {
        return Err("nenhum monitor disponível para compartilhar".into());
    }
    Ok(streams)
}

struct State {
    session: Session,
    quality: Quality,
    link: Option<Link>,
    /// Code of the device on the other end of `link`.
    remote_code: Option<String>,
    sharing: Option<Sharing>,
    viewing: Option<Viewing>,
    pending_view: Option<Vec<StreamParams>>,
    /// Control was requested before the remote's Hello arrived.
    want_control: Option<Option<String>>,
    /// Generation of the connection attempt in flight (stale results are dropped).
    connecting: Option<u64>,
    next_attempt: u64,
    clock: Arc<Mutex<ClockSync>>,
    /// This device's code (tie-break when two devices dial each other).
    our_code: String,
    /// Access code of our own request when `link` was dialed by us.
    dialed: Option<Option<String>>,
    /// The last `Sharing` being torn down: a new capture of the same screen
    /// must wait for it (Windows allows one duplication per output).
    sharing_teardown: Option<tokio::task::JoinHandle<()>>,
    audio_share: Arc<std::sync::atomic::AtomicBool>,
    audio_play: Arc<std::sync::atomic::AtomicBool>,
    /// Injects the remote's input while it controls this machine.
    injection: Option<Injection>,
    /// Last Secure Keyboard Entry warning (rate limit).
    secure_warned: Option<std::time::Instant>,
    /// Last "could not send" error shown (rate limit).
    send_warned: Option<std::time::Instant>,
    clipboard: Option<ClipboardSync>,
    sync_clipboard: bool,
    /// What our control requests ask for (extra screens or not).
    extend: Option<tablex_proto::ExtendRequest>,
    /// Extra screens created for the remote while it controls this machine.
    virtuals: Arc<Mutex<Vec<VirtualDisplay>>>,
    /// Counters for the session in progress (opened on accept, logged on exit).
    summary: Option<Arc<SessionSummary>>,
    /// This Mac's speakers were muted for a Windows controller (restore at end).
    muted: bool,
    /// The sound capture of the current sharing session delivers nothing.
    audio_stalled: bool,
    /// This machine's microphone is muted (it controls a Mac).
    mic_muted: bool,
    /// The microphone driver was offered / declined in this session.
    mic_offered: bool,
    mic_declined: bool,
}

/// Mute this Mac's speakers only while a Windows controller is actually
/// getting its sound: otherwise the meeting would be silent on both sides.
fn should_mute(remote_os: Option<Os>, audio_flowing: bool, share: bool) -> bool {
    remote_os == Some(Os::Windows) && audio_flowing && share
}

/// Offer to install the "TableX" microphone driver when it is not installed
/// (or outdated), at most once per session, and not after "Agora não".
fn should_offer(
    state: tablex_audio::driver::DriverState,
    offered_this_session: bool,
    declined: bool,
) -> bool {
    state != tablex_audio::driver::DriverState::Installed && !offered_this_session && !declined
}

/// Where the Mac's sound is saved while a Windows PC controls it.
pub fn mute_file() -> Option<std::path::PathBuf> {
    Some(crate::settings::data_dir()?.join("som-restaurar.json"))
}

impl State {
    /// Opens a fresh session summary, logging any leftover one first.
    fn begin_summary(&mut self, role: Role) {
        self.end_summary();
        self.summary = Some(Arc::new(SessionSummary::new(role)));
    }

    /// Logs and clears the session summary, if any. Every way a session ends
    /// passes here, so the sound comes back here too.
    fn end_summary(&mut self) {
        self.end_mute();
        self.mic_offered = false;
        self.mic_declined = false;
        if let Some(s) = self.summary.take() {
            tracing::info!("{}", s.finish());
        }
    }

    /// Sharing to a Windows controller that gets this Mac's sound: the
    /// person listens on the PC's headset, so this Mac's speakers go quiet
    /// (saved first, see [`tablex_audio::mute`]); back on as soon as the
    /// sound stops going over. Failing only leaves the sound on.
    fn update_mute(&mut self) {
        let flowing =
            self.sharing.as_ref().is_some_and(|s| s.audio_started()) && !self.audio_stalled;
        let want = cfg!(target_os = "macos")
            && should_mute(
                self.session.remote.as_ref().map(|r| r.os),
                flowing,
                self.audio_share.load(std::sync::atomic::Ordering::Relaxed),
            );
        if !want {
            self.end_mute();
            return;
        }
        if self.muted {
            return;
        }
        let Some(file) = mute_file() else { return };
        match tablex_audio::mute::begin(&file) {
            Ok(()) => self.muted = true,
            Err(e) => tracing::warn!("could not mute this Mac: {e}"),
        }
    }

    /// Being controlled by a Windows PC: its microphone can only become this
    /// Mac's "TableX" microphone with the driver, so offer it if needed.
    fn offer_mic_driver(&mut self, ctx: &Ctx) {
        let from_windows = self.session.remote.as_ref().map(|r| r.os) == Some(Os::Windows);
        if !cfg!(target_os = "macos") || !from_windows {
            return;
        }
        let Some(bundled) = crate::selftest::bundled_driver() else {
            tracing::info!("mic driver: not bundled (not running from TableX.app)");
            return;
        };
        let state = tablex_audio::driver::driver_state(&bundled);
        tracing::info!("mic driver: {state:?}");
        if should_offer(state, self.mic_offered, self.mic_declined) {
            self.mic_offered = true;
            ctx.notify.send(Event::OfferMicDriver);
        }
    }

    fn end_mute(&mut self) {
        if !std::mem::take(&mut self.muted) {
            return;
        }
        if let Some(file) = mute_file()
            && let Err(e) = tablex_audio::mute::end(&file)
        {
            tracing::warn!("could not restore this Mac's sound: {e}");
        }
    }

    fn reset(&mut self, ctx: &Ctx) {
        self.end_summary();
        if let Some(s) = self.sharing.take() {
            self.sharing_teardown = Some(drop_blocking(s));
            ctx.notify.send(Event::StoppedSharing);
        }
        let viewing = self.viewing.take();
        if viewing.is_some() || self.pending_view.take().is_some() {
            ctx.notify.send(Event::StoppedViewing);
        }
        if let Some(v) = viewing {
            drop_blocking(v);
        }
        self.want_control = None;
        self.remote_code = None;
        self.dialed = None;
        if let Some(l) = self.link.take() {
            l.close();
        }
        // Wrong-code counters survive reconnects (no free retries).
        let (failures, locked) = (
            self.session.code_failures,
            self.session.code_locked_until_us,
        );
        self.session = Session::new(self.session.local.clone(), self.session.policy.clone());
        self.session.code_failures = failures;
        self.session.code_locked_until_us = locked;
        *self.clock.lock().unwrap() = ClockSync::default();
        *ctx.rtt_us.lock().unwrap() = None;
    }

    /// The microphone goes to the remote. Never opened by a synthetic peer.
    fn wants_mic(&self, synthetic: bool) -> bool {
        let remote = self.session.remote.as_ref().map(|r| r.os);
        !synthetic && crate::media::wants_mic(remote, self.mic_muted)
    }

    /// A session (either direction) is running or being set up.
    fn in_session(&self) -> bool {
        self.sharing.is_some()
            || self.viewing.is_some()
            || self.pending_view.is_some()
            || !matches!(self.session.sharing, tablex_session::Sharing::Idle)
            || matches!(
                self.session.controlling,
                tablex_session::Controlling::Active { .. }
            )
    }

    /// Nothing is happening on the current link (no session, no request):
    /// it may be replaced by a new incoming connection.
    fn link_idle(&self) -> bool {
        self.sharing.is_none()
            && self.viewing.is_none()
            && self.pending_view.is_none()
            && self.want_control.is_none()
            && self.connecting.is_none()
            && matches!(self.session.sharing, tablex_session::Sharing::Idle)
            && matches!(self.session.controlling, tablex_session::Controlling::Idle)
    }

    fn choose(
        &self,
        synthetic: bool,
    ) -> impl FnOnce(&StreamRequest) -> Result<Vec<StreamParams>, String> + use<> {
        let q = self.quality;
        let virtuals = self.virtuals.clone();
        move |r| choose_streams(q, r, &virtuals, synthetic)
    }
}

/// Results of background network work, fed back into the main loop.
enum NetEvent {
    Incoming(Link),
    Dialed {
        attempt: u64,
        addr: SocketAddr,
        access_code: Option<String>,
        expect: Option<String>,
        result: Result<Link, NetError>,
    },
}

async fn run(
    peer: Peer,
    session: Session,
    quality: Quality,
    mut commands: tmpsc::UnboundedReceiver<Command>,
    ctx: Ctx,
) {
    let (net_tx, mut net_rx) = tmpsc::unbounded_channel::<NetEvent>();
    let (hello_tx, hello_rx) = tokio::sync::watch::channel(session.hello());

    // Accept loop: each handshake runs in its own task (bounded by a
    // timeout), so a slow or silent peer never blocks anything else.
    {
        let (peer, net_tx, synthetic) = (peer.clone(), net_tx.clone(), ctx.synthetic);
        tokio::spawn(async move {
            while let Some(incoming) = peer.incoming().await {
                let hello = hello_rx.borrow().clone();
                let net_tx = net_tx.clone();
                tokio::spawn(async move {
                    let hello = current_hello(hello, synthetic).await;
                    match Peer::finish_accept(incoming, &hello).await {
                        Ok(link) => {
                            let _ = net_tx.send(NetEvent::Incoming(link));
                        }
                        Err(e) => tracing::info!("incoming connection failed: {e}"),
                    }
                });
            }
        });
    }

    let mut st = State {
        session,
        quality,
        link: None,
        remote_code: None,
        sharing: None,
        viewing: None,
        pending_view: None,
        want_control: None,
        connecting: None,
        next_attempt: 0,
        clock: Arc::new(Mutex::new(ClockSync::default())),
        our_code: peer.fingerprint().short(),
        dialed: None,
        sharing_teardown: None,
        audio_share: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        audio_play: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        injection: None,
        secure_warned: None,
        send_warned: None,
        clipboard: None,
        sync_clipboard: true,
        extend: None,
        virtuals: Default::default(),
        summary: None,
        muted: false,
        audio_stalled: false,
        mic_muted: false,
        mic_offered: false,
        mic_declined: false,
    };
    let mut ping = ping_timer();

    loop {
        tokio::select! {
            ev = net_rx.recv() => {
                let Some(ev) = ev else { break };
                handle_net(ev, &mut st, &ctx).await;
                services(&mut st, &ctx);
            }
            _ = ping.tick(), if st.link.is_some() => {
                send(&mut st, &ctx, Control::Ping { t0: now_us() }).await;
            }
            cmd = commands.recv() => {
                let Some(cmd) = cmd else { break };
                // Input and the like: hot path, changes no state.
                let only_sends = matches!(cmd, Command::SendControl(_));
                let quit = matches!(cmd, Command::Shutdown(_));
                handle_command(cmd, &mut st, &peer, &net_tx, &ctx).await;
                if quit {
                    break;
                }
                if !only_sends {
                    services(&mut st, &ctx);
                    let _ = hello_tx.send(st.session.hello());
                }
            }
            msg = async { st.link.as_mut().unwrap().recv().await }, if st.link.is_some() => match msg {
                Ok(msg) => {
                    handle_message(msg, &mut st, &ctx).await;
                    services(&mut st, &ctx);
                }
                Err(e) => {
                    tracing::info!("link closed: {e}");
                    // A control message that does not decode before the Hello
                    // is a peer on another release: say so.
                    let shown = if matches!(e, NetError::Proto(_)) {
                        st.session.on_malformed()
                    } else {
                        vec![]
                    };
                    st.reset(&ctx);
                    apply(shown, &mut st, &ctx).await;
                    services(&mut st, &ctx);
                    ctx.notify.send(Event::DismissRequest);
                    ctx.notify.send(Event::Disconnected);
                }
            },
        }
    }
}

/// Largest control message once a session is running (clipboard images).
const SESSION_MAX_MESSAGE: usize = 32 * 1024 * 1024;

/// Starts/stops what runs alongside an active session (clipboard sync,
/// larger messages), after every state change.
fn services(st: &mut State, ctx: &Ctx) {
    let active = st.link.is_some()
        && (st.sharing.is_some() || st.viewing.is_some() || st.pending_view.is_some());
    if let Some(link) = st.link.as_mut() {
        link.set_max_message(if active {
            SESSION_MAX_MESSAGE
        } else {
            256 * 1024
        });
    }
    // Extra screens live exactly as long as the sharing session.
    if matches!(st.session.sharing, tablex_session::Sharing::Idle) {
        let gone = std::mem::take(&mut *st.virtuals.lock().unwrap());
        if !gone.is_empty() {
            tracing::info!("removing {} extra screen(s)", gone.len());
        }
    }
    if st.injection.is_some() && (st.sharing.is_none() || !st.session.policy.allow_control) {
        drop_blocking(st.injection.take());
    }
    let want_clipboard = active && st.sync_clipboard && !ctx.synthetic;
    if want_clipboard && st.clipboard.is_none() {
        let commands = ctx.commands.clone();
        st.clipboard = ClipboardSync::start(move |data| {
            let _ = commands.send(Command::SendControl(Control::Clipboard(data)));
        });
    } else if !want_clipboard && st.clipboard.is_some() {
        drop_blocking(st.clipboard.take());
    }
}

/// Makes `link` the current connection.
fn adopt(link: Link, st: &mut State) {
    st.remote_code = link.remote_fingerprint().map(|f| f.short());
    st.link = Some(link);
}

fn code_of(link: &Link) -> String {
    link.remote_fingerprint()
        .map(|f| f.short())
        .unwrap_or_default()
}

/// Asks for control over the current link (now, or once its Hello arrives).
async fn request_on_current(st: &mut State, ctx: &Ctx, access_code: Option<String>) {
    if st.session.remote.is_none() {
        st.want_control = Some(access_code);
    } else {
        let actions = st.session.request_control_with(
            tablex_codec::supported_codecs(),
            access_code,
            st.extend.clone(),
        );
        apply(actions, st, ctx).await;
    }
}

async fn handle_net(ev: NetEvent, st: &mut State, ctx: &Ctx) {
    match ev {
        NetEvent::Incoming(link) => {
            let code = code_of(&link);
            let same_peer = st.remote_code.as_deref() == Some(code.as_str());
            if same_peer && !st.in_session() && st.dialed.is_some() {
                // Both devices dialed each other at the same moment. Both
                // sides keep the connection dialed by the lower code.
                if st.our_code < code {
                    link.close();
                    return;
                }
                let access_code = st.dialed.take().flatten();
                st.reset(ctx);
                adopt(link, st);
                st.want_control = Some(access_code);
                return;
            }
            if st.link.is_some() && !st.link_idle() {
                // Busy with a real session: refuse the newcomer.
                link.close();
                return;
            }
            if st.link.is_some() {
                // An idle connection (possibly a peer that connected and went
                // silent) must not block everyone else: replace it.
                st.reset(ctx);
                ctx.notify.send(Event::Disconnected);
            }
            adopt(link, st);
        }
        NetEvent::Dialed {
            attempt,
            addr,
            access_code,
            expect,
            result,
        } => {
            if st.connecting != Some(attempt) {
                if let Ok(link) = result {
                    link.close(); // cancelled or superseded
                }
                return;
            }
            st.connecting = None;
            let link = match result {
                Ok(link) => link,
                Err(e) => {
                    let msg = match e {
                        NetError::Timeout => format!("{addr} não respondeu"),
                        e => format!("Não foi possível conectar a {addr}: {e}"),
                    };
                    ctx.notify.send(Event::Error(msg));
                    return;
                }
            };
            let got = code_of(&link);
            if let Some(expected) = expect.filter(|e| !e.eq_ignore_ascii_case(&got)) {
                link.close();
                ctx.notify.send(Event::Error(format!(
                    "A identidade do dispositivo não confere (esperado {expected}, recebido {got}). Conexão recusada."
                )));
                return;
            }
            if st.link.is_some() {
                let same_peer = st.remote_code.as_deref() == Some(got.as_str());
                if same_peer && (st.in_session() || st.our_code > got) {
                    // Already connected to this device (it dialed us, or it
                    // controls us): one link carries both directions.
                    link.close();
                    request_on_current(st, ctx, access_code).await;
                    return;
                }
                if !same_peer && st.in_session() {
                    // Someone else started a session with us meanwhile.
                    link.close();
                    ctx.notify.send(Event::Error(
                        "Outro dispositivo iniciou uma sessão com este enquanto a conexão era feita. Encerre-a para se conectar."
                            .into(),
                    ));
                    return;
                }
                st.reset(ctx);
                if !same_peer {
                    ctx.notify.send(Event::Disconnected);
                }
            }
            adopt(link, st);
            st.dialed = Some(access_code.clone());
            st.want_control = Some(access_code);
        }
    }
}

type NetTx = tmpsc::UnboundedSender<NetEvent>;

async fn send(st: &mut State, ctx: &Ctx, msg: Control) {
    let Some(l) = st.link.as_mut() else { return };
    // Images go on their own stream, behind keys and clicks.
    let sent = match &msg {
        Control::Clipboard(_) => l.send_clipboard(&msg).await,
        _ => l.send(&msg).await,
    };
    match sent {
        // Closed: the loop is about to see it and say "disconnected".
        Ok(()) | Err(NetError::Closed) => {}
        Err(e) => {
            if st
                .send_warned
                .is_none_or(|t| t.elapsed() > Duration::from_secs(10))
            {
                st.send_warned = Some(std::time::Instant::now());
                tracing::warn!("send: {e}");
                ctx.notify
                    .send(Event::Error(format!("Falha ao enviar: {e}")));
            }
        }
    }
}

async fn handle_command(cmd: Command, st: &mut State, peer: &Peer, net_tx: &NetTx, ctx: &Ctx) {
    let actions = match cmd {
        Command::Control {
            addr,
            access_code,
            expect,
        } => {
            let same = st.link.as_ref().is_some_and(|l| l.remote_addr() == addr);
            let mismatch = expect.as_ref().is_some_and(|e| {
                !st.remote_code
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case(e))
            });
            if same && mismatch {
                ctx.notify.send(Event::Error(
                    "A identidade do dispositivo neste endereço mudou. Conexão recusada.".into(),
                ));
                return;
            }
            if same {
                if st.session.remote.is_none() {
                    st.want_control = Some(access_code);
                    vec![]
                } else {
                    st.session.request_control_with(
                        tablex_codec::supported_codecs(),
                        access_code,
                        st.extend.clone(),
                    )
                }
            } else if st.sharing.is_some() || st.viewing.is_some() {
                ctx.notify.send(Event::Error(
                    "Encerre a sessão atual antes de se conectar a outro dispositivo.".into(),
                ));
                return;
            } else {
                // Dial in the background: the network task keeps serving
                // pings, incoming connections and commands meanwhile.
                st.next_attempt += 1;
                let attempt = st.next_attempt;
                st.connecting = Some(attempt);
                let (peer, net_tx, hello) = (peer.clone(), net_tx.clone(), st.session.hello());
                let synthetic = ctx.synthetic;
                tokio::spawn(async move {
                    let hello = current_hello(hello, synthetic).await;
                    let result = peer.connect(addr, &hello).await;
                    let _ = net_tx.send(NetEvent::Dialed {
                        attempt,
                        addr,
                        access_code,
                        expect,
                        result,
                    });
                });
                vec![]
            }
        }
        Command::CancelConnect => {
            st.connecting = None;
            st.want_control = None;
            st.session.stop_controlling()
        }
        Command::StopControl => st.session.stop_controlling(),
        Command::StopSharing => st.session.stop_sharing(),
        Command::Answer(accept) => {
            let choose = st.choose(ctx.synthetic);
            st.session.answer_request(accept, choose)
        }
        Command::SetPolicy(policy) => {
            st.session.set_policy(policy);
            // A disabled machine ends any session it is part of.
            if !st.session.policy.sharing_enabled {
                st.session.stop_sharing()
            } else {
                vec![]
            }
        }
        Command::SetQuality(q) => {
            st.quality = q;
            vec![]
        }
        Command::SetClipboardSync(on) => {
            st.sync_clipboard = on;
            vec![]
        }
        Command::SetAudio { share, play } => {
            // Read live by the running capture / player.
            st.audio_share
                .store(share, std::sync::atomic::Ordering::Relaxed);
            st.audio_play
                .store(play, std::sync::atomic::Ordering::Relaxed);
            st.update_mute();
            vec![]
        }
        Command::SetMic { muted } => {
            st.mic_muted = muted;
            if let Some(v) = &st.viewing {
                v.set_mic(st.wants_mic(ctx.synthetic));
            }
            vec![]
        }
        Command::DeclineMicDriver => {
            // Only for the session in progress (a late answer is ignored).
            if st.sharing.is_some() {
                st.mic_declined = true;
            }
            vec![]
        }
        Command::AudioStalled(stalled) => {
            st.audio_stalled = stalled;
            st.update_mute();
            vec![]
        }
        Command::Shutdown(done) => {
            let mut actions = st.session.stop_controlling();
            actions.extend(st.session.stop_sharing());
            apply(actions, st, ctx).await;
            st.end_mute();
            // Let the stop messages go out, then close the connection: the
            // other side ends its session at once (no 6 s timeout).
            tokio::time::sleep(Duration::from_millis(120)).await;
            if let Some(l) = &st.link {
                l.close();
            }
            peer.shutdown(Duration::from_millis(500)).await;
            let _ = done.send(());
            vec![]
        }
        Command::SetExtend(extend) => {
            st.extend = extend;
            vec![]
        }
        Command::AttachViewers(viewers) => {
            if let (Some(streams), Some(link)) = (st.pending_view.take(), &st.link) {
                let control = ctx.commands.clone();
                match Viewing::start(
                    &streams,
                    viewers,
                    link.datagrams(),
                    st.clock.clone(),
                    ctx.stats.clone(),
                    move |msg| {
                        let _ = control.send(Command::SendControl(msg));
                    },
                    {
                        let commands = ctx.commands.clone();
                        Arc::new(move |msg| {
                            let _ = commands.send(Command::MediaError { viewing: true, msg });
                        })
                    },
                    st.audio_play.clone(),
                    st.summary.clone(),
                    st.wants_mic(ctx.synthetic),
                    {
                        let notify = ctx.notify.clone();
                        Arc::new(move |text| notify.send(Event::Notice(text)))
                    },
                ) {
                    Ok(v) => st.viewing = Some(v),
                    Err(e) => {
                        ctx.notify.send(Event::Error(format!("Visualizador: {e}")));
                        // The other side is already sharing: end it there too.
                        let actions = st.session.stop_controlling();
                        apply(actions, st, ctx).await;
                    }
                }
            }
            vec![]
        }
        Command::SendControl(msg) => {
            if let (Some(sum), Control::Input(tablex_proto::InputEvent::Key { .. })) =
                (&st.summary, &msg)
            {
                sum.keys_sent
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            vec![Action::Send(msg)]
        }
        Command::MediaError { viewing, msg } => {
            ctx.notify.send(Event::Error(msg));
            if viewing {
                st.session.stop_controlling()
            } else {
                st.session.stop_sharing()
            }
        }
    };
    apply(actions, st, ctx).await;
}

async fn handle_message(msg: Control, st: &mut State, ctx: &Ctx) {
    // Media/clock messages are handled here; the rest goes to the session.
    match msg {
        Control::Ping { t0 } => {
            let t1 = now_us();
            send(
                st,
                ctx,
                Control::Pong {
                    t0,
                    t1,
                    t2: now_us(),
                },
            )
            .await;
            return;
        }
        Control::Pong { t0, t1, t2 } => {
            let mut clock = st.clock.lock().unwrap();
            clock.on_pong(t0, t1, t2, now_us());
            *ctx.rtt_us.lock().unwrap() = clock.rtt_us();
            return;
        }
        Control::RequestControl { .. } if st.viewing.is_some() || st.pending_view.is_some() => {
            // One direction at a time: we are already watching this peer.
            let reason = RejectReason::Other(
                "Este computador está controlando o seu agora. Encerre essa sessão para inverter."
                    .into(),
            );
            send(st, ctx, Control::Reject { reason }).await;
            return;
        }
        Control::RequestControl { .. }
            if st.session.controlling == tablex_session::Controlling::Requested =>
        {
            let theirs = st.remote_code.clone().unwrap_or_default();
            if our_request_stands(&st.our_code, &theirs) {
                let reason = RejectReason::Other(
                    "Os dois computadores pediram o controle ao mesmo tempo; vale o pedido do outro."
                        .into(),
                );
                send(st, ctx, Control::Reject { reason }).await;
                return;
            }
            // Theirs stands: withdraw ours, then handle it below.
            let actions = st.session.stop_controlling();
            apply(actions, st, ctx).await;
        }
        Control::RequestKeyframe { display_id } => {
            if let Some(s) = &st.sharing {
                s.request_keyframe(display_id);
            }
            return;
        }
        Control::Input(ev) if !ev.is_sane() => return,
        Control::Input(ev) => {
            if let (Some(sum), tablex_proto::InputEvent::Key { .. }) = (&st.summary, &ev) {
                sum.keys_received
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            // Only exists while this machine is shared with control allowed.
            if let Some(inj) = &st.injection {
                if matches!(ev, tablex_proto::InputEvent::Key { .. })
                    && st
                        .secure_warned
                        .is_none_or(|t| t.elapsed() > Duration::from_secs(20))
                    && tablex_input::secure_input_enabled()
                {
                    // macOS drops synthetic keys while another app holds
                    // Secure Keyboard Entry: say so on both sides.
                    st.secure_warned = Some(std::time::Instant::now());
                    let who = tablex_input::secure_input_app()
                        .map_or("Outro app".to_string(), |n| format!("O app “{n}”"));
                    let text = format!(
                        "{who} ativou a Entrada Segura de Teclado no Mac: o teclado remoto fica bloqueado até ela ser desligada (ex.: feche o campo de senha ou desative em Terminal › Entrada Segura de Teclado)."
                    );
                    tracing::warn!("secure keyboard entry on: {text}");
                    ctx.notify.send(Event::Notice(text.clone()));
                    inj.send(ev);
                    send(st, ctx, Control::Notice { text }).await;
                    return;
                }
                inj.send(ev);
            }
            return;
        }
        Control::Notice { text } => {
            ctx.notify.send(Event::Notice(text));
            return;
        }
        Control::InputUnavailable { reason } => {
            ctx.notify.send(Event::Notice(format!(
                "Teclado e mouse não estão disponíveis: {reason}."
            )));
            return;
        }
        Control::CursorShape {
            width,
            height,
            hot_x,
            hot_y,
            scale,
            rgba,
        } => {
            // Validated by the viewer (size must match); only while viewing.
            if st.viewing.is_some() && width <= 256 && height <= 256 {
                ctx.notify.send(Event::Cursor(tablex_render::Cursor {
                    width,
                    height,
                    hot_x: hot_x.min(width),
                    hot_y: hot_y.min(height),
                    scale: if scale.is_finite() {
                        scale.clamp(1.0, 4.0)
                    } else {
                        1.0
                    },
                    rgba,
                }));
            }
            return;
        }
        Control::Clipboard(data) => {
            if let Some(c) = &st.clipboard {
                c.apply(data);
            }
            return;
        }
        _ => {}
    }
    let was_unknown = st.session.remote.is_none();
    let choose = st.choose(ctx.synthetic);
    let mut actions = st.session.on_message(msg, choose);
    if was_unknown {
        if let (Some(info), Some(l)) = (&st.session.remote, &st.link) {
            ctx.notify.send(Event::Connected {
                info: info.clone(),
                addr: l.remote_addr(),
                code: st.remote_code.clone().unwrap_or_default(),
            });
            if let Some(code) = st.want_control.take() {
                actions.extend(st.session.request_control_with(
                    tablex_codec::supported_codecs(),
                    code,
                    st.extend.clone(),
                ));
            }
        }
    }
    apply(actions, st, ctx).await;
}

async fn apply(actions: Vec<Action>, st: &mut State, ctx: &Ctx) {
    for action in actions {
        match action {
            Action::Send(msg) => send(st, ctx, msg).await,
            Action::AskUser { from } => ctx.notify.send(Event::IncomingRequest {
                from,
                code: st.remote_code.clone().unwrap_or_default(),
            }),
            Action::DismissAsk => ctx.notify.send(Event::DismissRequest),
            Action::StartViewing(streams) => {
                st.begin_summary(Role::Controlling);
                st.pending_view = Some(streams.clone());
                ctx.notify.send(Event::Controlling(streams));
            }
            Action::StartSharing(streams) => {
                if st.link.is_none() {
                    continue;
                }
                st.begin_summary(Role::Sharing);
                let Some(link) = &st.link else { continue };
                // Capture start waits on the OS; keep it off the async workers.
                let out = link.datagrams();
                let s2 = streams.clone();
                let commands = ctx.commands.clone();
                let on_error: crate::media::OnError = Arc::new(move |msg| {
                    let _ = commands.send(Command::MediaError {
                        viewing: false,
                        msg,
                    });
                });
                // The previous capture must be fully released first.
                if let Some(t) = st.sharing_teardown.take() {
                    let _ = t.await;
                }
                let commands = ctx.commands.clone();
                let control: Arc<dyn Fn(Control) + Send + Sync> = Arc::new(move |msg| {
                    let _ = commands.send(Command::SendControl(msg));
                });
                let share_audio = st.audio_share.clone();
                let summary = st.summary.clone();
                let synthetic = ctx.synthetic;
                let commands = ctx.commands.clone();
                let on_audio_stalled: Arc<dyn Fn(bool) + Send + Sync> = Arc::new(move |stalled| {
                    let _ = commands.send(Command::AudioStalled(stalled));
                });
                st.audio_stalled = false;
                match tokio::task::spawn_blocking(move || {
                    Sharing::start(
                        &s2,
                        out,
                        on_error,
                        control,
                        share_audio,
                        summary,
                        on_audio_stalled,
                        synthetic,
                    )
                })
                .await
                {
                    Ok(Ok(s)) => {
                        st.sharing = Some(s);
                        st.update_mute();
                        if st.session.policy.allow_control && !synthetic {
                            match Injection::start() {
                                Ok(i) => st.injection = Some(i),
                                Err(reason) => {
                                    ctx.notify.send(Event::Notice(
                                        "Conceda a permissão de Acessibilidade para que o outro dispositivo possa usar teclado e mouse aqui."
                                            .into(),
                                    ));
                                    send(st, ctx, Control::InputUnavailable { reason }).await;
                                }
                            }
                        }
                        let with = st
                            .session
                            .remote
                            .as_ref()
                            .map_or("?".into(), |r| r.name.clone());
                        ctx.notify.send(Event::Sharing { with });
                        // After `Sharing`: the UI shows the offer over the session.
                        st.offer_mic_driver(ctx);
                    }
                    failed => {
                        let e = match failed {
                            Ok(Err(e)) => e.to_string(),
                            Err(e) => e.to_string(),
                            Ok(Ok(_)) => unreachable!(),
                        };
                        ctx.notify.send(Event::Error(format!(
                            "Não foi possível compartilhar a tela: {e}"
                        )));
                        st.end_summary();
                        st.session.sharing = tablex_session::Sharing::Idle;
                        send(st, ctx, Control::StopSharing).await;
                    }
                }
            }
            Action::StopSharing => {
                st.end_summary();
                if let Some(s) = st.sharing.take() {
                    st.sharing_teardown = Some(drop_blocking(s));
                }
                ctx.notify.send(Event::StoppedSharing);
            }
            Action::StopViewing => {
                st.end_summary();
                if let Some(v) = st.viewing.take() {
                    drop_blocking(v);
                }
                st.pending_view = None;
                ctx.notify.send(Event::StoppedViewing);
            }
            Action::Rejected(reason) => ctx.notify.send(Event::Rejected(reason)),
            Action::ShowError(e) => ctx.notify.send(Event::Error(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutes_only_while_a_windows_controller_gets_the_sound() {
        assert!(should_mute(Some(Os::Windows), true, true));
        // Capture did not start, or stopped delivering: sound stays on here.
        assert!(!should_mute(Some(Os::Windows), false, true));
        // Sound sharing turned off.
        assert!(!should_mute(Some(Os::Windows), true, false));
        // A Mac controller, or no remote known.
        assert!(!should_mute(Some(Os::MacOs), true, true));
        assert!(!should_mute(None, true, true));
    }

    /// An hour without a connection must not become 7200 pings at once.
    #[tokio::test(start_paused = true)]
    async fn idle_time_does_not_become_a_burst_of_pings() {
        let mut timer = ping_timer();
        timer.tick().await;
        tokio::time::advance(Duration::from_secs(3600)).await;
        let start = tokio::time::Instant::now();
        for _ in 0..5 {
            timer.tick().await;
        }
        assert!(start.elapsed() >= Duration::from_secs(2));
    }

    #[test]
    fn crossed_requests_have_one_winner() {
        assert_ne!(
            our_request_stands("AAAA", "BBBB"),
            our_request_stands("BBBB", "AAAA")
        );
    }

    /// The controller has the monitor list of when it connected.
    #[test]
    fn a_changed_monitor_list_still_shares_something() {
        let codecs = tablex_codec::supported_codecs();
        if codecs.is_empty() {
            return; // no video codec on this machine (CI)
        }
        let ask = |displays| StreamRequest {
            displays,
            codecs: codecs.clone(),
            extend: None,
        };
        let choose =
            |displays| choose_streams(Quality::Auto, &ask(displays), &Mutex::default(), true);
        assert_eq!(choose(vec![0]).unwrap().len(), 1);
        assert_eq!(choose(vec![999]).unwrap()[0].display_id, 0);
    }

    #[test]
    fn offers_the_mic_driver_once_per_session() {
        use tablex_audio::driver::DriverState;
        let outdated = DriverState::Outdated {
            installed: 1,
            bundled: 2,
        };
        assert!(should_offer(DriverState::Missing, false, false));
        assert!(should_offer(outdated, false, false));
        // Not twice.
        assert!(!should_offer(DriverState::Missing, true, false));
        // Not when installed.
        assert!(!should_offer(DriverState::Installed, false, false));
        // Not after "Agora não".
        assert!(!should_offer(DriverState::Missing, false, true));
        assert!(!should_offer(outdated, true, true));
    }
}
