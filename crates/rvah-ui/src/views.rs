//! Thin egui rendering of [`UiState`]. Everything here only reads state and
//! emits [`UiIntent`]s; all logic lives in [`crate::state`].

use std::time::{Duration, Instant};

use eframe::egui;
use rvah_addon_sdk::PageItem;
use rvah_core::ErrorClass;
use rvah_player::PlayerState;

use crate::service::{CoreHandle, CoreRequest, PlayerCommand};
use crate::state::{
    focused_intent, intent, key_intent, player_can_stop, player_primary_action, reduce, ErrorView,
    Load, NavKey, Screen, UiIntent, UiState,
};

/// The eframe application shell.
pub struct RvahApp {
    state: UiState,
    handle: CoreHandle,
    /// Shown when the app fell back to the mock player (mpv not found).
    pub backend_note: Option<String>,
    last_auth_poll: Instant,
    video_surface: Option<Box<dyn VideoSurface>>,
}

/// Platform adapter for a native child window that mpv paints into.
///
/// Keeping this tiny boundary here lets the UI reserve and position the video
/// rectangle without making `rvah-ui` depend on X11 or another window system.
pub trait VideoSurface {
    fn place(&mut self, rect: egui::Rect, pixels_per_point: f32);
    fn hide(&mut self);
}

impl RvahApp {
    pub fn new(handle: CoreHandle) -> Self {
        let mut state = UiState::default();
        // Initial load.
        if let Some(req) = intent(&mut state, UiIntent::OpenHome) {
            let _ = handle.requests.send(req);
        }
        Self {
            state,
            handle,
            backend_note: None,
            last_auth_poll: Instant::now(),
            video_surface: None,
        }
    }

    pub fn set_video_surface(&mut self, surface: Box<dyn VideoSurface>) {
        self.video_surface = Some(surface);
    }

    fn dispatch(&mut self, intents: Vec<UiIntent>) {
        for i in intents {
            // The core is busy while it tries a release: leaving reaches it
            // through this flag, since it reads no request until it is done.
            match i {
                UiIntent::LeaveSources | UiIntent::OpenHome => self
                    .handle
                    .cancel
                    .store(true, std::sync::atomic::Ordering::SeqCst),
                UiIntent::PlayRelease { .. } | UiIntent::PlayItem { .. } => self
                    .handle
                    .cancel
                    .store(false, std::sync::atomic::Ordering::SeqCst),
                _ => {}
            }
            if let Some(req) = intent(&mut self.state, i) {
                let _ = self.handle.requests.send(req);
            }
        }
    }
}

