//! Everything on screen: the home screen, the connection request, and a session's
//! toolbar and picture.

use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{
    Align, Align2, Color32, CornerRadius, Frame, Key, Layout, Margin, Modal, RichText, Stroke, Ui,
    Vec2,
};
use opendesk_session::chat::{Author, Chat, MAX_CHAT_CHARS};
use opendesk_session::files::{Batch, Direction, FileTransfers, Transfer, TransferState};
use opendesk_transport::session_code::format_id;

use crate::client_service::{ClientPhase, ClientShared};
use crate::config::Config;
use crate::desktop;
use crate::firewall::{Firewall, FirewallStatus};
use crate::host_service::{ControlState, Decision, HostPhase, HostShared, DECISION_TIMEOUT};
use crate::recent::{self, RecentEntry};
use crate::{Form, Session, UiAction};

pub const BACKGROUND: Color32 = Color32::from_rgb(15, 19, 25);
pub const CARD: Color32 = Color32::from_rgb(26, 32, 42);
pub const CARD_EDGE: Color32 = Color32::from_rgb(44, 53, 67);
const FIELD: Color32 = Color32::from_rgb(17, 22, 29);
pub const ACCENT: Color32 = Color32::from_rgb(59, 130, 246);
const DANGER: Color32 = Color32::from_rgb(220, 53, 69);
/// `DANGER` is for fills. This one stays readable as text on a dark menu.
const DANGER_TEXT: Color32 = Color32::from_rgb(248, 113, 113);
const SUCCESS: Color32 = Color32::from_rgb(52, 180, 110);
pub const WARNING: Color32 = Color32::from_rgb(240, 180, 70);
pub const TEXT: Color32 = Color32::from_rgb(232, 236, 242);
pub const MUTED: Color32 = Color32::from_rgb(148, 160, 178);
pub const CLEAR_COLOR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
const RECENT_PANEL_HEIGHT: f32 = 178.0;
const CHAT_PANEL_WIDTH: f32 = 300.0;
const FILE_LIST_MAX_HEIGHT: f32 = 150.0;
const FILE_ROW_HEIGHT: f32 = 48.0;
const FILE_BAR_REDRAW: std::time::Duration = std::time::Duration::from_millis(200);
const FILE_PROGRESS_WIDTH: f32 = 220.0;
const CHAT_INPUT_MAX_HEIGHT: f32 = 120.0;
/// The other person's messages. Your own use the accent colour.
const BUBBLE: Color32 = Color32::from_rgb(52, 62, 78);
const SCROLLBAR_ROOM: f32 = 12.0;

pub fn apply_theme(context: &egui::Context) {
    context.set_visuals(egui::Visuals::dark());
    context.all_styles_mut(|style| {
        style.spacing.item_spacing = Vec2::new(8.0, 8.0);
        style.spacing.button_padding = Vec2::new(14.0, 7.0);
        style.spacing.interact_size.y = 34.0;
        let visuals = &mut style.visuals;
        visuals.panel_fill = BACKGROUND;
        visuals.window_fill = CARD;
        visuals.extreme_bg_color = FIELD;
        visuals.override_text_color = Some(TEXT);
        visuals.selection.bg_fill = ACCENT;
        visuals.selection.stroke = Stroke::new(1.0, ACCENT);
        for widget in [
            &mut visuals.widgets.inactive,
            &mut visuals.widgets.hovered,
            &mut visuals.widgets.active,
        ] {
            widget.corner_radius = CornerRadius::same(6);
        }
        visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(45, 54, 68);
        visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(58, 69, 86);
        visuals.widgets.active.weak_bg_fill = Color32::from_rgb(70, 83, 103);
    });
}

fn card(ui: &mut Ui, contents: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, CARD_EDGE))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(22))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_min_height(ui.available_height());
            contents(ui);
        });
}

fn primary_button(ui: &mut Ui, text: &str, enabled: bool, color: Color32) -> bool {
    let button = egui::Button::new(RichText::new(text).strong().color(Color32::WHITE))
        .fill(if enabled { color } else { CARD_EDGE })
        .corner_radius(CornerRadius::same(6))
        .min_size(Vec2::new(0.0, 40.0));
    ui.add_enabled(enabled, button).clicked()
}

/// A labelled value someone reads out, with a button to copy it.
fn code_row(ui: &mut Ui, label: &str, shown: &str, copied: &str) {
    ui.label(RichText::new(label).color(MUTED).size(13.0));
    ui.horizontal(|ui| {
        ui.label(RichText::new(shown).monospace().size(28.0).strong());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Copy").clicked() {
                ui.ctx().copy_text(copied.to_string());
            }
        });
    });
}

/// The background parts of the app that the interface shows and controls.
pub struct Services<'a> {
    pub host: Option<&'a HostShared>,
    pub firewall: &'a Arc<Firewall>,
    pub client: &'a Arc<ClientShared>,
}

pub fn draw(
    ui: &mut Ui,
    config: Result<&Config, &String>,
    services: &Services<'_>,
    session: Option<&mut Session>,
    form: &mut Form,
    fullscreen: bool,
) -> Option<UiAction> {
    let Services {
        host,
        firewall,
        client,
    } = *services;
    let config = match config {
        Ok(config) => config,
        Err(message) => {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.centered_and_justified(|ui| ui.label(RichText::new(message).size(16.0)));
            });
            return None;
        }
    };

    if let Some(host) = host {
        draw_request(ui.ctx(), host, form);
    }
    if let Some(session) = session {
        return draw_session(ui, session, fullscreen);
    }
    draw_home(ui, config, host, firewall, client, form);
    None
}

