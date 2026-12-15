//! Renders the UI offscreen to PNG files for visual review (no screen
//! permission needed). Run: `cargo test -p tablex snapshots -- --ignored`
//! Files go to `$TABLEX_SNAPSHOTS` (default: target/snapshots).

use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, vec2};
use egui_kittest::Harness;

use super::overlay::{self, ToolbarState};
use super::{App, MAIN_SIZE, Page, SHARING_SIZE, theme};
use crate::media::Snapshot;
use crate::settings::Settings;

fn out_dir() -> std::path::PathBuf {
    let dir = std::env::var_os("TABLEX_SNAPSHOTS")
        .map(Into::into)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/snapshots")
        });
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn save(harness: &mut Harness<'_, App>, name: &str) {
    harness.run_steps(4);
    let image = harness.render().expect("render");
    image.save(out_dir().join(format!("{name}.png"))).unwrap();
}

fn app_harness(size: egui::Vec2, setup: impl FnOnce(&mut App) + 'static) -> Harness<'static, App> {
    let mut setup = Some(setup);
    Harness::builder()
        .with_accessibility_check(false)
        .with_size(size)
        .with_pixels_per_point(2.0)
        .build_eframe(move |cc| {
            theme::setup(&cc.egui_ctx);
            let gfx = theme::Gfx::new(&cc.egui_ctx);
            let handle = crate::peer::spawn(
                "Mac-de-Teste".into(),
                Settings::default().policy(),
                Settings::default().quality,
                tablex_net::Identity::generate().unwrap(),
            )
            .expect("peer");
            let mut app = App::new(handle, Settings::default(), gfx);
            app.applied_size = Some(app.wanted_size());
            (setup.take().unwrap())(&mut app);
            app.applied_size = Some(app.wanted_size());
            app
        })
}

#[test]
#[ignore = "renders with the GPU; run explicitly"]
fn snapshots() {
    let mut h = app_harness(MAIN_SIZE, |_| {});
    save(&mut h, "1-main-geral");

    let mut h = app_harness(MAIN_SIZE, |app| {
        app.page = Page::Security;
        app.target = "PC-Escritorio".into();
        app.status = Some((
            true,
            "“PC-Escritorio” não foi encontrado na rede local".into(),
        ));
    });
    save(&mut h, "1b-main-seguranca");

    // Self-test result window.
    let mut h = app_harness(MAIN_SIZE, |app| {
        use crate::selftest::{Check, Report, Status};
        let shared = std::sync::Arc::new(super::SelfTestShared::default());
        let report = Report {
            header: String::new(),
            checks: vec![
                Check {
                    name: "Monitores",
                    status: Status::Ok,
                    detail: "Monitor 1: 2560x1440, escala 2.00, 60 Hz, principal".into(),
                },
                Check {
                    name: "Codificador",
                    status: Status::Aviso,
                    detail: "usando o codificador de software".into(),
                },
                Check {
                    name: "Som",
                    status: Status::Falhou,
                    detail: "nenhum dispositivo de saída".into(),
                },
            ],
        };
        let path = std::path::PathBuf::from("/Users/teste/TableX/autoteste-20261215-120000.txt");
        *shared.result.lock().unwrap() = Some((report, Ok(path)));
        app.selftest = Some(shared);
    });
    save(&mut h, "1c-autoteste");

    let mut h = app_harness(SHARING_SIZE, |app| {
        app.sharing = Some(super::SharingInfo {
            since: Instant::now() - Duration::from_secs(757),
            with: "PC-Escritorio".into(),
        });
    });
    save(&mut h, "3-sharing");

    // Viewer overlays, drawn over the artwork as a stand-in for the remote screen.
    let controls = tablex_render::ViewControls::default();
    let state = ToolbarState {
        since: Instant::now() - Duration::from_secs(757),
        stats: Snapshot {
            p50_ms: 9.2,
            p95_ms: 11.1,
            fps: 60.0,
            mbps: 12.0,
            lost: 0,
            degraded: false,
        },
        remote_name: "MacBook".into(),
        rtt: "0.40 ms".into(),
        fullscreen: false,
        pinned: true,
        keyboard: true,
        monitors: 2,
        only_one_monitor: false,
        mic: Some(false),
        degraded: false,
    };
    let degraded = ToolbarState {
        stats: Snapshot {
            p50_ms: 21.4,
            p95_ms: 38.0,
            lost: 12,
            degraded: true,
            ..state.stats
        },
        degraded: true,
        ..state.clone()
    };
    let mut remote_cursor = true;
    let mut audio = true;
    let mut gfx = None;
    let mut h = Harness::builder()
        .with_accessibility_check(false)
        .with_size(vec2(1200.0, 680.0))
        .with_pixels_per_point(2.0)
        .build_ui(move |ui| {
            if gfx.is_none() {
                theme::setup(ui.ctx());
                gfx = Some(theme::Gfx::new(ui.ctx()));
            }
            let r = ui.max_rect();
            super::widgets::art_panel(ui.painter(), r, gfx.as_ref().unwrap());
            let t = egui::Rect::from_min_size(
                pos2(r.center().x - overlay::TOOLBAR.x / 2.0, r.top()),
                overlay::TOOLBAR,
            );
            overlay::toolbar_ui(ui, t, &state, &mut remote_cursor);
            let a = egui::Rect::from_min_size(
                pos2(r.left() + 16.0, r.bottom() - overlay::AUDIO.y - 16.0),
                overlay::AUDIO,
            );
            overlay::audio_ui(ui, a, &mut audio);
            let z = egui::Rect::from_min_size(
                pos2(
                    r.right() - overlay::ZOOM.x - 16.0,
                    r.bottom() - overlay::ZOOM.y - 16.0,
                ),
                overlay::ZOOM,
            );
            overlay::zoom_ui(ui, z, &controls);
        });
    h.run_steps(4);
    h.render()
        .unwrap()
        .save(out_dir().join("2-viewer-overlay.png"))
        .unwrap();

    // Toolbar with the "Conexão instável" indicator.
    let mut remote_cursor = true;
    let mut ready = false;
    let mut h = Harness::builder()
        .with_accessibility_check(false)
        .with_size(overlay::TOOLBAR)
        .with_pixels_per_point(2.0)
        .build_ui(move |ui| {
            if !ready {
                theme::setup(ui.ctx());
                ready = true;
            }
            let r = ui.max_rect();
            overlay::toolbar_ui(ui, r, &degraded, &mut remote_cursor);
        });
    h.run_steps(4);
    h.render()
        .unwrap()
        .save(out_dir().join("2b-toolbar-instavel.png"))
        .unwrap();

    // Badge shown on the shared machine.
    let since = Instant::now() - Duration::from_secs(757);
    let mut ready = false;
    let mut h = Harness::builder()
        .with_accessibility_check(false)
        .with_size(super::floating::BADGE)
        .with_pixels_per_point(2.0)
        .build_ui(move |ui| {
            if !ready {
                theme::setup(ui.ctx());
                ready = true;
            }
            super::floating::badge_ui(ui, "DESKTOP-ESCRITORIO", since);
        });
    h.run_steps(4);
    h.render()
        .unwrap()
        .save(out_dir().join("4-sharing-badge.png"))
        .unwrap();
}
