//! Which of this machine's monitors become screens of the remote Mac.

use std::collections::BTreeSet;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use tablex_render::{Monitor, Power, fingerprint};

/// A monitor without power (unplugged, HDMI still connected) does not say it
/// is off: it says nothing, just like one that never answers. `answering`
/// tells them apart: the monitors that have answered before. Learns from this
/// reading; returns whether it learned anything.
pub fn settle_power(monitors: &mut [Monitor], answering: &mut BTreeSet<String>) -> bool {
    let mut learned = false;
    for m in monitors {
        let key = fingerprint(std::slice::from_ref(m));
        match m.power {
            Power::On | Power::Off => learned |= answering.insert(key),
            Power::Unknown if answering.contains(&key) => m.power = Power::Off,
            Power::Unknown => {}
        }
    }
    learned
}

/// Monitors to use: the remembered choice if any of it is still connected
/// (minus the ones known to be off), else the ones that say they are on. A
/// silent monitor next to one that answers is most likely off with its cable
/// still in, so it is left out; only when none answers do the silent ones
/// count. Never empty (falls back to the primary one).
pub fn screens_for(monitors: &[Monitor], choice: Option<&[String]>) -> Vec<Monitor> {
    if let Some(choice) = choice {
        let picked: Vec<Monitor> = monitors
            .iter()
            .filter(|m| choice.contains(&m.id))
            .cloned()
            .collect();
        let lit = with_power(&picked, |p| p != Power::Off);
        if !lit.is_empty() {
            return lit;
        }
        if !picked.is_empty() {
            return picked;
        }
    }
    for wanted in [Power::On, Power::Unknown] {
        let active = with_power(monitors, |p| p == wanted);
        if !active.is_empty() {
            return active;
        }
    }
    monitors
        .iter()
        .find(|m| m.primary)
        .or(monitors.first())
        .cloned()
        .into_iter()
        .collect()
}

fn with_power(monitors: &[Monitor], keep: impl Fn(Power) -> bool) -> Vec<Monitor> {
    monitors.iter().filter(|m| keep(m.power)).cloned().collect()
}

/// Follows the monitors during a session, so that the number of extra screens
/// changes along with them.
#[derive(Default)]
pub struct Watch {
    reading: Option<Receiver<Vec<Monitor>>>,
    last: Option<Instant>,
    /// A change seen once; it counts when the next reading agrees (a monitor
    /// may miss an answer, and Windows moves things around when one appears).
    seen: Option<String>,
}

impl Watch {
    const EVERY: Duration = Duration::from_secs(5);
    const CONFIRM: Duration = Duration::from_millis(1500);

    /// A finished reading, if any; starts the next one when it is time. The
    /// power question takes tens of ms per monitor: never on the UI thread.
    pub fn poll(&mut self) -> Option<Vec<Monitor>> {
        if let Some(rx) = &self.reading {
            let result = rx.try_recv();
            if !matches!(result, Err(TryRecvError::Empty)) {
                self.reading = None;
            }
            return result.ok();
        }
        let wait = if self.seen.is_some() {
            Self::CONFIRM
        } else {
            Self::EVERY
        };
        let now = Instant::now();
        if now.duration_since(*self.last.get_or_insert(now)) >= wait {
            self.last = Some(now);
            let mut monitors = tablex_render::monitors(); // UI thread (macOS)
            let (tx, rx) = channel();
            std::thread::spawn(move || {
                for m in &mut monitors {
                    m.power = tablex_render::monitor_power(&m.id);
                }
                let _ = tx.send(monitors);
            });
            self.reading = Some(rx);
        }
        None
    }

