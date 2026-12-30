//! The two computers' folders side by side, for the person who connected. Choose things on
//! either side and copy them across, by button or by dragging. Nothing here deletes or
//! replaces anything: a copy with a name that's already taken gets a number added.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;

use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Frame, Layout, Margin, RichText, Sense, Stroke,
    StrokeKind, Ui, Vec2,
};
use opendesk_session::browse::{self, Listing};
use opendesk_session::files::{safe_file_name, FileTransfers, ListFailure};
use opendesk_transport::{DirEntry, EntryKind};

use crate::recent;
use crate::ui::{format_size, ACCENT, CARD, CARD_EDGE, MUTED, TEXT, WARNING};

const ROW_HEIGHT: f32 = 28.0;
const SIZE_WIDTH: f32 = 76.0;
const DATE_WIDTH: f32 = 108.0;
/// Too narrow for the dates, there's still room for what matters.
const WIDTH_FOR_DATES: f32 = 400.0;
const FOLDER_COLOR: Color32 = Color32::from_rgb(240, 180, 70);
const SELECTED: Color32 = Color32::from_rgb(38, 72, 128);
const HOVERED: Color32 = Color32::from_rgb(36, 44, 57);
/// The width of a character of a path, in the monospace font it's shown in.
const PATH_CHAR_WIDTH: f32 = 7.3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    ThisComputer,
    OtherComputer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Column {
    Name,
    Size,
    Date,
}

enum Waiting {
    Here(Receiver<Result<Listing, String>>),
    There(u32),
}

/// One side's folder and what's chosen in it.
struct Pane {
    side: Side,
    path: String,
    parent: Option<String>,
    entries: Vec<DirEntry>,
    places: Vec<DirEntry>,
    /// Which entries are on show, in order. Kept, as a folder can hold thousands.
    visible: Vec<usize>,
    selected: HashSet<String>,
    anchor: Option<usize>,
    waiting: Option<Waiting>,
    problem: Option<String>,
    refused: bool,
    show_hidden: bool,
    sort: (Column, bool),
    new_folder: Option<String>,
}

impl Pane {
    fn new(side: Side) -> Self {
        Self {
            side,
            path: String::new(),
            parent: None,
            entries: Vec::new(),
            places: Vec::new(),
            visible: Vec::new(),
            selected: HashSet::new(),
            anchor: None,
            waiting: None,
            problem: None,
            refused: false,
            show_hidden: false,
            sort: (Column::Name, true),
            new_folder: None,
        }
    }

    fn is_loaded(&self) -> bool {
        !self.path.is_empty()
    }

    /// Start showing a folder. What's on show stays until the answer arrives.
    fn open(&mut self, base: &str, name: &str, files: &FileTransfers, context: &egui::Context) {
        self.problem = None;
        self.waiting = Some(match self.side {
            Side::OtherComputer => Waiting::There(files.request_listing(base, name)),
            Side::ThisComputer => {
                let (base, name) = (base.to_string(), name.to_string());
                Self::on_a_thread(context, move || browse::list(&base, &name))
            }
        });
    }

    /// Slow disks and network drives mustn't freeze the window.
    fn on_a_thread(
        context: &egui::Context,
        work: impl FnOnce() -> Result<Listing, String> + Send + 'static,
    ) -> Waiting {
        let (answer, result) = mpsc::channel();
        let context = context.clone();
        std::thread::spawn(move || {
            let _ = answer.send(work());
            context.request_repaint();
        });
        Waiting::Here(result)
    }

    fn reload(&mut self, files: &FileTransfers, context: &egui::Context) {
        if self.is_loaded() && !self.refused {
            let path = self.path.clone();
            self.open(&path, "", files, context);
        }
    }

    fn make_folder(&mut self, name: &str, files: &FileTransfers, context: &egui::Context) {
        let name = safe_file_name(name);
        self.problem = None;
        let base = self.path.clone();
        self.waiting = Some(match self.side {
            Side::OtherComputer => Waiting::There(files.request_new_folder(&base, &name)),
            Side::ThisComputer => Self::on_a_thread(context, move || {
                browse::make_folder(&base, &name)?;
                browse::list(&base, "")
            }),
        });
    }

