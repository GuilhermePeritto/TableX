//! User settings, persisted as JSON in the OS config folder
//! (macOS: ~/Library/Application Support/TableX, Windows: %APPDATA%\TableX).

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tablex_session::Policy;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Quality {
    Auto,
    Max,
    Balanced,
    Saver,
}

impl Quality {
    pub const ALL: [Quality; 4] = [
        Quality::Auto,
        Quality::Max,
        Quality::Balanced,
        Quality::Saver,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Quality::Auto => "Automática",
            Quality::Max => "Máxima",
            Quality::Balanced => "Equilibrada",
            Quality::Saver => "Economia",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Quality::Auto => "Ajusta a qualidade de acordo com sua conexão.",
            Quality::Max => "Resolução nativa e mais banda. Ideal em rede cabeada.",
            Quality::Balanced => "Até 1080p, boa nitidez com menos banda.",
            Quality::Saver => "Até 720p, para redes Wi-Fi congestionadas.",
        }
    }

    /// Longest side of the stream, in pixels (`None` = native).
    pub fn max_side(self) -> Option<u32> {
        match self {
            Quality::Auto => Some(2560),
            Quality::Max => None,
            Quality::Balanced => Some(1920),
            Quality::Saver => Some(1280),
        }
    }

    pub fn bitrate_kbps(self) -> u32 {
        match self {
            Quality::Auto => 50_000,
            Quality::Max => 80_000,
            Quality::Balanced => 25_000,
            Quality::Saver => 8_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub sharing_enabled: bool,
    pub allow_control: bool,
    pub require_confirmation: bool,
    pub access_code: Option<String>,
    pub quality: Quality,
    pub share_audio: bool,
    pub remote_audio: bool,
    pub notify_requests: bool,
    pub notify_session_end: bool,
    pub last_target: String,
    /// Ctrl ⇄ Cmd when controlling a machine with the other OS, so Ctrl+C
    /// on a PC keyboard copies on the Mac (and Cmd+C on a Mac copies on a PC).
    pub swap_ctrl_cmd: bool,
    pub sync_clipboard: bool,
    /// Open the remote screen in full screen.
    pub start_fullscreen: bool,
    /// Viewer toolbar always visible (otherwise it hides itself).
    pub toolbar_pinned: bool,
    /// Toolbar position along the top edge, 0 = left, 1 = right.
    pub toolbar_x: f32,
    /// Side of the Mac's screen where the extra screens sit.
    pub extend_side: tablex_proto::Side,
    /// Look for new versions automatically (GitHub releases).
    pub check_updates: bool,
    /// "Use only this monitor": monitor ids picked for a set of monitors
    /// (key = `tablex_render::fingerprint`).
    pub monitor_choice: HashMap<String, Vec<String>>,
    /// Monitors that have told their power state before (key = `fingerprint`
    /// of that monitor alone): silence from one of them means it is off.
    pub monitors_answering: BTreeSet<String>,
    /// Monitors already pointed out as never telling whether they are on.
    pub monitors_hinted: BTreeSet<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            sharing_enabled: true,
            allow_control: true,
            require_confirmation: true,
            access_code: None,
            quality: Quality::Auto,
            share_audio: true,
            remote_audio: true,
            notify_requests: true,
            notify_session_end: true,
            last_target: String::new(),
            swap_ctrl_cmd: true,
            sync_clipboard: true,
            start_fullscreen: true,
            toolbar_pinned: false,
            toolbar_x: 0.5,
            extend_side: tablex_proto::Side::Left,
            check_updates: true,
            monitor_choice: HashMap::new(),
            monitors_answering: BTreeSet::new(),
            monitors_hinted: BTreeSet::new(),
        }
    }
}

/// The app's data folder.
pub fn data_dir() -> Option<PathBuf> {
    Some(if cfg!(target_os = "macos") {
        PathBuf::from(std::env::var_os("HOME")?).join("Library/Application Support/TableX")
    } else if cfg!(target_os = "windows") {
        PathBuf::from(std::env::var_os("APPDATA")?).join("TableX")
    } else {
        PathBuf::from(std::env::var_os("HOME")?).join(".config/tablex")
    })
}

fn path() -> Option<PathBuf> {
    Some(data_dir()?.join("settings.json"))
}

/// Writes a file only the current user can read (atomic replace).
fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(path.parent().expect("has a parent"))?;
    let tmp = path.with_extension("tmp");
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let dir = path.parent().expect("has a parent");
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        // `mode` applies only on creation: never reuse a leftover file.
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(bytes)?;
    }
    #[cfg(not(unix))]
    std::fs::write(&tmp, bytes)?; // %APPDATA% is already per-user
    std::fs::rename(tmp, path)
}

/// This device's TLS identity. Created once and kept, so the device code
/// (certificate fingerprint) other machines see never changes.
pub fn identity() -> anyhow::Result<tablex_net::Identity> {
    let file = data_dir().map(|d| d.join("identity.bin"));
    if let Some(bytes) = file.as_ref().and_then(|f| std::fs::read(f).ok()) {
        if bytes.len() > 4 {
            let n = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
            if let Some(rest) = bytes.get(4..).filter(|r| r.len() > n) {
                match tablex_net::Identity::from_der(rest[..n].to_vec(), rest[n..].to_vec()) {
                    Ok(id) => return Ok(id),
                    Err(e) => tracing::warn!("stored identity unusable ({e}); creating a new one"),
                }
            }
        }
    }
    let id = tablex_net::Identity::generate()?;
    if let Some(f) = file {
        let (cert, key) = id.to_der();
        let mut bytes = (cert.len() as u32).to_le_bytes().to_vec();
        bytes.extend_from_slice(&cert);
        bytes.extend_from_slice(&key);
        if let Err(e) = write_private(&f, &bytes) {
            tracing::warn!("could not save identity (the device code will change): {e}");
        }
    }
    Ok(id)
}

impl Settings {
    pub fn load() -> Self {
        path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(p) = path() else { return };
        // Private: it holds the access code.
        let write =
            || -> std::io::Result<()> { write_private(&p, &serde_json::to_vec_pretty(self)?) };
        if let Err(e) = write() {
            tracing::warn!("could not save settings: {e}");
        }
    }

    pub fn policy(&self) -> Policy {
        Policy {
            sharing_enabled: self.sharing_enabled,
            allow_control: self.allow_control,
            require_confirmation: self.require_confirmation,
            access_code: self.access_code.clone().filter(|c| !c.is_empty()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_settings_with_removed_fields_still_load() {
        let s: Settings =
            serde_json::from_str(r#"{"extend_screens": true, "last_target": "mac"}"#).unwrap();
        assert_eq!(s.last_target, "mac");
        assert!(s.monitor_choice.is_empty());
    }
}
