//! `cargo app`: builds the app for this OS into `dist/`.
//! - macOS: `dist/TableX.app` and `dist/TableX-<version>.dmg` (see `scripts/bundle-macos.sh`);
//! - Windows: `dist/TableX.exe` and, with Inno Setup 6 installed,
//!   `dist/TableX-Setup-<version>.exe` (see `installer/windows/TableX.iss`).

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
    if cfg!(windows) {
        installer(&root)?;
    }
    Ok(())
}

/// Inno Setup compiler: on PATH or in its default folders.
fn iscc() -> Option<PathBuf> {
    let mut candidates = vec![PathBuf::from("iscc.exe")];
    for var in ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"] {
        if let Some(dir) = std::env::var_os(var) {
            let dir = PathBuf::from(dir);
            candidates.push(dir.join("Inno Setup 6").join("ISCC.exe"));
            candidates.push(dir.join("Programs").join("Inno Setup 6").join("ISCC.exe"));
        }
    }
    candidates
        .into_iter()
        .find(|c| Command::new(c).arg("/?").output().is_ok())
}

fn version(root: &Path) -> Result<String, String> {
    let toml = std::fs::read_to_string(root.join("Cargo.toml")).map_err(|e| e.to_string())?;
    toml.lines()
        .find_map(|l| {
            l.strip_prefix("version = \"")
                .and_then(|v| v.strip_suffix('"'))
        })
        .map(str::to_string)
        .ok_or_else(|| "versão não encontrada no Cargo.toml".into())
}

fn installer(root: &Path) -> Result<(), String> {
    let Some(iscc) = iscc() else {
        println!(
            "Instalador não gerado: instale o Inno Setup 6 (winget install JRSoftware.InnoSetup) e rode de novo."
        );
        return Ok(());
    };
    let version = version(root)?;
    run(Command::new(iscc)
        .arg("/Q")
        .arg(format!("/DAppVersion={version}"))
        .arg(format!(
            "/DSourceExe={}",
            root.join("target/release/tablex.exe").display()
        ))
        .arg(root.join("installer/windows/TableX.iss")))?;
    println!("Instalador: dist/TableX-Setup-{version}.exe");
    Ok(())
}

/// `cargo release 0.2.0`: sets the version, commits, tags `v0.2.0` and
/// pushes; GitHub Actions (release.yml) builds and publishes the release.
fn release(new: Option<String>) -> Result<(), String> {
    let root = root();
    let new = new.ok_or("uso: cargo release <versão>  (ex.: cargo release 0.2.0)")?;
    let new = new.trim_start_matches('v').to_string();
    let parts: Vec<_> = new.split('.').collect();
    if parts.len() != 3 || parts.iter().any(|p| p.parse::<u64>().is_err()) {
        return Err(format!("versão inválida: {new} (use X.Y.Z)"));
    }
    let git = |args: &[&str]| run(Command::new("git").args(args).current_dir(&root));
    let dirty = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(&root)
        .output()
        .map_err(|e| e.to_string())?;
    if !dirty.stdout.is_empty() {
        return Err("há alterações sem commit; faça o commit antes da release".into());
    }
    let old = version(&root)?;
    let path = root.join("Cargo.toml");
    let toml = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    std::fs::write(
        &path,
        toml.replacen(
            &format!("version = \"{old}\""),
            &format!("version = \"{new}\""),
            1,
        ),
    )
    .map_err(|e| e.to_string())?;
    // Refresh Cargo.lock with the new version.
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    run(Command::new(cargo)
        .args(["metadata", "--format-version", "1", "-q"])
        .stdout(std::process::Stdio::null())
        .current_dir(&root))?;
    git(&["commit", "-am", &format!("Versão {new}")])?;
    git(&["tag", &format!("v{new}")])?;
    git(&["push"])?;
    git(&["push", "origin", &format!("v{new}")])?;
    println!(
        "\nTag v{new} enviada. Acompanhe a build em https://github.com/GuilhermePeritto/TableX/actions"
    );
    Ok(())
}

fn main() -> ExitCode {
    let task = std::env::args().nth(1).unwrap_or_default();
    let result = match task.as_str() {
        "app" => app(),
        "release" => release(std::env::args().nth(2)),
        _ => Err("uso: cargo app | cargo release <versão>".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("erro: {e}");
            ExitCode::FAILURE
        }
    }
}
