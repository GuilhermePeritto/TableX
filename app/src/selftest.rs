//! Self-test: checks, on this computer, what the app needs to work and writes
//! a report the user can send back. Used by `tablex selftest` and by the
//! "Testar este computador" button. Each area adds a [`Probe`] to [`probes`].

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    Aviso,
    Falhou,
    Pulado,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Ok => "[OK]",
            Status::Aviso => "[AVISO]",
            Status::Falhou => "[FALHOU]",
            Status::Pulado => "[PULADO]",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Check {
    pub name: &'static str,
    pub status: Status,
    pub detail: String,
}

#[derive(Clone, Debug)]
pub struct Report {
    pub header: String,
    pub checks: Vec<Check>,
}

impl Report {
    pub fn count(&self, status: Status) -> usize {
        self.checks.iter().filter(|c| c.status == status).count()
    }

    /// Plain text: header, one line per check, then the summary line.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(self.header.trim_end());
        out.push_str("\n\n");
        for c in &self.checks {
            out.push_str(&format!("{} {} — {}\n", c.status.label(), c.name, c.detail));
        }
        out.push_str(&format!(
            "\n{} ok, {} avisos, {} falhou",
            self.count(Status::Ok),
            self.count(Status::Aviso),
            self.count(Status::Falhou)
        ));
        let skipped = self.count(Status::Pulado);
        if skipped > 0 {
            out.push_str(&format!(", {skipped} pulados"));
        }
        out.push('\n');
        out
    }

    /// Writes the report to `<data dir>/autoteste-AAAAMMDD-HHMMSS.txt` (UTC).
    pub fn save(&self) -> std::io::Result<PathBuf> {
        let dir = crate::settings::data_dir()
            .ok_or_else(|| std::io::Error::other("pasta de dados indisponível"))?;
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("autoteste-{}.txt", file_stamp()));
        std::fs::write(&path, self.to_text())?;
        Ok(path)
    }
}

/// Where the probes say what they are doing ("Pressione algumas teclas…").
pub trait Prompt: Sync {
    fn say(&self, text: &str);
}

pub trait Probe: Send {
    fn name(&self) -> &'static str;
    fn run(&mut self, ui: &dyn Prompt) -> Check;
}

/// Every probe, in the order they run. Later tasks add theirs here.
pub fn probes() -> Vec<Box<dyn Probe>> {
    vec![
        Box::new(Monitors),
        Box::new(Video),
        Box::new(Keyboard),
        Box::new(SystemSound),
        Box::new(Playback),
    ]
}

pub fn run(prompt: &dyn Prompt, progress: impl Fn(usize, usize)) -> Report {
    run_with(probes(), prompt, progress)
}

/// `progress(done, total)` is called before the first probe and after each one.
pub fn run_with(
    mut probes: Vec<Box<dyn Probe>>,
    prompt: &dyn Prompt,
    progress: impl Fn(usize, usize),
) -> Report {
    let total = probes.len();
    let mut checks = Vec::with_capacity(total);
    progress(0, total);
    for (i, probe) in probes.iter_mut().enumerate() {
        let name = probe.name();
        // A probe that panics must not take the report (or the app) down.
        let check =
            catch_unwind(AssertUnwindSafe(|| probe.run(prompt))).unwrap_or_else(|_| Check {
                name,
                status: Status::Falhou,
                detail: "o teste travou inesperadamente".into(),
            });
        checks.push(check);
        progress(i + 1, total);
    }
    Report {
        header: header(),
        checks,
    }
}

// ----------------------------------------------------------------- monitors

/// `tablex_render::monitors()` only works on the main thread on macOS, but
/// the UI runs the probes on a worker. The main thread calls
/// [`capture_monitors`] first; the probe uses that list when present.
static MONITORS: Mutex<Option<Vec<tablex_render::Monitor>>> = Mutex::new(None);

/// Call on the main thread before [`run`].
pub fn capture_monitors() {
    *MONITORS.lock().unwrap() = Some(tablex_render::monitors());
}

struct Monitors;

impl Probe for Monitors {
    fn name(&self) -> &'static str {
        "Monitores"
    }

    fn run(&mut self, _ui: &dyn Prompt) -> Check {
        let mut list = MONITORS
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(tablex_render::monitors);
        // DDC/CI is slow and not main-thread-bound: fine on this worker.
        for m in &mut list {
            m.power = tablex_render::monitor_power(&m.id);
        }
        let (status, detail) = describe_monitors(&list);
        Check {
            name: self.name(),
            status,
            detail,
        }
    }
}