fn draw_home(
    ui: &mut Ui,
    config: &Config,
    host: Option<&HostShared>,
    firewall: &Arc<Firewall>,
    client: &Arc<ClientShared>,
    form: &mut Form,
) {
    if let Some(host) = host {
        draw_sharing_banner(ui, host);
    }
    // While sharing, the conversation is what this window is for.
    let chat = host.and_then(HostShared::chat);
    if chat.is_none() {
        form.chat_draft.clear();
    }
    if let (Some(chat), Some(host)) = (chat, host) {
        let name = host.sharing_with().unwrap_or_default();
        let files = host.files();
        if let Some(files) = &files {
            draw_files(ui, files, &name, false);
        }
        egui::CentralPanel::default()
            .frame(Frame::new().fill(BACKGROUND).inner_margin(Margin::same(24)))
            .show(ui, |ui| {
                card(ui, |ui| {
                    if let Some(files) = &files {
                        ui.horizontal(|ui| {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.button("Send files").clicked() {
                                    desktop::choose_and_send(files.clone());
                                }
                                ui.label(
                                    RichText::new("or drag files onto this window")
                                        .color(MUTED)
                                        .size(12.0),
                                );
                            });
                        });
                    }
                    let focused = ui.input(|i| i.focused);
                    draw_chat(ui, &chat, &name, &mut form.chat_draft, false, focused);
                });
            });
        return;
    }
    draw_recent_panel(ui, client, form);
    egui::CentralPanel::default()
        .frame(Frame::new().fill(BACKGROUND).inner_margin(Margin::same(24)))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("OpenDesk").size(26.0).strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(&config.computer_name).color(MUTED));
                });
            });
            ui.add_space(14.0);
            let height = (ui.available_height() - 34.0).max(280.0);
            ui.columns(2, |columns| {
                columns[0].set_height(height);
                columns[1].set_height(height);
                card(&mut columns[0], |ui| {
                    draw_this_computer(ui, config, host, firewall)
                });
                card(&mut columns[1], |ui| draw_connect(ui, config, client, form));
            });
            ui.add_space(8.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new(
                        "Both computers need OpenDesk open and must be on the same network.",
                    )
                    .color(MUTED)
                    .size(13.0),
                );
            });
        });
}

fn draw_this_computer(
    ui: &mut Ui,
    config: &Config,
    host: Option<&HostShared>,
    firewall: &Arc<Firewall>,
) {
    ui.label(RichText::new("This computer").size(18.0).strong());
    ui.label(
        RichText::new("Give these to the person who will connect to you.")
            .color(MUTED)
            .size(13.0),
    );
    ui.add_space(14.0);
    code_row(ui, "ID", &format_id(&config.id), &config.id);
    ui.add_space(10.0);

    let Some(host) = host else {
        return;
    };
    // Not on show during a session, when this very screen is being shared.
    if matches!(*host.phase.lock().unwrap(), HostPhase::Sharing { .. }) {
        ui.label(RichText::new("Passcode").color(MUTED).size(13.0));
        ui.label(
            RichText::new("Hidden while sharing. You'll get a new one afterwards.").color(MUTED),
        );
        return;
    }
    let passcode = host.passcode.lock().unwrap().clone();
    code_row(ui, "Passcode", &passcode, &passcode);
    ui.add_space(4.0);
    ui.with_layout(Layout::top_down(Align::Min), |ui| {
        if ui.button("Get a new passcode").clicked() {
            host.new_passcode();
        }
        ui.label(
            RichText::new(
                "It changes after every session. You'll be asked before anyone connects.",
            )
            .color(MUTED)
            .size(12.0),
        );
    });

    draw_firewall_notice(ui, firewall);
    if let Some(problem) = host.problem.lock().unwrap().as_ref() {
        ui.add_space(8.0);
        ui.colored_label(
            DANGER,
            format!("Others can't connect to this computer: {problem}"),
        );
    }
    let notice = host.notice.lock().unwrap().clone();
    if let Some(notice) = notice {
        ui.add_space(8.0);
        ui.colored_label(WARNING, RichText::new(notice).size(13.0));
    }
}

/// Shown when Windows Firewall would stop others reaching this computer.
fn draw_firewall_notice(ui: &mut Ui, firewall: &Arc<Firewall>) {
    let status = firewall.status();
    if status == FirewallStatus::Allowed {
        return;
    }
    ui.add_space(8.0);
    ui.with_layout(Layout::top_down(Align::Min), |ui| match status {
        FirewallStatus::Waiting => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.colored_label(
                    WARNING,
                    RichText::new("Answer the Windows prompt…").size(13.0),
                );
            });
        }
        _ => {
            let message = if status == FirewallStatus::NotGranted {
                "Windows didn't give permission, so others still can't connect to this computer."
            } else {
                "Windows Firewall stops others connecting to this computer."
            };
            ui.colored_label(WARNING, RichText::new(message).size(13.0));
            if ui.button("Allow through firewall").clicked() {
                firewall.request_permission();
            }
        }
    });
}

