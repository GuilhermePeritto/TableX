//! Which of this machine's monitors become screens of the remote Mac.

use tablex_render::{Monitor, Power};

/// Monitors to use: the remembered choice if any of it is still connected,
/// else every monitor not explicitly off. Never empty (falls back to the
/// primary one). A monitor that did not answer DDC/CI is `Unknown` and stays.
pub fn screens_for(monitors: &[Monitor], choice: Option<&[String]>) -> Vec<Monitor> {
    if let Some(choice) = choice {
        let picked: Vec<Monitor> = monitors
            .iter()
            .filter(|m| choice.contains(&m.id))
            .cloned()
            .collect();
        if !picked.is_empty() {
            return picked;
        }
    }
    let active: Vec<Monitor> = monitors
        .iter()
        .filter(|m| m.power != Power::Off)
        .cloned()
        .collect();
    if !active.is_empty() {
        return active;
    }
    monitors
        .iter()
        .find(|m| m.primary)
        .or(monitors.first())
        .cloned()
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tablex_render::{Rect, fingerprint};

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

    #[test]
    fn unknown_power_still_counts() {
        let list = [mon("A", true, Power::On), mon("B", false, Power::Unknown)];
        assert_eq!(ids(&screens_for(&list, None)), ["A", "B"]);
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