impl eframe::App for RvahApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(event) = self.handle.events.try_recv() {
            reduce(&mut self.state, event);
        }

        // Work completes on the core thread, which does not itself wake egui.
        // Poll while a request is pending so a remote user does not need to
        // wiggle a mouse or press another key to see the result of Play.
        if ui_is_waiting(&self.state) {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        // Keep playback position/state fresh while a session is active.
        if self.state.screen == Screen::Player
            && matches!(
                self.state.player.state,
                Some(PlayerState::Playing | PlayerState::Buffering | PlayerState::Seeking)
                    | Some(PlayerState::Loading)
            )
        {
            let _ = self.handle.requests.send(CoreRequest::TickPlayback);
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        // Poll a pending device-code flow about once a second.
        if self.state.screen == Screen::Auth
            && self.last_auth_poll.elapsed() > Duration::from_secs(1)
        {
            if let Load::Loaded(auth) = &self.state.auth {
                if auth.status == "pending" {
                    let _ = self.handle.requests.send(CoreRequest::PollAuth);
                }
            }
            self.last_auth_poll = Instant::now();
            ctx.request_repaint_after(Duration::from_secs(1));
        }

        let mut intents = Vec::new();

        // Remote-friendly keys (FR-045 direction): mapping lives in
        // `state::key_intent`; this block only translates egui key events.
        let typing = ctx.memory(|m| m.focused().is_some());
        let mut keys = Vec::new();
        ctx.input(|i| {
            if i.key_pressed(egui::Key::Escape) {
                keys.push(NavKey::Home);
            }
            if !typing && i.key_pressed(egui::Key::Backspace) {
                keys.push(NavKey::Back);
            }
            if i.modifiers.alt && i.key_pressed(egui::Key::ArrowLeft) {
                keys.push(NavKey::Back);
            }
            if i.modifiers.alt && i.key_pressed(egui::Key::ArrowRight) {
                keys.push(NavKey::Forward);
            }
            if !typing && i.key_pressed(egui::Key::Space) {
                keys.push(NavKey::PlayPause);
            }
            if !typing && i.key_pressed(egui::Key::S) {
                keys.push(NavKey::Stop);
            }
            if !typing && i.key_pressed(egui::Key::ArrowUp) {
                keys.push(NavKey::Up);
            }
            if !typing && i.key_pressed(egui::Key::ArrowDown) {
                keys.push(NavKey::Down);
            }
            if !typing && !i.modifiers.alt && i.key_pressed(egui::Key::ArrowLeft) {
                keys.push(NavKey::Left);
            }
            if !typing && !i.modifiers.alt && i.key_pressed(egui::Key::ArrowRight) {
                keys.push(NavKey::Right);
            }
            if !typing && i.key_pressed(egui::Key::Enter) {
                keys.push(NavKey::Select);
            }
        });
        for key in keys {
            if let Some(mapped) = key_intent(&self.state, key) {
                intents.push(mapped);
            }
        }

        egui::TopBottomPanel::top("nav").show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui
                    .add_sized([120.0, 44.0], egui::Button::new("Home"))
                    .clicked()
                {
                    intents.push(UiIntent::OpenHome);
                }
                if self.state.screen != Screen::Home
                    && ui
                        .add_sized([120.0, 44.0], egui::Button::new("Back"))
                        .clicked()
                {
                    intents.push(if self.state.screen == Screen::Browse {
                        UiIntent::NavBack
                    } else {
                        UiIntent::OpenHome
                    });
                }
                if ui
                    .add_sized([120.0, 44.0], egui::Button::new("Search"))
                    .clicked()
                {
                    intents.push(UiIntent::OpenSearch { addon_id: None });
                }
                if let Some(note) = &self.backend_note {
                    ui.separator();
                    ui.colored_label(egui::Color32::YELLOW, note);
                }
            });
        });

        if let Some(banner) = self.state.banner.clone() {
            egui::TopBottomPanel::top("banner").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    error_label(ui, &banner);
                    if ui.button("dismiss").clicked() {
                        intents.push(UiIntent::DismissBanner);
                    }
                });
            });
        }

        let mut video_rect = None;
        egui::CentralPanel::default().show(ctx, |ui| match self.state.screen {
            Screen::Home => home_view(ui, &self.state, &mut intents),
            Screen::Browse => browse_view(ui, &self.state, &mut intents),
            Screen::Search => search_view(ui, &mut self.state, &mut intents),
            Screen::Player => video_rect = Some(player_view(ui, &self.state, &mut intents)),
            Screen::Sources => sources_view(ui, &self.state, &mut intents),
            Screen::Permissions => permissions_view(ui, &self.state, &mut intents),
            Screen::Settings => settings_view(ui, &self.state, &mut intents),
            Screen::Diagnostics => diagnostics_view(ui, &self.state, &mut intents),
            Screen::Auth => auth_view(ui, &self.state, &mut intents),
            Screen::Install => install_view(ui, &mut self.state, &mut intents),
        });

        if let Some(surface) = &mut self.video_surface {
            if let Some(rect) = video_rect {
                surface.place(rect, ctx.pixels_per_point());
            } else {
                surface.hide();
            }
        }

        self.dispatch(intents);
    }
}