fn draw_connect(ui: &mut Ui, config: &Config, client: &Arc<ClientShared>, form: &mut Form) {
    ui.label(
        RichText::new("Connect to another computer")
            .size(18.0)
            .strong(),
    );
    ui.label(
        RichText::new("Enter the ID and passcode shown on the other computer.")
            .color(MUTED)
            .size(13.0),
    );
    ui.add_space(14.0);

    let idle = client.is_idle_or_failed();
    let mut submitted = false;
    ui.add_enabled_ui(idle, |ui| {
        ui.label(RichText::new("ID").color(MUTED).size(13.0));
        let id = ui.add(
            egui::TextEdit::singleline(&mut form.id)
                .hint_text("123 456 789")
                .desired_width(f32::INFINITY)
                .font(egui::TextStyle::Monospace)
                .margin(Margin::symmetric(10, 8)),
        );
        ui.add_space(6.0);
        ui.label(RichText::new("Passcode").color(MUTED).size(13.0));
        let passcode = ui.add(
            egui::TextEdit::singleline(&mut form.passcode)
                .hint_text("1234")
                .desired_width(f32::INFINITY)
                .font(egui::TextStyle::Monospace)
                .margin(Margin::symmetric(10, 8)),
        );
        if std::mem::take(&mut form.focus_passcode) {
            passcode.request_focus();
        }
        let enter = ui.input(|input| input.key_pressed(Key::Enter));
        submitted = enter && (id.lost_focus() || passcode.lost_focus());
    });
    ui.add_space(12.0);

    if idle {
        let clicked = ui
            .with_layout(Layout::top_down_justified(Align::Center), |ui| {
                primary_button(ui, "Connect", true, ACCENT)
            })
            .inner;
        if clicked || submitted {
            crate::client_service::connect(
                client,
                &form.id,
                form.passcode.clone(),
                &config.id,
                config.computer_name.clone(),
            );
        }
    } else if ui
        .with_layout(Layout::top_down_justified(Align::Center), |ui| {
            ui.button("Cancel").clicked()
        })
        .inner
    {
        client.cancel();
    }

    ui.add_space(10.0);
    let status = match &*client.phase.lock().unwrap() {
        ClientPhase::Idle | ClientPhase::Connected(_) => None,
        ClientPhase::Searching => Some((MUTED, "Looking for that computer…".to_string(), true)),
        ClientPhase::Authenticating => Some((MUTED, "Checking the passcode…".to_string(), true)),
        ClientPhase::WaitingForAcceptance => Some((
            MUTED,
            "Waiting for the other person to accept…".to_string(),
            true,
        )),
        ClientPhase::Failed(message) => Some((WARNING, message.clone(), false)),
    };
    if let Some((color, text, busy)) = status {
        ui.horizontal_wrapped(|ui| {
            if busy {
                ui.spinner();
            }
            ui.colored_label(color, RichText::new(text).size(13.0));
        });
    }
}

/// What a row in the recent list asks for, done once the list has been drawn.
enum RecentAction {
    UseForConnecting(String),
    StartRename(String, String),
    SaveRename(String, String),
    CancelRename,
    Remove(String),
}

/// The computers connected to before, across the bottom of the home screen.
fn draw_recent_panel(ui: &mut Ui, client: &Arc<ClientShared>, form: &mut Form) {
    let mut action = None;
    egui::Panel::bottom("recent")
        .resizable(false)
        .exact_size(RECENT_PANEL_HEIGHT)
        .frame(Frame::new().fill(BACKGROUND).inner_margin(Margin {
            left: 24,
            right: 24,
            top: 10,
            bottom: 16,
        }))
        .show(ui, |ui| {
            ui.label(RichText::new("Recent connections").size(16.0).strong());
            ui.add_space(2.0);
            if let Some(error) = &form.recent_error {
                ui.colored_label(WARNING, RichText::new(error).size(12.0));
            }
            let Some(list) = &form.recent else {
                return;
            };
            if list.entries().is_empty() {
                ui.label(
                    RichText::new("Computers you connect to will appear here.")
                        .color(MUTED)
                        .size(13.0),
                );
                return;
            }
            let now = recent::now_seconds();
            let can_connect = client.is_idle_or_failed();
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for entry in list.entries() {
                        let renaming = match &mut form.renaming {
                            Some((id, text)) if *id == entry.id => Some(text),
                            _ => None,
                        };
                        draw_recent_row(ui, entry, renaming, now, can_connect, &mut action);
                    }
                });
        });

    let Some(action) = action else {
        return;
    };
    let saved = match (action, &mut form.recent) {
        (RecentAction::UseForConnecting(id), _) => {
            form.id = format_id(&id);
            form.passcode.clear();
            form.focus_passcode = true;
            client.reset();
            Ok(())
        }
        (RecentAction::StartRename(id, current), _) => {
            form.renaming = Some((id, current));
            Ok(())
        }
        (RecentAction::CancelRename, _) => {
            form.renaming = None;
            Ok(())
        }
        (RecentAction::SaveRename(id, name), Some(list)) => {
            form.renaming = None;
            list.rename(&id, &name)
        }
        (RecentAction::Remove(id), Some(list)) => {
            if form
                .renaming
                .as_ref()
                .is_some_and(|(editing, _)| *editing == id)
            {
                form.renaming = None;
            }
            list.remove(&id)
        }
        _ => Ok(()),
    };
    form.recent_error = saved.err().map(|e| format!("{e:#}"));
}

