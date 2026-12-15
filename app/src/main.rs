//! TableX: one binary, one UI, on every OS. Each instance is a peer that can
//! share its screen and control another peer at the same time.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod bench;
mod control;
mod latency;
mod media;
mod peer;
mod permissions;
mod remote;
mod screens;
mod selftest;
mod settings;
mod summary;
mod ui;
mod update;

fn main() -> anyhow::Result<()> {
    // GUI subsystem on Windows (no console window); when started from a
    // terminal (`tablex bench`, logs) reuse that terminal for output.
    #[cfg(windows)]
    unsafe {
        let _ = windows::Win32::System::Console::AttachConsole(
            windows::Win32::System::Console::ATTACH_PARENT_PROCESS,
        );
    }
    init_logging();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("bench") {
        return bench::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("selftest") {
        return selftest::cli();
    }

    // The app stopped during a session with this Mac muted: sound back on.
    if let Some(file) = peer::mute_file() {
        tablex_audio::mute::restore_pending(&file);
    }

    let name = gethostname::gethostname().to_string_lossy().into_owned();
    let name = name.trim_end_matches(".local").to_string();
    let settings = settings::Settings::load();
    let handle = peer::spawn(
        name,
        settings.policy(),
        settings.quality,
        settings::identity()?,
    )?;
    tracing::info!(
        "listening on {}, device code {}",
        handle.listen,
        handle.code
    );

    // Development shortcuts: --connect IP[:PORT] [--control]
    if let Some(i) = args.iter().position(|a| a == "--connect") {
        let addr = args
            .get(i + 1)
            .and_then(|a| ui::parse_addr(a))
            .ok_or_else(|| anyhow::anyhow!("--connect needs an address"))?;
        if args.iter().any(|a| a == "--control") {
            handle.send(peer::Command::Control {
                addr,
                access_code: None,
                expect: None,
            });
        }
    }
    ui::run(handle, settings)
}

/// Logs to the terminal and to `tablex.log` in the data folder (overwritten
/// at each start), so a session can be diagnosed when the app was opened
/// from the Dock / Start menu.
fn init_logging() {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    use tracing_subscriber::{EnvFilter, fmt};

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    let file = settings::data_dir().and_then(|dir| {
        std::fs::create_dir_all(&dir).ok()?;
        summary::rotate_log(&dir);
        std::fs::File::create(dir.join("tablex.log")).ok()
    });
    let file_layer = file.map(|f| {
        fmt::layer()
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(f))
    });
    tracing_subscriber::registry()
        .with(filter)
        .with(fmt::layer())
        .with(file_layer)
        .init();
}