fn describe_monitors(list: &[tablex_render::Monitor]) -> (Status, String) {
    if list.is_empty() {
        return (Status::Falhou, "nenhum monitor encontrado".into());
    }
    let items: Vec<String> = list
        .iter()
        .enumerate()
        .map(|(i, m)| {
            format!(
                "Monitor {}: {}x{}, escala {:.2}, {:.0} Hz, energia {}{}",
                i + 1,
                m.width,
                m.height,
                m.scale,
                m.refresh_hz,
                m.power.label(),
                if m.primary { ", principal" } else { "" }
            )
        })
        .collect();
    (Status::Ok, items.join("; "))
}

// ----------------------------------------------------------------- keyboard

/// How long the user has to press keys.
const KEY_WINDOW: std::time::Duration = std::time::Duration::from_secs(5);

/// `seen`: mapped keys the hook saw; `grabbed`: those it swallowed for the remote.
fn key_verdict(seen: u64, grabbed: u64) -> Status {
    if seen == 0 {
        Status::Falhou
    } else if grabbed < seen {
        Status::Aviso
    } else {
        Status::Ok
    }
}

struct Keyboard;

impl Probe for Keyboard {
    fn name(&self) -> &'static str {
        "Teclado"
    }

    fn run(&mut self, ui: &dyn Prompt) -> Check {
        let name = self.name();
        let fail = |detail: String| Check {
            name,
            status: Status::Falhou,
            detail,
        };
        let mut grabber = match tablex_input::grabber() {
            Ok(g) => g,
            Err(tablex_input::InputError::PermissionDenied) => {
                return fail("sem permissão de Acessibilidade para o TableX".into());
            }
            Err(e) => return fail(format!("não foi possível observar o teclado: {e}")),
        };
        // Same decision the hook makes in a session. macOS: the tap only
        // looks at the switch. Windows: keys go remote when the window in
        // front is a target (the viewer's HWND in a session), so the front
        // window at probe start stands in for it.
        let grab = tablex_input::GrabSwitch::default();
        if cfg!(target_os = "macos") {
            grab.set(true);
        } else {
            grab.set(false);
            grab.set_targets(true, vec![tablex_render::foreground_id()]);
        }
        let before = tablex_input::stats::snapshot();
        let started = grabber.start(grab.clone(), Box::new(|_| {}));
        if let Err(e) = started {
            return match e {
                tablex_input::InputError::PermissionDenied => {
                    fail("sem permissão de Acessibilidade para o TableX".into())
                }
                e => fail(format!("não foi possível observar o teclado: {e}")),
            };
        }
        ui.say(
            "Pressione algumas teclas (5 s), mantendo a janela do TableX na frente. Elas não chegam a outros apps durante o teste.",
        );
        std::thread::sleep(KEY_WINDOW);
        let after = tablex_input::stats::snapshot();
        // Restore: stop the hook and leave the switch as found.
        grab.set(false);
        grab.set_targets(false, Vec::new());
        grabber.stop();
        drop(grabber);

        let grabbed = after.0.saturating_sub(before.0);
        let passed = after.1.saturating_sub(before.1);
        let unmapped = after.2.saturating_sub(before.2);
        let seen = grabbed + passed;
        let secure = tablex_input::secure_input_app();
        let mut detail = format!(
            "hook chamado: {}; hook viu {seen} teclas; seriam enviadas {grabbed}; deixadas locais {passed}; sem mapeamento {unmapped}; entrada segura: {}",
            if tablex_input::hook_alive() {
                "sim"
            } else {
                "não"
            },
            secure.as_deref().unwrap_or("não")
        );
        let status = key_verdict(seen, grabbed);
        match status {
            Status::Falhou => detail.push_str(if cfg!(target_os = "macos") {
                ". Provável causa: falta a permissão de Acessibilidade (Ajustes do Sistema → Privacidade e Segurança) ou nenhuma tecla foi pressionada"
            } else {
                ". Possíveis causas: um app executado como administrador estava na frente (o Windows não deixa o hook ver as teclas dele) ou nenhuma tecla foi pressionada"
            }),
            Status::Aviso => detail.push_str(
                ". Parte das teclas ficou local: a janela da frente mudou ou não era a do teste",
            ),
            _ => {}
        }
        Check {
            name,
            status,
            detail,
        }
    }
}

// -------------------------------------------------------------------- sound

/// A capture counts as hearing something above this peak (full scale = 1).
const SOUND_PEAK: f32 = 0.01;
/// How long each listening phase plays sounds.
const SOUND_WINDOW: std::time::Duration = std::time::Duration::from_secs(3);