    /// Whether the session in `current` should move to `wanted`. `all`: the
    /// reading it came from. No monitor on and some off is this computer
    /// putting its screens to sleep, not a change.
    pub fn changed(&mut self, all: &[Monitor], current: &[Monitor], wanted: &[Monitor]) -> bool {
        let new = fingerprint(wanted);
        let asleep =
            all.iter().any(|m| m.power == Power::Off) && !all.iter().any(|m| m.power == Power::On);
        if asleep || new == fingerprint(current) {
            self.seen = None;
            return false;
        }
        if self.seen.as_ref() == Some(&new) {
            self.seen = None;
            return true;
        }
        self.seen = Some(new);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tablex_render::Rect;

    fn mon(id: &str, primary: bool, power: Power) -> Monitor {
        Monitor {
            id: id.into(),
            power,
            rect: Rect {
                x: 0.0,
                y: 0.0,
                w: 1920.0,
                h: 1080.0,
            },
            width: 1920,
            height: 1080,
            scale: 1.0,
            refresh_hz: 60.0,
            primary,
            native: [0, 0, 1920, 1080],
        }
    }

    fn ids(list: &[Monitor]) -> Vec<&str> {
        list.iter().map(|m| m.id.as_str()).collect()
    }

    #[test]
    fn off_monitor_is_skipped() {
        let list = [mon("A", true, Power::On), mon("B", false, Power::Off)];
        assert_eq!(ids(&screens_for(&list, None)), ["A"]);
    }

    /// The real case: two monitors, one unplugged from the wall with the HDMI
    /// cable still in.
    #[test]
    fn silence_from_a_monitor_that_used_to_answer_means_off() {
        let mut answering = BTreeSet::new();
        let mut both = [mon("A", true, Power::On), mon("B", false, Power::On)];
        assert!(settle_power(&mut both, &mut answering));
        assert_eq!(ids(&screens_for(&both, None)), ["A", "B"]);

        let mut unplugged = [mon("A", true, Power::On), mon("B", false, Power::Unknown)];
        assert!(!settle_power(&mut unplugged, &mut answering));
        assert_eq!(ids(&screens_for(&unplugged, None)), ["A"]);
        // Back on: used again.
        settle_power(&mut both, &mut answering);
        assert_eq!(ids(&screens_for(&both, None)), ["A", "B"]);
    }

    #[test]
    fn number_of_screens_follows_the_monitors() {
        let (a, b) = (mon("A", true, Power::On), mon("B", false, Power::On));
        let both = [a.clone(), b.clone()];
        let mut w = Watch::default();
        // Nothing new.
        assert!(!w.changed(&both, &both, &both));
        // B unplugged: only after a second reading agrees.
        let one = [a.clone()];
        assert!(!w.changed(&one, &both, &one));
        assert!(w.changed(&one, &both, &one));
        // B back.
        assert!(!w.changed(&both, &one, &both));
        assert!(w.changed(&both, &one, &both));
        // One missed answer changes nothing.
        assert!(!w.changed(&both, &both, &one));
        assert!(!w.changed(&both, &both, &both));
        assert!(!w.changed(&both, &both, &one));
    }

    /// Windows turning the screens off when idle must not touch the session.
    #[test]
    fn screens_asleep_do_not_end_the_session() {
        let both = [mon("A", true, Power::Off), mon("B", false, Power::Off)];
        let wanted = screens_for(&both, None);
        let mut w = Watch::default();
        assert!(!w.changed(&both, &both, &wanted));
        assert!(!w.changed(&both, &both, &wanted));
    }

    /// Off since TableX was installed: it has never answered, but the other
    /// one does.
    #[test]
    fn silent_monitor_next_to_one_that_answers_is_left_out() {
        let mut list = [mon("A", false, Power::Unknown), mon("B", true, Power::On)];
        settle_power(&mut list, &mut BTreeSet::new());
        assert_eq!(ids(&screens_for(&list, None)), ["B"]);
        // "Usar todos os monitores": on, but does not speak DDC/CI.
        let all = ["A".to_string(), "B".to_string()];
        assert_eq!(ids(&screens_for(&list, Some(&all))), ["A", "B"]);
    }

    #[test]
    fn silent_monitors_count_when_none_answers() {
        let list = [
            mon("A", true, Power::Unknown),
            mon("B", false, Power::Unknown),
        ];
        assert_eq!(ids(&screens_for(&list, None)), ["A", "B"]);
    }

    #[test]
    fn choice_leaves_out_a_monitor_known_to_be_off() {
        let list = [mon("A", true, Power::On), mon("B", false, Power::Off)];
        let all = ["A".to_string(), "B".to_string()];
        assert_eq!(ids(&screens_for(&list, Some(&all))), ["A"]);
        let only_b = ["B".to_string()];
        assert_eq!(ids(&screens_for(&list, Some(&only_b))), ["B"]);
    }

    /// The answering monitor goes to sleep next to a silent one: the session
    /// must not jump to the silent one.
    #[test]
    fn sleep_next_to_a_silent_monitor_changes_nothing() {
        let on = [mon("A", true, Power::On)];
        let all = [mon("A", true, Power::Off), mon("B", false, Power::Unknown)];
        let wanted = screens_for(&all, None);
        let mut w = Watch::default();
        assert!(!w.changed(&all, &on, &wanted));
        assert!(!w.changed(&all, &on, &wanted));
    }

    #[test]
    fn remembered_choice_wins() {
        let list = [mon("A", true, Power::On), mon("B", false, Power::On)];
        let choice = ["B".to_string()];
        assert_eq!(ids(&screens_for(&list, Some(&choice))), ["B"]);
    }

    #[test]
    fn stale_choice_ignored() {
        let list = [mon("A", true, Power::On), mon("B", false, Power::Off)];
        let choice = ["Z".to_string()];
        assert_eq!(ids(&screens_for(&list, Some(&choice))), ["A"]);
    }

    #[test]
    fn never_empty() {
        let list = [mon("A", false, Power::Off), mon("B", true, Power::Off)];
        assert_eq!(ids(&screens_for(&list, None)), ["B"]);
    }

    #[test]
    fn fingerprint_is_order_independent() {
        let a = mon("A", true, Power::On);
        let b = mon("B", false, Power::On);
        assert_eq!(fingerprint(&[a.clone(), b.clone()]), fingerprint(&[b, a]));
        assert_eq!(fingerprint(&[mon("A", true, Power::On)]), "A:1920x1080");
    }
}