fn error_label(ui: &mut egui::Ui, error: &ErrorView) {
    let color = match error.class {
        ErrorClass::UserActionable => egui::Color32::LIGHT_BLUE,
        ErrorClass::Recoverable => egui::Color32::YELLOW,
        ErrorClass::Developer => egui::Color32::LIGHT_RED,
        ErrorClass::FatalHost => egui::Color32::RED,
    };
    ui.colored_label(color, format!("[{}] {}", error.context, error.message));
}

/// Render a `Load` slot's non-loaded states; returns the payload when loaded.
fn loaded<'a, T>(ui: &mut egui::Ui, load: &'a Load<T>, what: &str) -> Option<&'a T> {
    match load {
        Load::Idle | Load::Loading => {
            ui.spinner();
            ui.label(format!("loading {what}…"));
            None
        }
        Load::Failed(error) => {
            error_label(ui, error);
            None
        }
        Load::Loaded(value) => Some(value),
    }
}

/// Button that renders highlighted and kept in view when it is the D-pad
/// focused row (FR-045).
fn nav_button(
    ui: &mut egui::Ui,
    text: impl Into<egui::WidgetText>,
    focused: &Option<UiIntent>,
    this: &UiIntent,
) -> bool {
    let mut resp = ui.add(egui::Button::new(text).min_size(egui::vec2(140.0, 44.0)));
    if focused.as_ref() == Some(this) {
        resp = resp.highlight();
        resp.scroll_to_me(Some(egui::Align::Center));
    }
    resp.clicked()
}

/// `nav_button`, small variant.
fn nav_small_button(
    ui: &mut egui::Ui,
    text: impl Into<egui::WidgetText>,
    focused: &Option<UiIntent>,
    this: &UiIntent,
) -> bool {
    let mut resp = ui.small_button(text);
    if focused.as_ref() == Some(this) {
        resp = resp.highlight();
        resp.scroll_to_me(Some(egui::Align::Center));
    }
    resp.clicked()
}

fn home_view(ui: &mut egui::Ui, state: &UiState, intents: &mut Vec<UiIntent>) {
    let focused = focused_intent(state);
    ui.heading("RVAH");
    if let Some(done) = &state.install_done {
        ui.colored_label(egui::Color32::GREEN, done);
    }
    let Some(home) = loaded(ui, &state.home, "home") else {
        return;
    };
    ui.separator();
    ui.heading("Add-ons");
    if home.addons.is_empty() {
        ui.label("No add-ons installed. Use `rvah install` to add one.");
    }
    for addon in &home.addons {
        ui.horizontal(|ui| {
            ui.label(format!(
                "{} v{} ({:?})",
                addon.id, addon.version, addon.status
            ));
            let enabled = matches!(addon.status, rvah_data::AddonStatus::Enabled);
            if enabled {
                let open = UiIntent::OpenBrowse {
                    addon_id: addon.id.clone(),
                    path: None,
                };
                if nav_button(ui, "Open", &focused, &open) {
                    intents.push(open);
                }
                let disable = UiIntent::SetEnabled {
                    addon_id: addon.id.clone(),
                    enabled: false,
                };
                if nav_button(ui, "Disable", &focused, &disable) {
                    intents.push(disable);
                }
            } else {
                let enable = UiIntent::SetEnabled {
                    addon_id: addon.id.clone(),
                    enabled: true,
                };
                if nav_button(ui, "Enable", &focused, &enable) {
                    intents.push(enable);
                }
            }
            let permissions = UiIntent::OpenPermissions {
                addon_id: addon.id.clone(),
            };
            if nav_button(ui, "Permissions", &focused, &permissions) {
                intents.push(permissions);
            }
            let settings = UiIntent::OpenSettings {
                addon_id: addon.id.clone(),
            };
            if nav_button(ui, "Settings", &focused, &settings) {
                intents.push(settings);
            }
            if addon.capabilities.iter().any(|c| c == "auth") {
                let auth = UiIntent::OpenAuth {
                    addon_id: addon.id.clone(),
                };
                if nav_button(ui, "Sign in", &focused, &auth) {
                    intents.push(auth);
                }
            }
        });
    }
    ui.separator();
    ui.heading("Favorites");
    if home.favorites.is_empty() {
        ui.label("Nothing favorited yet.");
    }
    for fav in &home.favorites {
        ui.horizontal(|ui| {
            let play = UiIntent::PlayItem {
                addon_id: fav.addon_id.clone(),
                item_id: fav.item_id.clone(),
            };
            if nav_button(ui, &fav.title, &focused, &play) {
                intents.push(play);
            }
            let remove = UiIntent::RemoveFavorite {
                addon_id: fav.addon_id.clone(),
                item_id: fav.item_id.clone(),
            };
            if nav_small_button(ui, "✕", &focused, &remove) {
                intents.push(remove);
            }
        });
    }
    ui.separator();
    ui.heading("Continue watching");
    for recent in home.recents.iter().filter(|r| !r.watched) {
        let play = UiIntent::PlayItem {
            addon_id: recent.addon_id.clone(),
            item_id: recent.item_id.clone(),
        };
        let label = format!(
            "{}:{} — {:.0}s of {:.0}s",
            recent.addon_id, recent.item_id, recent.position_secs, recent.duration_secs
        );
        if nav_button(ui, label, &focused, &play) {
            intents.push(play);
        }
    }
    ui.separator();
    ui.heading("Tools");
    ui.horizontal(|ui| {
        if nav_button(ui, "Install add-on", &focused, &UiIntent::OpenInstall) {
            intents.push(UiIntent::OpenInstall);
        }
        if nav_button(ui, "Diagnostics", &focused, &UiIntent::OpenDiagnostics) {
            intents.push(UiIntent::OpenDiagnostics);
        }
    });
}

