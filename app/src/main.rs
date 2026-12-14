//! TableX: one binary, one UI, on every OS. Each instance is a peer that can
//! share its screen and control another peer at the same time.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod bench;
mod control;
mod media;
mod peer;
mod permissions;
mod remote;
mod settings;
mod ui;

fn main() -> anyhow::Result<()> {
    // GUI subsystem on Windows (no console window); when started from a
    // terminal (`tablex bench`, logs) reuse that terminal for output.
    #[cfg(windows)]
    unsafe {
        let _ = windows::Win32::System::Console::AttachConsole(
            windows::Win32::System::Console::ATTACH_PARENT_PROCESS,
        );
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("bench") {
        return bench::run(&args[1..]);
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
