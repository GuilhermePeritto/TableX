//! Main window: sidebar navigation, settings pages, and the "access another
//! device" panel (reference image 1).

use eframe::egui::{
    self, Align2, Color32, CornerRadius, Rect, RichText, Sense, Stroke, Ui, pos2, vec2,
};
use egui_phosphor::regular as ph;

use super::widgets::{self, card_frame, option_row, section_title, toggle};
use super::{App, Dialog, Mode, Page, chrome_action, format_duration, theme};
use crate::peer::os_label;
use crate::permissions::{self, Permission};
use crate::settings::Quality;

/// The switch hotkey, as shown to the user.
pub const HOTKEY_LABEL: &str = "Ctrl + Alt + Shift + F12";
/// Turns game mode on and off during a session.
pub const GAME_HOTKEY_LABEL: &str = "Ctrl + Alt + Shift + F11";

/// Status and "Permitir" button for each OS permission TableX needs.
pub fn permission_rows(ui: &mut Ui, missing: &[Permission], requested: &mut bool) {
    if permissions::relevant().is_empty() {
        ui.label(
            RichText::new("Este sistema não exige permissões adicionais.")
                .font(theme::regular(13.5))
                .color(theme::MUTED),
        );
        return;
    }
    for &perm in permissions::relevant() {
        let icon = match perm {
            Permission::ScreenRecording => ph::MONITOR,
            Permission::Accessibility => ph::KEYBOARD,
        };
        option_row(ui, icon, perm.title(), perm.purpose(), |ui| {
            if missing.contains(&perm) {
                if widgets::secondary_button(ui, "Permitir").clicked() {
                    perm.request();
                    if perm.needs_restart() {
                        *requested = true;
                    }
                }
            } else {
                ui.label(
                    RichText::new(format!("{}  Concedida", ph::CHECK_CIRCLE))
                        .font(theme::medium(13.5))
                        .color(theme::GREEN),
                );
            }
        });
    }
    if *requested && missing.contains(&Permission::ScreenRecording) {
        option_row(
            ui,
            ph::ARROW_CLOCKWISE,
            "Reabrir o TableX",
            "Depois de ativar Gravação de Tela, o macOS só aplica a permissão ao reabrir o app.",
            |ui| {
                if widgets::secondary_button(ui, "Reabrir agora").clicked() {
                    permissions::relaunch();
                }
            },
        );
    }
}

const SIDEBAR: f32 = 250.0;
const RIGHT: f32 = 380.0;

pub fn show(app: &mut App, ui: &mut Ui, rect: Rect) {
    let sidebar = Rect::from_min_max(rect.min, pos2(rect.left() + SIDEBAR, rect.bottom()));
    let right = Rect::from_min_max(pos2(rect.right() - RIGHT, rect.top()), rect.max);
    let center = Rect::from_min_max(
        pos2(sidebar.right(), rect.top()),
        pos2(right.left(), rect.bottom()),
    );

    // Whole top strip drags the window.
    widgets::drag_area(
        ui,
        Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + 40.0)),
    );

    sidebar_ui(app, ui, sidebar);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(center.shrink2(vec2(36.0, 0.0))));
    egui::ScrollArea::vertical()
        .id_salt("page")
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .show(&mut child, |ui| {
            ui.add_space(52.0);
            match app.page {
                Page::General => general(app, ui),
                Page::Security => security(app, ui),
                Page::Notifications => notifications(app, ui),
                Page::About => about(app, ui),
            }
            ui.add_space(24.0);
        });

    // Separator + right panel.
    ui.painter().line_segment(
        [
            pos2(right.left(), rect.top() + 36.0),
            pos2(right.left(), rect.bottom() - 36.0),
        ],
        Stroke::new(1.0, theme::BORDER),
    );
    connect_panel(app, ui, right.shrink2(vec2(34.0, 0.0)));
}

