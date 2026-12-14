//! OS permissions TableX needs, with helpers to request them.
//!
//! macOS:
//! - Screen Recording: to share this screen (asked when sharing starts;
//!   granting it takes effect after reopening the app).
//! - Accessibility: to inject the remote's keyboard/mouse and to grab the
//!   local keyboard while controlling another machine.
//!
//! Windows needs neither.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    ScreenRecording,
    Accessibility,
}

impl Permission {
    pub const ALL: [Permission; 2] = [Permission::ScreenRecording, Permission::Accessibility];

    pub fn title(self) -> &'static str {
        match self {
            Permission::ScreenRecording => "Gravação de Tela",
            Permission::Accessibility => "Acessibilidade",
        }
    }

    pub fn purpose(self) -> &'static str {
        match self {
            Permission::ScreenRecording => "Necessária para que outro dispositivo veja esta tela.",
            Permission::Accessibility => {
                "Necessária para usar teclado e mouse remotos e para controlar outro dispositivo."
            }
        }
    }

    /// Takes effect only after the app is reopened.
    pub fn needs_restart(self) -> bool {
        matches!(self, Permission::ScreenRecording)
    }

    pub fn granted(self) -> bool {
        #[cfg(target_os = "macos")]
        return match self {
            Permission::ScreenRecording => unsafe { CGPreflightScreenCaptureAccess() },
            Permission::Accessibility => tablex_input::has_permission(),
        };
        #[allow(unreachable_code)]
        true
    }

    /// Shows the system prompt (first time) and opens the right pane of
    /// System Settings, where the user flips the switch for TableX.
    pub fn request(self) {
        #[cfg(target_os = "macos")]
        {
            match self {
                Permission::ScreenRecording => unsafe {
                    CGRequestScreenCaptureAccess();
                },
                Permission::Accessibility => {
                    tablex_input::request_permission();
                }
            }
            let pane = match self {
                Permission::ScreenRecording => "Privacy_ScreenCapture",
                Permission::Accessibility => "Privacy_Accessibility",
            };
            let _ = std::process::Command::new("open")
                .arg(format!(
                    "x-apple.systempreferences:com.apple.preference.security?{pane}"
                ))
                .spawn();
        }
    }
}

/// Permissions this OS asks for at all.
pub fn relevant() -> &'static [Permission] {
    if cfg!(target_os = "macos") {
        &Permission::ALL
    } else {
        &[]
    }
}

pub fn missing() -> Vec<Permission> {
    relevant()
        .iter()
        .copied()
        .filter(|p| !p.granted())
        .collect()
}

/// Starts a fresh copy of the app and quits this one (macOS applies a new
/// Screen Recording permission only to newly started processes).
pub fn relaunch() {
    if let Ok(exe) = std::env::current_exe() {
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        // Started after a short delay, once this process has released the
        // network port.
        let started = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("sleep 0.7; exec \"$0\" \"$@\"")
            .arg(exe)
            .args(args)
            .spawn();
        if started.is_ok() {
            std::process::exit(0);
        }
    }
}

#[cfg(target_os = "macos")]
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}