    fn check_for_answer(&mut self, files: &FileTransfers) {
        let answer = match &self.waiting {
            None => return,
            Some(Waiting::Here(result)) => match result.try_recv() {
                Ok(answer) => answer.map_err(ListFailure::Problem),
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => Err(ListFailure::Problem(
                    "Couldn't read this folder.".to_string(),
                )),
            },
            Some(Waiting::There(id)) => match files.take_listing(*id) {
                Some(answer) => answer,
                None => return,
            },
        };
        self.waiting = None;
        match answer {
            Ok(listing) => self.show(listing),
            Err(ListFailure::Refused) => self.refused = true,
            Err(ListFailure::Problem(problem)) => self.problem = Some(problem),
        }
    }

    fn show(&mut self, listing: Listing) {
        if self.path != listing.path {
            self.selected.clear();
            self.anchor = None;
        }
        self.path = listing.path;
        self.parent = listing.parent;
        let (places, entries): (Vec<_>, Vec<_>) = listing
            .entries
            .into_iter()
            .partition(|entry| entry.kind == EntryKind::Place);
        self.places = places;
        self.entries = entries;
        let names: HashSet<&String> = self.entries.iter().map(|e| &e.name).collect();
        self.selected.retain(|name| names.contains(name));
        self.arrange();
    }

    /// Work out which entries to show, and in what order. Folders always come first.
    fn arrange(&mut self) {
        let entries = &self.entries;
        let mut visible: Vec<usize> = (0..entries.len())
            .filter(|&n| self.show_hidden || !entries[n].hidden)
            .collect();
        let (column, ascending) = self.sort;
        visible.sort_by(|&a, &b| {
            let (a, b) = (&entries[a], &entries[b]);
            let by_kind = (a.kind != EntryKind::Folder).cmp(&(b.kind != EntryKind::Folder));
            let by_name = || a.name.to_lowercase().cmp(&b.name.to_lowercase());
            let order = match column {
                Column::Name => by_name(),
                Column::Size => a.size.cmp(&b.size).then_with(by_name),
                Column::Date => a.modified.cmp(&b.modified).then_with(by_name),
            };
            by_kind.then(if ascending { order } else { order.reverse() })
        });
        self.visible = visible;
    }

    fn sort_by(&mut self, column: Column) {
        self.sort = if self.sort.0 == column {
            (column, !self.sort.1)
        } else {
            (column, true)
        };
        self.arrange();
    }

    fn selected_names(&self) -> Vec<String> {
        self.visible
            .iter()
            .map(|&n| &self.entries[n].name)
            .filter(|name| self.selected.contains(*name))
            .cloned()
            .collect()
    }

    /// A click on a row, doing what a click does in any file manager.
    fn clicked(&mut self, position: usize, name: &str, modifiers: egui::Modifiers) {
        if modifiers.shift {
            let anchor = self.anchor.unwrap_or(position);
            let (from, to) = (anchor.min(position), anchor.max(position));
            if !modifiers.command {
                self.selected.clear();
            }
            for &n in &self.visible[from..=to] {
                self.selected.insert(self.entries[n].name.clone());
            }
            return;
        }
        if modifiers.command {
            if !self.selected.remove(name) {
                self.selected.insert(name.to_string());
            }
        } else {
            self.selected.clear();
            self.selected.insert(name.to_string());
        }
        self.anchor = Some(position);
    }

    fn select_all(&mut self) {
        self.selected = self
            .visible
            .iter()
            .map(|&n| self.entries[n].name.clone())
            .collect();
    }
}

pub struct FileManager {
    this: Pane,
    other: Pane,
    copies_finished: usize,
}

impl Default for FileManager {
    fn default() -> Self {
        Self {
            this: Pane::new(Side::ThisComputer),
            other: Pane::new(Side::OtherComputer),
            copies_finished: 0,
        }
    }
}