fn sidebar_ui(app: &mut App, ui: &mut Ui, rect: Rect) {
    let p = ui.painter().clone();
    let radius = CornerRadius {
        nw: 14,
        sw: 14,
        ne: 0,
        se: 0,
    };
    p.add(
        egui::epaint::RectShape::filled(rect, radius, Color32::WHITE).with_texture(
            app.gfx.sidebar_v.id(),
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        ),
    );
    widgets::sidebar_waves(&p.with_clip_rect(rect), rect);

    let action = widgets::traffic_lights(ui, rect.min + vec2(20.0, 18.0));
    chrome_action(ui.ctx(), action);

    widgets::logo(&p, pos2(rect.center().x, rect.top() + 104.0), 58.0);
    p.text(
        pos2(rect.center().x, rect.top() + 160.0),
        Align2::CENTER_CENTER,
        "TableX",
        theme::semibold(21.0),
        theme::TEXT,
    );
    p.text(
        pos2(rect.center().x, rect.top() + 184.0),
        Align2::CENTER_CENTER,
        "Compartilhamento de Tela",
        theme::regular(13.0),
        theme::MUTED,
    );
    p.line_segment(
        [
            pos2(rect.left() + 24.0, rect.top() + 214.0),
            pos2(rect.right() - 24.0, rect.top() + 214.0),
        ],
        Stroke::new(1.0, theme::BORDER),
    );

    let items = [
        (Page::General, ph::GEAR_SIX, "Geral"),
        (Page::Security, ph::LOCK_SIMPLE, "Segurança"),
        (Page::Notifications, ph::BELL, "Notificações"),
        (Page::About, ph::INFO, "Sobre"),
    ];
    for (i, (page, icon, label)) in items.into_iter().enumerate() {
        let r = Rect::from_min_size(
            pos2(rect.left() + 16.0, rect.top() + 232.0 + i as f32 * 56.0),
            vec2(rect.width() - 32.0, 48.0),
        );
        let resp = ui
            .interact(r, ui.scope_id().with(("nav", i)), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let selected = app.page == page;
        if selected {
            p.rect_filled(
                r.expand(2.0),
                CornerRadius::same(13),
                theme::ACCENT.gamma_multiply(0.18),
            );
            p.add(
                egui::epaint::RectShape::filled(r, CornerRadius::same(11), Color32::WHITE)
                    .with_texture(
                        app.gfx.accent_h.id(),
                        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    ),
            );
        } else if resp.hovered() {
            p.rect_filled(r, CornerRadius::same(11), Color32::from_white_alpha(8));
        }
        let color = if selected {
            Color32::WHITE
        } else {
            theme::MUTED
        };
        p.text(
            pos2(r.left() + 26.0, r.center().y),
            Align2::CENTER_CENTER,
            icon,
            theme::icon(22.0),
            color,
        );
        p.text(
            pos2(r.left() + 54.0, r.center().y),
            Align2::LEFT_CENTER,
            label,
            theme::medium(15.0),
            if selected {
                Color32::WHITE
            } else {
                theme::TEXT
            },
        );
        if resp.clicked() {
            app.page = page;
        }
    }
}

fn page_header(ui: &mut Ui, title: &str, subtitle: &str) {
    ui.label(RichText::new(title).font(theme::semibold(28.0)));
    ui.label(
        RichText::new(subtitle)
            .font(theme::regular(15.0))
            .color(theme::MUTED),
    );
    ui.add_space(14.0);
}

/// Banner shown while this machine is being controlled but the settings are open.
fn sharing_banner(app: &mut App, ui: &mut Ui) {
    let Some(super::SharingInfo { since, with }) = &app.sharing else {
        return;
    };
    let text = format!(
        "Compartilhando com {with} · {}",
        format_duration(since.elapsed())
    );
    card_frame()
        .fill(theme::ACCENT.gamma_multiply(0.22))
        .stroke(Stroke::new(1.0, theme::ACCENT))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(ph::BROADCAST)
                        .font(theme::icon(20.0))
                        .color(theme::ACCENT_SOFT),
                );
                ui.label(RichText::new(text).font(theme::medium(14.0)));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::secondary_button(ui, "Voltar à sessão").clicked() {
                        app.show_settings_while_sharing = false;
                    }
                });
            });
        });
    ui.add_space(12.0);
}