fn browse_view(ui: &mut egui::Ui, state: &UiState, intents: &mut Vec<UiIntent>) {
    let Some(loc) = &state.browse_loc else {
        ui.label("Nothing open.");
        return;
    };
    ui.heading(format!(
        "{} — {}",
        loc.addon_id,
        loc.path.as_deref().unwrap_or("/")
    ));
    let Some(page) = loaded(ui, &state.browse, "page") else {
        return;
    };
    if page.items.is_empty() {
        ui.label("This page is empty.");
        return;
    }
    let focused = focused_intent(state);
    egui::ScrollArea::vertical().show(ui, |ui| {
        for item in &page.items {
            match item {
                PageItem::Directory(dir) => {
                    let open = UiIntent::OpenBrowse {
                        addon_id: loc.addon_id.clone(),
                        path: Some(dir.path.clone()),
                    };
                    if nav_button(ui, format!("📁 {}", dir.title), &focused, &open) {
                        intents.push(open);
                    }
                }
                PageItem::Media(media) => {
                    ui.horizontal(|ui| {
                        let play = UiIntent::PlayItem {
                            addon_id: loc.addon_id.clone(),
                            item_id: media.id.clone(),
                        };
                        if nav_button(ui, format!("▶ {}", media.title), &focused, &play) {
                            intents.push(play);
                        }
                        if let Some(year) = media.year {
                            ui.weak(year.to_string());
                        }
                        let favorite = UiIntent::AddFavorite {
                            addon_id: loc.addon_id.clone(),
                            item_id: media.id.clone(),
                            title: media.title.clone(),
                        };
                        if nav_small_button(ui, "☆", &focused, &favorite) {
                            intents.push(favorite);
                        }
                    });
                }
            }
        }
        if page.cursor_next.is_some() {
            if state.loading_more {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.weak("loading more…");
                });
            } else if nav_button(ui, "Load more", &focused, &UiIntent::LoadMore) {
                intents.push(UiIntent::LoadMore);
            }
        }
    });
}