fn draw_recent_row(
    ui: &mut Ui,
    entry: &RecentEntry,
    renaming: Option<&mut String>,
    now: u64,
    can_connect: bool,
    action: &mut Option<RecentAction>,
) {
    let shown_id = format_id(&entry.id);
    Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, CARD_EDGE))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 4))
        .show(ui, |ui| {
            // Leaves room for the list's scrollbar beside the row.
            ui.set_width(ui.available_width() - SCROLLBAR_ROOM);
            ui.horizontal(|ui| {
                if let Some(text) = renaming {
                    let field = ui.add(
                        egui::TextEdit::singleline(text)
                            .char_limit(recent::MAX_NAME_CHARS)
                            .hint_text(entry.host_name.as_deref().unwrap_or("Name"))
                            .desired_width(240.0)
                            .margin(Margin::symmetric(8, 4)),
                    );
                    if !field.has_focus() && !field.lost_focus() {
                        field.request_focus();
                    }
                    let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    let escape = ui.input(|i| i.key_pressed(Key::Escape));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Cancel").clicked() || escape {
                            *action = Some(RecentAction::CancelRename);
                        }
                        if ui.button("Save").clicked() || enter {
                            *action =
                                Some(RecentAction::SaveRename(entry.id.clone(), text.clone()));
                        }
                    });
                    return;
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    draw_recent_menu(ui, entry, action);
                    if ui
                        .add_enabled(can_connect, egui::Button::new("Connect"))
                        .clicked()
                    {
                        *action = Some(RecentAction::UseForConnecting(entry.id.clone()));
                    }
                    ui.label(
                        RichText::new(recent::time_ago(entry.last_connected, now))
                            .color(MUTED)
                            .size(12.0),
                    );
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(entry.name().unwrap_or(&shown_id)).strong(),
                            )
                            .truncate(),
                        );
                        if entry.name().is_some() {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&shown_id).monospace().color(MUTED).size(12.0),
                                )
                                .truncate(),
                            );
                        }
                    });
                });
            });
        });
}

/// The less common actions for a row, behind a three-dot button.
fn draw_recent_menu(ui: &mut Ui, entry: &RecentEntry, action: &mut Option<RecentAction>) {
    let button = ui
        .add(egui::Button::new("").min_size(Vec2::splat(34.0)))
        .on_hover_text("More options");
    // Drawn as shapes, so it can't depend on a character the font may not have.
    for offset in [-6.0, 0.0, 6.0] {
        ui.painter()
            .circle_filled(button.rect.center() + Vec2::new(0.0, offset), 1.8, TEXT);
    }
    egui::Popup::menu(&button).show(|ui| {
        ui.set_min_width(130.0);
        if ui.button("Rename").clicked() {
            let current = entry.name().unwrap_or_default().to_string();
            *action = Some(RecentAction::StartRename(entry.id.clone(), current));
        }
        if ui
            .button(RichText::new("Remove").color(DANGER_TEXT))
            .clicked()
        {
            *action = Some(RecentAction::Remove(entry.id.clone()));
        }
    });
}

fn control_summary(control: ControlState) -> (&'static str, Option<&'static str>) {
    match control {
        ControlState::Allowed => ("can see your screen and use your mouse and keyboard", None),
        ControlState::ViewOnly => ("can see your screen, but not control it", None),
        ControlState::Unavailable => (
            "can see your screen, but not control it",
            Some("Remote control isn't set up here. Reinstalling OpenDesk and signing in again usually fixes this."),
        ),
        ControlState::SameMachine => (
            "can see your screen, but not control it",
            Some("That's this same computer, where remote control would loop back on itself."),
        ),
    }
}

/// A clear sign that the screen is being shared, with a way to stop it at once.
fn draw_sharing_banner(ui: &mut Ui, host: &HostShared) {
    let summary = match &*host.phase.lock().unwrap() {
        HostPhase::Sharing {
            name,
            control,
            share_clipboard,
            share_files,
            started,
            ..
        } => Some((
            name.clone(),
            *control,
            *share_clipboard,
            *share_files,
            *started,
        )),
        _ => None,
    };
    let Some((name, control, share_clipboard, share_files, started)) = summary else {
        return;
    };
    let (summary, note) = control_summary(control);
    let also = match (share_clipboard, share_files) {
        (true, true) => "Copy and paste is shared. They can browse and copy your files.",
        (true, false) => "Copy and paste is shared.",
        (false, true) => "They can browse and copy your files.",
        (false, false) => "",
    };
    egui::Panel::top("sharing")
        .frame(
            Frame::new()
                .fill(DANGER)
                .inner_margin(Margin::symmetric(20, 10)),
        )
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(format!("{name} {summary}"))
                            .color(Color32::WHITE)
                            .strong(),
                    );
                    if !also.is_empty() {
                        ui.label(RichText::new(also).color(Color32::WHITE).size(12.0));
                    }
                    if let Some(note) = note {
                        ui.label(RichText::new(note).color(Color32::WHITE).size(12.0));
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let stop =
                        egui::Button::new(RichText::new("Disconnect").strong().color(DANGER))
                            .fill(Color32::WHITE);
                    if ui.add(stop).clicked() {
                        host.disconnect();
                    }
                    ui.label(
                        RichText::new(connected_time(ui.ctx(), started))
                            .color(Color32::WHITE)
                            .strong()
                            .monospace(),
                    );
                });
            });
        });
}

