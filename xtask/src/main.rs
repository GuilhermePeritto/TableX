//! `cargo app`: builds the app for this OS into `dist/`.
//! - macOS: `dist/TableX.app` and `dist/TableX-<version>.dmg` (see `scripts/bundle-macos.sh`);
//! - Windows: `dist/TableX.exe`.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn run(cmd: &mut Command) -> Result<(), String> {
    let status = cmd.status().map_err(|e| format!("{cmd:?}: {e}"))?;
    status
        .success()
        .then_some(())
        .ok_or_else(|| format!("{cmd:?} falhou ({status})"))
}

fn app() -> Result<(), String> {
    let root = root();
    if cfg!(target_os = "macos") {
        return run(Command::new("sh")
            .arg(root.join("scripts/bundle-macos.sh"))
            .current_dir(&root));
    }
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    run(Command::new(cargo)
        .args(["build", "--release", "-p", "tablex"])
        .current_dir(&root))?;
    let exe = if cfg!(windows) {
        "tablex.exe"
    } else {
        "tablex"
    };
    let out = if cfg!(windows) {
        "TableX.exe"
    } else {
        "tablex"
    };
    std::fs::create_dir_all(root.join("dist")).map_err(|e| e.to_string())?;
    std::fs::copy(
        root.join("target/release").join(exe),
        root.join("dist").join(out),
    )
    .map_err(|e| e.to_string())?;
    println!("\nPronto: dist/{out}");
    Ok(())
}

fn main() -> ExitCode {
    let task = std::env::args().nth(1).unwrap_or_default();
    let result = match task.as_str() {
        "app" => app(),
        _ => Err("uso: cargo app".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("erro: {e}");
            ExitCode::FAILURE
        }
    }
}