fn search_view(ui: &mut egui::Ui, state: &mut UiState, intents: &mut Vec<UiIntent>) {
    ui.heading(match &state.search_addon {
        Some(id) => format!("Search {id}"),
        None => "Search all add-ons".to_string(),
    });
    ui.horizontal(|ui| {
        let response = ui.text_edit_singleline(&mut state.search_query);
        let submitted = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if ui.button("Search").clicked() || submitted {
            intents.push(UiIntent::SubmitSearch);
        }
    });
    if matches!(state.search, Load::Idle) {
        return;
    }
    let focused = focused_intent(state);
    let Some(results) = loaded(ui, &state.search, "results") else {
        return;
    };
    for (addon_id, result) in results {
        ui.separator();
        ui.strong(addon_id);
        match result {
            Err(message) => {
                ui.colored_label(egui::Color32::LIGHT_RED, message);
            }
            Ok(page) if page.items.is_empty() => {
                ui.label("no results");
            }
            Ok(page) => {
                for item in &page.items {
                    if let PageItem::Media(media) = item {
                        let play = UiIntent::PlayItem {
                            addon_id: addon_id.clone(),
                            item_id: media.id.clone(),
                        };
                        if nav_button(ui, format!("▶ {}", media.title), &focused, &play) {
                            intents.push(play);
                        }
                    }
                }
            }
        }
    }
}

fn player_view(ui: &mut egui::Ui, state: &UiState, intents: &mut Vec<UiIntent>) -> egui::Rect {
    let focused = focused_intent(state);
    ui.heading("Now playing");
    if let Some(now_playing) = &state.player.now_playing {
        ui.weak(now_playing);
    }
    let player_state = state.player.state;
    if state.player.resolving {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Resolving video…");
        });
    } else {
        ui.label(player_status_text(player_state));
    }

    let available = ui.available_size();
    let width = available.x.max(1.0);
    let height = (width * 9.0 / 16.0)
        .min((available.y - 120.0).max(180.0))
        .max(1.0);
    let (video_rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    ui.painter()
        .rect_filled(video_rect, 4.0, egui::Color32::BLACK);

    let duration = state.player.duration_secs.unwrap_or(0.0);
    let mut position = state.player.position_secs;
    ui.horizontal(|ui| {
        ui.label(format!("{:.0}s / {:.0}s", position, duration));
        if duration > 0.0 {
            let slider = ui.add(egui::Slider::new(&mut position, 0.0..=duration).show_value(false));
            if slider.drag_stopped() {
                intents.push(UiIntent::Player(PlayerCommand::Seek(position)));
            }
        }
    });
    ui.horizontal(|ui| {
        if let Some((label, command)) = player_primary_action(player_state) {
            let primary = UiIntent::Player(command);
            if nav_button(ui, label, &focused, &primary) {
                intents.push(primary);
            }
        }
        if player_can_stop(player_state) {
            let stop = UiIntent::Player(PlayerCommand::Stop);
            if nav_button(ui, "Stop", &focused, &stop) {
                intents.push(stop);
            }
        }
        let mut volume = state.player.volume;
        if ui
            .add(egui::Slider::new(&mut volume, 0.0..=1.0).text("vol"))
            .changed()
        {
            intents.push(UiIntent::Player(PlayerCommand::Volume(volume)));
        }
    });
    // What the companion stream is doing, when one plays.
    for line in &state.stream_details {
        ui.label(egui::RichText::new(line).monospace().small());
    }
    if !state.player.subtitles.is_empty() {
        ui.horizontal(|ui| {
            ui.label("Subtitles:");
            let off = state.player.subtitle_selected.is_none();
            if ui.selectable_label(off, "off").clicked() && !off {
                intents.push(UiIntent::Player(PlayerCommand::Subtitle(None)));
            }
            for (index, label) in state.player.subtitles.iter().enumerate() {
                let selected = state.player.subtitle_selected == Some(index);
                if ui.selectable_label(selected, label).clicked() && !selected {
                    intents.push(UiIntent::Player(PlayerCommand::Subtitle(Some(index))));
                }
            }
        });
    }
    video_rect
}