/// How to describe "the selection" on a button.
fn count_of(count: usize) -> String {
    if count == 1 {
        "1 item".to_string()
    } else {
        format!("{count} items")
    }
}

/// The last part of a path, whichever system it's from.
fn short_path(path: &str) -> &str {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(path)
}

impl FileManager {
    fn copy_across(&self, from: Side, files: &Arc<FileTransfers>) {
        match from {
            Side::ThisComputer => {
                let paths: Vec<PathBuf> = self
                    .this
                    .selected_names()
                    .iter()
                    .map(|name| PathBuf::from(&self.this.path).join(name))
                    .collect();
                if self.other.refused {
                    // They'll be asked about each file instead.
                    files.send_paths(paths);
                } else if self.other.is_loaded() {
                    files.copy_to_other(paths, self.other.path.clone());
                }
            }
            Side::OtherComputer => {
                let names = self.other.selected_names();
                if self.this.is_loaded() && !names.is_empty() {
                    files.copy_from_other(&self.other.path, &names, PathBuf::from(&self.this.path));
                }
            }
        }
    }

    /// Files dragged in from the desktop go to the folder open on the other computer.
    pub fn file_dropped(&self, path: PathBuf, files: &Arc<FileTransfers>) {
        if self.other.is_loaded() && !self.other.refused {
            files.copy_to_other(vec![path], self.other.path.clone());
        } else {
            files.send_paths(vec![path]);
        }
    }

    pub fn draw(&mut self, ui: &mut Ui, files: &Arc<FileTransfers>, their_name: &str) {
        let context = ui.ctx().clone();
        for pane in [&mut self.this, &mut self.other] {
            pane.check_for_answer(files);
            if !pane.is_loaded()
                && pane.waiting.is_none()
                && !pane.refused
                && pane.problem.is_none()
            {
                pane.open("", "", files, &context);
            }
        }
        // Finished copies show up in the folders without anyone having to ask.
        let finished = files.batches().iter().filter(|b| b.is_over()).count();
        if finished > self.copies_finished {
            self.this.reload(files, &context);
            self.other.reload(files, &context);
        }
        self.copies_finished = finished;

        let mut copy = None;
        let destinations = (
            short_path(&self.other.path).to_string(),
            short_path(&self.this.path).to_string(),
        );
        let refused = self.other.refused;
        ui.columns(2, |columns| {
            copy = draw_pane(
                &mut columns[0],
                &mut self.this,
                files,
                "This computer",
                &CopyTarget {
                    label: if refused {
                        format!("Send to {their_name}")
                    } else {
                        format!("Copy to {their_name}")
                    },
                    folder: if refused {
                        None
                    } else {
                        Some(destinations.0.clone())
                    },
                    arrow_after: true,
                    ready: true,
                },
            )
            .or(copy);
            copy = draw_pane(
                &mut columns[1],
                &mut self.other,
                files,
                their_name,
                &CopyTarget {
                    label: "Copy to this computer".to_string(),
                    folder: Some(destinations.1.clone()),
                    arrow_after: false,
                    ready: !refused,
                },
            )
            .or(copy);
        });
        if let Some(from) = copy {
            self.copy_across(from, files);
        }
        draw_dragged_label(&context);
    }
}

struct CopyTarget {
    label: String,
    folder: Option<String>,
    arrow_after: bool,
    ready: bool,
}

/// What's being dragged follows the pointer, so it's clear something is happening.
fn draw_dragged_label(context: &egui::Context) {
    if egui::DragAndDrop::payload::<Side>(context).is_none() {
        return;
    }
    let Some(position) = context.pointer_interact_pos() else {
        return;
    };
    let painter = context.layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        egui::Id::NULL.with("dragged files"),
    ));
    let text = painter.layout_no_wrap(
        "Drop on the other side to copy".to_string(),
        FontId::proportional(13.0),
        Color32::WHITE,
    );
    let at = position + Vec2::new(16.0, 12.0);
    let area = egui::Rect::from_min_size(at, text.size()).expand(7.0);
    painter.rect_filled(area, CornerRadius::same(6), ACCENT);
    painter.galley(at, text, Color32::WHITE);
}