fn general(app: &mut App, ui: &mut Ui) {
    sharing_banner(app, ui);
    page_header(
        ui,
        "Geral",
        "Configure como você compartilha e acessa seus dispositivos.",
    );
    let mut changed = false;

    // Hero: master switch.
    card_frame()
        .inner_margin(egui::Margin::symmetric(22, 20))
        .show(ui, |ui| {
            let width = ui.available_width();
            ui.allocate_ui_with_layout(
                vec2(width, 90.0),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    changed |= toggle(ui, &mut app.settings.sharing_enabled).changed();
                    ui.add_space(16.0);
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(96.0, 84.0), Sense::hover());
                        widgets::monitor_badge(
                            ui.painter(),
                            r.center(),
                            app.settings.sharing_enabled,
                        );
                        ui.add_space(14.0);
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new("Compartilhamento de Tela").font(theme::medium(17.0)),
                            );
                            let desc = if app.settings.sharing_enabled {
                                "Seu dispositivo está pronto para receber conexões remotas."
                            } else {
                                "Desativado: ninguém consegue se conectar a este dispositivo."
                            };
                            ui.add(
                                egui::Label::new(
                                    RichText::new(desc)
                                        .font(theme::regular(13.5))
                                        .color(theme::MUTED),
                                )
                                .wrap(),
                            );
                        });
                    });
                },
            );
        });

    if !permissions::relevant().is_empty() {
        let pending = app.missing_permissions.len();
        section_title(
            ui,
            "Permissões do sistema",
            Some(if pending == 0 {
                "Tudo pronto."
            } else {
                "Sem elas, o compartilhamento e o controle não funcionam."
            }),
        );
        card_frame()
            .inner_margin(egui::Margin::symmetric(18, 10))
            .show(ui, |ui| {
                permission_rows(
                    ui,
                    &app.missing_permissions,
                    &mut app.screen_permission_requested,
                );
            });
    }

    section_title(
        ui,
        "Controle remoto",
        Some(
            "Como teclado, mouse e área de transferência se comportam ao controlar outro dispositivo.",
        ),
    );
    card_frame()
        .inner_margin(egui::Margin::symmetric(18, 10))
        .show(ui, |ui| {
            option_row(
                ui,
                ph::COMMAND,
                "Trocar Ctrl e ⌘ entre Windows e Mac",
                "Ctrl+C no teclado do PC copia no Mac (e ⌘+C no Mac copia no PC).",
                |ui| {
                    changed |= toggle(ui, &mut app.settings.swap_ctrl_cmd).changed();
                },
            );
            option_row(
                ui,
                ph::CLIPBOARD_TEXT,
                "Sincronizar área de transferência",
                "Texto e imagens copiados em um dispositivo ficam disponíveis no outro.",
                |ui| {
                    changed |= toggle(ui, &mut app.settings.sync_clipboard).changed();
                },
            );
            option_row(
                ui,
                ph::ARROWS_OUT,
                "Abrir em tela cheia",
                "A tela remota ocupa todo o monitor ao conectar.",
                |ui| {
                    changed |= toggle(ui, &mut app.settings.start_fullscreen).changed();
                },
            );
            info_row(
                ui,
                ph::KEYBOARD,
                "Alternar entre este computador e o remoto",
                HOTKEY_LABEL,
            );
        });

    section_title(
        ui,
        "Telas",
        Some("Ao controlar um Mac, os monitores ligados deste computador viram telas extras dele."),
    );
    card_frame()
        .inner_margin(egui::Margin::symmetric(18, 10))
        .show(ui, |ui| {
            use tablex_proto::Side;
            let label = |s: Side| match s {
                Side::Left => "À esquerda do Mac",
                Side::Right => "À direita do Mac",
                Side::Above => "Acima do Mac",
            };
            // A number fixed with "Usar só este monitor" in the session bar.
            let fixed = app
                .settings
                .monitor_choice
                .get(&app.local_fingerprint)
                .map(Vec::len);
            option_row(
                ui,
                ph::MONITOR,
                "Quantidade de telas extras",
                "Automática: acompanha os monitores ligados, mesmo durante a sessão.",
                |ui| {
                    let fixed_label = fixed.map(|n| format!("Fixa em {n}"));
                    let current = fixed_label.as_deref().unwrap_or("Automática");
                    egui::ComboBox::from_id_salt("extend_count")
                        .selected_text(RichText::new(current).font(theme::medium(14.0)))
                        .width(150.0)
                        .show_ui(ui, |ui| {
                            if ui.selectable_label(fixed.is_none(), "Automática").clicked()
                                && fixed.is_some()
                            {
                                app.settings.monitor_choice.remove(&app.local_fingerprint);
                                changed = true;
                            }
                            if let Some(label) = &fixed_label {
                                let _ = ui.selectable_label(true, label);
                            }
                        });
                },
            );
            option_row(
                ui,
                ph::ARROWS_LEFT_RIGHT,
                "Posição das telas extras",
                "O mouse passa da tela do Mac para as telas extras por esse lado.",
                |ui| {
                    let side = app.settings.extend_side;
                    egui::ComboBox::from_id_salt("extend_side")
                        .selected_text(RichText::new(label(side)).font(theme::medium(14.0)))
                        .width(150.0)
                        .show_ui(ui, |ui| {
                            for option in [Side::Left, Side::Right, Side::Above] {
                                changed |= ui
                                    .selectable_value(
                                        &mut app.settings.extend_side,
                                        option,
                                        label(option),
                                    )
                                    .changed();
                            }
                        });
                },
            );
        });

    section_title(
        ui,
        "Opções de compartilhamento",
        Some("Valem para quem tenta acessar este dispositivo."),
    );
    card_frame()
        .inner_margin(egui::Margin::symmetric(18, 10))
        .show(ui, |ui| {
            ui.add_enabled_ui(app.settings.sharing_enabled, |ui| {
                option_row(
                    ui,
                    ph::MONITOR_PLAY,
                    "Permitir acesso remoto",
                    "Permite que outros dispositivos controlem esta máquina.",
                    |ui| {
                        changed |= toggle(ui, &mut app.settings.allow_control).changed();
                    },
                );
                option_row(
                    ui,
                    ph::SHIELD_CHECK,
                    "Exigir autenticação",
                    "Solicitar confirmação antes de permitir o acesso.",
                    |ui| {
                        changed |= toggle(ui, &mut app.settings.require_confirmation).changed();
                    },
                );
                let has_code = app.settings.access_code.is_some();
                let desc = if has_code {
                    "Código definido. Será pedido a quem se conectar."
                } else {
                    "Adicione um código para maior segurança."
                };
                option_row(ui, ph::KEY, "Código de acesso (opcional)", desc, |ui| {
                    let label = if has_code {
                        "Alterar código"
                    } else {
                        "Definir código"
                    };
                    if widgets::secondary_button(ui, label).clicked() {
                        let code = app.settings.access_code.clone().unwrap_or_default();
                        app.dialog = Some(Dialog::SetCode { code });
                    }
                });
            });
        });

    section_title(
        ui,
        "Qualidade da conexão",
        Some("Resolução e banda do vídeo que este dispositivo envia."),
    );
    card_frame()
        .inner_margin(egui::Margin::symmetric(18, 10))
        .show(ui, |ui| {
            let q = app.settings.quality;
            option_row(ui, ph::GAUGE, q.label(), q.description(), |ui| {
                egui::ComboBox::from_id_salt("quality")
                    .selected_text(RichText::new(q.label()).font(theme::medium(14.0)))
                    .width(130.0)
                    .show_ui(ui, |ui| {
                        for option in Quality::ALL {
                            changed |= ui
                                .selectable_value(&mut app.settings.quality, option, option.label())
                                .changed();
                        }
                    });
            });
        });

    if changed {
        app.settings_changed();
    }
}

