//! Editor for the rewards track. The backend checks an edit, saves it in its data folder and uses it at once.
use std::collections::{BTreeSet, HashMap};

use eframe::egui::{self, Color32, RichText};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::admin::{Admin, Purpose};

fn yes() -> bool { true }
fn is_yes(value: &bool) -> bool { *value }

#[derive(Clone, PartialEq, Deserialize, Serialize)]
struct Config {
    #[serde(default = "yes")]
    enabled: bool,
    #[serde(default)]
    xp: Xp,
    tracks: Vec<Track>,
}

/// What earns XP in the track.
#[derive(Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
struct Xp {
    player_xp: f64,
    daily_challenges: f64,
    per_match: u32,
    per_win: u32,
}

impl Default for Xp {
    fn default() -> Self { Self { player_xp: 1.0, daily_challenges: 1.0, per_match: 0, per_win: 0 } }
}

#[derive(Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Track {
    id: String,
    #[serde(default = "yes", skip_serializing_if = "is_yes")]
    enabled: bool,
    name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    starts_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ends_at: Option<String>,
    xp_per_tier: u32,
    tiers: Vec<Tier>,
}

#[derive(Clone, Default, PartialEq, Deserialize, Serialize)]
struct Tier {
    /// Its own cost; None for the track's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    xp: Option<u32>,
    rewards: Vec<Reward>,
}

#[derive(Clone, PartialEq, Deserialize, Serialize)]
struct Reward {
    item: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    quantity: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

/// An item a track may give.
#[derive(Clone, Deserialize)]
struct Item {
    item: String,
    name: String,
    file: String,
    /// The file's name, or the image's where one file holds several items.
    label: String,
    category: String,
    rarity: Option<String>,
}

impl Item {
    fn rarity(&self) -> &str { self.rarity.as_deref().unwrap_or("Common") }
}

#[derive(Default)]
pub struct Editor {
    asked: bool,
    pending: bool,
    custom: bool,
    saved: Option<Config>,
    draft: Option<Config>,
    items: Vec<Item>,
    /// Store UID and file name (lower case) -> place in `items`.
    index: HashMap<String, usize>,
    track: usize,
    tier: usize,
    category: String,
    search: String,
    confirm: Option<Confirm>,
    feedback: Option<(bool, String)>,
}

#[derive(Clone, Copy, PartialEq)]
enum Confirm { DeleteTrack, UseDefault }

const MAX_REWARDS: usize = 4;

impl Editor {
    pub fn poll(&mut self, admin: &Admin) {
        if !self.asked {
            self.asked = true;
            admin.send_backend(Purpose::RewardsItems, "rewards-items");
            admin.send_backend(Purpose::RewardsTrack, "rewards-track");
        }
    }

    pub fn receive_items(&mut self, result: Result<Value, String>) {
        match result.and_then(|value| serde_json::from_value::<Vec<Item>>(value).map_err(|error| error.to_string())) {
            Ok(mut items) => {
                items.sort_by(|a, b| (&a.category, &a.name, &a.label).cmp(&(&b.category, &b.name, &b.label)));
                self.index = items.iter().enumerate().flat_map(|(at, item)| [(item.file.clone(), at), (item.item.to_lowercase(), at)]).collect();
                self.items = items;
            }
            Err(error) => self.feedback = Some((false, error)),
        }
    }