/// The question that must be answered before anyone sees anything.
fn draw_request(context: &egui::Context, host: &HostShared, form: &mut Form) {
    let request = match &*host.phase.lock().unwrap() {
        HostPhase::Incoming {
            name,
            address,
            since,
            ..
        } => Some((name.clone(), address.clone(), since.elapsed())),
        _ => None,
    };
    let Some((name, address, waited)) = request else {
        return;
    };
    let remaining = DECISION_TIMEOUT.saturating_sub(waited).as_secs();
    context.request_repaint_after(std::time::Duration::from_millis(250));

    let mut answer = None;
    Modal::new(egui::Id::NULL.with("connection request"))
        .frame(
            Frame::window(&context.global_style())
                .fill(CARD)
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::same(24)),
        )
        .show(context, |ui| {
            ui.set_width(380.0);
            ui.label(RichText::new("Allow this connection?").size(20.0).strong());
            ui.add_space(4.0);
            ui.label(RichText::new(&name).size(16.0).color(ACCENT).strong());
            ui.label(
                RichText::new(format!("wants to connect from {address}"))
                    .color(MUTED)
                    .size(13.0),
            );
            ui.add_space(10.0);
            ui.label(
                "They entered the correct passcode. If you accept, they will see your screen.",
            );
            ui.add_space(6.0);
            ui.checkbox(
                &mut form.allow_control,
                "Let them use my mouse and keyboard",
            );
            ui.checkbox(&mut form.share_clipboard, "Share copy and paste with them");
            // Someone only allowed to watch shouldn't be able to go through the files.
            ui.add_enabled(
                form.allow_control,
                egui::Checkbox::new(
                    &mut form.share_files,
                    "Let them browse my folders and copy files",
                ),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!("Declines automatically in {remaining} seconds."))
                    .color(MUTED)
                    .size(12.0),
            );
            ui.add_space(12.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if primary_button(ui, "  Accept  ", true, SUCCESS) {
                    answer = Some(Some(Decision {
                        allow_control: form.allow_control,
                        share_clipboard: form.share_clipboard,
                        share_files: form.allow_control && form.share_files,
                    }));
                }
                if ui
                    .add(egui::Button::new("  Reject  ").min_size(Vec2::new(0.0, 40.0)))
                    .clicked()
                {
                    answer = Some(None);
                }
            });
        });
    if let Some(answer) = answer {
        host.answer_request(answer);
    }
}

/// The largest rectangle with the picture's shape that fits, centred.
pub fn fit_picture(area: egui::Rect, picture: (u32, u32)) -> egui::Rect {
    let (w, h) = (picture.0 as f32, picture.1 as f32);
    let scale = (area.width() / w).min(area.height() / h);
    egui::Rect::from_center_size(area.center(), Vec2::new(w * scale, h * scale))
}

/// How long something has been going, as 04:09 or 1:04:09.
fn format_elapsed(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

/// How long a session has been connected, making sure it gets redrawn as the next second
/// starts. A still screen has no other reason to redraw.
fn connected_time(context: &egui::Context, started: Instant) -> String {
    let elapsed = started.elapsed();
    let until_next = Duration::from_secs(1)
        .saturating_sub(Duration::from_nanos(u64::from(elapsed.subsec_nanos())));
    context.request_repaint_after(until_next);
    format_elapsed(elapsed)
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes == 1 {
        return "1 byte".to_string();
    }
    if bytes < 1000 {
        return format!("{bytes} bytes");
    }
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    while value >= 1000.0 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

/// Files on offer or on their way, in a bar that's only there while it has something to
/// show. Nothing on it gets answered without someone clicking.
fn draw_files(ui: &mut Ui, files: &Arc<FileTransfers>, their_name: &str, at_bottom: bool) {
    let mut transfers = files.loose_transfers();
    let batches = files.batches();
    if transfers.is_empty() && batches.is_empty() {
        return;
    }
    // The list measures itself a frame late, and a still screen has no next frame.
    ui.ctx().request_repaint_after(FILE_BAR_REDRAW);
    // Whatever needs an answer comes first, so it's never scrolled out of sight.
    transfers.sort_by_key(|t| t.state != TransferState::WaitingForYou);
    let waiting = transfers
        .iter()
        .filter(|t| t.state == TransferState::WaitingForYou)
        .count();
    let over = transfers.iter().filter(|t| t.is_over()).count()
        + batches.iter().filter(|b| b.is_over()).count();
    let panel = if at_bottom {
        egui::Panel::bottom("files")
    } else {
        egui::Panel::top("files")
    };
    panel
        .resizable(false)
        .frame(
            Frame::new()
                .fill(CARD)
                .inner_margin(Margin::symmetric(12, 8)),
        )
        .show(ui, |ui| {
            if waiting > 0 || over > 1 {
                ui.horizontal(|ui| {
                    if waiting > 0 {
                        ui.label(
                            RichText::new(
                                "Saved files go in your Downloads folder. Only save files you expect.",
                            )
                            .color(WARNING)
                            .size(12.0),
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if waiting > 1 && primary_button(ui, "Save all", true, ACCENT) {
                            files.accept_all();
                        }
                        if over > 1 && ui.button("Clear finished").clicked() {
                            files.clear_finished();
                        }
                    });
                });
            }
            egui::ScrollArea::vertical()
                .id_salt("file list")
                // The panel takes its size from this list, so the list has to ask for
                // the room it needs rather than make do with what the panel has.
                .min_scrolled_height(
                    ((transfers.len() + batches.len()) as f32 * FILE_ROW_HEIGHT)
                        .min(FILE_LIST_MAX_HEIGHT),
                )
                .max_height(FILE_LIST_MAX_HEIGHT)
                .show(ui, |ui| {
                    for transfer in &transfers {
                        ui.push_id(transfer.key, |ui| {
                            draw_transfer(ui, files, transfer, their_name);
                        });
                    }
                    for batch in &batches {
                        ui.push_id(("batch", batch.key), |ui| {
                            draw_batch(ui, files, batch, their_name);
                        });
                    }
                });
        });
}

fn plural_files(count: usize) -> String {
    if count == 1 {
        "1 file".to_string()
    } else {
        format!("{count} files")
    }
}

/// One copy, as a single line however many files it comes to.
fn draw_batch(ui: &mut Ui, files: &FileTransfers, batch: &Batch, their_name: &str) {
    let way = match batch.key.direction {
        Direction::Sending => "to",
        Direction::Receiving => "from",
    };
    let over = batch.is_over();
    let (text, color) = if batch.cancelled && over {
        (
            format!(
                "Cancelled copy {way} {their_name}. {} had already arrived.",
                plural_files(batch.files_done)
            ),
            WARNING,
        )
    } else if over && batch.files_failed + usize::from(batch.problem.is_some()) > 0 {
        let reason = batch.problem.as_deref().unwrap_or_default();
        (
            format!(
                "Copied {} {way} {their_name}, {} failed. {reason}",
                plural_files(batch.files_done),
                batch.files_failed
            ),
            WARNING,
        )
    } else if over {
        (
            format!(
                "Copied {} {way} {their_name}",
                plural_files(batch.files_done)
            ),
            SUCCESS,
        )
    } else {
        let current = batch.current.as_deref().unwrap_or("looking for files");
        (
            format!(
                "Copying {way} {their_name}: {} of {} ({current})",
                batch.files_done,
                plural_files(batch.files)
            ),
            TEXT,
        )
    };
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if over {
                if ui.button("Dismiss").clicked() {
                    files.dismiss_batch(batch.key);
                }
                if let Some(path) = &batch.first_saved {
                    if ui.button("Show in folder").clicked() {
                        desktop::show_in_folder(path);
                    }
                }
            } else {
                if ui.button("Cancel").clicked() {
                    files.cancel_batch(batch.key);
                }
                let fraction = if batch.bytes == 0 {
                    0.0
                } else {
                    batch.bytes_done as f32 / batch.bytes as f32
                };
                ui.add(
                    egui::ProgressBar::new(fraction)
                        .desired_width(FILE_PROGRESS_WIDTH)
                        .text(format!(
                            "{} of {}",
                            format_size(batch.bytes_done),
                            format_size(batch.bytes)
                        )),
                );
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let label = ui.add(egui::Label::new(RichText::new(&text).color(color)).truncate());
                label.on_hover_text(&text);
            });
        });
    });
}

