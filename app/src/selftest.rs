//! Self-test: checks, on this computer, what the app needs to work and writes
//! a report the user can send back. Used by `tablex selftest` and by the
//! "Testar este computador" button. Each area adds a [`Probe`] to [`probes`].

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    Aviso,
    Falhou,
    Pulado,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Ok => "[OK]",
            Status::Aviso => "[AVISO]",
            Status::Falhou => "[FALHOU]",
            Status::Pulado => "[PULADO]",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Check {
    pub name: &'static str,
    pub status: Status,
    pub detail: String,
}

#[derive(Clone, Debug)]
pub struct Report {
    pub header: String,
    pub checks: Vec<Check>,
}

impl Report {
    pub fn count(&self, status: Status) -> usize {
        self.checks.iter().filter(|c| c.status == status).count()
    }

    /// Plain text: header, one line per check, then the summary line.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(self.header.trim_end());
        out.push_str("\n\n");
        for c in &self.checks {
            out.push_str(&format!("{} {} — {}\n", c.status.label(), c.name, c.detail));
        }
        out.push_str(&format!(
            "\n{} ok, {} avisos, {} falhou",
            self.count(Status::Ok),
            self.count(Status::Aviso),
            self.count(Status::Falhou)
        ));
        let skipped = self.count(Status::Pulado);
        if skipped > 0 {
            out.push_str(&format!(", {skipped} pulados"));
        }
        out.push('\n');
        out
    }

    /// Writes the report to `<data dir>/autoteste-AAAAMMDD-HHMMSS.txt` (UTC).
    pub fn save(&self) -> std::io::Result<PathBuf> {
        let dir = crate::settings::data_dir()
            .ok_or_else(|| std::io::Error::other("pasta de dados indisponível"))?;
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("autoteste-{}.txt", file_stamp()));
        std::fs::write(&path, self.to_text())?;
        Ok(path)
    }
}

/// Where the probes say what they are doing ("Pressione algumas teclas…").
pub trait Prompt: Sync {
    // Used by the probes added in later tasks.
    #[allow(dead_code)]
    fn say(&self, text: &str);
}

pub trait Probe: Send {
    fn name(&self) -> &'static str;
    fn run(&mut self, ui: &dyn Prompt) -> Check;
}

/// Every probe, in the order they run. Later tasks add theirs here.
pub fn probes() -> Vec<Box<dyn Probe>> {
    vec![Box::new(Monitors)]
}

pub fn run(prompt: &dyn Prompt, progress: impl Fn(usize, usize)) -> Report {
    run_with(probes(), prompt, progress)
}

/// `progress(done, total)` is called before the first probe and after each one.
pub fn run_with(
    mut probes: Vec<Box<dyn Probe>>,
    prompt: &dyn Prompt,
    progress: impl Fn(usize, usize),
) -> Report {
    let total = probes.len();
    let mut checks = Vec::with_capacity(total);
    progress(0, total);
    for (i, probe) in probes.iter_mut().enumerate() {
        let name = probe.name();
        // A probe that panics must not take the report (or the app) down.
        let check =
            catch_unwind(AssertUnwindSafe(|| probe.run(prompt))).unwrap_or_else(|_| Check {
                name,
                status: Status::Falhou,
                detail: "o teste travou inesperadamente".into(),
            });
        checks.push(check);
        progress(i + 1, total);
    }
    Report {
        header: header(),
        checks,
    }
}

// ----------------------------------------------------------------- monitors

/// `tablex_render::monitors()` only works on the main thread on macOS, but
/// the UI runs the probes on a worker. The main thread calls
/// [`capture_monitors`] first; the probe uses that list when present.
static MONITORS: Mutex<Option<Vec<tablex_render::Monitor>>> = Mutex::new(None);

/// Call on the main thread before [`run`].
pub fn capture_monitors() {
    *MONITORS.lock().unwrap() = Some(tablex_render::monitors());
}

struct Monitors;