    /// The configuration in force, after opening the page or `saving` an edit.
    pub fn receive(&mut self, result: Result<Value, String>, saving: bool) {
        self.pending = false;
        let config = result.and_then(|mut value| {
            self.custom = value["custom"].as_bool() == Some(true);
            let problem = value["error"].as_str().map(str::to_owned);
            serde_json::from_value::<Config>(value["config"].take()).map(|config| (config, problem)).map_err(|error| error.to_string())
        });
        match config {
            Ok((config, problem)) => {
                self.feedback = problem.map(|problem| (false, format!("The saved file is not used: {problem}")))
                    .or_else(|| saving.then(|| (true, "Saved. Players see it the next time they start the game.".into())));
                self.track = self.track.min(config.tracks.len().saturating_sub(1));
                self.saved = Some(config.clone());
                self.draft = Some(config);
            }
            Err(error) => self.feedback = Some((false, error)),
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, admin: &Admin) {
        ui.heading("Rewards track");
        ui.label(RichText::new("The game's battle pass screen as a free track: players earn XP and unlock an item at each tier. Season 3 only.").weak());
        if let Some((ok, text)) = &self.feedback {
            ui.colored_label(if *ok { Color32::LIGHT_GREEN } else { Color32::LIGHT_RED }, text);
        }
        if self.draft.is_none() {
            ui.add_space(8.0);
            if !self.pending && self.feedback.is_some() && ui.button("Try again").clicked() { self.asked = false; self.feedback = None; }
            return;
        }
        ui.add_space(8.0);
        self.actions(ui, admin);
        ui.separator();
        ui.add_enabled_ui(!self.pending, |ui| ui.horizontal_top(|ui| {
            let height = ui.available_height();
            let column = |ui: &mut egui::Ui, width: f32, add: &mut dyn FnMut(&mut egui::Ui)| {
                ui.allocate_ui_with_layout(egui::vec2(width, height), egui::Layout::top_down(egui::Align::Min), |ui| { ui.set_width(width); add(ui); });
            };
            let rest = (ui.available_width() - 240.0).max(560.0);
            column(ui, 210.0, &mut |ui| self.tracks(ui));
            ui.separator();
            column(ui, rest * 0.56, &mut |ui| self.tiers(ui));
            ui.separator();
            column(ui, rest * 0.4, &mut |ui| self.picker(ui));
        }));
    }

    fn actions(&mut self, ui: &mut egui::Ui, admin: &Admin) {
        let changed = self.draft != self.saved;
        ui.horizontal(|ui| {
            if ui.add_enabled(changed && !self.pending, egui::Button::new("Save")).clicked() {
                let json = serde_json::to_string(&self.draft).expect("rewards track");
                self.pending = true;
                admin.send_backend(Purpose::RewardsSave, &format!("rewards-track-save {json}"));
            }
            if ui.add_enabled(changed && !self.pending, egui::Button::new("Undo changes")).clicked() {
                self.draft.clone_from(&self.saved);
                self.feedback = None;
                self.track = 0;
            }
            if self.custom && ui.add_enabled(!self.pending, egui::Button::new("Use the shipped tracks")).clicked() { self.confirm = Some(Confirm::UseDefault); }
            if changed { ui.weak("Unsaved changes"); }
        });
        if self.confirm == Some(Confirm::UseDefault) {
            ui.horizontal(|ui| {
                ui.label("Replace your tracks with the ones shipped with the server? Players keep what they earned.");
                if ui.button("Replace").clicked() {
                    self.confirm = None;
                    self.pending = true;
                    admin.send_backend(Purpose::RewardsSave, "rewards-track-default");
                } else if ui.button("Cancel").clicked() { self.confirm = None; }
            });
        }
    }

    fn tracks(&mut self, ui: &mut egui::Ui) {
        let Some(config) = &mut self.draft else { return };
        ui.checkbox(&mut config.enabled, "Show the rewards track");
        ui.add_space(6.0);
        ui.strong("XP");
        egui::Grid::new("track-xp").show(ui, |ui| {
            ui.label("Player XP ×").on_hover_text("Share of the player XP of a match that also counts for the track.");
            ui.add(egui::DragValue::new(&mut config.xp.player_xp).range(0.0..=100.0).speed(0.05)); ui.end_row();
            ui.label("Daily challenges ×").on_hover_text("Share of the XP daily challenges give.");
            ui.add(egui::DragValue::new(&mut config.xp.daily_challenges).range(0.0..=100.0).speed(0.05)); ui.end_row();
            ui.label("Per match +"); ui.add(egui::DragValue::new(&mut config.xp.per_match).range(0..=1_000_000).speed(10)); ui.end_row();
            ui.label("Per win +"); ui.add(egui::DragValue::new(&mut config.xp.per_win).range(0..=1_000_000).speed(10)); ui.end_row();
        });
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.strong("Tracks").on_hover_text("Players finish them from top to bottom. A track with dates comes first while it runs.");
            if ui.small_button("+ New").clicked() {
                let id = (1..).map(|number| format!("track-{number}")).find(|id| !config.tracks.iter().any(|track| &track.id == id)).expect("free name");
                config.tracks.push(Track { id, enabled: true, name: "New track".into(), description: String::new(), starts_at: None, ends_at: None,
                    xp_per_tier: 5000, tiers: vec![Tier::default()] });
                self.track = config.tracks.len() - 1;
                self.tier = 0;
            }
            let at = self.track;
            if ui.add_enabled(at > 0, egui::Button::new("Up").small()).clicked() { config.tracks.swap(at, at - 1); self.track -= 1; }
            if ui.add_enabled(at + 1 < config.tracks.len(), egui::Button::new("Down").small()).clicked() { config.tracks.swap(at, at + 1); self.track += 1; }
        });
        egui::ScrollArea::vertical().id_salt("reward-tracks").auto_shrink([false, false]).show(ui, |ui| {
            for (at, track) in config.tracks.iter().enumerate() {
                let label = format!("{}{}{}", if track.enabled { "" } else { "(off) " }, track.name, if track.starts_at.is_some() || track.ends_at.is_some() { "  (timed)" } else { "" });
                if ui.selectable_label(at == self.track, label).clicked() { self.track = at; self.tier = 0; self.confirm = None; }
            }
        });
    }

