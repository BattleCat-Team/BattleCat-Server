//! Host playlist policy. The proxy validates and persists edits before menus are refreshed.
use eframe::egui::{self, Color32};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::admin::{Admin, Purpose};
use crate::matches::Catalog;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Playlist {
    pub key: String,
    pub name: String,
    pub enabled: bool,
    pub modes: Vec<String>,
    pub maps: Vec<String>,
    pub minimum_players: u32,
    pub maximum_players: u32,
    pub revision: Option<String>,
    pub preset: bool,
    pub screen: i32,
}

#[derive(Deserialize)]
pub(crate) struct Unavailable { pub name: String, pub reason: String }

#[derive(Default)]
pub struct Editor {
    build: String,
    draft: Option<Playlist>,
    pending: bool,
    feedback: Option<(bool, String)>,
}

impl Editor {
    pub fn saved(&mut self, result: Result<Value, String>) -> bool {
        match result.and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string())) {
            Ok(playlist) => { self.draft = Some(playlist); true }
            Err(error) => { self.pending = false; self.feedback = Some((false, error)); false }
        }
    }

    pub fn synced(&mut self, result: Result<Value, String>) {
        self.pending = false;
        self.feedback = Some(match result {
            Ok(_) => (true, "Saved. Client menus updated.".into()),
            Err(error) => (false, format!("Saved; menu update failed: {error}")),
        });
    }

    pub fn show(&mut self, ui: &mut egui::Ui, admin: &Admin, catalogs: &[Catalog]) {
        if catalogs.is_empty() { return; }
        if !catalogs.iter().any(|c| c.build == self.build) { self.build.clone_from(&catalogs[0].build); }
        let previous = self.build.clone();
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("playlist-build").selected_text(catalogs.iter().find(|c| c.build == self.build).unwrap().label())
                .show_ui(ui, |ui| { for c in catalogs { ui.selectable_value(&mut self.build, c.build.clone(), c.label()); } });
            if ui.add_enabled(!self.pending, egui::Button::new("Update client menus")).clicked() {
                self.pending = true;
                admin.send(Purpose::PlaylistSync, "playlist-sync");
            }
        });
        if previous != self.build { self.draft = None; self.feedback = None; }
        let catalog = catalogs.iter().find(|c| c.build == self.build).unwrap();
        if self.draft.is_none() { self.draft = catalog.playlists.first().cloned(); }
        ui.add_space(10.0);
        if let Some((ok, text)) = &self.feedback {
            ui.colored_label(if *ok { Color32::LIGHT_GREEN } else { Color32::LIGHT_RED }, text);
            ui.add_space(8.0);
        }
        let editor_width = (ui.available_width() - 280.0).max(350.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(egui::vec2(260.0, ui.available_height()), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.horizontal(|ui| {
                    ui.strong("Playlists");
                    if ui.add_enabled(!self.pending, egui::Button::new("+ New")).clicked() {
                        let key = (1..).map(|i| format!("custom-{i}")).find(|k| !catalog.playlists.iter().any(|p| &p.key == k)).unwrap();
                        let mode = &catalog.modes[0].key;
                        self.draft = Some(Playlist { key, name: "Custom playlist".into(), enabled: true, modes: vec![mode.clone()],
                            maps: catalog.maps.iter().filter(|m| m.modes.contains(mode)).map(|m| m.key.clone()).collect(),
                            minimum_players: 2, maximum_players: 12, revision: None, preset: false, screen: 3 });
                        self.feedback = None;
                    }
                });
                ui.add_space(8.0);
                egui::ScrollArea::vertical().id_salt("host-playlists").show(ui, |ui| {
                    for p in &catalog.playlists {
                        let selected = self.draft.as_ref().is_some_and(|d| d.key == p.key);
                        let label = format!("{}{}", if p.enabled { "" } else { "○  " }, p.name);
                        if ui.add_enabled(!self.pending, egui::Button::new(label).selected(selected).min_size(egui::vec2(245.0, 34.0))).clicked() {
                            self.draft = Some(p.clone()); self.feedback = None;
                        }
                    }
                    if !catalog.unavailable.is_empty() {
                        ui.add_space(16.0);
                        ui.weak("Variants awaiting reconstruction");
                        for item in &catalog.unavailable { ui.add_enabled(false, egui::Button::new(&item.name)).on_disabled_hover_text(&item.reason); }
                    }
                });
            });
            ui.separator();
            ui.allocate_ui_with_layout(egui::vec2(editor_width, ui.available_height()), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_width(editor_width);
                let Some(draft) = &mut self.draft else { ui.weak("Select a playlist or create one."); return; };
                ui.add_enabled_ui(!self.pending, |ui| {
                    ui.heading(&draft.name);
                    ui.add_space(12.0);
                    egui::Grid::new("playlist-properties").spacing([18.0, 10.0]).show(ui, |ui| {
                        ui.label("Name"); ui.add_sized([290.0,ui.spacing().interact_size.y], egui::TextEdit::singleline(&mut draft.name).char_limit(128)); ui.end_row();
                        ui.label("Available in game"); ui.checkbox(&mut draft.enabled, "Enabled"); ui.end_row();
                        ui.label("Menu category");
                        egui::ComboBox::from_id_salt("playlist-category").selected_text(match draft.screen { 6 => "Vs Bots", 7 => "Tactical", _ => "Unranked" }).show_ui(ui, |ui| {
                            ui.selectable_value(&mut draft.screen, 3, "Unranked");
                            if catalog.features.iter().any(|f| f == "playPvE") { ui.selectable_value(&mut draft.screen, 6, "Vs Bots"); }
                            if catalog.features.iter().any(|f| f == "playHighlightedMode") { ui.selectable_value(&mut draft.screen, 7, "Tactical"); }
                        }); ui.end_row();
                        let maximum = if draft.screen == 6 { 6 } else { 24 };
                        draft.maximum_players = draft.maximum_players.min(maximum);
                        draft.minimum_players = draft.minimum_players.min(draft.maximum_players);
                        ui.label("Minimum players").on_hover_text("The lobby becomes ready at this count. Map handoff is the next development step.");
                        ui.add(egui::DragValue::new(&mut draft.minimum_players).range(2..=draft.maximum_players)); ui.end_row();
                        ui.label("Player limit");
                        egui::ComboBox::from_id_salt("playlist-capacity").selected_text(draft.maximum_players.to_string()).show_ui(ui, |ui| {
                            for n in [2,4,6,8,10,12,16,20,24].into_iter().filter(|n| *n <= maximum) { ui.selectable_value(&mut draft.maximum_players, n, n.to_string()); }
                        });
                        draft.minimum_players = draft.minimum_players.min(draft.maximum_players); ui.end_row();
                    });
                    ui.add_space(18.0);
                    let width = ui.available_width();
                    ui.horizontal_top(|ui| {
                        ui.allocate_ui_with_layout(egui::vec2(width * 0.4, 300.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                            ui.strong("Game modes");
                            egui::ScrollArea::vertical().id_salt("playlist-modes").max_height(280.0).show(ui, |ui| {
                                for m in &catalog.modes {
                                    let mut selected = draft.modes.contains(&m.key);
                                    if ui.checkbox(&mut selected, &m.name).changed() {
                                        if selected { draft.modes.push(m.key.clone()); } else { draft.modes.retain(|k| k != &m.key); }
                                        draft.maps.retain(|k| catalog.maps.iter().find(|m| &m.key == k).unwrap().modes.iter().any(|k| draft.modes.contains(k)));
                                    }
                                }
                            });
                        });
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.strong(format!("Map pool · {}", draft.maps.len()));
                                if ui.small_button("All").clicked() { draft.maps = catalog.maps.iter().filter(|m| m.modes.iter().any(|k| draft.modes.contains(k))).map(|m| m.key.clone()).collect(); }
                                if ui.small_button("None").clicked() { draft.maps.clear(); }
                            });
                            egui::ScrollArea::vertical().id_salt("playlist-maps").max_height(280.0).show(ui, |ui| {
                                for m in &catalog.maps {
                                    let mut selected = draft.maps.contains(&m.key);
                                    let compatible = m.modes.iter().any(|k| draft.modes.contains(k));
                                    if ui.add_enabled(compatible, egui::Checkbox::new(&mut selected, &m.name)).changed() {
                                        if selected { draft.maps.push(m.key.clone()); } else { draft.maps.retain(|k| k != &m.key); }
                                    }
                                }
                            });
                        });
                    });
                    ui.add_space(16.0);
                    let valid = !draft.name.trim().is_empty() && !draft.modes.is_empty() && !draft.maps.is_empty();
                    if ui.add_enabled(valid, egui::Button::new("Save playlist")).clicked() {
                        let mut payload = serde_json::to_value(&*draft).expect("playlist edit");
                        payload["build"] = self.build.clone().into();
                        admin.send_proxy(Purpose::PlaylistAction, &format!("playlist-save {payload}"));
                        self.pending = true; self.feedback = None;
                    }
                });
            });
        });
    }
}