impl Probe for Monitors {
    fn name(&self) -> &'static str {
        "Monitores"
    }

    fn run(&mut self, _ui: &dyn Prompt) -> Check {
        let mut list = MONITORS
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(tablex_render::monitors);
        // DDC/CI is slow and not main-thread-bound: fine on this worker.
        for m in &mut list {
            m.power = tablex_render::monitor_power(&m.id);
        }
        let (status, detail) = describe_monitors(&list);
        Check {
            name: self.name(),
            status,
            detail,
        }
    }
}

fn describe_monitors(list: &[tablex_render::Monitor]) -> (Status, String) {
    if list.is_empty() {
        return (Status::Falhou, "nenhum monitor encontrado".into());
    }
    let items: Vec<String> = list
        .iter()
        .enumerate()
        .map(|(i, m)| {
            format!(
                "Monitor {}: {}x{}, escala {:.2}, {:.0} Hz, energia {}{}",
                i + 1,
                m.width,
                m.height,
                m.scale,
                m.refresh_hz,
                m.power.label(),
                if m.primary { ", principal" } else { "" }
            )
        })
        .collect();
    (Status::Ok, items.join("; "))
}

// ------------------------------------------------------------------- header

fn header() -> String {
    format!(
        "TableX autoteste\nVersão: {}\nSistema: {}\nComputador: {}\nCPU: {}\nGPU: {}\nData: {} (UTC)",
        env!("CARGO_PKG_VERSION"),
        os_version(),
        gethostname::gethostname().to_string_lossy(),
        cpu_name(),
        gpu_name(),
        utc_stamp("-", ":", " "),
    )
}

fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !text.is_empty()).then_some(text)
}

fn os_version() -> String {
    if cfg!(target_os = "macos") {
        let v = command_output("sw_vers", &["-productVersion"]).unwrap_or_else(|| "?".into());
        format!("macOS {v}")
    } else if cfg!(target_os = "windows") {
        // "Microsoft Windows [Version 10.0.26100.1]"
        command_output("cmd", &["/C", "ver"]).unwrap_or_else(|| "Windows".into())
    } else {
        std::env::consts::OS.into()
    }
}

fn cpu_name() -> String {
    if cfg!(target_os = "macos") {
        command_output("sysctl", &["-n", "machdep.cpu.brand_string"])
    } else {
        std::env::var("PROCESSOR_IDENTIFIER").ok()
    }
    .unwrap_or_else(|| "desconhecida".into())
}

#[cfg(target_os = "windows")]
fn gpu_name() -> String {
    tablex_capture::gpu_name().unwrap_or_else(|| "desconhecida".into())
}

#[cfg(not(target_os = "windows"))]
fn gpu_name() -> String {
    match command_output("sysctl", &["-n", "hw.model"]) {
        Some(model) => format!("Apple ({model})"),
        None => "Apple".into(),
    }
}

// --------------------------------------------------------------------- time

/// Current UTC time as "AAAA-MM-DD HH:MM:SS" with the given separators.
fn utc_stamp(date_sep: &str, time_sep: &str, between: &str) -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (y, m, d, hh, mm, ss) = civil(secs);
    format!(
        "{y:04}{date_sep}{m:02}{date_sep}{d:02}{between}{hh:02}{time_sep}{mm:02}{time_sep}{ss:02}"
    )
}

fn file_stamp() -> String {
    utc_stamp("", "", "-")
}

/// Unix seconds to UTC (year, month, day, hour, minute, second).
fn civil(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400) as u32;
    // Howard Hinnant's days-to-civil algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, rem / 3600, rem % 3600 / 60, rem % 60)
}

// ---------------------------------------------------------------------- CLI

/// Terminal prompt: prints the message and waits 5 s so the person can act.
struct Terminal;

impl Prompt for Terminal {
    fn say(&self, text: &str) {
        println!("{text}");
        std::thread::sleep(std::time::Duration::from_secs(5));
    }
}