fn info_row(ui: &mut Ui, icon: &str, title: &str, value: &str) {
    option_row(ui, icon, title, value, |_| {});
}

fn security(app: &mut App, ui: &mut Ui) {
    page_header(
        ui,
        "Segurança",
        "Identidade deste dispositivo e proteção das conexões.",
    );
    card_frame().show(ui, |ui| {
        // The code is long (80 bits): it goes in the text, the button copies it.
        let code = app.peer.code.clone();
        option_row(
            ui,
            ph::FINGERPRINT,
            &format!("Código deste dispositivo: {code}"),
            "Confira este código ao conectar de outra máquina.",
            |ui| {
                if widgets::secondary_button(ui, "Copiar").clicked() {
                    ui.ctx().copy_text(code.clone());
                }
            },
        );
        info_row(
            ui,
            ph::LOCK_SIMPLE,
            "Conexão criptografada",
            "QUIC com TLS 1.3 e certificados próprios em cada dispositivo.",
        );
    });
    section_title(ui, "Acesso", None);
    let mut changed = false;
    card_frame().show(ui, |ui| {
        option_row(
            ui,
            ph::SHIELD_CHECK,
            "Exigir autenticação",
            "Solicitar confirmação antes de permitir o acesso.",
            |ui| {
                changed |= toggle(ui, &mut app.settings.require_confirmation).changed();
            },
        );
        let has_code = app.settings.access_code.is_some();
        option_row(
            ui,
            ph::KEY,
            "Código de acesso",
            if has_code { "Definido" } else { "Nenhum" },
            |ui| {
                if has_code && widgets::secondary_button(ui, "Remover").clicked() {
                    app.settings.access_code = None;
                    changed = true;
                }
                if widgets::secondary_button(ui, if has_code { "Alterar" } else { "Definir" })
                    .clicked()
                {
                    app.dialog = Some(Dialog::SetCode {
                        code: app.settings.access_code.clone().unwrap_or_default(),
                    });
                }
            },
        );
    });
    if changed {
        app.settings_changed();
    }
}

