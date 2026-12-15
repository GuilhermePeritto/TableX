//! The "TableX" microphone driver (macOS AudioServerPlugIn, `mac-driver/`):
//! whether it is installed and up to date, its installation, and a recorder
//! for the self-test to hear what comes out of it.
//!
//! The driver is a loopback: what is played into the "TableX" output comes
//! back out of the "TableX" input, which meeting apps use as a microphone.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::AudioError;

/// Name of the device the driver publishes (input and output).
pub const DEVICE_NAME: &str = "TableX";
/// Where the HAL loads it from.
pub const INSTALLED_PATH: &str = "/Library/Audio/Plug-Ins/HAL/TableXAudio.driver";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriverState {
    Missing,
    Outdated { installed: u32, bundled: u32 },
    Installed,
}

/// Compares the installed driver with the one bundled in the app (both
/// `.driver` bundles).
pub fn driver_state(bundled: &Path) -> DriverState {
    let read = |driver: &Path| std::fs::read_to_string(driver.join("Contents/Info.plist")).ok();
    state_from(
        read(Path::new(INSTALLED_PATH)).as_deref(),
        read(bundled).as_deref(),
    )
}

/// State from the installed and bundled `Info.plist` texts (`None`: no file).
/// An installed copy whose version cannot be read counts as outdated.
fn state_from(installed: Option<&str>, bundled: Option<&str>) -> DriverState {
    let Some(installed) = installed else {
        return DriverState::Missing;
    };
    let installed = bundle_version(installed).unwrap_or(0);
    match bundled.and_then(bundle_version) {
        Some(bundled) if installed < bundled => DriverState::Outdated { installed, bundled },
        _ => DriverState::Installed,
    }
}

/// `CFBundleVersion` of an XML `Info.plist` (an integer for the driver).
fn bundle_version(plist: &str) -> Option<u32> {
    let after_key = plist.split_once("<key>CFBundleVersion</key>")?.1;
    let value = after_key.trim_start().strip_prefix("<string>")?;
    value.split_once("</string>")?.0.trim().parse().ok()
}

/// Copies `bundled` (the `.driver` in the app) into the HAL plug-in folder,
/// strips the quarantine flag (an app from a downloaded zip carries it, and
/// it would keep the HAL from loading the driver), and restarts `coreaudiod`, all in one administrator shell so the password is
/// asked once. Then waits up to 5 s for the "TableX" device to appear.
pub fn install(bundled: &Path) -> Result<(), AudioError> {
    if !cfg!(target_os = "macos") {
        return Err(AudioError::Unsupported);
    }
    let source = applescript(bundled)?;
    let out = std::process::Command::new("osascript")
        .arg("-e")
        .arg(&source)
        .output()
        .map_err(|e| AudioError::Os(format!("osascript: {e}")))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(AudioError::Os(if err.contains("-128") {
            "instalação cancelada".into()
        } else {
            format!("a instalação falhou: {}", err.trim())
        }));
    }
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        if device_present() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err(AudioError::Os(
        "o dispositivo TableX não apareceu depois da instalação".into(),
    ))
}

/// The AppleScript `install` runs.
fn applescript(bundled: &Path) -> Result<String, AudioError> {
    let bundled = bundled
        .to_str()
        .ok_or_else(|| AudioError::Os("caminho do driver inválido".into()))?;
    let (src, dst) = (shell_quote(bundled), shell_quote(INSTALLED_PATH));
    let shell = format!(
        "mkdir -p /Library/Audio/Plug-Ins/HAL && rm -rf {dst} && cp -R {src} {dst} && \
         (xattr -dr com.apple.quarantine {dst} || true) && chown -R root:wheel {dst} && \
         (launchctl kickstart -k system/com.apple.audio.coreaudiod || killall coreaudiod)"
    );
    Ok(format!(
        "do shell script \"{}\" with prompt \"O TableX vai instalar o microfone TableX.\" with administrator privileges",
        applescript_escape(&shell)
    ))
}

/// One shell word: single quotes, with `'` written as `'\''`.
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Contents of an AppleScript string literal.
fn applescript_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Whether the system has an input device named "TableX" (the driver loaded).
pub fn device_present() -> bool {
    cpal::default_host()
        .input_devices()
        .map(|mut devices| devices.any(|d| d.name().is_ok_and(|n| n == DEVICE_NAME)))
        .unwrap_or(false)
}

