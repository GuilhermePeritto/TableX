//! Two TableX on this computer in a real session (network task, QUIC, video
//! and sound pipelines), sharing a test pattern. Used by the self-test and by
//! the end-to-end tests. Never touches the keyboard, the mouse, the clipboard,
//! the microphone or the real screen.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tablex_codec::DecodedFrame;
use tablex_render::{Presenter, RenderError, ViewControls};
use tablex_session::Policy;

use crate::peer::{self, Command, Event, PeerHandle};
use crate::settings::Quality;

/// Longest wait for any single step.
const STEP: Duration = Duration::from_secs(10);

pub struct Outcome {
    /// Asking for control → first frame on "screen".
    pub first_frame_ms: f32,
    pub fps: f32,
    pub p50_ms: f32,
    pub p95_ms: f32,
    pub lost: u64,
}

/// A screen that only counts what it is given.
struct Counter(Arc<AtomicU64>);

impl Presenter for Counter {
    fn present(&mut self, _: DecodedFrame) -> Result<(), RenderError> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn redraw(&mut self) -> Result<(), RenderError> {
        Ok(())
    }
}

/// One of the two TableX; shut down when dropped.
struct Local {
    peer: PeerHandle,
    frames: Arc<AtomicU64>,
}

impl Drop for Local {
    fn drop(&mut self) {
        let (tx, rx) = mpsc::channel();
        self.peer.send(Command::Shutdown(tx));
        let _ = rx.recv_timeout(Duration::from_secs(3));
    }
}

impl Local {
    fn start(name: &str, policy: Policy) -> Result<Self, String> {
        let identity = tablex_net::Identity::generate().map_err(|e| e.to_string())?;
        let peer = peer::spawn_with(name.into(), policy, Quality::Auto, identity, true)
            .map_err(|e| format!("não iniciou: {e}"))?;
        // Sound travels, but nothing is played.
        peer.send(Command::SetAudio {
            share: true,
            play: false,
        });
        Ok(Self {
            peer,
            frames: Arc::default(),
        })
    }

    fn control(&self, other: &Local) {
        self.peer.send(Command::Control {
            addr: other.peer.listen,
            access_code: None,
            expect: Some(other.peer.code.clone()),
        });
    }

