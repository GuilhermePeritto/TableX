//! Updates from the GitHub releases of the (public) repository.
//!
//! A release (made by `.github/workflows/release.yml` for a `v*` tag) has:
//! - `TableX-<v>-mac.zip`: the .app, swapped in place on macOS;
//! - `TableX-<v>.dmg`: manual install on macOS;
//! - `TableX-Setup-<v>.exe`: the Windows installer, run silently;
//! - `SHA256SUMS`: every download is checked against it before use.
//!
//! The check runs on a background thread; the UI polls [`Updater::state`].

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

const REPO: &str = "GuilhermePeritto/TableX";
pub const RELEASES_URL: &str = "https://github.com/GuilhermePeritto/TableX/releases";
/// Generic client name: no user or machine details go to GitHub.
const USER_AGENT: &str = "TableX-updater";
const RECHECK: Duration = Duration::from_secs(6 * 3600);

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    /// Development build (not installed): updates are off.
    Unavailable,
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Downloading {
        version: String,
        percent: u8,
    },
    /// Downloaded and verified; installing restarts TableX.
    Ready(Release),
    Failed(String),
    /// Manual check refused by GitHub's rate limit (403/429).
    TryLater,
}

/// What an HTTP error status from the releases API means for the check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// No release published yet.
    UpToDate,
    /// Rate limited: not an error, try again later.
    TryLater,
    Error,
}

fn classify(status: u16) -> Outcome {
    match status {
        404 => Outcome::UpToDate,
        403 | 429 => Outcome::TryLater,
        _ => Outcome::Error,
    }
}

/// Why a check produced no answer.
enum CheckError {
    TryLater,
    Failed(String),
}