    fn tiers(&mut self, ui: &mut egui::Ui) {
        let Some(track) = self.draft.as_mut().and_then(|config| config.tracks.get_mut(self.track)) else { ui.weak("Add a track."); return };
        let known = self.saved.as_ref().is_some_and(|saved| saved.tracks.iter().any(|entry| entry.id == track.id));
        egui::Grid::new("track-properties").num_columns(2).show(ui, |ui| {
            ui.label("Name"); ui.add(egui::TextEdit::singleline(&mut track.name).char_limit(80)); ui.end_row();
            ui.label("Description"); ui.add(egui::TextEdit::singleline(&mut track.description).char_limit(300)); ui.end_row();
            ui.label("ID").on_hover_text("Players' progress is stored under this name, so a saved track keeps it.");
            ui.add_enabled(!known, egui::TextEdit::singleline(&mut track.id).char_limit(64)); ui.end_row();
            for (label, value) in [("Starts", &mut track.starts_at), ("Ends", &mut track.ends_at)] {
                ui.label(label);
                let mut text = value.clone().unwrap_or_default();
                if ui.add(egui::TextEdit::singleline(&mut text).hint_text("no date; or 2027-01-31T09:00:00Z")).changed() { *value = (!text.trim().is_empty()).then_some(text); }
                ui.end_row();
            }
            ui.label("XP per tier"); ui.add(egui::DragValue::new(&mut track.xp_per_tier).range(1..=1_000_000).speed(50)); ui.end_row();
        });
        let total: u64 = track.tiers.iter().map(|tier| u64::from(tier.xp.unwrap_or(track.xp_per_tier))).sum();
        let mut delete = false;
        ui.horizontal(|ui| {
            ui.checkbox(&mut track.enabled, "Enabled");
            ui.weak(format!("{} tiers, {total} XP", track.tiers.len()));
            if self.confirm == Some(Confirm::DeleteTrack) {
                ui.label("Delete this track?");
                if ui.button("Delete").clicked() { delete = true; }
                if ui.button("Cancel").clicked() { self.confirm = None; }
            } else if ui.button("Delete track").clicked() { self.confirm = Some(Confirm::DeleteTrack); }
        });
        self.tier = self.tier.min(track.tiers.len().saturating_sub(1));
        let at = self.tier;
        ui.horizontal(|ui| {
            ui.strong(format!("Tier {}", at + 1));
            if ui.small_button("+ Insert after").clicked() { track.tiers.insert((at + 1).min(track.tiers.len()), Tier::default()); self.tier = (at + 1).min(track.tiers.len() - 1); }
            if ui.add_enabled(at > 0, egui::Button::new("Up").small()).clicked() { track.tiers.swap(at, at - 1); self.tier -= 1; }
            if ui.add_enabled(at + 1 < track.tiers.len(), egui::Button::new("Down").small()).clicked() { track.tiers.swap(at, at + 1); self.tier += 1; }
            if ui.add_enabled(track.tiers.len() > 1, egui::Button::new("Remove tier").small()).clicked() { track.tiers.remove(at); self.tier = at.min(track.tiers.len() - 1); }
        });
        let default = track.xp_per_tier;
        if let Some(tier) = track.tiers.get_mut(self.tier) {
            ui.horizontal(|ui| {
                let mut own = tier.xp.is_some();
                if ui.checkbox(&mut own, "Own XP cost").changed() { tier.xp = own.then_some(default); }
                if let Some(xp) = &mut tier.xp { ui.add(egui::DragValue::new(xp).range(1..=1_000_000).speed(50)); }
            });
            let mut removed = None;
            for (slot, reward) in tier.rewards.iter_mut().enumerate() {
                let item = self.index.get(&reward.item.to_lowercase()).map(|&at| &self.items[at]);
                ui.horizontal(|ui| {
                    if ui.small_button("Remove").clicked() { removed = Some(slot); }
                    if item.is_some_and(|item| item.category == "Boosters") {
                        let mut quantity = reward.quantity.unwrap_or(1);
                        if ui.add(egui::DragValue::new(&mut quantity).range(1..=100).prefix("× ")).changed() { reward.quantity = (quantity > 1).then_some(quantity); }
                    }
                    ui.colored_label(item.map_or(Color32::LIGHT_RED, |item| rarity_color(item.rarity())), reward_name(reward, item));
                });
            }
            if let Some(slot) = removed { tier.rewards.remove(slot); }
            if tier.rewards.is_empty() { ui.weak("No reward. Choose an item on the right."); }
        }
        ui.separator();
        let (items, index, chosen) = (&self.items, &self.index, &mut self.tier);
        egui::ScrollArea::vertical().id_salt("reward-tiers").auto_shrink([false, false]).show_rows(ui, 18.0, track.tiers.len(), |ui, rows| {
            for at in rows {
                let tier = &track.tiers[at];
                let names: Vec<_> = tier.rewards.iter().map(|reward| reward_name(reward, index.get(&reward.item.to_lowercase()).map(|&at| &items[at]))).collect();
                let cost = tier.xp.map_or_else(String::new, |xp| format!("  [{xp} XP]"));
                let text = format!("{:>3}  {}{cost}", at + 1, if names.is_empty() { "—".into() } else { names.join(" + ") });
                if ui.add(egui::Button::selectable(at == *chosen, text).truncate()).clicked() { *chosen = at; }
            }
        });
        if delete {
            self.confirm = None;
            if let Some(config) = &mut self.draft { config.tracks.remove(self.track); }
            self.track = self.track.saturating_sub(1);
            self.tier = 0;
        }
    }