    /// Waits for the event `wanted` picks; `what` names it in the error.
    /// An error event on the way ends the wait.
    fn wait<T>(
        &self,
        what: &str,
        mut wanted: impl FnMut(&Event) -> Option<T>,
    ) -> Result<T, String> {
        let until = Instant::now() + STEP;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let ev = self
                .peer
                .events
                .recv_timeout(left)
                .map_err(|_| format!("{what}: sem resposta"))?;
            if let Some(found) = wanted(&ev) {
                return Ok(found);
            }
            if let Event::Error(e) = ev {
                return Err(format!("{what}: {e}"));
            }
        }
    }

    /// Accepted: opens the "windows", then waits for the picture.
    fn watch(&self) -> Result<(), String> {
        let streams = self.wait("pedido de controle", |e| match e {
            Event::Controlling(streams) => Some(streams.len()),
            _ => None,
        })?;
        self.frames.store(0, Ordering::Relaxed);
        self.peer.send(Command::AttachViewers(
            (0..streams)
                .map(|_| {
                    (
                        Box::new(Counter(self.frames.clone())) as Box<dyn Presenter>,
                        Arc::new(ViewControls::default()),
                    )
                })
                .collect(),
        ));
        let until = Instant::now() + STEP;
        while self.frames.load(Ordering::Relaxed) == 0 {
            // A pipeline that failed says why.
            while let Ok(ev) = self.peer.events.try_recv() {
                if let Event::Error(e) = ev {
                    return Err(format!("vídeo: {e}"));
                }
            }
            if Instant::now() > until {
                return Err("conectou, mas nenhuma imagem chegou".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    }
}

/// A policy that accepts without asking anyone.
fn open_policy() -> Policy {
    Policy {
        require_confirmation: false,
        ..Policy::default()
    }
}

/// A session watched for `watch`, ended, and started again.
pub fn run(watch: Duration) -> Result<Outcome, String> {
    let controller = Local::start("Autoteste A", open_policy())?;
    let sharer = Local::start("Autoteste B", open_policy())?;

    let asked = Instant::now();
    controller.control(&sharer);
    controller.watch()?;
    let first_frame_ms = asked.elapsed().as_secs_f32() * 1000.0;
    std::thread::sleep(watch);
    let stats = controller.peer.stats.snapshot();

    controller.peer.send(Command::StopControl);
    sharer.wait("fim da sessão", |e| {
        matches!(e, Event::StoppedSharing).then_some(())
    })?;
    controller.control(&sharer);
    controller
        .watch()
        .map_err(|e| format!("ao reconectar: {e}"))?;

    Ok(Outcome {
        first_frame_ms,
        fps: stats.fps,
        p50_ms: stats.p50_ms,
        p95_ms: stats.p95_ms,
        lost: stats.lost,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    /// One session at a time: hardware encoders are few.
    fn turn() -> MutexGuard<'static, ()> {
        static TURN: Mutex<()> = Mutex::new(());
        TURN.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// CI machines may have no usable video codec; everything that needs a
    /// picture is skipped there (and says so).
    fn has_video() -> bool {
        let works = tablex_codec::supported_codecs()
            .first()
            .is_some_and(|&codec| {
                let params = tablex_proto::StreamParams {
                    display_id: 0,
                    codec,
                    width: 1920,
                    height: 1080,
                    fps: 60,
                    bitrate_kbps: 10_000,
                    local_monitor: None,
                    area: None,
                };
                tablex_codec::encoder(&params).is_ok() && tablex_codec::decoder(&params).is_ok()
            });
        if !works {
            eprintln!("PULADO: esta máquina não tem codec de vídeo");
        }
        works
    }

    fn pair(policy: Policy) -> (Local, Local) {
        (
            Local::start("A", policy.clone()).unwrap(),
            Local::start("B", policy).unwrap(),
        )
    }

    fn stopped_sharing(e: &Event) -> Option<()> {
        matches!(e, Event::StoppedSharing).then_some(())
    }

    #[test]
    fn session_starts_ends_and_starts_again() {
        let _turn = turn();
        if !has_video() {
            return;
        }
        let o = run(Duration::from_millis(1200)).unwrap();
        assert!(o.fps > 5.0, "{} fps", o.fps);
        assert!(o.p50_ms > 0.0);
    }

    #[test]
    fn refused_request_reaches_the_person() {
        let _turn = turn();
        let (a, b) = pair(Policy::default());
        a.control(&b);
        let from = b
            .wait("pergunta", |e| match e {
                Event::IncomingRequest { from, .. } => Some(from.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(from, "A");
        b.peer.send(Command::Answer(false));
        a.wait("recusa", |e| matches!(e, Event::Rejected(_)).then_some(()))
            .unwrap();
    }

    /// Monitors changed: the new session must not ask the person again.
    #[test]
    fn restarting_an_approved_session_does_not_ask_again() {
        let _turn = turn();
        if !has_video() {
            return;
        }
        let (a, b) = pair(Policy::default());
        a.control(&b);
        b.wait("pergunta", |e| {
            matches!(e, Event::IncomingRequest { .. }).then_some(())
        })
        .unwrap();
        b.peer.send(Command::Answer(true));
        a.watch().unwrap();
        a.peer.send(Command::StopControl);
        a.control(&b);
        b.wait("fim", stopped_sharing).unwrap();
        b.wait("compartilhar", |e| {
            assert!(!matches!(e, Event::IncomingRequest { .. }), "asked again");
            matches!(e, Event::Sharing { .. }).then_some(())
        })
        .unwrap();
        a.watch().unwrap();
    }

    #[test]
    fn wrong_identity_is_refused() {
        let _turn = turn();
        let (a, b) = pair(open_policy());
        a.peer.send(Command::Control {
            addr: b.peer.listen,
            access_code: None,
            expect: Some("outro-codigo".into()),
        });
        let e = a.wait("recusa", |_| None::<()>).unwrap_err();
        assert!(e.contains("identidade"), "{e}");
    }

    /// The other computer closes TableX in the middle of a session.
    #[test]
    fn the_other_side_closing_ends_the_session_here() {
        let _turn = turn();
        if !has_video() {
            return;
        }
        let (a, b) = pair(open_policy());
        a.control(&b);
        a.watch().unwrap();
        drop(b);
        a.wait("fim", |e| matches!(e, Event::StoppedViewing).then_some(()))
            .unwrap();
        a.wait("queda", |e| matches!(e, Event::Disconnected).then_some(()))
            .unwrap();
        // And this side is ready for another computer.
        let c = Local::start("C", open_policy()).unwrap();
        a.control(&c);
        a.watch().unwrap();
    }

    /// Both people click "Controlar" at the same moment: exactly one session,
    /// and it can be ended normally.
    #[test]
    fn crossed_requests_give_one_direction() {
        let _turn = turn();
        if !has_video() {
            return;
        }
        let (a, b) = pair(open_policy());
        // Connected first, so that the requests cross on the same link.
        a.control(&b);
        a.watch().unwrap();
        a.peer.send(Command::StopControl);
        b.wait("fim", stopped_sharing).unwrap();
        a.wait("fim", |e| matches!(e, Event::StoppedViewing).then_some(()))
            .unwrap();

        // Dialing and listening share one port, so both reuse the link.
        for (from, addr) in [(&a, b.peer.listen), (&b, a.peer.listen)] {
            from.peer.send(Command::Control {
                addr,
                access_code: None,
                expect: None,
            });
        }
        let lower_is_a = a.peer.code < b.peer.code;
        let (winner, loser) = if lower_is_a { (&a, &b) } else { (&b, &a) };
        winner.watch().unwrap();
        loser
            .wait("compartilhar", |e| {
                assert!(!matches!(e, Event::Controlling(_)), "two directions");
                matches!(e, Event::Sharing { .. }).then_some(())
            })
            .unwrap();
        winner.peer.send(Command::StopControl);
        loser.wait("fim", stopped_sharing).unwrap();
    }
}