/// Wait before the next automatic check after `n` consecutive rate limits:
/// 1 h, then 2 h, then [`RECHECK`].
fn retry_delay(n: u32) -> Duration {
    match n {
        0 => RECHECK,
        1 => Duration::from_secs(3600),
        2 => Duration::from_secs(2 * 3600),
        _ => RECHECK,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub version: String,
    pub notes: String,
    asset_url: String,
    asset_name: String,
    sums_url: Option<String>,
    /// Set once downloaded and verified.
    file: Option<PathBuf>,
}

pub struct Updater {
    state: Arc<Mutex<State>>,
    last_check: Option<Instant>,
    /// Consecutive rate-limited checks (drives [`retry_delay`]).
    rate_limited: Arc<AtomicU32>,
}

impl Updater {
    pub fn new() -> Self {
        let state = if installed() {
            State::Idle
        } else {
            State::Unavailable
        };
        Self {
            state: Arc::new(Mutex::new(state)),
            last_check: None,
            rate_limited: Arc::new(AtomicU32::new(0)),
        }
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    fn set(state: &Mutex<State>, s: State) {
        *state.lock().unwrap() = s;
    }

    /// Automatic check: shortly after start, then every 6 h (longer gaps
    /// of 1 h, 2 h, 6 h while GitHub rate limits us).
    pub fn tick(&mut self, enabled: bool, started: Instant) {
        if !enabled || started.elapsed() < Duration::from_secs(10) {
            return;
        }
        let delay = retry_delay(self.rate_limited.load(Ordering::Relaxed));
        if self.last_check.is_none_or(|t| t.elapsed() > delay)
            && matches!(
                self.state(),
                State::Idle | State::UpToDate | State::Failed(_) | State::TryLater
            )
        {
            self.run_check(false);
        }
    }

    /// Manual check ("Procurar"): looks for a newer release (background thread).
    pub fn check(&mut self) {
        self.run_check(true);
    }

    fn run_check(&mut self, manual: bool) {
        if matches!(
            self.state(),
            State::Unavailable | State::Checking | State::Downloading { .. } | State::Ready(_)
        ) {
            return;
        }
        self.last_check = Some(Instant::now());
        let previous = self.state();
        Self::set(&self.state, State::Checking);
        let state = self.state.clone();
        let rate_limited = self.rate_limited.clone();
        std::thread::spawn(move || {
            let result = latest();
            if !matches!(result, Err(CheckError::TryLater)) {
                rate_limited.store(0, Ordering::Relaxed);
            }
            let next = match result {
                Ok(Some(r)) => {
                    tracing::info!("update {} available", r.version);
                    State::Available(r)
                }
                Ok(None) => State::UpToDate,
                Err(CheckError::TryLater) => {
                    let n = rate_limited.load(Ordering::Relaxed).saturating_add(1);
                    rate_limited.store(n, Ordering::Relaxed);
                    tracing::info!("update check rate limited (#{n})");
                    if manual { State::TryLater } else { previous }
                }
                Err(CheckError::Failed(e)) => {
                    tracing::warn!("update check failed: {e}");
                    State::Failed("Não foi possível procurar atualizações agora.".into())
                }
            };
            Self::set(&state, next);
        });
    }

    /// Downloads and verifies the available release (background thread).
    pub fn download(&mut self) {
        let State::Available(release) = self.state() else {
            return;
        };
        let state = self.state.clone();
        Self::set(
            &state,
            State::Downloading {
                version: release.version.clone(),
                percent: 0,
            },
        );
        std::thread::spawn(move || {
            let progress = |percent| {
                Self::set(
                    &state,
                    State::Downloading {
                        version: release.version.clone(),
                        percent,
                    },
                )
            };
            match fetch(&release, progress) {
                Ok(file) => {
                    tracing::info!("update {} downloaded and verified", release.version);
                    Self::set(
                        &state,
                        State::Ready(Release {
                            file: Some(file),
                            ..release
                        }),
                    );
                }
                Err(e) => {
                    tracing::warn!("update download failed: {e}");
                    Self::set(
                        &state,
                        State::Failed(format!("Não foi possível baixar a atualização: {e}")),
                    );
                }
            }
        });
    }

    /// Starts the installer / swap script. On success the app must quit
    /// right away (the script waits for this process to exit).
    pub fn install(&mut self) -> Result<(), String> {
        let State::Ready(release) = self.state() else {
            return Err("nenhuma atualização pronta".into());
        };
        let file = release.file.ok_or("arquivo da atualização ausente")?;
        let result = install(&file);
        if let Err(e) = &result {
            tracing::warn!("update install failed: {e}");
            Self::set(&self.state, State::Failed(e.clone()));
        }
        result
    }
}

/// Installed copy (not `cargo run` from the source tree).
fn installed() -> bool {
    if std::env::var_os("TABLEX_UPDATE_TEST").is_some() {
        return true;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let path = exe.to_string_lossy().replace('\\', "/");
    !path.contains("/target/")
}

/// `0.2.10` → [0, 2, 10]; tags may start with `v`.
fn parse_version(v: &str) -> Option<Vec<u64>> {
    v.trim()
        .trim_start_matches('v')
        .split(['.', '-', '+'])
        .take(3)
        .map(|p| p.parse().ok())
        .collect()
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

fn asset_matches(name: &str) -> bool {
    if cfg!(target_os = "macos") {
        name.ends_with("-mac.zip")
    } else if cfg!(target_os = "windows") {
        name.starts_with("TableX-Setup-") && name.ends_with(".exe")
    } else {
        false
    }
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(60))
        .user_agent(USER_AGENT)
        .build()
}

/// The newest published release, if newer than this build.
fn latest() -> Result<Option<Release>, CheckError> {
    let fail = |e: &dyn std::fmt::Display| CheckError::Failed(e.to_string());
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let response = agent()
        .get(&url)
        .set("Accept", "application/vnd.github+json")
        .call();
    let response = match response {
        Ok(r) => r,
        Err(ureq::Error::Status(code, _)) => match classify(code) {
            Outcome::UpToDate => return Ok(None),
            Outcome::TryLater => return Err(CheckError::TryLater),
            Outcome::Error => return Err(CheckError::Failed(format!("HTTP {code}"))),
        },
        Err(e) => return Err(fail(&e)),
    };
    let body = response.into_string().map_err(|e| fail(&e))?;
    let json: serde_json::Value = serde_json::from_str(&body).map_err(|e| fail(&e))?;
    let tag = json["tag_name"]
        .as_str()
        .ok_or_else(|| fail(&"release sem tag"))?;
    if !is_newer(tag, env!("CARGO_PKG_VERSION")) {
        return Ok(None);
    }
    let assets = json["assets"].as_array().cloned().unwrap_or_default();
    let find = |pred: &dyn Fn(&str) -> bool| {
        assets.iter().find_map(|a| {
            let name = a["name"].as_str()?;
            pred(name).then(|| {
                (
                    name.to_string(),
                    a["browser_download_url"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                )
            })
        })
    };
    let Some((asset_name, asset_url)) = find(&asset_matches) else {
        // Published without this OS's package (yet).
        return Ok(None);
    };
    let sums_url = find(&|n| n == "SHA256SUMS").map(|(_, url)| url);
    Ok(Some(Release {
        version: tag.trim_start_matches('v').to_string(),
        notes: json["body"].as_str().unwrap_or_default().to_string(),
        asset_url,
        asset_name,
        sums_url,
        file: None,
    }))
}

fn updates_dir(version: &str) -> Result<PathBuf, String> {
    let dir = crate::settings::data_dir()
        .ok_or("pasta de dados indisponível")?
        .join("updates")
        .join(version);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

/// Downloads the package and checks it against `SHA256SUMS`.
fn fetch(release: &Release, progress: impl Fn(u8)) -> Result<PathBuf, String> {
    let sums_url = release
        .sums_url
        .as_ref()
        .ok_or("a release não tem SHA256SUMS")?;
    let sums = agent()
        .get(sums_url)
        .call()
        .map_err(|e| e.to_string())?
        .into_string()
        .map_err(|e| e.to_string())?;
    let expected = sums
        .lines()
        .find_map(|l| {
            let (hash, name) = l.split_once(char::is_whitespace)?;
            (name.trim().trim_start_matches('*') == release.asset_name).then(|| hash.to_lowercase())
        })
        .ok_or("pacote ausente no SHA256SUMS")?;

    let dir = updates_dir(&release.version)?;
    let target = dir.join(&release.asset_name);
    let response = agent()
        .get(&release.asset_url)
        .call()
        .map_err(|e| e.to_string())?;
    let total: u64 = response
        .header("Content-Length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut reader = response.into_reader().take(512 * 1024 * 1024);
    let mut file = std::fs::File::create(&target).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut received = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        std::io::Write::write_all(&mut file, &buf[..n]).map_err(|e| e.to_string())?;
        received += n as u64;
        if let Some(pct) = (received * 100).checked_div(total) {
            progress(pct.min(100) as u8);
        }
    }
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if digest != expected {
        let _ = std::fs::remove_file(&target);
        return Err("o arquivo baixado não confere com o SHA256SUMS".into());
    }
    Ok(target)
}

#[cfg(target_os = "macos")]
fn install(zip: &Path) -> Result<(), String> {
    use std::process::Command;
    let run = |cmd: &mut Command| -> Result<(), String> {
        let out = cmd.output().map_err(|e| e.to_string())?;
        out.status
            .success()
            .then_some(())
            .ok_or_else(|| String::from_utf8_lossy(&out.stderr).trim().to_string())
    };
    // …/TableX.app/Contents/MacOS/TableX → …/TableX.app
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let bundle = exe
        .ancestors()
        .nth(3)
        .filter(|p| p.extension().is_some_and(|e| e == "app"))
        .ok_or("o TableX não está rodando de um .app")?
        .to_path_buf();
    let path = bundle.to_string_lossy();
    if path.starts_with("/Volumes/") || path.contains("/AppTranslocation/") {
        return Err("Mova o TableX para a pasta Aplicativos e tente de novo.".into());
    }
    let parent = bundle.parent().ok_or("pasta do app inválida")?;
    let dir = zip.parent().ok_or("pasta da atualização inválida")?;
    let extracted = dir.join("app");
    let _ = std::fs::remove_dir_all(&extracted);
    run(Command::new("ditto")
        .arg("-x")
        .arg("-k")
        .arg(zip)
        .arg(&extracted))?;
    let new_app = extracted.join("TableX.app");
    if !new_app.exists() {
        return Err("o pacote não contém o TableX.app".into());
    }
    run(Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(&new_app))
    .map_err(|e| format!("assinatura inválida: {e}"))?;
    // Writable install folder? (else the swap would fail after quitting)
    let probe = parent.join(".tablex-update-probe");
    std::fs::write(&probe, b"").map_err(|_| {
        "Sem permissão para trocar o app nesta pasta. Baixe a versão nova pela página de releases."
            .to_string()
    })?;
    let _ = std::fs::remove_file(&probe);

    let q = |p: &Path| format!("'{}'", p.to_string_lossy().replace('\'', "'\\''"));
    let backup = bundle.with_extension("app.bak");
    let script = dir.join("install.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             while kill -0 {pid} 2>/dev/null; do sleep 0.3; done\n\
             rm -rf {bak}\n\
             mv {app} {bak} || exit 1\n\
             if mv {new} {app}; then\n\
             \x20 xattr -dr com.apple.quarantine {app} 2>/dev/null\n\
             \x20 rm -rf {bak}\n\
             else\n\
             \x20 mv {bak} {app}\n\
             fi\n\
             open {app}\n",
            pid = std::process::id(),
            app = q(&bundle),
            bak = q(&backup),
            new = q(&new_app),
        ),
    )
    .map_err(|e| e.to_string())?;
    Command::new("/bin/sh")
        .arg(&script)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(target_os = "windows")]
fn install(setup: &Path) -> Result<(), String> {
    // Inno Setup: closes TableX if still open, installs over it, starts it.
    std::process::Command::new(setup)
        .args([
            "/SILENT",
            "/SUPPRESSMSGBOXES",
            "/NORESTART",
            "/CLOSEAPPLICATIONS",
        ])
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn install(_file: &Path) -> Result<(), String> {
    Err("atualização automática indisponível neste sistema".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_rate_limit() {
        assert_eq!(classify(403), Outcome::TryLater);
        assert_eq!(classify(429), Outcome::TryLater);
        assert_eq!(classify(404), Outcome::UpToDate);
        assert_eq!(classify(500), Outcome::Error);
    }

    #[test]
    fn spaces_retries_1h_2h_6h() {
        assert_eq!(retry_delay(0), RECHECK);
        assert_eq!(retry_delay(1), Duration::from_secs(3600));
        assert_eq!(retry_delay(2), Duration::from_secs(7200));
        assert_eq!(retry_delay(3), RECHECK);
    }

    #[test]
    fn compares_versions() {
        assert!(is_newer("v0.2.0", "0.1.9"));
        assert!(is_newer("0.10.0", "0.9.3"));
        assert!(is_newer("v1.0.0", "0.99.99"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("v0.0.9", "0.1.0"));
        assert!(!is_newer("nightly", "0.1.0"));
    }

    #[test]
    fn picks_this_systems_package() {
        if cfg!(target_os = "macos") {
            assert!(asset_matches("TableX-0.2.0-mac.zip"));
            assert!(!asset_matches("TableX-0.2.0.dmg"));
            assert!(!asset_matches("TableX-Setup-0.2.0.exe"));
        }
        if cfg!(target_os = "windows") {
            assert!(asset_matches("TableX-Setup-0.2.0.exe"));
            assert!(!asset_matches("TableX-0.2.0-mac.zip"));
        }
    }
}