fn notifications(app: &mut App, ui: &mut Ui) {
    page_header(
        ui,
        "Notificações",
        "Escolha quando o TableX deve chamar sua atenção.",
    );
    let mut changed = false;
    card_frame().show(ui, |ui| {
        option_row(
            ui,
            ph::BELL,
            "Pedidos de acesso",
            "Traz a janela para frente quando alguém pede acesso.",
            |ui| {
                changed |= toggle(ui, &mut app.settings.notify_requests).changed();
            },
        );
        option_row(
            ui,
            ph::CLOCK,
            "Fim de sessão",
            "Avisa quando uma sessão remota termina.",
            |ui| {
                changed |= toggle(ui, &mut app.settings.notify_session_end).changed();
            },
        );
    });
    if changed {
        app.settings.save();
    }
}

fn about(app: &mut App, ui: &mut Ui) {
    page_header(ui, "Sobre", "TableX — KVM por rede entre Windows e macOS.");
    let ip = app.peer.lan_ip.map_or("?".to_string(), |ip| ip.to_string());
    card_frame().show(ui, |ui| {
        info_row(
            ui,
            ph::DESKTOP,
            &app.peer.name,
            &format!(
                "{} · {}:{}",
                os_label(app.peer.os),
                ip,
                app.peer.listen.port()
            ),
        );
        info_row(
            ui,
            ph::INFO,
            "Versão",
            &format!(
                "{} · protocolo {}",
                env!("CARGO_PKG_VERSION"),
                tablex_proto::PROTOCOL_VERSION
            ),
        );
        info_row(
            ui,
            ph::GAUGE,
            "Meta de latência",
            "Menos de 16 ms entre a captura e a imagem na tela.",
        );
    });
    section_title(ui, "Atualizações", None);
    let mut changed = false;
    card_frame().show(ui, |ui| {
        update_row(app, ui);
        option_row(
            ui,
            ph::CLOCK,
            "Procurar automaticamente",
            "Verifica as releases do GitHub ao abrir e a cada 6 horas.",
            |ui| {
                changed |= toggle(ui, &mut app.settings.check_updates).changed();
            },
        );
    });
    if changed {
        app.settings.save();
    }
    section_title(ui, "Diagnóstico", None);
    card_frame().show(ui, |ui| {
        let in_session = !matches!(app.mode, Mode::Idle) || app.sharing.is_some();
        let ctx = ui.ctx().clone();
        option_row(
            ui,
            ph::STETHOSCOPE,
            "Testar este computador",
            if in_session {
                "Encerre a sessão para testar."
            } else {
                "Verifica tela, teclado, som e codificador e gera um relatório."
            },
            |ui| {
                if !in_session && widgets::secondary_button(ui, "Testar").clicked() {
                    app.start_selftest(&ctx);
                }
            },
        );
    });
    section_title(ui, "Licenças", None);
    card_frame().show(ui, |ui| {
        info_row(ui, ph::TEXT_AA, "Inter", "SIL Open Font License 1.1");
        info_row(ui, ph::SHAPES, "Phosphor Icons", "MIT");
    });
}