/// As much of a path as fits, keeping its end: that's the part saying where this is.
fn path_tail(path: &str, width: f32) -> String {
    let fits = ((width - 24.0) / PATH_CHAR_WIDTH).max(8.0) as usize;
    let length = path.chars().count();
    if length <= fits {
        return path.to_string();
    }
    let tail: String = path.chars().skip(length - fits + 1).collect();
    format!("…{tail}")
}

/// A small drawn icon, which unlike a font's emoji looks the same everywhere.
fn draw_icon(ui: &Ui, center: egui::Pos2, folder: bool) {
    let painter = ui.painter();
    if folder {
        let body =
            egui::Rect::from_center_size(center + Vec2::new(0.0, 1.0), Vec2::new(16.0, 11.0));
        let tab = egui::Rect::from_min_size(body.min - Vec2::new(0.0, 2.5), Vec2::new(7.0, 4.0));
        painter.rect_filled(tab, CornerRadius::same(1), FOLDER_COLOR);
        painter.rect_filled(body, CornerRadius::same(2), FOLDER_COLOR);
    } else {
        let page = egui::Rect::from_center_size(center, Vec2::new(11.0, 14.0));
        painter.rect_stroke(
            page,
            CornerRadius::same(2),
            Stroke::new(1.2, MUTED),
            StrokeKind::Inside,
        );
        for line in [-2.0, 1.0] {
            painter.hline(
                (page.left() + 2.5)..=(page.right() - 2.5),
                center.y + line,
                Stroke::new(1.0, MUTED),
            );
        }
    }
}

fn draw_header(ui: &mut Ui, pane: &mut Pane, show_dates: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 22.0), Sense::hover());
    let mut cell = |ui: &mut Ui, area: egui::Rect, title: &str, column: Column, align: Align2| {
        let response = ui.interact(area, ui.scope_id().with(title), Sense::click());
        let color = if response.hovered() { TEXT } else { MUTED };
        let at = match align {
            Align2::RIGHT_CENTER => egui::pos2(area.right() - 4.0, area.center().y),
            _ => egui::pos2(area.left() + 8.0, area.center().y),
        };
        let drawn = ui
            .painter()
            .text(at, align, title, FontId::proportional(12.0), color);
        if pane.sort.0 == column {
            // Drawn, as the built-in fonts don't have these arrows.
            let center = match align {
                Align2::RIGHT_CENTER => egui::pos2(drawn.left() - 8.0, area.center().y),
                _ => egui::pos2(drawn.right() + 8.0, area.center().y),
            };
            let tip = if pane.sort.1 { -3.5 } else { 3.5 };
            ui.painter().add(egui::Shape::convex_polygon(
                vec![
                    center + Vec2::new(0.0, tip),
                    center + Vec2::new(4.0, -tip),
                    center + Vec2::new(-4.0, -tip),
                ],
                color,
                Stroke::NONE,
            ));
        }
        if response.clicked() {
            pane.sort_by(column);
        }
    };
    let date_room = if show_dates { DATE_WIDTH } else { 0.0 };
    let size_left = rect.right() - SCROLLBAR_ROOM - date_room - SIZE_WIDTH;
    let name_area = egui::Rect::from_min_max(rect.min, egui::pos2(size_left, rect.max.y));
    let size_area = egui::Rect::from_min_max(
        egui::pos2(size_left, rect.min.y),
        egui::pos2(size_left + SIZE_WIDTH, rect.max.y),
    );
    cell(ui, name_area, "Name", Column::Name, Align2::LEFT_CENTER);
    cell(ui, size_area, "Size", Column::Size, Align2::RIGHT_CENTER);
    if show_dates {
        let date_area = egui::Rect::from_min_max(
            egui::pos2(size_left + SIZE_WIDTH, rect.min.y),
            egui::pos2(rect.right() - SCROLLBAR_ROOM, rect.max.y),
        );
        cell(ui, date_area, "Changed", Column::Date, Align2::RIGHT_CENTER);
    }
}

