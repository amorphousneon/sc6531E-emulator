//! In-app custom keymap matrix editor with press-a-key capture, conflict
//! highlighting, live press indicator, and hot-reload onto the running VM.

use super::dialogs::{DialogPathsResult, pick_keymap_file_async, pick_save_keymap_async};
use super::theme;
use crate::config::{
    KNOWN_ACTIONS, KeyAction, KeymapProfile, MAX_MATRIX_DIM, default_label_for_sc_code,
    delete_custom_keymap, keymaps_dir, parse_hex_u8, slugify_keymap_name,
};
use crate::periph::keypad::rc;
use eframe::egui::{self, Align2, Color32, FontFamily, FontId, Layout, RichText, Rounding, Sense, Stroke, Vec2};
use std::path::PathBuf;
use std::sync::mpsc::Receiver;

/// Parse a host key name into an `egui::Key`, accepting both `Key::from_name`
/// spellings and `"Num0".."Num9"`.
pub fn parse_host_key(name: &str) -> Option<egui::Key> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(digit) = trimmed.strip_prefix("Num")
        && digit.len() == 1
        && digit.as_bytes()[0].is_ascii_digit()
    {
        return egui::Key::from_name(digit);
    }
    egui::Key::from_name(trimmed)
}

/// Action returned from [`KeymapEditor::show`] to the parent [`super::EmulatorApp`].
#[derive(Default)]
pub struct KeymapEditorResult {
    pub close: bool,
    /// When set, hot-reload this profile onto the running bus immediately.
    pub apply_live: Option<(KeymapProfile, Option<PathBuf>)>,
    /// Refresh the toolbar's custom keymap list (after save/delete/load).
    pub refresh_custom_list: bool,
    /// If a custom file was deleted while active, switch back to chip default.
    pub deleted_path: Option<PathBuf>,
}

enum KeymapDialog {
    Load(Receiver<DialogPathsResult>),
    SaveAs(Receiver<DialogPathsResult>),
}

enum PendingDiscard {
    NewPreset(KeymapProfile),
    LoadFile,
    Close,
}

/// Interactive `rows × cols` keymap matrix editor window.
pub struct KeymapEditor {
    draft: KeymapProfile,
    /// Reference matrix used by "Reset cell".
    base: KeymapProfile,
    /// Last saved or loaded snapshot (used for unsaved-changes confirmation).
    saved_snapshot: KeymapProfile,
    /// Backing file path on disk (`None` for unsaved or built-in preset clones).
    file_path: Option<PathBuf>,
    selected_cell: Option<(u8, u8)>,
    /// When `Some((r, c))`, the next physical key press binds that cell.
    capturing: Option<(u8, u8)>,
    /// Editable hex code buffer for the selected cell inspector.
    hex_input: String,
    hex_cell: Option<(u8, u8)>,
    pending_dialog: Option<KeymapDialog>,
    pending_discard: Option<PendingDiscard>,
    status_ok: Option<String>,
    status_err: Option<String>,
    /// Confirm dialog state before deleting a file on disk.
    confirm_delete: bool,
}