fn update_row(app: &mut App, ui: &mut Ui) {
    use crate::update::State;
    let state = app.updater.state();
    let in_session = !matches!(app.mode, Mode::Idle) || app.sharing.is_some();
    let (title, desc) = match &state {
        State::Unavailable => (
            "Atualizações desligadas".to_string(),
            "Esta é uma build de desenvolvimento.".to_string(),
        ),
        State::Idle => ("Versão atual".into(), "Ainda não verificado.".into()),
        State::Checking => ("Procurando…".into(), "Consultando as releases.".into()),
        State::UpToDate => (
            "Você está na versão mais recente".into(),
            format!("TableX {}", env!("CARGO_PKG_VERSION")),
        ),
        State::Available(r) => (
            format!("TableX {} disponível", r.version),
            first_line(&r.notes)
                .unwrap_or("Nova versão publicada.")
                .to_string(),
        ),
        State::Downloading { version, percent } => {
            (format!("Baixando {version}…"), format!("{percent}%"))
        }
        State::Ready(r) => (
            format!("TableX {} pronto para instalar", r.version),
            if in_session {
                "Encerre a sessão atual para instalar.".into()
            } else {
                "O TableX fecha e reabre já atualizado.".into()
            },
        ),
        State::Failed(e) => ("Falha na atualização".into(), e.clone()),
        State::TryLater => (
            "Versão atual".into(),
            "O GitHub limitou as consultas; tente mais tarde".into(),
        ),
    };
    let ctx = ui.ctx().clone();
    option_row(ui, ph::ARROWS_CLOCKWISE, &title, &desc, |ui| match &state {
        State::Available(_) => {
            if widgets::secondary_button(ui, "Baixar").clicked() {
                app.updater.download();
            }
        }
        State::Ready(_) => {
            if !in_session && widgets::secondary_button(ui, "Reiniciar e atualizar").clicked() {
                app.install_update(&ctx);
            }
        }
        State::Idle | State::UpToDate | State::Failed(_) | State::TryLater => {
            if widgets::secondary_button(ui, "Procurar").clicked() {
                app.updater.check();
            }
        }
        State::Unavailable => {
            if widgets::secondary_button(ui, "Releases").clicked() {
                ctx.open_url(egui::OpenUrl::new_tab(crate::update::RELEASES_URL));
            }
        }
        State::Checking | State::Downloading { .. } => {
            ui.spinner();
        }
    });
}

fn first_line(notes: &str) -> Option<&str> {
    notes
        .lines()
        .map(|l| l.trim().trim_start_matches(['-', '*', '#']).trim())
        .find(|l| !l.is_empty())
}