/// What the system capture delivered during one phase.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Heard {
    chunks: u64,
    peak: f32,
}

impl Heard {
    fn sound(&self) -> bool {
        self.chunks > 0 && self.peak > SOUND_PEAK
    }

    fn describe(&self) -> String {
        format!("{} blocos, pico {:.3}", self.chunks, self.peak)
    }
}

/// `normal`: sounds played with the speakers on; `muted`: the same with the
/// Mac muted as in a session (`None`: not measured, e.g. on Windows;
/// `Some(Err)`: muting failed).
fn sound_verdict(normal: Heard, muted: Option<&Result<Heard, String>>) -> (Status, &'static str) {
    if !normal.sound() {
        return (Status::Falhou, "a captura não ouviu os sons de teste");
    }
    match muted {
        None => (Status::Ok, ""),
        Some(Ok(m)) if m.sound() => (Status::Ok, ""),
        Some(Ok(_)) => (Status::Falhou, "captura silencia com o Mac mudo"),
        Some(Err(_)) => (Status::Aviso, "não foi possível deixar o Mac mudo"),
    }
}

/// Plays `secs` of a 440 Hz tone through `player`, paced like a session.
fn play_tone(player: &tablex_audio::Player, secs: f32) {
    use tablex_proto::audio::{AudioPacket, FRAME, RATE};
    let packets = (secs * RATE as f32 / FRAME as f32) as usize;
    let start = std::time::Instant::now();
    for seq in 0..packets {
        let samples = (0..FRAME)
            .flat_map(|i| {
                let t = (seq * FRAME + i) as f32 / RATE as f32;
                let v = (t * 440.0 * std::f32::consts::TAU).sin() * 0.3 * i16::MAX as f32;
                [v as i16, v as i16]
            })
            .collect();
        player.push(&AudioPacket {
            seq: seq as u16,
            capture_us: 0,
            channels: 2,
            samples,
        });
        // Stay just ahead of playback (the jitter buffer holds ~20-60 ms).
        let due = std::time::Duration::from_secs_f32((seq + 1) as f32 * FRAME as f32 / RATE as f32);
        std::thread::sleep(due.saturating_sub(start.elapsed()));
    }
}

/// Plays the test sounds for [`SOUND_WINDOW`]: three system pings on the
/// Mac, a tone through the app's own player on Windows.
fn play_test_sounds(player: Option<&tablex_audio::Player>) {
    if let Some(player) = player {
        play_tone(player, SOUND_WINDOW.as_secs_f32());
        return;
    }
    let mut children = Vec::new();
    for _ in 0..3 {
        if let Ok(c) = std::process::Command::new("afplay")
            .arg("/System/Library/Sounds/Ping.aiff")
            .spawn()
        {
            children.push(c);
        }
        std::thread::sleep(SOUND_WINDOW / 3);
    }
    for mut c in children {
        let _ = c.wait();
    }
}

/// Puts the sound back (`mute::end`) when dropped.
struct Unmute(PathBuf);

impl Drop for Unmute {
    fn drop(&mut self) {
        if let Err(e) = tablex_audio::mute::end(&self.0) {
            tracing::warn!("self-test: could not restore the sound: {e}");
        }
    }
}

/// The system capture used in sessions (ScreenCaptureKit on the Mac, WASAPI
/// loopback on Windows) must hear what this computer plays; on the Mac also
/// while muted for a Windows controller.
struct SystemSound;