const SCROLLBAR_ROOM: f32 = 12.0;

/// Draw the list of what's in the folder. Returns the folder to go into, if one was
/// double-clicked.
fn draw_rows(ui: &mut Ui, pane: &mut Pane, show_dates: bool) -> Option<String> {
    let mut enter = None;
    let now = recent::now_seconds();
    let modifiers = ui.input(|i| i.modifiers);
    let count = pane.visible.len();
    egui::ScrollArea::vertical()
        .id_salt("rows")
        .auto_shrink(false)
        .show_rows(ui, ROW_HEIGHT, count, |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for position in range {
                let entry = pane.entries[pane.visible[position]].clone();
                let is_folder = entry.kind == EntryKind::Folder;
                let (rect, response) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), ROW_HEIGHT),
                    Sense::click_and_drag(),
                );
                let selected = pane.selected.contains(&entry.name);
                if selected {
                    ui.painter()
                        .rect_filled(rect, CornerRadius::same(4), SELECTED);
                } else if response.hovered() {
                    ui.painter()
                        .rect_filled(rect, CornerRadius::same(4), HOVERED);
                }
                draw_icon(
                    ui,
                    egui::pos2(rect.left() + 16.0, rect.center().y),
                    is_folder,
                );
                let color = if entry.hidden { MUTED } else { TEXT };
                let date_room = if show_dates { DATE_WIDTH } else { 0.0 };
                let size_left = rect.right() - SCROLLBAR_ROOM - date_room - SIZE_WIDTH;
                let name_left = rect.left() + 30.0;
                let name = ui.painter().layout(
                    entry.name.clone(),
                    FontId::proportional(14.0),
                    color,
                    (size_left - name_left - 4.0).max(10.0),
                );
                // Long names are clipped rather than wrapped, so rows stay in line.
                let clip = egui::Rect::from_min_max(
                    egui::pos2(name_left, rect.top()),
                    egui::pos2(size_left, rect.bottom()),
                );
                let first_line = name.rows.first().map_or(16.0, |row| row.height());
                ui.painter().with_clip_rect(clip).galley(
                    egui::pos2(name_left, rect.center().y - first_line / 2.0),
                    name,
                    color,
                );
                if !is_folder {
                    ui.painter().text(
                        egui::pos2(size_left + SIZE_WIDTH - 4.0, rect.center().y),
                        Align2::RIGHT_CENTER,
                        format_size(entry.size),
                        FontId::proportional(12.0),
                        MUTED,
                    );
                }
                if show_dates && entry.modified > 0 {
                    ui.painter().text(
                        egui::pos2(rect.right() - SCROLLBAR_ROOM - 4.0, rect.center().y),
                        Align2::RIGHT_CENTER,
                        recent::time_ago(entry.modified, now),
                        FontId::proportional(12.0),
                        MUTED,
                    );
                }
                let response = response.on_hover_text_at_pointer(&entry.name);
                if response.double_clicked() && is_folder {
                    enter = Some(entry.name.clone());
                } else if response.clicked() {
                    pane.clicked(position, &entry.name, modifiers);
                }
                if response.drag_started() && !selected {
                    pane.clicked(position, &entry.name, egui::Modifiers::NONE);
                }
                response.dnd_set_drag_payload(pane.side);
            }
        });
    enter
}