/// A title's releases: one is chosen, and it or the next that will play
/// is played.
fn sources_view(ui: &mut egui::Ui, state: &UiState, intents: &mut Vec<UiIntent>) {
    let focused = focused_intent(state);
    let Some(view) = &state.sources else {
        return;
    };
    ui.horizontal(|ui| {
        if ui.button("Back").clicked() {
            intents.push(UiIntent::LeaveSources);
        }
        ui.heading(&view.title);
    });
    if let Some(line) = &view.preparing {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(line);
        });
    } else if view.searching {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(if view.rows.is_empty() {
                "Searching…"
            } else {
                "Still searching…"
            });
        });
    } else if view.rows.is_empty() && view.note.is_none() {
        ui.label("No sources were found.");
    }
    if let Some(note) = &view.note {
        ui.colored_label(egui::Color32::LIGHT_RED, note);
    }
    ui.separator();
    egui::ScrollArea::vertical().show(ui, |ui| {
        for row in &view.rows {
            let play = UiIntent::PlayRelease {
                info_hash: row.info_hash.clone(),
            };
            ui.horizontal(|ui| {
                if nav_button(ui, "Play", &focused, &play) {
                    intents.push(play.clone());
                }
                ui.vertical(|ui| {
                    ui.label(&row.name);
                    ui.weak(&row.line);
                    if let Some(note) = &row.note {
                        ui.colored_label(egui::Color32::LIGHT_RED, note);
                    }
                });
            });
        }
    });
}

fn ui_is_waiting(state: &UiState) -> bool {
    state.player.resolving
        || state.loading_more
        || matches!(&state.home, Load::Loading)
        || matches!(&state.browse, Load::Loading)
        || matches!(&state.search, Load::Loading)
        || matches!(&state.permissions, Load::Loading)
        || matches!(&state.settings, Load::Loading)
        || matches!(&state.diagnostics, Load::Loading)
        || matches!(&state.auth, Load::Loading)
        || matches!(&state.install, Load::Loading)
}

fn player_status_text(state: Option<PlayerState>) -> &'static str {
    match state {
        Some(PlayerState::Loading | PlayerState::Buffering | PlayerState::Seeking) => {
            "Opening stream"
        }
        Some(PlayerState::Playing) => "Playing",
        Some(PlayerState::Paused) => "Paused",
        Some(PlayerState::Ended) => "Ended",
        Some(PlayerState::Error) => "Playback error",
        Some(PlayerState::Idle) => "Stopped",
        None => "Preparing player",
    }
}

fn permissions_view(ui: &mut egui::Ui, state: &UiState, intents: &mut Vec<UiIntent>) {
    let Some(addon_id) = state.permissions_addon.clone() else {
        return;
    };
    ui.heading(format!("Permissions — {addon_id}"));
    let Some(granted) = loaded(ui, &state.permissions, "permissions") else {
        return;
    };
    match granted {
        Some(json) => {
            ui.label("Granted permission set:");
            ui.code(json);
            if ui.button("Revoke").clicked() {
                intents.push(UiIntent::Revoke {
                    addon_id: addon_id.clone(),
                });
            }
        }
        None => {
            ui.label("No permissions granted (revoked or never approved).");
            if ui.button("Re-approve manifest permissions").clicked() {
                intents.push(UiIntent::Grant {
                    addon_id: addon_id.clone(),
                });
            }
        }
    }
}

fn settings_view(ui: &mut egui::Ui, state: &UiState, intents: &mut Vec<UiIntent>) {
    let Some(addon_id) = &state.settings_addon else {
        return;
    };
    ui.heading(format!("Settings — {addon_id}"));
    let Some(entries) = loaded(ui, &state.settings, "settings") else {
        return;
    };
    if entries.is_empty() {
        ui.label("This add-on declares no settings.");
        return;
    }
    for entry in entries {
        ui.horizontal(|ui| {
            ui.label(&entry.key);
            if !entry.options.is_empty() {
                for option in &entry.options {
                    let selected = *option == entry.value;
                    if ui.selectable_label(selected, option).clicked() && !selected {
                        intents.push(UiIntent::SaveSetting {
                            key: entry.key.clone(),
                            value: option.clone(),
                        });
                    }
                }
            } else if entry.value_type == "bool" {
                let mut on = entry.value == "true";
                if ui.checkbox(&mut on, "").changed() {
                    intents.push(UiIntent::SaveSetting {
                        key: entry.key.clone(),
                        value: on.to_string(),
                    });
                }
            } else {
                let mut value = entry.value.clone();
                let response = ui.text_edit_singleline(&mut value);
                if response.lost_focus() && value != entry.value {
                    intents.push(UiIntent::SaveSetting {
                        key: entry.key.clone(),
                        value,
                    });
                }
            }
        });
    }
}