/// Records channel 1 of a named input device (for the self-test). The cpal
/// stream lives on its own thread (it is not `Send` on every platform).
pub struct Recorder {
    samples: Arc<Mutex<Vec<f32>>>,
    rate: u32,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Recorder {
    pub fn start(device_name: &str) -> Result<Self, AudioError> {
        let name = device_name.to_string();
        let samples = Arc::new(Mutex::new(Vec::new()));
        let sink = samples.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let (tx, rx) = std::sync::mpsc::channel::<Result<u32, AudioError>>();
        let thread = std::thread::Builder::new()
            .name("tablex-audio-rec".into())
            .spawn(move || {
                let opened = (|| {
                    let device = cpal::default_host()
                        .input_devices()
                        .map_err(|e| AudioError::Os(e.to_string()))?
                        .find(|d| d.name().is_ok_and(|n| n == name))
                        .ok_or(AudioError::NoDevice)?;
                    let supported = device
                        .default_input_config()
                        .map_err(|e| AudioError::Os(e.to_string()))?;
                    if supported.sample_format() != cpal::SampleFormat::F32 {
                        return Err(AudioError::Os(format!(
                            "formato de entrada {:?} não suportado",
                            supported.sample_format()
                        )));
                    }
                    let config: cpal::StreamConfig = supported.into();
                    let channels = (config.channels as usize).max(1);
                    let stream = device
                        .build_input_stream(
                            &config,
                            move |data: &[f32], _| {
                                if let Ok(mut s) = sink.lock() {
                                    s.extend(data.iter().step_by(channels));
                                }
                            },
                            |e| tracing::warn!("audio input: {e}"),
                            None,
                        )
                        .map_err(|e| AudioError::Os(e.to_string()))?;
                    stream.play().map_err(|e| AudioError::Os(e.to_string()))?;
                    Ok((stream, config.sample_rate.0))
                })();
                match opened {
                    Ok((stream, rate)) => {
                        let _ = tx.send(Ok(rate));
                        while !stop2.load(Ordering::Relaxed) {
                            std::thread::park_timeout(Duration::from_millis(200));
                        }
                        drop(stream);
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e));
                    }
                }
            })
            .map_err(|e| AudioError::Os(e.to_string()))?;
        let rate = rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| AudioError::Os("a entrada de áudio não abriu".into()))??;
        Ok(Self {
            samples,
            rate,
            stop,
            thread: Some(thread),
        })
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Samples recorded so far.
    pub fn len(&self) -> usize {
        self.samples.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Everything recorded so far.
    pub fn samples(&self) -> Vec<f32> {
        self.samples.lock().unwrap().clone()
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plist(version: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\n    <key>CFBundleIdentifier</key><string>app.tablex.audio</string>\n    <key>CFBundleShortVersionString</key><string>9</string>\n    <key>CFBundleVersion</key>\n    <string>{version}</string>\n</dict>\n</plist>\n"
        )
    }

    #[test]
    fn missing_when_no_plist() {
        assert_eq!(state_from(None, Some(&plist("2"))), DriverState::Missing);
    }

    #[test]
    fn outdated_when_lower_version() {
        assert_eq!(
            state_from(Some(&plist("1")), Some(&plist("2"))),
            DriverState::Outdated {
                installed: 1,
                bundled: 2
            }
        );
    }

    #[test]
    fn installed_when_same() {
        assert_eq!(
            state_from(Some(&plist("2")), Some(&plist("2"))),
            DriverState::Installed
        );
    }

    #[test]
    fn higher_installed_version_counts_as_installed() {
        assert_eq!(
            state_from(Some(&plist("3")), Some(&plist("2"))),
            DriverState::Installed
        );
        // Unreadable installed version: reinstall.
        assert_eq!(
            state_from(Some("<plist/>"), Some(&plist("2"))),
            DriverState::Outdated {
                installed: 0,
                bundled: 2
            }
        );
    }

    #[test]
    fn reads_the_bundled_info_plist() {
        let text = include_str!("../../../mac-driver/Info.plist");
        assert!(bundle_version(text).is_some_and(|v| v >= 1));
    }

    #[test]
    fn install_script_quotes_paths() {
        let script = applescript(Path::new(
            "/Applications/Meu \"TableX\" d'ouro.app/TableXAudio.driver",
        ))
        .unwrap();
        assert!(script.starts_with("do shell script \""), "{script}");
        assert!(
            script.ends_with("with administrator privileges"),
            "{script}"
        );
        // Shell: single-quoted, the quote closed and reopened; AppleScript:
        // `"` and `\` escaped.
        assert!(
            script.contains(r#"cp -R '/Applications/Meu \"TableX\" d'\\''ouro.app/TableXAudio.driver' '/Library/Audio/Plug-Ins/HAL/TableXAudio.driver'"#),
            "{script}"
        );
        assert!(script.contains(
            "(xattr -dr com.apple.quarantine '/Library/Audio/Plug-Ins/HAL/TableXAudio.driver' || true) && chown -R root:wheel '/Library/Audio/Plug-Ins/HAL/TableXAudio.driver'"
        ));
        assert!(script.contains(
            "launchctl kickstart -k system/com.apple.audio.coreaudiod || killall coreaudiod"
        ));
    }
}