fn draw_toolbar(ui: &mut Ui, pane: &mut Pane, files: &FileTransfers) {
    let context = ui.ctx().clone();
    ui.horizontal(|ui| {
        let up = egui::Button::new("Up");
        if ui
            .add_enabled(pane.parent.is_some(), up)
            .on_hover_text("Go to the folder this one is in")
            .clicked()
        {
            if let Some(parent) = pane.parent.clone() {
                pane.open(&parent, "", files, &context);
            }
        }
        let mut chosen = None;
        egui::ComboBox::from_id_salt("places")
            .selected_text("Go to")
            .width(92.0)
            // Tall enough to show the drives, which come after the usual folders.
            .height(420.0)
            .show_ui(ui, |ui| {
                for place in &pane.places {
                    if ui.selectable_label(false, &place.name).clicked() {
                        chosen = Some(place.target.clone());
                    }
                }
            });
        if let Some(target) = chosen {
            pane.open(&target, "", files, &context);
        }
        if ui.button("Refresh").clicked() {
            pane.reload(files, &context);
        }
        if ui.button("New folder").clicked() {
            pane.new_folder = Some(String::new());
        }
        if ui
            .checkbox(&mut pane.show_hidden, "Hidden")
            .on_hover_text("Show hidden files and folders")
            .changed()
        {
            pane.arrange();
        }
    });
    let new_folder = pane.new_folder.take();
    if let Some(mut name) = new_folder {
        let mut keep = true;
        ui.horizontal(|ui| {
            let input = ui.add(
                egui::TextEdit::singleline(&mut name)
                    .hint_text("Name of the new folder")
                    .desired_width((ui.available_width() - 130.0).max(60.0)),
            );
            if !input.has_focus() && name.is_empty() {
                input.request_focus();
            }
            let pressed_enter = input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (ui.button("Create").clicked() || pressed_enter) && !name.trim().is_empty() {
                pane.make_folder(&name, files, &context);
                keep = false;
            }
            if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                keep = false;
            }
        });
        if keep {
            pane.new_folder = Some(name);
        }
    }
}

/// Draw one side. Returns which side to copy from, if someone asked for a copy.
fn draw_pane(
    ui: &mut Ui,
    pane: &mut Pane,
    files: &Arc<FileTransfers>,
    title: &str,
    target: &CopyTarget,
) -> Option<Side> {
    let mut copy = None;
    let context = ui.ctx().clone();
    let outer = Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, CARD_EDGE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_min_height(ui.available_height());
            ui.push_id(pane.side as u8, |ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(RichText::new(title).size(16.0).strong()).truncate());
                });
                if pane.refused {
                    draw_refused(ui, title);
                    return;
                }
                draw_toolbar(ui, pane, files);
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(path_tail(&pane.path, ui.available_width()))
                                .color(MUTED)
                                .size(12.0)
                                .monospace(),
                        )
                        .truncate(),
                    )
                    .on_hover_text(&pane.path);
                    if pane.waiting.is_some() {
                        ui.add(egui::Spinner::new().size(12.0));
                    }
                });
                if let Some(problem) = &pane.problem {
                    ui.colored_label(WARNING, RichText::new(problem).size(12.0));
                }
                ui.separator();

                egui::Panel::bottom("copy")
                    .frame(Frame::new().inner_margin(Margin {
                        top: 8,
                        ..Margin::ZERO
                    }))
                    .show_separator_line(false)
                    .resizable(false)
                    .show(ui, |ui| {
                        if draw_copy_button(ui, pane.selected_names().len(), target) {
                            copy = Some(pane.side);
                        }
                    });
                let show_dates = ui.available_width() >= WIDTH_FOR_DATES;
                draw_header(ui, pane, show_dates);
                if pane.visible.is_empty() {
                    ui.add_space(24.0);
                    ui.vertical_centered(|ui| {
                        let text = if pane.waiting.is_some() {
                            "Loading…"
                        } else {
                            "This folder is empty."
                        };
                        ui.label(RichText::new(text).color(MUTED));
                    });
                } else if let Some(name) = draw_rows(ui, pane, show_dates) {
                    let base = pane.path.clone();
                    pane.open(&base, &name, files, &context);
                }
            });
        });

    let area = ui.interact(
        outer.response.rect,
        egui::Id::NULL.with(("pane area", pane.side as u8)),
        Sense::hover(),
    );
    // A drop from the other side is a copy to here.
    if area
        .dnd_hover_payload::<Side>()
        .is_some_and(|from| *from != pane.side)
    {
        ui.painter().rect_stroke(
            outer.response.rect,
            CornerRadius::same(10),
            Stroke::new(2.0, ACCENT),
            StrokeKind::Inside,
        );
    }
    if let Some(from) = area.dnd_release_payload::<Side>() {
        if *from != pane.side {
            copy = Some(*from);
        }
    }
    // Not while typing a folder's name.
    if area.contains_pointer() && !context.egui_wants_keyboard_input() {
        let (select_all, go_up) = ui.input(|i| {
            (
                i.modifiers.command && i.key_pressed(egui::Key::A),
                i.key_pressed(egui::Key::Backspace),
            )
        });
        if select_all {
            pane.select_all();
        }
        if go_up {
            if let Some(parent) = pane.parent.clone() {
                pane.open(&parent, "", files, &context);
            }
        }
    }
    copy
}