fn diagnostics_view(ui: &mut egui::Ui, state: &UiState, intents: &mut Vec<UiIntent>) {
    ui.heading("Diagnostics");
    ui.horizontal(|ui| {
        if ui.button("Export bundle").clicked() {
            let path = std::env::temp_dir().join(format!("rvah-diagnostics-{}.json", {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0)
            }));
            intents.push(UiIntent::ExportDiagnostics { path });
        }
        if let Some(status) = &state.export_status {
            ui.weak(status);
        }
    });
    let Some(events) = loaded(ui, &state.diagnostics, "events") else {
        return;
    };
    if events.is_empty() {
        ui.label("No diagnostic events recorded.");
    }
    egui::ScrollArea::vertical().show(ui, |ui| {
        for event in events {
            ui.label(format!(
                "[{}] {} {} — {}",
                event.level,
                event.addon_id.as_deref().unwrap_or("-"),
                event.code,
                event.message
            ));
        }
    });
}

fn install_view(ui: &mut egui::Ui, state: &mut UiState, intents: &mut Vec<UiIntent>) {
    ui.heading("Install add-on");
    ui.horizontal(|ui| {
        ui.label("Package (.rvah):");
        let mut pkg = state.install_pkg.clone();
        if ui.text_edit_singleline(&mut pkg).changed() {
            intents.push(UiIntent::SetInstallPkg(pkg));
        }
    });
    ui.horizontal(|ui| {
        ui.label("Publisher key (.pub):");
        let mut key = state.install_pubkey.clone();
        if ui.text_edit_singleline(&mut key).changed() {
            intents.push(UiIntent::SetInstallPubkey(key));
        }
    });
    ui.horizontal(|ui| {
        if ui.button("Verify & preview").clicked() {
            intents.push(UiIntent::PreviewInstall);
        }
        if ui.button("Cancel").clicked() {
            intents.push(UiIntent::CancelInstall);
        }
    });
    match &state.install {
        Load::Idle => {}
        Load::Loading => {
            ui.spinner();
        }
        Load::Failed(error) => error_label(ui, error),
        Load::Loaded(preview) => {
            ui.separator();
            ui.strong(format!("{} v{}", preview.id, preview.version));
            ui.label("This add-on requests:");
            ui.label(format!("• network: {:?}", preview.network));
            ui.label(format!("• storage: {} bytes", preview.storage_bytes));
            ui.label(format!("• secrets: {:?}", preview.secrets));
            ui.horizontal(|ui| {
                if ui.button("✓ Approve & install").clicked() {
                    intents.push(UiIntent::ConfirmInstall);
                }
                if ui.button("✕ Deny").clicked() {
                    intents.push(UiIntent::CancelInstall);
                }
            });
        }
    }
}

fn auth_view(ui: &mut egui::Ui, state: &UiState, _intents: &mut Vec<UiIntent>) {
    ui.heading("Sign in");
    let Some(auth) = loaded(ui, &state.auth, "auth") else {
        return;
    };
    match auth.status.as_str() {
        "pending" => {
            ui.label("Visit the verification URL and enter the code:");
            if let Some(url) = &auth.verification_url {
                ui.hyperlink(url);
            }
            if let Some(code) = &auth.user_code {
                ui.heading(code);
            }
            ui.spinner();
        }
        "authorized" => {
            ui.colored_label(
                egui::Color32::GREEN,
                "Signed in — token stored in the vault.",
            );
        }
        other => {
            ui.colored_label(egui::Color32::LIGHT_RED, format!("Auth {other}."));
        }
    }
}
