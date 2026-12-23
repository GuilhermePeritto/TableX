//! Session services besides video: input injection on the controlled side
//! and clipboard sync on both sides.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use tablex_input::DisplayRect;
use tablex_proto::{ClipboardData, InputEvent};

// ---------------------------------------------------------------- injection

/// Injects the controller's input on this machine, on its own thread (the OS
/// calls may block briefly; the network task must not).
pub struct Injection {
    tx: Option<mpsc::Sender<InputEvent>>,
    thread: Option<JoinHandle<()>>,
}

impl Injection {
    /// Fails with a user-facing reason (e.g. missing macOS permission).
    pub fn start() -> Result<Self, String> {
        if !tablex_input::has_permission() {
            return Err(
                "o outro dispositivo ainda não concedeu a permissão de Acessibilidade ao TableX"
                    .into(),
            );
        }
        let resolver: tablex_input::DisplayResolver = Box::new(|id| {
            tablex_capture::display_rect(id).map(|[x, y, w, h]| DisplayRect { x, y, w, h })
        });
        let mut injector = tablex_input::injector(resolver).map_err(|e| e.to_string())?;
        tracing::info!(
            "input injection started (permission ok, secure input {})",
            tablex_input::secure_input_enabled()
        );
        let (tx, rx) = mpsc::channel::<InputEvent>();
        let thread = std::thread::Builder::new()
            .name("tablex-inject".into())
            .spawn(move || {
                let mut log = InjectLog::default();
                let mut batch = Vec::new();
                loop {
                    match rx.recv_timeout(Duration::from_secs(2)) {
                        Ok(first) => {
                            // Whatever piled up during a network stall or a
                            // slow OS call: jump to where the pointer is now.
                            batch.push(first);
                            batch.extend(rx.try_iter());
                            tablex_proto::coalesce_pointer(&mut batch);
                            for ev in batch.drain(..) {
                                log.count(&ev);
                                if let Err(e) = injector.inject(ev) {
                                    tracing::warn!("inject: {e}");
                                }
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                    log.maybe_flush();
                }
                log.flush();
                tracing::info!("input injection stopped");
                // Dropping the injector releases every held key and button.
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            tx: Some(tx),
            thread: Some(thread),
        })
    }

    pub fn send(&self, ev: InputEvent) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(ev);
        }
    }
}

impl Drop for Injection {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Every 2 s with activity: how much input arrived and was injected (which
/// keys is never logged).
struct InjectLog {
    keys: u64,
    mouse: u64,
    buttons: u64,
    scroll: u64,
    since: std::time::Instant,
    failed_before: u64,
}

impl Default for InjectLog {
    fn default() -> Self {
        Self {
            keys: 0,
            mouse: 0,
            buttons: 0,
            scroll: 0,
            since: std::time::Instant::now(),
            failed_before: tablex_input::stats::snapshot().3,
        }
    }
}

impl InjectLog {
    fn count(&mut self, ev: &InputEvent) {
        match ev {
            InputEvent::Key { .. } => self.keys += 1,
            InputEvent::MouseAbs { .. } | InputEvent::MouseRel { .. } => self.mouse += 1,
            InputEvent::Button { .. } => self.buttons += 1,
            InputEvent::Scroll { .. } => self.scroll += 1,
            InputEvent::ReleaseAll => {}
        }
    }

    fn maybe_flush(&mut self) {
        if self.since.elapsed() >= Duration::from_secs(2) {
            self.flush();
        }
    }

    fn flush(&mut self) {
        let failed = tablex_input::stats::snapshot().3;
        if self.keys + self.mouse + self.buttons + self.scroll > 0 {
            tracing::info!(
                "injected: {} keys ({} failed), {} mouse moves, {} buttons, {} scrolls; secure input {}",
                self.keys,
                failed - self.failed_before,
                self.mouse,
                self.buttons,
                self.scroll,
                tablex_input::secure_input_enabled()
            );
        }
        *self = Self {
            failed_before: failed,
            ..Self::default()
        };
    }
}

// ---------------------------------------------------------------- clipboard

/// Watches the local clipboard and applies the remote one.
pub struct ClipboardSync {
    incoming: mpsc::Sender<ClipboardData>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ClipboardSync {
    /// `on_change` gets local clipboard content to send to the other side.
    pub fn start(on_change: impl Fn(ClipboardData) + Send + 'static) -> Option<Self> {
        let (incoming, rx) = mpsc::channel::<ClipboardData>();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new()
            .name("tablex-clipboard".into())
            .spawn(move || {
                let mut clip = match tablex_clipboard::Clipboard::new() {
                    Ok(c) => c,
                    Err(e) => return tracing::warn!("clipboard unavailable: {e}"),
                };
                // Only changes made during the session are sent.
                let mut seen = tablex_clipboard::change_count();
                let mut last_sent: Option<ClipboardData> = None;
                while !stop2.load(Ordering::Relaxed) {
                    match rx.recv_timeout(Duration::from_millis(150)) {
                        Ok(data) => {
                            if let Err(e) = clip.write(&data) {
                                tracing::warn!("clipboard write: {e}");
                            }
                            // Our own write is not a change to send back.
                            seen = tablex_clipboard::change_count();
                            last_sent = Some(data);
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                    let now = tablex_clipboard::change_count();
                    if now == seen {
                        continue;
                    }
                    seen = now;
                    if let Some(data) = clip.read() {
                        if last_sent.as_ref() != Some(&data) {
                            on_change(data.clone());
                            last_sent = Some(data);
                        }
                    }
                }
            })
            .ok()?;
        Some(Self {
            incoming,
            stop,
            thread: Some(thread),
        })
    }

    /// Content copied on the other machine.
    pub fn apply(&self, data: ClipboardData) {
        let _ = self.incoming.send(data);
    }
}

impl Drop for ClipboardSync {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