fn draw_copy_button(ui: &mut Ui, selected: usize, target: &CopyTarget) -> bool {
    let mut pressed = false;
    ui.horizontal(|ui| {
        let what = if selected == 0 {
            "Select something to copy".to_string()
        } else {
            format!("{} selected", count_of(selected))
        };
        ui.add(egui::Label::new(RichText::new(what).color(MUTED).size(12.0)).truncate());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            // Room is left for an arrow, drawn as the built-in fonts don't have one.
            let label = if target.arrow_after {
                format!("{}        ", target.label)
            } else {
                format!("        {}", target.label)
            };
            let enabled = selected > 0 && target.ready;
            let color = if enabled { Color32::WHITE } else { MUTED };
            let button = egui::Button::new(RichText::new(label).strong().color(color))
                .fill(if enabled { ACCENT } else { CARD_EDGE })
                .min_size(Vec2::new(0.0, 36.0));
            let response = ui.add_enabled(enabled, button);
            let (start, direction) = if target.arrow_after {
                (response.rect.right() - 28.0, 16.0)
            } else {
                (response.rect.left() + 28.0, -16.0)
            };
            ui.painter().arrow(
                egui::pos2(start, response.rect.center().y),
                Vec2::new(direction, 0.0),
                Stroke::new(1.6, color),
            );
            let response = match &target.folder {
                Some(folder) => response.on_hover_text(format!("Goes in: {folder}")),
                None => response,
            };
            pressed = response.clicked();
        });
    });
    pressed
}