    fn picker(&mut self, ui: &mut egui::Ui) {
        let Some(config) = &mut self.draft else { return };
        let used: BTreeSet<String> = config.tracks.iter().flat_map(|track| &track.tiers).flat_map(|tier| &tier.rewards)
            .filter_map(|reward| self.index.get(&reward.item.to_lowercase())).map(|&at| self.items[at].item.clone()).collect();
        ui.strong("Items");
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("reward-category").selected_text(if self.category.is_empty() { "All types" } else { &self.category }).show_ui(ui, |ui| {
                ui.selectable_value(&mut self.category, String::new(), "All types");
                let categories: BTreeSet<&String> = self.items.iter().map(|item| &item.category).collect();
                for category in categories { ui.selectable_value(&mut self.category, category.clone(), category); }
            });
            ui.add(egui::TextEdit::singleline(&mut self.search).hint_text("Search name, file or rarity"));
        });
        let words: Vec<String> = self.search.to_lowercase().split_whitespace().map(str::to_owned).collect();
        let found: Vec<&Item> = self.items.iter().filter(|item| (self.category.is_empty() || item.category == self.category) && {
            let text = format!("{} {} {} {} {}", item.name, item.file, item.label, item.rarity(), item.category).to_lowercase();
            words.iter().all(|word| text.contains(word))
        }).collect();
        ui.weak(format!("{} items. Click adds to the chosen tier, + adds a new tier. • is in a track already.", found.len()));
        let Some(track) = config.tracks.get_mut(self.track) else { return };
        let chosen = &mut self.tier;
        egui::ScrollArea::vertical().id_salt("reward-items").auto_shrink([false, false]).show_rows(ui, 18.0, found.len(), |ui, rows| {
            for item in &found[rows] {
                ui.horizontal(|ui| {
                    let reward = || Reward { item: item.item.clone(), quantity: None, name: None, note: Some(format!("{}: {} ({})", item.category, item.name, item.rarity())) };
                    if ui.small_button("+").clicked() { track.tiers.push(Tier { xp: None, rewards: vec![reward()] }); *chosen = track.tiers.len() - 1; }
                    let text = format!("{}{}  ·  {}", if used.contains(&item.item) { "• " } else { "" }, item.name, item.label);
                    let button = egui::Button::selectable(false, RichText::new(text).color(rarity_color(item.rarity()))).truncate();
                    if ui.add(button).clicked() && let Some(tier) = track.tiers.get_mut(*chosen) && tier.rewards.len() < MAX_REWARDS { tier.rewards.push(reward()); }
                });
            }
        });
    }
}