impl Probe for SystemSound {
    fn name(&self) -> &'static str {
        "Som do sistema"
    }

    fn run(&mut self, ui: &dyn Prompt) -> Check {
        let name = self.name();
        let mac = cfg!(target_os = "macos");
        if !mac && !cfg!(target_os = "windows") {
            return Check {
                name,
                status: Status::Pulado,
                detail: "só no Mac e no Windows".into(),
            };
        }
        let fail = |detail: String| Check {
            name,
            status: Status::Falhou,
            detail,
        };
        // Windows: the loopback hears what the app's own player plays.
        let player = if mac {
            None
        } else {
            match tablex_audio::Player::start() {
                Ok(p) => Some(p),
                Err(e) => return fail(format!("a saída de som não abriu: {e}")),
            }
        };
        let mut capture = match tablex_audio::system_capture() {
            Ok(c) => c,
            Err(e) => return fail(format!("a captura não está disponível: {e}")),
        };
        let heard = Arc::new(Mutex::new(Heard::default()));
        let sink = heard.clone();
        let started = capture.start(Box::new(move |chunk| {
            let mut h = sink.lock().unwrap();
            h.chunks += 1;
            h.peak = chunk.samples.iter().fold(h.peak, |p, s| p.max(s.abs()));
        }));
        if let Err(e) = started {
            let hint = if mac {
                " (o TableX precisa da permissão de Gravação de Tela)"
            } else {
                ""
            };
            return fail(format!("a captura não abriu: {e}{hint}"));
        }
        let listen = || {
            *heard.lock().unwrap() = Heard::default();
            play_test_sounds(player.as_ref());
            *heard.lock().unwrap()
        };
        ui.say(if mac {
            "Tocando sons de teste (3 s) e depois de novo com o Mac mudo (3 s)."
        } else {
            "Tocando um tom de teste (3 s)."
        });
        let normal = listen();
        // Muted exactly as in a session, restored right after.
        let muted = mac.then(|| match crate::peer::mute_file() {
            None => Err("pasta de dados indisponível".to_string()),
            Some(file) => tablex_audio::mute::begin(&file)
                .map_err(|e| e.to_string())
                .map(|()| {
                    // Restores even if listening panics.
                    let _unmute = Unmute(file);
                    listen()
                }),
        });
        capture.stop();
        let (status, cause) = sound_verdict(normal, muted.as_ref());
        let mut parts = vec![format!("normal: {}", normal.describe())];
        match &muted {
            Some(Ok(m)) => parts.push(format!("mudo: {}", m.describe())),
            Some(Err(e)) => parts.push(format!("mudo: {e}")),
            None => {}
        }
        let notes = tablex_audio::capture_notes();
        if !notes.is_empty() {
            parts.push(notes);
        }
        if !cause.is_empty() {
            parts.insert(0, cause.to_string());
        }
        Check {
            name,
            status,
            detail: parts.join("; "),
        }
    }
}

/// The player used for the remote's sound opens and plays 1 s of a tone.
struct Playback;

impl Probe for Playback {
    fn name(&self) -> &'static str {
        "Reprodução"
    }

    fn run(&mut self, _ui: &dyn Prompt) -> Check {
        match tablex_audio::Player::start() {
            Ok(player) => {
                play_tone(&player, 1.0);
                Check {
                    name: self.name(),
                    status: Status::Ok,
                    detail: format!("tom de 440 Hz tocado em: {}", player.device_name()),
                }
            }
            Err(e) => Check {
                name: self.name(),
                status: Status::Falhou,
                detail: format!("a saída de som não abriu: {e}"),
            },
        }
    }
}

// -------------------------------------------------------------------- video

/// Frames each encoder gets (about one second of video).
const VIDEO_FRAMES: usize = 60;
/// Encode budget of a hardware encoder (p95): half of the 16 ms end-to-end
/// budget (Apple M4 VideoToolbox, 1080p HEVC: about 6.7 ms).
const ENCODE_BUDGET_MS: f32 = 8.0;
/// Captured images kept per screen and cycled through while encoding
/// (holding more would stall the capturer's buffer pool).
const HELD_FRAMES: usize = 8;

#[derive(Clone, Debug)]
struct Timing {
    first_ms: f32,
    p50_ms: f32,
    p95_ms: f32,
}

#[derive(Clone, Debug)]
struct EncoderRun {
    name: String,
    hardware: bool,
    outcome: Result<Timing, String>,
}

/// One screen's stream settings and a few of its captured images.
struct Screen {
    params: tablex_proto::StreamParams,
    frames: Vec<tablex_capture::GpuFrame>,
}

/// Opens every encoder candidate on every screen, as a session would, and
/// times [`VIDEO_FRAMES`] frames; then two hardware encoders at once.
struct Video;