/// Where a file went, in words short enough to show its whole name.
fn saved_description(path: &std::path::Path) -> String {
    let name = |path: Option<&std::ffi::OsStr>| {
        path.map_or_else(String::new, |name| name.to_string_lossy().into_owned())
    };
    let folder = name(path.parent().and_then(std::path::Path::file_name));
    format!("Saved {} in {folder}", name(path.file_name()))
}

fn draw_transfer(ui: &mut Ui, files: &FileTransfers, transfer: &Transfer, their_name: &str) {
    let name = &transfer.name;
    let size = format_size(transfer.size);
    let (text, color) = match &transfer.state {
        TransferState::WaitingForYou => (
            format!("{their_name} wants to send you {name} ({size})"),
            TEXT,
        ),
        TransferState::WaitingForThem => (
            format!("Waiting for {their_name} to accept {name} ({size})"),
            MUTED,
        ),
        TransferState::Running => match transfer.key.direction {
            Direction::Sending => (format!("Sending {name}"), TEXT),
            Direction::Receiving => (format!("Receiving {name}"), TEXT),
        },
        TransferState::Finished {
            saved_as: Some(path),
        } => (saved_description(path), SUCCESS),
        TransferState::Finished { saved_as: None } => (format!("Sent {name} ({size})"), SUCCESS),
        TransferState::Stopped(reason) if name.is_empty() => (reason.clone(), WARNING),
        TransferState::Stopped(reason) => (format!("{name}: {reason}"), WARNING),
    };
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            match &transfer.state {
                TransferState::WaitingForYou => {
                    if ui.button("Decline").clicked() {
                        files.cancel(transfer.key);
                    }
                    if primary_button(ui, "Save", true, ACCENT) {
                        files.accept(transfer.key);
                    }
                }
                TransferState::WaitingForThem => {
                    if ui.button("Cancel").clicked() {
                        files.cancel(transfer.key);
                    }
                }
                TransferState::Running => {
                    if ui.button("Cancel").clicked() {
                        files.cancel(transfer.key);
                    }
                    let fraction = if transfer.size == 0 {
                        1.0
                    } else {
                        transfer.done as f32 / transfer.size as f32
                    };
                    ui.add(
                        egui::ProgressBar::new(fraction)
                            .desired_width(FILE_PROGRESS_WIDTH)
                            .text(format!("{} of {size}", format_size(transfer.done))),
                    );
                }
                TransferState::Finished { saved_as } => {
                    if ui.button("Dismiss").clicked() {
                        files.dismiss(transfer.key);
                    }
                    if let Some(path) = saved_as {
                        if ui.button("Show in folder").clicked() {
                            desktop::show_in_folder(path);
                        }
                    }
                }
                TransferState::Stopped(_) => {
                    if ui.button("Dismiss").clicked() {
                        files.dismiss(transfer.key);
                    }
                }
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let label = ui.add(egui::Label::new(RichText::new(text).color(color)).truncate());
                if let TransferState::Finished {
                    saved_as: Some(path),
                } = &transfer.state
                {
                    label.on_hover_text(path.display().to_string());
                }
            });
        });
    });
}