fn connect_panel(app: &mut App, ui: &mut Ui, rect: Rect) {
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    let ui = &mut child;
    ui.add_space(52.0);
    let (art, _) = ui.allocate_exact_size(vec2(ui.available_width(), 150.0), Sense::hover());
    widgets::devices_illustration(ui.painter(), art, &app.gfx);
    ui.add_space(14.0);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new("Acessar outro dispositivo").font(theme::semibold(20.0)));
        ui.add(
            egui::Label::new(
                RichText::new("Conecte-se facilmente a outro dispositivo com segurança e rapidez.")
                    .font(theme::regular(14.5))
                    .color(theme::MUTED),
            )
            .halign(egui::Align::Center)
            .wrap(),
        );
    });
    ui.add_space(18.0);

    let busy = matches!(app.mode, Mode::Connecting | Mode::Controlling { .. });
    let input = widgets::text_input(
        ui,
        ph::MONITOR,
        &mut app.target,
        "Nome, código ou IP do dispositivo",
        52.0,
    );
    let enter = input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    ui.add_space(12.0);
    let width = ui.available_width();
    match app.mode {
        Mode::Controlling { .. } => {
            if widgets::primary_button(ui, &app.gfx, ph::STOP, "Encerrar sessão", width, 52.0)
                .clicked()
            {
                app.end_control();
            }
        }
        Mode::Connecting => {
            if widgets::primary_button(ui, &app.gfx, ph::X, "Cancelar conexão", width, 52.0)
                .clicked()
            {
                app.cancel_connect();
            }
        }
        _ => {
            if (widgets::primary_button(ui, &app.gfx, ph::PLAY, "Conectar", width, 52.0).clicked()
                || enter)
                && !busy
            {
                app.connect();
            }
        }
    }

    if let Some((is_err, msg)) = &app.status {
        ui.add_space(8.0);
        let color = if *is_err {
            theme::RED_HOVER
        } else {
            theme::MUTED
        };
        ui.vertical_centered(|ui| {
            ui.add(
                egui::Label::new(RichText::new(msg).font(theme::regular(13.0)).color(color))
                    .halign(egui::Align::Center)
                    .wrap(),
            );
        });
    }

    ui.add_space(10.0);
    widgets::divider_text(ui, "ou");
    ui.add_space(10.0);

    // Devices found on the LAN (replaces the QR code of the mock-up: desktops
    // rarely have cameras, and LAN discovery needs no extra step).
    let peers = app
        .peer
        .discovery
        .as_ref()
        .map(|d| d.peers())
        .unwrap_or_default();
    let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 56.0), Sense::click());
    let p = ui.painter();
    p.rect_filled(
        row,
        CornerRadius::same(12),
        if resp.hovered() {
            theme::CARD_HOVER
        } else {
            theme::CARD
        },
    );
    p.rect_stroke(
        row,
        CornerRadius::same(12),
        Stroke::new(1.0, theme::BORDER),
        egui::StrokeKind::Inside,
    );
    p.text(
        pos2(row.left() + 30.0, row.center().y),
        Align2::CENTER_CENTER,
        ph::WIFI_HIGH,
        theme::icon(24.0),
        theme::TEXT,
    );
    let label = match peers.len() {
        0 => "Buscando dispositivos…".to_string(),
        1 => "1 dispositivo na rede".to_string(),
        n => format!("{n} dispositivos na rede"),
    };
    p.text(
        pos2(row.left() + 62.0, row.center().y),
        Align2::LEFT_CENTER,
        label,
        theme::medium(14.5),
        theme::TEXT,
    );
    let chevron = if app.show_devices {
        ph::CARET_DOWN
    } else {
        ph::CARET_RIGHT
    };
    p.text(
        pos2(row.right() - 26.0, row.center().y),
        Align2::CENTER_CENTER,
        chevron,
        theme::icon(18.0),
        theme::MUTED,
    );
    if resp
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
    {
        app.show_devices = !app.show_devices;
    }

    if app.show_devices && !peers.is_empty() {
        ui.add_space(6.0);
        egui::ScrollArea::vertical()
            .id_salt("devices")
            .max_height(ui.available_height() - 16.0)
            .show(ui, |ui| {
                for d in peers {
                    let (r, resp) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::click());
                    let p = ui.painter();
                    if resp.hovered() {
                        p.rect_filled(r, CornerRadius::same(10), theme::CARD_HOVER);
                    }
                    let icon = if d.os == "macOS" {
                        ph::LAPTOP
                    } else {
                        ph::DESKTOP
                    };
                    p.text(
                        pos2(r.left() + 30.0, r.center().y),
                        Align2::CENTER_CENTER,
                        icon,
                        theme::icon(20.0),
                        theme::ACCENT_SOFT,
                    );
                    p.text(
                        pos2(r.left() + 62.0, r.center().y - 8.0),
                        Align2::LEFT_CENTER,
                        &d.name,
                        theme::medium(14.0),
                        theme::TEXT,
                    );
                    p.text(
                        pos2(r.left() + 62.0, r.center().y + 9.0),
                        Align2::LEFT_CENTER,
                        format!("{} · {}", d.os, d.code),
                        theme::regular(12.0),
                        theme::MUTED,
                    );
                    p.text(
                        pos2(r.right() - 26.0, r.center().y),
                        Align2::CENTER_CENTER,
                        ph::PLAY,
                        theme::icon(16.0),
                        theme::MUTED,
                    );
                    if resp
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                        && !busy
                    {
                        app.target = d.name.clone();
                        app.connect();
                    }
                }
            });
    }
}