fn draw_refused(ui: &mut Ui, their_name: &str) {
    ui.add_space(40.0);
    ui.vertical_centered(|ui| {
        ui.label(
            RichText::new("Their folders aren't shared")
                .size(15.0)
                .strong(),
        );
        ui.add_space(6.0);
        ui.label(
            RichText::new(format!(
                "{their_name} chose not to share its files in this session. You can still send \
                 files from your side: they'll be asked whether to save each one."
            ))
            .color(MUTED),
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, kind: EntryKind, size: u64, modified: u64, hidden: bool) -> DirEntry {
        DirEntry {
            name: name.to_string(),
            kind,
            size,
            modified,
            hidden,
            target: String::new(),
        }
    }

    fn pane() -> Pane {
        let mut pane = Pane::new(Side::ThisComputer);
        pane.show(Listing {
            path: "/here".to_string(),
            parent: Some("/".to_string()),
            entries: vec![
                entry("Home", EntryKind::Place, 0, 0, false),
                entry("b.txt", EntryKind::File, 100, 5, false),
                entry("a.txt", EntryKind::File, 300, 9, false),
                entry("zebra", EntryKind::Folder, 0, 1, false),
                entry(".hidden", EntryKind::File, 1, 1, true),
            ],
        });
        pane
    }

    fn order(pane: &Pane) -> Vec<&str> {
        pane.visible
            .iter()
            .map(|&n| pane.entries[n].name.as_str())
            .collect()
    }

    #[test]
    fn folders_stay_first_whichever_way_it_is_sorted() {
        let mut pane = pane();
        assert_eq!(order(&pane), ["zebra", "a.txt", "b.txt"]);
        pane.sort_by(Column::Name);
        assert_eq!(order(&pane), ["zebra", "b.txt", "a.txt"]);
        pane.sort_by(Column::Size);
        assert_eq!(order(&pane), ["zebra", "b.txt", "a.txt"]);
        pane.sort_by(Column::Size);
        assert_eq!(order(&pane), ["zebra", "a.txt", "b.txt"]);
        pane.sort_by(Column::Date);
        assert_eq!(order(&pane), ["zebra", "b.txt", "a.txt"]);
    }

    #[test]
    fn places_go_in_their_own_list() {
        let pane = pane();
        assert_eq!(pane.places.len(), 1);
        assert!(!order(&pane).contains(&"Home"));
    }

    #[test]
    fn hidden_files_only_show_when_asked_for() {
        let mut pane = pane();
        pane.show_hidden = true;
        pane.arrange();
        assert!(order(&pane).contains(&".hidden"));
    }

    #[test]
    fn clicking_selects_like_any_file_manager() {
        let mut pane = pane();
        let command = egui::Modifiers {
            command: true,
            ..egui::Modifiers::NONE
        };
        let shift = egui::Modifiers {
            shift: true,
            ..egui::Modifiers::NONE
        };
        pane.clicked(1, "a.txt", egui::Modifiers::NONE);
        assert_eq!(pane.selected_names(), ["a.txt"]);
        pane.clicked(2, "b.txt", egui::Modifiers::NONE);
        assert_eq!(pane.selected_names(), ["b.txt"]);
        pane.clicked(0, "zebra", command);
        assert_eq!(pane.selected_names(), ["zebra", "b.txt"]);
        pane.clicked(0, "zebra", command);
        assert_eq!(pane.selected_names(), ["b.txt"]);
        pane.clicked(0, "zebra", egui::Modifiers::NONE);
        pane.clicked(2, "b.txt", shift);
        assert_eq!(pane.selected_names(), ["zebra", "a.txt", "b.txt"]);
        pane.select_all();
        assert_eq!(pane.selected_names().len(), 3);
    }

    #[test]
    fn hidden_files_are_not_copied_when_they_are_not_on_show() {
        let mut pane = pane();
        pane.show_hidden = true;
        pane.arrange();
        pane.select_all();
        assert_eq!(pane.selected_names().len(), 4);
        pane.show_hidden = false;
        pane.arrange();
        assert_eq!(pane.selected_names().len(), 3);
    }

    #[test]
    fn going_to_another_folder_clears_the_selection_but_a_refresh_does_not() {
        let mut pane = pane();
        pane.clicked(1, "a.txt", egui::Modifiers::NONE);
        pane.show(Listing {
            path: "/here".to_string(),
            parent: None,
            entries: vec![entry("a.txt", EntryKind::File, 1, 1, false)],
        });
        assert_eq!(pane.selected_names(), ["a.txt"]);
        pane.show(Listing {
            path: "/elsewhere".to_string(),
            parent: None,
            entries: vec![entry("a.txt", EntryKind::File, 1, 1, false)],
        });
        assert!(pane.selected_names().is_empty());
    }

    #[test]
    fn long_paths_keep_their_end() {
        assert_eq!(path_tail("/home/me", 500.0), "/home/me");
        let long = format!("/{}/Downloads", "x".repeat(200));
        let shown = path_tail(&long, 200.0);
        assert!(
            shown.starts_with('…') && shown.ends_with("/Downloads"),
            "{shown}"
        );
        assert!(shown.chars().count() < 30);
    }

    #[test]
    fn short_paths_work_for_either_system() {
        assert_eq!(short_path("/home/me/Downloads"), "Downloads");
        assert_eq!(short_path("C:\\Users\\me\\Documents\\"), "Documents");
        assert_eq!(short_path("/"), "/");
        assert_eq!(short_path("C:\\"), "C:");
        assert_eq!(short_path(""), "");
    }
}