/// Whether what's typed is going into the chat box.
pub fn typing_in_chat(context: &egui::Context) -> bool {
    context.memory(|memory| memory.has_focus(chat_input_id()))
}

fn chat_input_id() -> egui::Id {
    egui::Id::NULL.with("chat input")
}

/// The conversation and the box to write in. It only takes the keyboard when told to:
/// on a shared computer, that could interrupt what the other person is typing.
fn draw_chat(
    ui: &mut Ui,
    chat: &Chat,
    their_name: &str,
    draft: &mut String,
    take_focus: bool,
    visible: bool,
) {
    if visible {
        chat.mark_read();
    }
    ui.label(
        RichText::new(format!("Chat with {their_name}"))
            .size(16.0)
            .strong(),
    );
    ui.add_space(6.0);
    egui::Panel::bottom("chat compose")
        .frame(Frame::new().inner_margin(Margin {
            top: 8,
            ..Margin::ZERO
        }))
        .show_separator_line(false)
        .resizable(false)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let send_width = 56.0;
                let input_width = ui.available_width() - send_width - 8.0;
                // It grows with the message, up to a point, and then scrolls.
                let input = egui::ScrollArea::vertical()
                    .id_salt("chat draft")
                    .max_width(input_width)
                    .max_height(CHAT_INPUT_MAX_HEIGHT)
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(draft)
                                .id(chat_input_id())
                                .hint_text("Type a message")
                                .char_limit(MAX_CHAT_CHARS)
                                .desired_rows(2)
                                .desired_width(f32::INFINITY)
                                // Tab stays in here. If it moved on, the rest of the
                                // message would be typed on the other computer.
                                .lock_focus(true)
                                .return_key(egui::KeyboardShortcut::new(
                                    egui::Modifiers::SHIFT,
                                    egui::Key::Enter,
                                ))
                                .margin(Margin::symmetric(8, 6)),
                        )
                    })
                    .inner;
                let pressed_enter = input.has_focus()
                    && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);
                let clicked = ui
                    .add_sized(
                        [send_width, 44.0],
                        egui::Button::new(RichText::new("Send").color(Color32::WHITE)).fill(ACCENT),
                    )
                    .clicked();
                if (pressed_enter || clicked) && chat.send(draft) {
                    draft.clear();
                    input.request_focus();
                }
                if take_focus {
                    input.request_focus();
                }
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new("Enter sends. Shift+Enter starts a new line. Messages aren't saved.")
                    .color(MUTED)
                    .size(11.0),
            );
        });
    draw_chat_messages(ui, chat, their_name);
}

fn draw_chat_messages(ui: &mut Ui, chat: &Chat, their_name: &str) {
    let log = chat.log();
    if log.is_empty() {
        ui.label(
            RichText::new("Send a message to the person on the other computer.")
                .color(MUTED)
                .size(13.0),
        );
        return;
    }
    egui::ScrollArea::vertical()
        .auto_shrink(false)
        .stick_to_bottom(true)
        .show(ui, |ui| {
            let widest = ui.available_width() * 0.85;
            for message in log.messages() {
                let mine = message.author == Author::Me;
                let (align, name, fill) = if mine {
                    (Align::Max, "You", ACCENT)
                } else {
                    (Align::Min, their_name, BUBBLE)
                };
                ui.with_layout(Layout::top_down(align), |ui| {
                    ui.label(RichText::new(name).color(MUTED).size(11.0));
                    Frame::new()
                        .fill(fill)
                        .corner_radius(8)
                        .inner_margin(Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.set_max_width(widest);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&message.text).color(Color32::WHITE),
                                )
                                .wrap()
                                .halign(Align::Min),
                            );
                        });
                });
                ui.add_space(6.0);
            }
        });
}