/// Progress while the self-test runs, then its lines with "Copiar" and
/// "Abrir pasta".
pub fn selftest_window(app: &mut App, ctx: &egui::Context) {
    use crate::selftest::Status;
    let Some(shared) = app.selftest.clone() else {
        return;
    };
    let result = shared.result.lock().unwrap().clone();
    let mut close = false;
    let frame = card_frame()
        .inner_margin(egui::Margin::same(24))
        .fill(theme::CARD);
    egui::Modal::new(egui::Id::unique("tablex-selftest"))
        .frame(frame)
        .backdrop_color(Color32::from_black_alpha(140))
        .show(ctx, |ui| {
            ui.set_width(460.0);
            ui.label(egui::RichText::new("Testar este computador").font(theme::semibold(20.0)));
            ui.add_space(8.0);
            let Some((report, saved)) = result else {
                let (done, total) = *shared.progress.lock().unwrap();
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!("Testando… {done}/{total}"));
                });
                let message = shared.message.lock().unwrap().clone();
                if !message.is_empty() {
                    ui.label(egui::RichText::new(message).color(theme::MUTED));
                }
                return;
            };
            for c in &report.checks {
                let (label, color) = match c.status {
                    Status::Ok => ("OK", theme::ACCENT_SOFT),
                    Status::Aviso => ("AVISO", Color32::from_rgb(230, 180, 60)),
                    Status::Falhou => ("FALHOU", theme::RED_HOVER),
                    Status::Pulado => ("PULADO", theme::MUTED),
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new(label)
                            .font(theme::semibold(13.0))
                            .color(color),
                    );
                    ui.label(egui::RichText::new(c.name).font(theme::semibold(14.0)));
                });
                ui.label(egui::RichText::new(&c.detail).color(theme::MUTED));
                ui.add_space(6.0);
            }
            match &saved {
                Ok(path) => ui.label(
                    egui::RichText::new(format!("Salvo em {}", path.display())).color(theme::MUTED),
                ),
                Err(e) => ui.label(
                    egui::RichText::new(format!("Não foi possível salvar: {e}"))
                        .color(theme::RED_HOVER),
                ),
            };
            let offer_install = crate::selftest::bundled_driver().is_some()
                && report
                    .checks
                    .iter()
                    .any(crate::selftest::offers_driver_install);
            let install = shared.install.lock().unwrap().clone();
            match &install {
                Some(None) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Instalando o microfone TableX… (digite a senha do Mac)");
                    });
                }
                Some(Some(Ok(()))) => {
                    ui.label(
                        egui::RichText::new(
                            "Microfone TableX instalado. Teste de novo para conferir.",
                        )
                        .color(theme::ACCENT_SOFT),
                    );
                }
                Some(Some(Err(e))) => {
                    ui.label(
                        egui::RichText::new(format!("Não foi possível instalar: {e}"))
                            .color(theme::RED_HOVER),
                    );
                }
                None => {}
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if offer_install
                    && !matches!(install, Some(None) | Some(Some(Ok(()))))
                    && widgets::secondary_button(ui, "Instalar").clicked()
                {
                    shared.install_driver(ui.ctx());
                }
                if widgets::secondary_button(ui, "Copiar").clicked() {
                    ui.ctx().copy_text(report.to_text());
                }
                if let Ok(path) = &saved {
                    if widgets::secondary_button(ui, "Abrir pasta").clicked() {
                        open_folder(path.parent().unwrap_or(path));
                    }
                }
                if widgets::secondary_button(ui, "Fechar").clicked() {
                    close = true;
                }
            });
        });
    if close {
        app.selftest = None;
    }
}

fn open_folder(dir: &std::path::Path) {
    let program = if cfg!(target_os = "windows") {
        "explorer"
    } else {
        "open"
    };
    let _ = std::process::Command::new(program).arg(dir).spawn();
}