impl Probe for Video {
    fn name(&self) -> &'static str {
        "Vídeo"
    }

    fn run(&mut self, _ui: &dyn Prompt) -> Check {
        let codec = tablex_codec::supported_codecs()[0];
        let (screens, source) = match crate::media::capture_source()
            .ok()
            .and_then(|mut c| grab_screens(&mut *c, codec))
        {
            Some(screens) => (screens, "tela real"),
            None => match tablex_capture::test_pattern()
                .and_then(|mut c| grab_screens(&mut *c, codec))
            {
                Some(screens) => (screens, "padrão de teste (sem acesso à tela)"),
                None => {
                    return Check {
                        name: self.name(),
                        status: Status::Falhou,
                        detail: "não foi possível capturar a tela nem o padrão de teste".into(),
                    };
                }
            },
        };
        let mut runs = Vec::new();
        let mut parts = vec![format!("{codec:?}, fonte: {source}")];
        for (i, screen) in screens.iter().enumerate() {
            let p = &screen.params;
            let mut items = Vec::new();
            for candidate in tablex_codec::encoder_candidates(p) {
                let run = EncoderRun {
                    name: candidate.name.clone(),
                    hardware: candidate.hardware,
                    outcome: time_encoder(&candidate, p, &screen.frames),
                };
                items.push(describe_run(&run));
                runs.push(run);
            }
            if items.is_empty() {
                items.push("nenhum codificador".into());
            }
            parts.push(format!(
                "Monitor {} ({}x{} {} fps): {}",
                i + 1,
                p.width,
                p.height,
                p.fps,
                items.join("; ")
            ));
        }
        let pair = encode_pair(&screens);
        if let Some(pair) = &pair {
            parts.push(match pair {
                Ok(()) => "dois de hardware ao mesmo tempo: ok".into(),
                Err(e) => format!("dois de hardware ao mesmo tempo: falhou: {e}"),
            });
        }
        Check {
            name: self.name(),
            status: video_status(&runs, &pair),
            detail: parts.join(". "),
        }
    }
}

/// A few frames of every screen of `capturer`; `None` when it gives none
/// (e.g. no screen-recording permission).
fn grab_screens(
    capturer: &mut dyn tablex_capture::ScreenCapturer,
    codec: tablex_proto::VideoCodec,
) -> Option<Vec<Screen>> {
    use std::time::{Duration, Instant};
    let displays = capturer.displays().ok()?;
    let mut screens = Vec::new();
    for d in displays {
        let quality = crate::settings::Quality::Auto;
        let params = tablex_proto::StreamParams {
            display_id: d.id,
            codec,
            width: d.width & !1,
            height: d.height & !1,
            fps: (d.refresh_hz.round() as u32).clamp(30, 120),
            bitrate_kbps: quality.bitrate_kbps(),
            local_monitor: None,
            area: None,
        };
        let (tx, rx) = std::sync::mpsc::sync_channel(HELD_FRAMES);
        capturer
            .start(
                &params,
                Box::new(move |f| {
                    let _ = tx.try_send(f);
                }),
            )
            .ok()?;
        let mut frames = Vec::new();
        // A static screen delivers one frame: wait for it, then take what
        // else comes in a short while.
        if let Ok(f) = rx.recv_timeout(Duration::from_secs(2)) {
            frames.push(f);
            let until = Instant::now() + Duration::from_millis(300);
            while frames.len() < HELD_FRAMES {
                let left = until.saturating_duration_since(Instant::now());
                match rx.recv_timeout(left) {
                    Ok(f) => frames.push(f),
                    Err(_) => break,
                }
            }
        }
        capturer.stop();
        if frames.is_empty() {
            return None;
        }
        screens.push(Screen { params, frames });
    }
    (!screens.is_empty()).then_some(screens)
}

/// Encodes [`VIDEO_FRAMES`] frames paced at the stream's fps.
fn encode_frames(
    encoder: &mut dyn tablex_codec::Encoder,
    params: &tablex_proto::StreamParams,
    frames: &[tablex_capture::GpuFrame],
) -> Result<Timing, String> {
    use std::time::{Duration, Instant};
    let interval = Duration::from_secs_f64(1.0 / params.fps.max(1) as f64);
    let start = Instant::now();
    let mut first_ms = None;
    let mut times = Vec::with_capacity(VIDEO_FRAMES);
    for i in 0..VIDEO_FRAMES {
        let mut frame = frames[i % frames.len()].clone();
        frame.capture_us = tablex_proto::clock::now_us();
        let t = Instant::now();
        let out = encoder
            .encode(frame, i == 0)
            .map_err(|e| format!("quadro {}: {e}", i + 1))?;
        let took = t.elapsed();
        if first_ms.is_none() && !out.is_empty() {
            first_ms = Some(start.elapsed().as_secs_f32() * 1000.0);
        }
        if i > 0 {
            times.push(took.as_secs_f32() * 1000.0);
        }
        std::thread::sleep(interval.saturating_sub(took));
    }
    let first_ms = first_ms.ok_or("nenhum quadro codificado")?;
    times.sort_by(f32::total_cmp);
    Ok(Timing {
        first_ms,
        p50_ms: percentile(&times, 0.5),
        p95_ms: percentile(&times, 0.95),
    })
}