/// `tablex selftest`: runs on the main thread, prints and saves the report.
pub fn cli() -> anyhow::Result<()> {
    capture_monitors();
    let report = run(&Terminal, |done, total| {
        println!("Testando… {done}/{total}");
    });
    println!("\n{}", report.to_text());
    match report.save() {
        Ok(path) => println!("Relatório salvo em {}", path.display()),
        Err(e) => eprintln!("Não foi possível salvar o relatório: {e}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Silent;
    impl Prompt for Silent {
        fn say(&self, _: &str) {}
    }

    struct Fake(&'static str);
    impl Probe for Fake {
        fn name(&self) -> &'static str {
            self.0
        }
        fn run(&mut self, _: &dyn Prompt) -> Check {
            Check {
                name: self.0,
                status: Status::Ok,
                detail: "feito".into(),
            }
        }
    }

    struct Panics;
    impl Probe for Panics {
        fn name(&self) -> &'static str {
            "Quebrado"
        }
        fn run(&mut self, _: &dyn Prompt) -> Check {
            panic!("boom");
        }
    }

    #[test]
    fn report_text_lists_every_check() {
        let report = Report {
            header: "cabeçalho".into(),
            checks: vec![
                Check {
                    name: "Monitores",
                    status: Status::Ok,
                    detail: "2 telas".into(),
                },
                Check {
                    name: "Som",
                    status: Status::Falhou,
                    detail: "sem saída".into(),
                },
            ],
        };
        let text = report.to_text();
        assert!(text.contains("[OK] Monitores — 2 telas"), "{text}");
        assert!(text.contains("[FALHOU] Som — sem saída"), "{text}");
        assert!(
            text.trim_end().ends_with("1 ok, 0 avisos, 1 falhou"),
            "{text}"
        );
    }

    #[test]
    fn run_uses_all_probes() {
        let seen = Mutex::new(Vec::new());
        let report = run_with(
            vec![Box::new(Fake("A")), Box::new(Fake("B"))],
            &Silent,
            |done, total| seen.lock().unwrap().push((done, total)),
        );
        let names: Vec<_> = report.checks.iter().map(|c| c.name).collect();
        assert_eq!(names, ["A", "B"]);
        assert_eq!(*seen.lock().unwrap(), [(0, 2), (1, 2), (2, 2)]);
    }

    #[test]
    fn panicking_probe_becomes_a_failure() {
        let report = run_with(
            vec![Box::new(Panics), Box::new(Fake("B"))],
            &Silent,
            |_, _| {},
        );
        assert_eq!(report.checks[0].status, Status::Falhou);
        assert_eq!(report.checks[0].name, "Quebrado");
        assert_eq!(report.checks[1].status, Status::Ok);
    }

    fn monitor(primary: bool) -> tablex_render::Monitor {
        tablex_render::Monitor {
            id: "display1".into(),
            power: tablex_render::Power::On,
            rect: tablex_render::Rect {
                x: 0.0,
                y: 0.0,
                w: 1280.0,
                h: 720.0,
            },
            width: 2560,
            height: 1440,
            scale: 2.0,
            refresh_hz: 60.0,
            primary,
            native: [0, 0, 2560, 1440],
        }
    }

    #[test]
    fn describe_monitors_lists_each_and_fails_when_empty() {
        let (status, detail) = describe_monitors(&[monitor(true), monitor(false)]);
        assert_eq!(status, Status::Ok);
        assert_eq!(
            detail,
            "Monitor 1: 2560x1440, escala 2.00, 60 Hz, energia ligado, principal; Monitor 2: 2560x1440, escala 2.00, 60 Hz, energia ligado"
        );
        assert_eq!(describe_monitors(&[]).0, Status::Falhou);
    }

    #[test]
    fn civil_matches_known_dates() {
        assert_eq!(civil(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(civil(1_781_524_800 + 3661), (2026, 6, 15, 13, 1, 1));
        assert_eq!(civil(951_782_400), (2000, 2, 29, 0, 0, 0));
    }
}