fn draw_session(ui: &mut Ui, session: &mut Session, fullscreen: bool) -> Option<UiAction> {
    let mut action = None;
    egui::Panel::top("toolbar")
        .frame(
            Frame::new()
                .fill(CARD)
                .inner_margin(Margin::symmetric(12, 5)),
        )
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("OpenDesk").strong());
                ui.colored_label(SUCCESS, RichText::new("Connected, encrypted").size(12.0));
                ui.label(
                    RichText::new(connected_time(ui.ctx(), session.started))
                        .color(TEXT)
                        .strong()
                        .monospace(),
                )
                .on_hover_text("How long this session has been connected");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if primary_button(ui, "Disconnect", true, DANGER) {
                        action = Some(UiAction::Disconnect);
                    }
                    let label = if fullscreen {
                        "Exit full screen"
                    } else {
                        "Full screen"
                    };
                    if ui.button(label).clicked() {
                        action = Some(UiAction::ToggleFullscreen);
                    }
                    let files_label = if session.files_open {
                        "Show screen"
                    } else {
                        "Files"
                    };
                    if ui.button(files_label).clicked() {
                        session.files_open = !session.files_open;
                    }
                    let unread = session.chat.unread();
                    let opened = if unread > 0 {
                        primary_button(ui, &format!("Chat ({unread})"), true, ACCENT)
                    } else {
                        ui.button("Chat").clicked()
                    };
                    if opened {
                        session.chat_open = !session.chat_open;
                        session.focus_chat = session.chat_open;
                    }
                    if let Some(stats) = &session.last_stats {
                        let latency = stats
                            .latency_ms
                            .map_or_else(|| "-".to_string(), |ms| format!("{ms:.0}"));
                        ui.label(
                            RichText::new(format!("{:.0} fps · {latency} ms", stats.fps))
                                .color(MUTED)
                                .size(12.0)
                                .monospace(),
                        );
                    }
                });
            });
        });

    draw_files(ui, &session.files, &session.host_name, session.files_open);

    if session.chat_open {
        // Opening the panel makes the picture smaller. So does nothing else: a message
        // arriving only changes the button, as a picture that jumps could cost someone
        // a click in the wrong place.
        egui::Panel::right("chat")
            .exact_size(CHAT_PANEL_WIDTH)
            .frame(Frame::new().fill(CARD).inner_margin(Margin::same(12)))
            .show(ui, |ui| {
                let focused = ui.input(|i| i.focused);
                draw_chat(
                    ui,
                    &session.chat,
                    &session.host_name,
                    &mut session.chat_draft,
                    std::mem::take(&mut session.focus_chat),
                    focused,
                );
            });
    }

    if session.files_open {
        session.video_area = None;
        egui::CentralPanel::default()
            .frame(Frame::new().fill(BACKGROUND).inner_margin(Margin::same(12)))
            .show(ui, |ui| {
                session
                    .file_manager
                    .draw(ui, &session.files, &session.host_name);
            });
        return action;
    }

    egui::CentralPanel::default()
        .frame(Frame::new().fill(Color32::BLACK))
        .show(ui, |ui| {
            let area = ui.max_rect();
            let ppp = ui.ctx().pixels_per_point();
            session.video_area = Some(egui::Rect::from_min_max(
                (area.min.to_vec2() * ppp).to_pos2(),
                (area.max.to_vec2() * ppp).to_pos2(),
            ));
            match &session.video {
                Some(video) => {
                    let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                    ui.painter().image(
                        video.id,
                        fit_picture(area, video.size()),
                        uv,
                        Color32::WHITE,
                    );
                }
                None => {
                    ui.painter().text(
                        area.center(),
                        Align2::CENTER_CENTER,
                        "Waiting for the other computer's screen…\nIt may be asking which screen to share.",
                        egui::FontId::proportional(16.0),
                        MUTED,
                    );
                }
            }
        });
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(w: f32, h: f32) -> egui::Rect {
        egui::Rect::from_min_size(egui::pos2(0.0, 0.0), Vec2::new(w, h))
    }

    #[test]
    fn a_saved_file_is_described_by_its_name_and_folder() {
        assert_eq!(
            saved_description(std::path::Path::new("/home/me/Downloads/report (1).pdf")),
            "Saved report (1).pdf in Downloads"
        );
    }

    #[test]
    fn connected_time_reads_naturally() {
        let shown = |seconds| format_elapsed(Duration::from_secs(seconds));
        assert_eq!(shown(0), "00:00");
        assert_eq!(shown(9), "00:09");
        assert_eq!(shown(59), "00:59");
        assert_eq!(shown(60), "01:00");
        assert_eq!(shown(3599), "59:59");
        assert_eq!(shown(3600), "1:00:00");
        assert_eq!(shown(3600 + 4 * 60 + 9), "1:04:09");
        assert_eq!(shown(100 * 3600), "100:00:00");
    }

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(format_size(0), "0 bytes");
        assert_eq!(format_size(1), "1 byte");
        assert_eq!(format_size(999), "999 bytes");
        assert_eq!(format_size(1000), "1.0 KB");
        assert_eq!(format_size(2_500_000), "2.5 MB");
        assert_eq!(format_size(350_000_000), "350 MB");
        assert_eq!(format_size(4_700_000_000), "4.7 GB");
        assert_eq!(format_size(u64::MAX), "18446744 TB");
    }

    #[test]
    fn a_wide_picture_gets_bars_above_and_below() {
        let fitted = fit_picture(rect(640.0, 480.0), (1920, 1080));
        assert_eq!(fitted.width(), 640.0);
        assert_eq!(fitted.height(), 360.0);
        assert_eq!(fitted.min.y, 60.0);
    }

    #[test]
    fn a_tall_area_ratio_gets_bars_at_the_sides() {
        let fitted = fit_picture(rect(1000.0, 400.0), (1920, 1200));
        assert_eq!(fitted.height(), 400.0);
        assert_eq!(fitted.width(), 640.0);
        assert_eq!(fitted.min.x, 180.0);
    }

    #[test]
    fn the_picture_and_the_pointer_mapping_agree() {
        // A click on the picture's corner must land on the remote screen's corner.
        let area = rect(640.0, 480.0);
        let remote = (1920, 1080);
        let fitted = fit_picture(area, remote);
        let corner = fitted.min;
        let mapped = opendesk_session::client::window_to_remote(
            (f64::from(corner.x), f64::from(corner.y)),
            (640, 480),
            remote,
        );
        assert_eq!(mapped, (0, 0));
        let far = fitted.max - Vec2::splat(0.5);
        let mapped = opendesk_session::client::window_to_remote(
            (f64::from(far.x), f64::from(far.y)),
            (640, 480),
            remote,
        );
        assert!(mapped.0 >= 1917 && mapped.1 >= 1077, "{mapped:?}");
    }
}