fn time_encoder(
    candidate: &tablex_codec::EncoderCandidate,
    params: &tablex_proto::StreamParams,
    frames: &[tablex_capture::GpuFrame],
) -> Result<Timing, String> {
    let mut encoder =
        tablex_codec::open_candidate(candidate, params).map_err(|e| format!("não abriu: {e}"))?;
    encode_frames(&mut *encoder, params, frames)
}

/// Two hardware encoders encoding at the same time, on two threads (one per
/// screen, like a session with two screens). `None` without hardware.
fn encode_pair(screens: &[Screen]) -> Option<Result<(), String>> {
    let a = screens.first()?;
    let b = screens.get(1).unwrap_or(a);
    let first_hardware = |s: &Screen| {
        tablex_codec::encoder_candidates(&s.params)
            .into_iter()
            .find(|c| c.hardware)
    };
    let (ca, cb) = (first_hardware(a)?, first_hardware(b)?);
    let open = |c: &tablex_codec::EncoderCandidate, s: &Screen| {
        tablex_codec::open_candidate(c, &s.params).map_err(|e| format!("não abriu: {e}"))
    };
    let result = (|| {
        let mut ea = open(&ca, a)?;
        let mut eb = open(&cb, b)?;
        // Frames are Send, not Sync: the other thread gets its own handles.
        let (params_b, frames_b) = (b.params.clone(), b.frames.clone());
        std::thread::scope(|scope| {
            let other = scope.spawn(move || encode_frames(&mut *eb, &params_b, &frames_b));
            let here = encode_frames(&mut *ea, &a.params, &a.frames);
            let there = other
                .join()
                .unwrap_or_else(|_| Err("o teste travou".into()));
            here.and(there).map(|_| ())
        })
    })();
    Some(result)
}

/// `Ok` when some hardware encoder works within budget (and two can run at
/// once), `Aviso` when only a slower path works, `Falhou` when none does.
fn video_status(runs: &[EncoderRun], pair: &Option<Result<(), String>>) -> Status {
    let fast_hardware = runs.iter().any(|r| {
        r.hardware
            && r.outcome
                .as_ref()
                .is_ok_and(|t| t.p95_ms <= ENCODE_BUDGET_MS)
    });
    let pair_ok = !matches!(pair, Some(Err(_)));
    if fast_hardware && pair_ok {
        Status::Ok
    } else if runs.iter().any(|r| r.outcome.is_ok()) {
        Status::Aviso
    } else {
        Status::Falhou
    }
}

fn describe_run(run: &EncoderRun) -> String {
    let kind = if run.hardware { "hardware" } else { "software" };
    match &run.outcome {
        Ok(t) => format!(
            "{} ({kind}): primeiro quadro {:.1} ms, p50 {:.1} ms, p95 {:.1} ms",
            run.name, t.first_ms, t.p50_ms, t.p95_ms
        ),
        Err(e) => format!("{} ({kind}): falhou: {e}", run.name),
    }
}

/// `p` quantile of ascending `sorted` values (0 when empty).
fn percentile(sorted: &[f32], p: f32) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[((sorted.len() - 1) as f32 * p) as usize]
}

// ------------------------------------------------------------------- header

fn header() -> String {
    format!(
        "TableX autoteste\nVersão: {}\nSistema: {}\nComputador: {}\nCPU: {}\nGPU: {}\nData: {} (UTC)",
        env!("CARGO_PKG_VERSION"),
        os_version(),
        gethostname::gethostname().to_string_lossy(),
        cpu_name(),
        gpu_name(),
        utc_stamp("-", ":", " "),
    )
}

fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !text.is_empty()).then_some(text)
}

fn os_version() -> String {
    if cfg!(target_os = "macos") {
        let v = command_output("sw_vers", &["-productVersion"]).unwrap_or_else(|| "?".into());
        format!("macOS {v}")
    } else if cfg!(target_os = "windows") {
        // "Microsoft Windows [Version 10.0.26100.1]"
        command_output("cmd", &["/C", "ver"]).unwrap_or_else(|| "Windows".into())
    } else {
        std::env::consts::OS.into()
    }
}

fn cpu_name() -> String {
    if cfg!(target_os = "macos") {
        command_output("sysctl", &["-n", "machdep.cpu.brand_string"])
    } else {
        std::env::var("PROCESSOR_IDENTIFIER").ok()
    }
    .unwrap_or_else(|| "desconhecida".into())
}

#[cfg(target_os = "windows")]
fn gpu_name() -> String {
    tablex_capture::gpu_name().unwrap_or_else(|| "desconhecida".into())
}