impl KeymapEditor {
    pub fn new(profile: KeymapProfile, file_path: Option<PathBuf>) -> Self {
        let base = profile.clone();
        let saved_snapshot = profile.clone();
        let selected_cell = Some((0, 0));
        let hex_input = profile
            .get(0, 0)
            .and_then(|a| a.sc_code)
            .map(|c| format!("0x{c:02X}"))
            .unwrap_or_default();
        Self {
            draft: profile,
            base,
            saved_snapshot,
            file_path,
            selected_cell,
            capturing: None,
            hex_input,
            hex_cell: selected_cell,
            pending_dialog: None,
            pending_discard: None,
            status_ok: None,
            status_err: None,
            confirm_delete: false,
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.draft != self.saved_snapshot
    }

    fn apply_preset(&mut self, preset: KeymapProfile) {
        let mut cloned = preset.clone();
        cloned.name = format!("{} (Custom)", preset.name);
        self.base = preset;
        self.saved_snapshot = cloned.clone();
        self.draft = cloned;
        self.file_path = None;
        self.selected_cell = Some((0, 0));
        self.hex_cell = None;
        self.capturing = None;
        self.confirm_delete = false;
        self.pending_discard = None;
        self.status_ok = Some("Created draft from preset".to_string());
        self.status_err = None;
    }

    fn begin_load_dialog(&mut self, ctx: &egui::Context) {
        self.capturing = None;
        self.pending_discard = None;
        let start = self
            .file_path
            .as_ref()
            .and_then(|p| p.parent().map(PathBuf::from))
            .or_else(|| Some(keymaps_dir()));
        let rx = pick_keymap_file_async(ctx.clone(), start);
        self.pending_dialog = Some(KeymapDialog::Load(rx));
    }

    pub fn is_capturing(&self) -> bool {
        self.capturing.is_some()
    }

    fn sync_hex_input(&mut self) {
        if self.hex_cell != self.selected_cell {
            self.hex_cell = self.selected_cell;
            self.hex_input = self
                .selected_cell
                .and_then(|(r, c)| self.draft.get(r, c))
                .and_then(|a| a.sc_code)
                .map(|c| format!("0x{c:02X}"))
                .unwrap_or_default();
        }
    }

    fn poll_dialog(&mut self, ctx: &egui::Context, result: &mut KeymapEditorResult) {
        enum Done {
            Load(DialogPathsResult),
            SaveAs(DialogPathsResult),
            Disconnected,
        }
        let done = match &self.pending_dialog {
            Some(KeymapDialog::Load(rx)) => match rx.try_recv() {
                Ok(r) => Some(Done::Load(r)),
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(80));
                    None
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Done::Disconnected),
            },
            Some(KeymapDialog::SaveAs(rx)) => match rx.try_recv() {
                Ok(r) => Some(Done::SaveAs(r)),
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(80));
                    None
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Done::Disconnected),
            },
            None => None,
        };
        let Some(done) = done else {
            return;
        };
        self.pending_dialog = None;
        match done {
            Done::Load(res) => {
                if let Some(err) = res.error {
                    self.status_err = Some(err);
                    self.status_ok = None;
                } else if let Some(path) = res.paths.into_iter().next() {
                    match KeymapProfile::load_from_file(&path) {
                        Ok(km) => {
                            self.base = km.clone();
                            self.saved_snapshot = km.clone();
                            self.draft = km;
                            self.file_path = Some(path.clone());
                            self.selected_cell = Some((0, 0));
                            self.hex_cell = None;
                            self.capturing = None;
                            self.confirm_delete = false;
                            self.pending_discard = None;
                            self.status_ok = Some(format!("Loaded {}", path.display()));
                            self.status_err = None;
                            result.refresh_custom_list = true;
                        }
                        Err(err) => {
                            self.status_err = Some(err);
                            self.status_ok = None;
                        }
                    }
                }
            }
            Done::SaveAs(res) => {
                if let Some(err) = res.error {
                    self.status_err = Some(err);
                    self.status_ok = None;
                } else if let Some(mut path) = res.paths.into_iter().next() {
                    if path.extension().is_none() {
                        path.set_extension("toml");
                    }
                    self.save_to(path, result);
                }
            }
            Done::Disconnected => {
                self.status_err = Some("File dialog thread ended unexpectedly".to_string());
            }
        }
    }

    fn save_to(&mut self, path: PathBuf, result: &mut KeymapEditorResult) {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if KeymapProfile::by_preset_name(stem).is_some() {
            self.status_err = Some(format!(
                "Name '{stem}' shadows a built-in preset (sc6531e/ipro/mixx); rename or use Save As…"
            ));
            self.status_ok = None;
            return;
        }
        match self.draft.save_to_file(&path) {
            Ok(()) => {
                self.file_path = Some(path.clone());
                self.base = self.draft.clone();
                self.saved_snapshot = self.draft.clone();
                self.confirm_delete = false;
                self.pending_discard = None;
                self.status_ok = Some(format!("Saved {}", path.display()));
                self.status_err = None;
                result.refresh_custom_list = true;
                result.apply_live = Some((self.draft.clone(), self.file_path.clone()));
            }
            Err(err) => {
                self.status_err = Some(err);
                self.status_ok = None;
            }
        }
    }

    fn handle_capture(&mut self, ctx: &egui::Context) {
        let Some((r, c)) = self.capturing else {
            return;
        };
        let mut captured_event: Option<Result<Option<String>, ()>> = None;
        ctx.input(|inp| {
            for ev in &inp.events {
                if let egui::Event::Key {
                    key,
                    pressed: true,
                    repeat: false,
                    ..
                } = ev
                {
                    match key {
                        egui::Key::Escape => {
                            captured_event = Some(Err(()));
                            break;
                        }
                        egui::Key::Backspace => {
                            captured_event = Some(Ok(None));
                            break;
                        }
                        other => {
                            let name = other.name().to_string();
                            captured_event = Some(Ok(Some(name)));
                            break;
                        }
                    }
                }
            }
        });
        match captured_event {
            Some(Err(())) => {
                self.capturing = None;
            }
            Some(Ok(None)) => {
                if let Some(Some(action)) = self.draft.get_mut(r, c) {
                    action.host_key = None;
                }
                self.capturing = None;
                self.status_ok = Some(format!("Unbound host key for ({r}, {c})"));
                self.status_err = None;
            }
            Some(Ok(Some(key_name))) => {
                let slot = self.draft.get_mut(r, c);
                if let Some(cell) = slot {
                    if let Some(action) = cell {
                        action.host_key = Some(key_name.clone());
                    } else {
                        *cell = Some(KeyAction {
                            label: format!("R{r}C{c}"),
                            sc_code: None,
                            host_key: Some(key_name.clone()),
                        });
                    }
                }
                self.capturing = None;
                self.status_ok = Some(format!("Bound ({r}, {c}) to '{key_name}'"));
                self.status_err = None;
            }
            None => {}
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, live_hw_code: u8) -> KeymapEditorResult {
        let mut result = KeymapEditorResult::default();
        self.poll_dialog(ctx, &mut result);
        if self.capturing.is_some() {
            self.handle_capture(ctx);
        }
        self.sync_hex_input();

        let conflicts = self.draft.host_key_conflicts();
        let live_cell = self.draft.cell_for_hw_code(live_hw_code);
        let dialog_open = self.pending_dialog.is_some();

        let mut open = true;
        let mut close_btn = false;

        egui::Window::new("Custom Keymap Editor")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([900.0, 660.0])
            .min_size([740.0, 540.0])
            .show(ctx, |ui| {
                // Top metadata + dimension controls.
                theme::section_card(ui, "Profile", |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Name:");
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.draft.name)
                                .desired_width(220.0)
                                .hint_text("My Custom Keymap"),
                        );
                        if resp.gained_focus() {
                            self.capturing = None;
                        }

                        ui.separator();
                        ui.label("Rows:");
                        let mut rows = self.draft.rows as i32;
                        if ui
                            .add(egui::DragValue::new(&mut rows).clamp_range(1..=MAX_MATRIX_DIM as i32))
                            .changed()
                        {
                            self.draft.resize(rows as u8, self.draft.cols);
                            if let Some((sr, sc)) = self.selected_cell
                                && (sr >= self.draft.rows || sc >= self.draft.cols)
                            {
                                self.selected_cell = Some((0, 0));
                                self.hex_cell = None;
                                self.capturing = None;
                            }
                        }
                        ui.label("Cols:");
                        let mut cols = self.draft.cols as i32;
                        if ui
                            .add(egui::DragValue::new(&mut cols).clamp_range(1..=MAX_MATRIX_DIM as i32))
                            .changed()
                        {
                            self.draft.resize(self.draft.rows, cols as u8);
                            if let Some((sr, sc)) = self.selected_cell
                                && (sr >= self.draft.rows || sc >= self.draft.cols)
                            {
                                self.selected_cell = Some((0, 0));
                                self.hex_cell = None;
                                self.capturing = None;
                            }
                        }

                        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                            if let Some(p) = &self.file_path {
                                let name = p
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_default();
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(name).small().color(theme::MUTED),
                                    )
                                    .selectable(false),
                                )
                                .on_hover_text(p.display().to_string());
                            } else {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new("unsaved").small().color(theme::MUTED),
                                    )
                                    .selectable(false),
                                );
                            }
                        });
                    });
                });

                ui.add_space(10.0);

                // Action toolbar.
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                    egui::ComboBox::from_id_source("km_new_preset")
                        .selected_text("New from preset…")
                        .show_ui(ui, |ui| {
                            for (_id, preset) in KeymapProfile::built_in_presets() {
                                if ui.selectable_label(false, &preset.name).clicked() {
                                    if self.is_dirty() {
                                        self.pending_discard =
                                            Some(PendingDiscard::NewPreset(preset));
                                    } else {
                                        self.apply_preset(preset);
                                    }
                                }
                            }
                        });
                    if ui.add_enabled(!dialog_open, egui::Button::new("Load file…")).clicked() {
                        if self.is_dirty() {
                            self.pending_discard = Some(PendingDiscard::LoadFile);
                        } else {
                            self.begin_load_dialog(ctx);
                        }
                    }
                    if ui.add_enabled(!dialog_open, egui::Button::new("Save")).clicked() {
                        self.capturing = None;
                        if let Some(existing) = self.file_path.clone() {
                            self.save_to(existing, &mut result);
                        } else {
                            let slug = slugify_keymap_name(&self.draft.name);
                            let target = keymaps_dir().join(format!("{slug}.toml"));
                            if KeymapProfile::by_preset_name(&slug).is_some() {
                                self.status_err = Some(format!(
                                    "Name '{slug}' shadows a built-in preset (sc6531e/ipro/mixx); rename or use Save As…"
                                ));
                                self.status_ok = None;
                            } else if target.exists() {
                                self.status_err = Some(format!(
                                    "{} already exists; rename the keymap or use Save As… to overwrite",
                                    target.display()
                                ));
                                self.status_ok = None;
                            } else {
                                self.save_to(target, &mut result);
                            }
                        }
                    }
                    if ui.add_enabled(!dialog_open, egui::Button::new("Save As…")).clicked() {
                        self.capturing = None;
                        let suggested = format!("{}.toml", slugify_keymap_name(&self.draft.name));
                        let start = self
                            .file_path
                            .as_ref()
                            .and_then(|p| p.parent().map(PathBuf::from))
                            .or_else(|| Some(keymaps_dir()));
                        let rx = pick_save_keymap_async(ctx.clone(), start, suggested);
                        self.pending_dialog = Some(KeymapDialog::SaveAs(rx));
                    }
                    let can_delete = self.file_path.as_ref().is_some_and(|p| p.is_file());
                    if self.confirm_delete && can_delete {
                        if theme::danger_small_button(ui, "Confirm Delete").clicked() {
                            if let Some(path) = self.file_path.take() {
                                match delete_custom_keymap(&path) {
                                    Ok(()) => {
                                        self.confirm_delete = false;
                                        self.status_ok = Some(format!("Deleted {}", path.display()));
                                        self.status_err = None;
                                        result.refresh_custom_list = true;
                                        result.deleted_path = Some(path);
                                    }
                                    Err(err) => {
                                        self.file_path = Some(path);
                                        self.confirm_delete = false;
                                        self.status_err = Some(err);
                                    }
                                }
                            }
                        }
                        if ui.button("Cancel").clicked() {
                            self.confirm_delete = false;
                        }
                    } else if ui
                        .add_enabled(can_delete && !dialog_open, egui::Button::new("Delete custom"))
                        .clicked()
                    {
                        self.confirm_delete = true;
                    }
                    ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::primary_button(ui, "Apply live").clicked() {
                            self.capturing = None;
                            result.apply_live = Some((self.draft.clone(), self.file_path.clone()));
                            self.status_ok = Some(format!(
                                "Applied '{}' live (no reboot)",
                                self.draft.name
                            ));
                            self.status_err = None;
                        }
                    });
                });

                ui.add_space(6.0);

                // Banners.
                if let Some((r, c)) = self.capturing {
                    let _ = theme::info_banner(
                        ui,
                        &format!(
                            "Press a host key to bind cell ({r}, {c}) — Esc to cancel, Backspace to unbind."
                        ),
                    );
                } else if !conflicts.is_empty() {
                    let summary: Vec<String> = conflicts
                        .iter()
                        .map(|(k, coords)| {
                            let list: Vec<String> =
                                coords.iter().map(|(r, c)| format!("({r},{c})")).collect();
                            format!("'{k}': {}", list.join(", "))
                        })
                        .collect();
                    let _ = theme::warning_banner(
                        ui,
                        &format!("Host key conflict — {}", summary.join(" · ")),
                    );
                } else if let Some(err) = &self.status_err {
                    let _ = theme::error_banner(ui, err);
                } else if let Some(ok) = &self.status_ok {
                    let _ = theme::info_banner(ui, ok);
                }

                ui.add_space(8.0);

                // Matrix grid inside a clean recessed surface.
                let grid_h = (ui.available_height() - 168.0).max(200.0);
                egui::Frame::none()
                    .fill(theme::INPUT_BG)
                    .stroke(Stroke::new(1.0_f32, theme::BORDER))
                    .rounding(Rounding::same(9.0))
                    .inner_margin(egui::Margin::same(12.0))
                    .show(ui, |ui| {
                egui::ScrollArea::both()
                    .id_source("keymap_matrix_scroll")
                    .max_height(grid_h)
                    .show(ui, |ui| {
                        let cell_w = 94.0_f32;
                        let cell_h = 62.0_f32;
                        let row_hdr_w = 30.0_f32;
                        let gap = 6.0_f32;

                        // Column header row.
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            ui.add_space(row_hdr_w);
                            for c in 0..self.draft.cols {
                                let (rect, _) =
                                    ui.allocate_exact_size(Vec2::new(cell_w, 18.0), Sense::hover());
                                ui.painter().text(
                                    rect.center(),
                                    Align2::CENTER_CENTER,
                                    format!("C{c}"),
                                    FontId::new(11.0, FontFamily::Monospace),
                                    theme::MUTED,
                                );
                            }
                        });

                        for r in 0..self.draft.rows {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = gap;
                                let (hdr, _) = ui.allocate_exact_size(
                                    Vec2::new(row_hdr_w, cell_h),
                                    Sense::hover(),
                                );
                                ui.painter().text(
                                    hdr.center(),
                                    Align2::CENTER_CENTER,
                                    format!("R{r}"),
                                    FontId::new(11.0, FontFamily::Monospace),
                                    theme::MUTED,
                                );

                                for c in 0..self.draft.cols {
                                    let action = self.draft.get(r, c);
                                    let hw_byte = rc(r, c);
                                    let is_selected = self.selected_cell == Some((r, c));
                                    let is_capturing = self.capturing == Some((r, c));
                                    let is_live = live_cell == Some((r, c));
                                    let conflict_list = action
                                        .and_then(|a| a.host_key.as_deref())
                                        .map(|k| k.trim().to_ascii_lowercase())
                                        .and_then(|k| conflicts.get(&k));
                                    let has_conflict = conflict_list.is_some();

                                    let (rect, resp) = ui.allocate_exact_size(
                                        Vec2::new(cell_w, cell_h),
                                        Sense::click(),
                                    );
                                    let bg = if is_capturing {
                                        Color32::from_rgba_unmultiplied(0x3B, 0x82, 0xF6, 0x45)
                                    } else if is_live {
                                        Color32::from_rgba_unmultiplied(0x22, 0xC5, 0x5E, 0x42)
                                    } else if is_selected {
                                        Color32::from_rgba_unmultiplied(0x3B, 0x82, 0xF6, 0x26)
                                    } else if has_conflict {
                                        Color32::from_rgba_unmultiplied(0xEA, 0xB3, 0x08, 0x22)
                                    } else if resp.hovered() {
                                        theme::HOVER
                                    } else {
                                        theme::CARD
                                    };
                                    let stroke = if is_capturing {
                                        Stroke::new(2.0_f32, theme::PRIMARY)
                                    } else if is_live {
                                        Stroke::new(2.0_f32, theme::SUCCESS)
                                    } else if has_conflict {
                                        Stroke::new(1.5_f32, theme::WARNING)
                                    } else if is_selected {
                                        Stroke::new(1.5_f32, theme::PRIMARY)
                                    } else {
                                        Stroke::new(1.0_f32, theme::BORDER)
                                    };

                                    let painter = ui.painter().with_clip_rect(rect);
                                    painter.rect(rect, Rounding::same(6.0), bg, stroke);

                                    // Top row: (r,c) and hw byte.
                                    painter.text(
                                        rect.min + Vec2::new(6.0, 5.0),
                                        Align2::LEFT_TOP,
                                        format!("({r},{c})"),
                                        FontId::new(9.5, FontFamily::Monospace),
                                        theme::MUTED,
                                    );
                                    painter.text(
                                        egui::pos2(rect.max.x - 6.0, rect.min.y + 5.0),
                                        Align2::RIGHT_TOP,
                                        format!("0x{hw_byte:02X}"),
                                        FontId::new(9.5, FontFamily::Monospace),
                                        theme::MUTED,
                                    );

                                    // Center: logical phone key label.
                                    let label = action
                                        .map(|a| a.label.as_str())
                                        .filter(|s| !s.is_empty())
                                        .unwrap_or("—");
                                    painter.text(
                                        egui::pos2(rect.center().x, rect.center().y - 1.0),
                                        Align2::CENTER_CENTER,
                                        label,
                                        FontId::new(13.0, FontFamily::Proportional),
                                        if action.is_some() { theme::TEXT } else { theme::MUTED },
                                    );

                                    // Bottom: bound host key badge.
                                    let host_text = if is_capturing {
                                        "press key…"
                                    } else {
                                        action
                                            .and_then(|a| a.host_key.as_deref())
                                            .filter(|s| !s.is_empty())
                                            .unwrap_or("unbound")
                                    };
                                    let host_color = if is_capturing {
                                        theme::PRIMARY_HOVER
                                    } else if has_conflict {
                                        theme::WARNING
                                    } else if action.and_then(|a| a.host_key.as_ref()).is_some() {
                                        Color32::from_rgb(0xA5, 0xD8, 0xFF)
                                    } else {
                                        theme::MUTED
                                    };
                                    painter.text(
                                        egui::pos2(rect.center().x, rect.max.y - 6.0),
                                        Align2::CENTER_BOTTOM,
                                        host_text,
                                        FontId::new(10.0, FontFamily::Monospace),
                                        host_color,
                                    );

                                    if resp.hovered() {
                                        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                                    }
                                    let mut tip = format!("Cell ({r}, {c}) · KPD_KEY_STATUS=0x{hw_byte:02X}");
                                    if let Some(sc) = action.and_then(|a| a.sc_code) {
                                        tip.push_str(&format!(" · sc_code=0x{sc:02X}"));
                                    }
                                    if let Some(list) = conflict_list {
                                        let others: Vec<String> = list
                                            .iter()
                                            .filter(|&&coord| coord != (r, c))
                                            .map(|(or, oc)| format!("({or},{oc})"))
                                            .collect();
                                        tip.push_str(&format!(
                                            "\nConflict with {}",
                                            others.join(", ")
                                        ));
                                    }
                                    if resp.on_hover_text(tip).clicked() {
                                        self.selected_cell = Some((r, c));
                                        self.hex_cell = None;
                                        self.capturing = Some((r, c));
                                    }
                                }
                            });
                            ui.add_space(6.0);
                        }
                    });
                    });

                ui.add_space(10.0);

                // Selected cell inspector (two clean, aligned rows).
                theme::section_card(ui, "Selected Cell", |ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(10.0, 8.0);
                    let Some((r, c)) = self.selected_cell else {
                        ui.label("Click any cell in the grid to inspect or rebind.");
                        return;
                    };
                    let hw_byte = rc(r, c);
                    ui.horizontal(|ui| {
                        theme::badge(
                            ui,
                            format!("({r}, {c}) · 0x{hw_byte:02X}"),
                            theme::BADGE_INFO_FG,
                            theme::BADGE_INFO_BG,
                        );
                        ui.add_space(4.0);

                        // Logical action preset dropdown.
                        let current_preset_label = self
                            .draft
                            .get(r, c)
                            .map(|a| a.label.clone())
                            .unwrap_or_else(|| "(empty)".to_string());
                        egui::ComboBox::from_id_source("km_cell_action")
                            .selected_text(current_preset_label)
                            .width(100.0)
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(self.draft.get(r, c).is_none(), "(empty)")
                                    .clicked()
                                {
                                    self.draft.set(r, c, None);
                                    self.hex_cell = None;
                                    self.capturing = None;
                                }
                                for &(label, code) in KNOWN_ACTIONS {
                                    let selected = self
                                        .draft
                                        .get(r, c)
                                        .and_then(|a| a.sc_code)
                                        == Some(code);
                                    if ui
                                        .selectable_label(selected, format!("{label} (0x{code:02X})"))
                                        .clicked()
                                    {
                                        let keep_host = self
                                            .draft
                                            .get(r, c)
                                            .and_then(|a| a.host_key.clone());
                                        self.draft.set(
                                            r,
                                            c,
                                            Some(KeyAction {
                                                label: label.to_string(),
                                                sc_code: Some(code),
                                                host_key: keep_host,
                                            }),
                                        );
                                        self.hex_cell = None;
                                        self.capturing = None;
                                    }
                                }
                            });

                        // Editable label.
                        ui.label("Label:");
                        let mut label_buf = self
                            .draft
                            .get(r, c)
                            .map(|a| a.label.clone())
                            .unwrap_or_default();
                        let label_resp = ui.add(
                            egui::TextEdit::singleline(&mut label_buf)
                                .desired_width(84.0)
                                .hint_text("OK"),
                        );
                        if label_resp.gained_focus() {
                            self.capturing = None;
                        }
                        if label_resp.changed() {
                            if let Some(Some(action)) = self.draft.get_mut(r, c) {
                                action.label = label_buf;
                            } else if !label_buf.trim().is_empty() {
                                self.draft.set(
                                    r,
                                    c,
                                    Some(KeyAction {
                                        label: label_buf,
                                        sc_code: None,
                                        host_key: None,
                                    }),
                                );
                            }
                        }

                        // Optional raw hex sc_code (e.g. 0x70).
                        ui.label("Hex:");
                        let hex_resp = ui.add(
                            egui::TextEdit::singleline(&mut self.hex_input)
                                .desired_width(60.0)
                                .hint_text("0x70"),
                        );
                        if hex_resp.gained_focus() {
                            self.capturing = None;
                        }
                        if hex_resp.changed() {
                            let trimmed = self.hex_input.trim();
                            if trimmed.is_empty() {
                                if let Some(Some(action)) = self.draft.get_mut(r, c) {
                                    action.sc_code = None;
                                }
                                self.status_err = None;
                            } else {
                                match parse_hex_u8(trimmed) {
                                    Ok(code) => {
                                        if let Some(Some(action)) = self.draft.get_mut(r, c) {
                                            action.sc_code = Some(code);
                                        } else {
                                            self.draft.set(
                                                r,
                                                c,
                                                Some(KeyAction {
                                                    label: default_label_for_sc_code(code),
                                                    sc_code: Some(code),
                                                    host_key: None,
                                                }),
                                            );
                                        }
                                        self.status_err = None;
                                    }
                                    Err(err) => {
                                        self.status_err = Some(err);
                                        self.status_ok = None;
                                    }
                                }
                            }
                        }
                    });

                    ui.horizontal(|ui| {
                        let bound = self
                            .draft
                            .get(r, c)
                            .and_then(|a| a.host_key.as_deref())
                            .unwrap_or("(unbound)");
                        ui.label(format!("Host key: {bound}"));
                        if ui.button("Capture key…").clicked() {
                            self.capturing = Some((r, c));
                        }
                        if ui
                            .add_enabled(
                                self.draft.get(r, c).and_then(|a| a.host_key.as_ref()).is_some(),
                                egui::Button::new("Clear host key"),
                            )
                            .clicked()
                        {
                            if let Some(Some(action)) = self.draft.get_mut(r, c) {
                                action.host_key = None;
                            }
                            self.capturing = None;
                        }
                        if ui.button("Reset cell").clicked() {
                            let orig = self.base.get(r, c).cloned();
                            self.draft.set(r, c, orig);
                            self.hex_cell = None;
                            self.capturing = None;
                        }
                        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Close").clicked() {
                                close_btn = true;
                            }
                        });
                    });
                });
                if let Some(pending) = &self.pending_discard {
                    let msg = match pending {
                        PendingDiscard::NewPreset(_) => "Discard unsaved changes and load preset?",
                        PendingDiscard::LoadFile => "Discard unsaved changes and open another file?",
                        PendingDiscard::Close => "Discard unsaved changes and close the editor?",
                    };
                    let mut confirm_discard = false;
                    let mut cancel_discard = false;
                    ui.add_space(6.0);
                    theme::warning_banner(ui, msg);
                    ui.horizontal(|ui| {
                        if theme::danger_small_button(ui, "Discard").clicked() {
                            confirm_discard = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel_discard = true;
                        }
                    });
                    if cancel_discard {
                        self.pending_discard = None;
                    } else if confirm_discard {
                        match self.pending_discard.take() {
                            Some(PendingDiscard::NewPreset(preset)) => self.apply_preset(preset),
                            Some(PendingDiscard::LoadFile) => self.begin_load_dialog(ctx),
                            Some(PendingDiscard::Close) => result.close = true,
                            None => {}
                        }
                    }
                }
            });

        if (!open || close_btn) && !result.close {
            if self.is_dirty() {
                self.pending_discard = Some(PendingDiscard::Close);
            } else {
                result.close = true;
            }
        }
        result
    }
}