fn reward_name(reward: &Reward, item: Option<&Item>) -> String {
    let quantity = reward.quantity.filter(|&quantity| quantity > 1).map_or_else(String::new, |quantity| format!("{quantity} × "));
    match item {
        Some(item) => format!("{quantity}{} ({})", reward.name.as_ref().unwrap_or(&item.name), item.category),
        None => format!("{quantity}{} (unknown item)", reward.note.as_ref().unwrap_or(&reward.item)),
    }
}

fn rarity_color(rarity: &str) -> Color32 {
    match rarity {
        "Rare" => Color32::from_rgb(110, 170, 255),
        "Epic" => Color32::from_rgb(200, 130, 255),
        "Legendary" => Color32::from_rgb(255, 190, 80),
        _ => Color32::GRAY,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_tracks_survive_an_edit_in_the_panel() {
        let shipped: Value = serde_json::from_str(include_str!("../../backend/config/rewards-track.json")).unwrap();
        let mut editor = Editor::default();
        editor.receive(Ok(serde_json::json!({ "custom": false, "error": null, "config": shipped })), false);
        assert!(editor.feedback.is_none());
        let written = serde_json::to_value(&editor.draft).unwrap();
        assert_eq!(written["tracks"], shipped["tracks"]);
        assert_eq!(written["xp"]["playerXp"].as_f64(), shipped["xp"]["playerXp"].as_f64());
    }

    #[test]
    fn a_refused_edit_stays_in_the_editor() {
        let mut editor = Editor::default();
        editor.receive(Ok(serde_json::json!({ "config": { "tracks": [] } })), false);
        editor.draft.as_mut().unwrap().enabled = false;
        editor.receive(Err("tracks[0]: needs a tiers list".into()), true);
        assert!(!editor.draft.as_ref().unwrap().enabled && editor.saved.as_ref().unwrap().enabled);
        assert_eq!(editor.feedback, Some((false, "tracks[0]: needs a tiers list".into())));
    }
}