#[cfg(not(target_os = "windows"))]
fn gpu_name() -> String {
    match command_output("sysctl", &["-n", "hw.model"]) {
        Some(model) => format!("Apple ({model})"),
        None => "Apple".into(),
    }
}

// --------------------------------------------------------------------- time

/// Current UTC time as "AAAA-MM-DD HH:MM:SS" with the given separators.
fn utc_stamp(date_sep: &str, time_sep: &str, between: &str) -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (y, m, d, hh, mm, ss) = civil(secs);
    format!(
        "{y:04}{date_sep}{m:02}{date_sep}{d:02}{between}{hh:02}{time_sep}{mm:02}{time_sep}{ss:02}"
    )
}

fn file_stamp() -> String {
    utc_stamp("", "", "-")
}

/// Unix seconds to UTC (year, month, day, hour, minute, second).
fn civil(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400) as u32;
    // Howard Hinnant's days-to-civil algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, rem / 3600, rem % 3600 / 60, rem % 60)
}

// ---------------------------------------------------------------------- CLI

/// Terminal prompt: prints the message and waits 5 s so the person can act.
struct Terminal;

impl Prompt for Terminal {
    fn say(&self, text: &str) {
        println!("{text}");
        std::thread::sleep(std::time::Duration::from_secs(5));
    }
}

/// `tablex selftest`: runs on the main thread, prints and saves the report.
pub fn cli() -> anyhow::Result<()> {
    capture_monitors();
    let report = run(&Terminal, |done, total| {
        println!("Testando… {done}/{total}");
    });
    println!("\n{}", report.to_text());
    match report.save() {
        Ok(path) => println!("Relatório salvo em {}", path.display()),
        Err(e) => eprintln!("Não foi possível salvar o relatório: {e}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_probe_verdicts() {
        assert_eq!(key_verdict(0, 0), Status::Falhou);
        assert_eq!(key_verdict(5, 3), Status::Aviso);
        assert_eq!(key_verdict(5, 5), Status::Ok);
    }

    struct Silent;
    impl Prompt for Silent {
        fn say(&self, _: &str) {}
    }

    struct Fake(&'static str);
    impl Probe for Fake {
        fn name(&self) -> &'static str {
            self.0
        }
        fn run(&mut self, _: &dyn Prompt) -> Check {
            Check {
                name: self.0,
                status: Status::Ok,
                detail: "feito".into(),
            }
        }
    }

    struct Panics;
    impl Probe for Panics {
        fn name(&self) -> &'static str {
            "Quebrado"
        }
        fn run(&mut self, _: &dyn Prompt) -> Check {
            panic!("boom");
        }
    }

    #[test]
    fn report_text_lists_every_check() {
        let report = Report {
            header: "cabeçalho".into(),
            checks: vec![
                Check {
                    name: "Monitores",
                    status: Status::Ok,
                    detail: "2 telas".into(),
                },
                Check {
                    name: "Som",
                    status: Status::Falhou,
                    detail: "sem saída".into(),
                },
            ],
        };
        let text = report.to_text();
        assert!(text.contains("[OK] Monitores — 2 telas"), "{text}");
        assert!(text.contains("[FALHOU] Som — sem saída"), "{text}");
        assert!(
            text.trim_end().ends_with("1 ok, 0 avisos, 1 falhou"),
            "{text}"
        );
    }

    #[test]
    fn run_uses_all_probes() {
        let seen = Mutex::new(Vec::new());
        let report = run_with(
            vec![Box::new(Fake("A")), Box::new(Fake("B"))],
            &Silent,
            |done, total| seen.lock().unwrap().push((done, total)),
        );
        let names: Vec<_> = report.checks.iter().map(|c| c.name).collect();
        assert_eq!(names, ["A", "B"]);
        assert_eq!(*seen.lock().unwrap(), [(0, 2), (1, 2), (2, 2)]);
    }

    #[test]
    fn panicking_probe_becomes_a_failure() {
        let report = run_with(
            vec![Box::new(Panics), Box::new(Fake("B"))],
            &Silent,
            |_, _| {},
        );
        assert_eq!(report.checks[0].status, Status::Falhou);
        assert_eq!(report.checks[0].name, "Quebrado");
        assert_eq!(report.checks[1].status, Status::Ok);
    }

    fn monitor(primary: bool) -> tablex_render::Monitor {
        tablex_render::Monitor {
            id: "display1".into(),
            power: tablex_render::Power::On,
            rect: tablex_render::Rect {
                x: 0.0,
                y: 0.0,
                w: 1280.0,
                h: 720.0,
            },
            width: 2560,
            height: 1440,
            scale: 2.0,
            refresh_hz: 60.0,
            primary,
            native: [0, 0, 2560, 1440],
        }
    }

    #[test]
    fn describe_monitors_lists_each_and_fails_when_empty() {
        let (status, detail) = describe_monitors(&[monitor(true), monitor(false)]);
        assert_eq!(status, Status::Ok);
        assert_eq!(
            detail,
            "Monitor 1: 2560x1440, escala 2.00, 60 Hz, energia ligado, principal; Monitor 2: 2560x1440, escala 2.00, 60 Hz, energia ligado"
        );
        assert_eq!(describe_monitors(&[]).0, Status::Falhou);
    }

    fn encoder_run(hardware: bool, outcome: Result<f32, &str>) -> EncoderRun {
        EncoderRun {
            name: if hardware { "hw" } else { "sw" }.into(),
            hardware,
            outcome: outcome
                .map(|p95| Timing {
                    first_ms: 20.0,
                    p50_ms: p95 / 2.0,
                    p95_ms: p95,
                })
                .map_err(str::to_string),
        }
    }

    #[test]
    fn video_status_prefers_fast_hardware() {
        let fast_hw = encoder_run(true, Ok(3.0));
        let slow_hw = encoder_run(true, Ok(9.0));
        let broken_hw = encoder_run(true, Err("stopped requesting input"));
        let sw = encoder_run(false, Ok(12.0));
        let broken_sw = encoder_run(false, Err("x"));
        let ok_pair = Some(Ok(()));
        let ok = |runs: &[&EncoderRun]| {
            video_status(
                &runs.iter().map(|r| (*r).clone()).collect::<Vec<_>>(),
                &ok_pair,
            )
        };
        assert_eq!(ok(&[&fast_hw, &sw]), Status::Ok);
        assert_eq!(ok(&[&broken_hw, &sw]), Status::Aviso);
        assert_eq!(ok(&[&slow_hw]), Status::Aviso);
        // An M4's VideoToolbox (about 6.7 ms) is within budget.
        assert_eq!(ok(&[&encoder_run(true, Ok(6.7))]), Status::Ok);
        assert_eq!(ok(&[&encoder_run(true, Ok(8.0))]), Status::Ok);
        assert_eq!(ok(&[&broken_hw, &broken_sw]), Status::Falhou);
        assert_eq!(video_status(&[], &None), Status::Falhou);
        // Both screens failing together was the real failure: a pair that
        // does not work means a session falls back to software.
        assert_eq!(
            video_status(std::slice::from_ref(&fast_hw), &Some(Err("x".into()))),
            Status::Aviso
        );
        assert_eq!(video_status(&[fast_hw], &None), Status::Ok);
    }

    #[test]
    fn describe_run_shows_timings_or_error() {
        assert_eq!(
            describe_run(&encoder_run(true, Ok(3.0))),
            "hw (hardware): primeiro quadro 20.0 ms, p50 1.5 ms, p95 3.0 ms"
        );
        assert_eq!(
            describe_run(&encoder_run(false, Err("não abriu"))),
            "sw (software): falhou: não abriu"
        );
    }

    #[test]
    fn percentile_of_samples() {
        let v: Vec<f32> = (1..=100).map(|x| x as f32).collect();
        assert_eq!(percentile(&v, 0.5), 50.0);
        assert_eq!(percentile(&v, 0.95), 95.0);
        assert_eq!(percentile(&[], 0.95), 0.0);
    }

    #[test]
    fn sound_verdicts() {
        let loud = Heard {
            chunks: 300,
            peak: 0.4,
        };
        let silent = Heard {
            chunks: 300,
            peak: 0.0,
        };
        let nothing = Heard::default();
        assert_eq!(sound_verdict(loud, None).0, Status::Ok);
        assert_eq!(sound_verdict(loud, Some(&Ok(loud))).0, Status::Ok);
        assert_eq!(sound_verdict(nothing, None).0, Status::Falhou);
        assert_eq!(sound_verdict(silent, Some(&Ok(loud))).0, Status::Falhou);
        assert_eq!(
            sound_verdict(loud, Some(&Ok(silent))),
            (Status::Falhou, "captura silencia com o Mac mudo")
        );
        assert_eq!(sound_verdict(loud, Some(&Err("x".into()))).0, Status::Aviso);
    }

    #[test]
    fn civil_matches_known_dates() {
        assert_eq!(civil(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(civil(1_781_524_800 + 3661), (2026, 6, 15, 13, 1, 1));
        assert_eq!(civil(951_782_400), (2000, 2, 29, 0, 0, 0));
    }
}
