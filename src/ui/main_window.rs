use crate::logging::{set_logging_enabled, LOG_DIR};
use crate::services::auto_connect_service::AutoConnectService;
use crate::services::geoip_service::GeoIPService;
use crate::services::profile_service::{is_http_url, is_image_path, ProfileService};
use crate::services::state_service::{Profile, StateService};
use crate::services::wireproxy_service::{WireProxyService, PORT_RANGE_END, PORT_RANGE_START};
use crate::ui::edit_dialog::{EditDialogAction, EditProfileDialog};
use egui::{Color32, Context, RichText, Sense, Vec2, Window};
use egui_extras::{Column, TableBuilder};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

enum UiEvent {
    ConnectStatus {
        profile_name: String,
        status: String,
    },
    ConnectFinished {
        profile_name: String,
        pid: u32,
        port: u16,
    },
    ConnectError {
        profile_name: String,
        error: String,
    },
}

enum ModalState {
    None,
    Edit(EditProfileDialog),
    EnterPort {
        profile_name: String,
        port_input: u16,
    },
    ConfirmPortOverride {
        profile_name: String,
        other_profile: String,
        port: u16,
    },
    ConfirmDelete {
        profile_names: Vec<String>,
    },
    Message {
        title: String,
        body: String,
        is_error: bool,
    },
}

pub struct MainWindow {
    state_service: StateService,
    profile_service: ProfileService,
    wireproxy_service: WireProxyService,
    geoip_service: GeoIPService,
    auto_connect_service: AutoConnectService,

    selected_rows: HashSet<usize>,
    last_selected_row: Option<usize>,
    transient_status: HashMap<String, String>,
    modal: ModalState,
    status_banner: Option<(String, bool, Instant)>,

    tx: Sender<UiEvent>,
    rx: Receiver<UiEvent>,
    last_status_poll: Instant,
}

impl MainWindow {
    pub fn new(
        state_service: StateService,
        profile_service: ProfileService,
        wireproxy_service: WireProxyService,
        geoip_service: GeoIPService,
        auto_connect_service: AutoConnectService,
    ) -> Self {
        profile_service.load_profiles_from_disk();
        wireproxy_service.cleanup_temp_files();

        let (tx, rx) = mpsc::channel();
        let mut win = Self {
            state_service,
            profile_service,
            wireproxy_service,
            geoip_service,
            auto_connect_service,
            selected_rows: HashSet::new(),
            last_selected_row: None,
            transient_status: HashMap::new(),
            modal: ModalState::None,
            status_banner: None,
            tx,
            rx,
            last_status_poll: Instant::now(),
        };
        win.sync_process_statuses();
        win
    }

    fn set_banner(&mut self, msg: impl Into<String>, is_error: bool) {
        self.status_banner = Some((msg.into(), is_error, Instant::now()));
    }

    fn show_message(&mut self, title: impl Into<String>, body: impl Into<String>, is_error: bool) {
        self.modal = ModalState::Message {
            title: title.into(),
            body: body.into(),
            is_error,
        };
    }

    fn sync_process_statuses(&mut self) {
        let mut changed = false;
        let profiles: Vec<(String, Option<u32>, bool)> = self.state_service.with_state(|s| {
            s.profiles
                .iter()
                .map(|p| (p.name.clone(), p.pid, p.running))
                .collect()
        });

        let mut updates = Vec::new();
        for (name, pid, was_running) in profiles {
            let alive = self.wireproxy_service.is_process_running(pid);
            if alive != was_running {
                updates.push((name, alive));
                changed = true;
            }
        }

        if changed {
            self.state_service.with_state_mut(|s| {
                for (name, alive) in updates {
                    if let Some(p) = s.profiles.iter_mut().find(|p| p.name == name) {
                        p.running = alive;
                        if !alive {
                            if let Some(port) = p.proxy_port.take() {
                                p.last_port = Some(port);
                            }
                            p.pid = None;
                        }
                    }
                }
            });
            self.state_service.save_state();
        }
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                UiEvent::ConnectStatus {
                    profile_name,
                    status,
                } => {
                    self.transient_status.insert(profile_name, status);
                }
                UiEvent::ConnectFinished {
                    profile_name,
                    pid,
                    port,
                } => {
                    self.transient_status.remove(&profile_name);
                    self.state_service.with_state_mut(|s| {
                        if let Some(p) = s.profiles.iter_mut().find(|p| p.name == profile_name) {
                            p.pid = Some(pid);
                            p.proxy_port = Some(port);
                            p.last_port = Some(port);
                            p.running = true;
                        }
                    });
                    self.state_service.save_state();
                    self.set_banner(
                        format!("Connected '{}' on 127.0.0.1:{}", profile_name, port),
                        false,
                    );
                }
                UiEvent::ConnectError {
                    profile_name,
                    error,
                } => {
                    self.transient_status.remove(&profile_name);
                    self.show_message("Connection Error", error, true);
                }
            }
        }
    }

    fn start_auto_pick_connect(&mut self, profile: Profile, ctx: &Context) {
        let name = profile.name.clone();
        self.transient_status
            .insert(name.clone(), "Finding port...".to_string());

        let wp = self.wireproxy_service.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();

        thread::spawn(move || {
            let Some(port) = wp.find_free_port(profile.last_port) else {
                let _ = tx.send(UiEvent::ConnectError {
                    profile_name: name,
                    error: "No free port available within the current limit.".to_string(),
                });
                ctx.request_repaint();
                return;
            };

            let _ = tx.send(UiEvent::ConnectStatus {
                profile_name: name.clone(),
                status: "Connecting...".to_string(),
            });
            ctx.request_repaint();

            match wp.start_process(&profile, port) {
                Ok(pid) => {
                    let _ = tx.send(UiEvent::ConnectFinished {
                        profile_name: name,
                        pid,
                        port,
                    });
                }
                Err(err) => {
                    let _ = tx.send(UiEvent::ConnectError {
                        profile_name: name,
                        error: err,
                    });
                }
            }
            ctx.request_repaint();
        });
    }

    fn request_connect_specific_port(&mut self, profile_name: String, port: u16, ctx: &Context) {
        let other = self.state_service.with_state(|s| {
            s.profiles
                .iter()
                .find(|p| p.proxy_port == Some(port) && p.name != profile_name)
                .cloned()
        });

        if let Some(other_p) = other {
            if self.wireproxy_service.is_process_running(other_p.pid) {
                self.modal = ModalState::ConfirmPortOverride {
                    profile_name,
                    other_profile: other_p.name,
                    port,
                };
                return;
            }
        }

        self.launch_connect_specific_port(profile_name, port, false, ctx);
    }

    fn launch_connect_specific_port(
        &mut self,
        profile_name: String,
        port: u16,
        wait_before_connect: bool,
        ctx: &Context,
    ) {
        let profile_opt = self
            .state_service
            .with_state(|s| s.profiles.iter().find(|p| p.name == profile_name).cloned());
        let Some(profile) = profile_opt else {
            return;
        };

        self.transient_status
            .insert(profile_name.clone(), "Connecting...".to_string());

        let wp = self.wireproxy_service.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();

        thread::spawn(move || {
            if wait_before_connect {
                thread::sleep(Duration::from_millis(500));
            }
            if !WireProxyService::is_port_free_os(port) {
                let _ = tx.send(UiEvent::ConnectError {
                    profile_name,
                    error: format!("Port {} is still in use by an external process.", port),
                });
                ctx.request_repaint();
                return;
            }
            match wp.start_process(&profile, port) {
                Ok(pid) => {
                    let _ = tx.send(UiEvent::ConnectFinished {
                        profile_name,
                        pid,
                        port,
                    });
                }
                Err(err) => {
                    let _ = tx.send(UiEvent::ConnectError {
                        profile_name,
                        error: err,
                    });
                }
            }
            ctx.request_repaint();
        });
    }

    fn get_ports_for_menu(&self, max_ports: usize) -> Vec<(u16, bool)> {
        let used = self.wireproxy_service.get_used_ports();
        let limit = self.state_service.with_state(|s| s.port_limit);
        let end = if limit > 0 {
            PORT_RANGE_START
                .saturating_add((limit - 1).min(u16::MAX as u32) as u16)
                .min(PORT_RANGE_END)
        } else {
            PORT_RANGE_END
        };

        let mut list = Vec::new();
        for port in PORT_RANGE_START..=end {
            if list.len() >= max_ports {
                break;
            }
            list.push((port, used.contains(&port)));
        }
        list
    }

    fn open_edit_dialog(&mut self, profile: &Profile) {
        if profile.running {
            self.show_message(
                "Running",
                "Please disconnect the profile before editing.",
                false,
            );
            return;
        }
        let Some(ref conf_path) = profile.conf_path else {
            self.show_message("Error", "Profile has no config file path.", true);
            return;
        };
        match fs::read_to_string(conf_path) {
            Ok(content) => {
                self.modal =
                    ModalState::Edit(EditProfileDialog::new(profile.name.clone(), content));
            }
            Err(e) => {
                self.show_message("Error", format!("Cannot read config file: {}", e), true);
            }
        }
    }

    fn prompt_delete_selected(&mut self, profiles: &[Profile]) {
        let names: Vec<String> = self
            .selected_rows
            .iter()
            .filter_map(|&idx| profiles.get(idx).map(|p| p.name.clone()))
            .collect();
        if !names.is_empty() {
            self.modal = ModalState::ConfirmDelete {
                profile_names: names,
            };
        }
    }

    fn on_import_file(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Choose WireGuard .conf")
            .add_filter("WireGuard Config", &["conf"])
            .add_filter("QR Image", &["png", "jpg", "jpeg", "bmp", "webp", "svg"])
            .pick_file()
        {
            let res = if is_image_path(&path) {
                self.profile_service.import_from_qr_path(&path)
            } else {
                self.profile_service.import_from_file(&path)
            };
            match res {
                Ok(msg) => self.set_banner(msg, false),
                Err(err) => self.show_message("Import Failed", err, true),
            }
        }
    }

    fn on_import_clipboard(&mut self) {
        let Ok(mut clipboard) = arboard::Clipboard::new() else {
            self.show_message("Clipboard Error", "Could not access system clipboard.", true);
            return;
        };

        if let Ok(text) = clipboard.get_text() {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                self.show_message("Clipboard Empty", "Your clipboard is empty.", false);
                return;
            }
            if is_http_url(trimmed) {
                match self.profile_service.import_from_url(trimmed) {
                    Ok(msg) => self.set_banner(msg, false),
                    Err(err) => self.show_message("Import Failed", err, true),
                }
                return;
            }
            let count = self.profile_service.import_from_clipboard_text(trimmed);
            if count > 0 {
                self.set_banner(format!("Imported {} profile(s) from clipboard.", count), false);
            } else {
                self.show_message(
                    "Not Found",
                    "No valid wireguard:// URLs or WireGuard config found in your clipboard.",
                    false,
                );
            }
        } else {
            self.show_message("Clipboard Empty", "Your clipboard has no text.", false);
        }
    }

    fn on_configure_wireproxy_path(&mut self) {
        let mut dialog = rfd::FileDialog::new().set_title("Choose WireProxy executable");
        #[cfg(windows)]
        {
            dialog = dialog.add_filter("Executables", &["exe"]);
        }
        if let Some(path) = dialog.pick_file() {
            let p_str = path.to_string_lossy().to_string();
            self.wireproxy_service.set_wireproxy_path(p_str.clone());
            self.show_message("Success", format!("WireProxy path set to:\n{}", p_str), false);
        }
    }

    fn on_open_logs_folder(&mut self) {
        let _ = fs::create_dir_all(LOG_DIR);
        let abs = fs::canonicalize(LOG_DIR).unwrap_or_else(|_| Path::new(LOG_DIR).to_path_buf());
        #[cfg(windows)]
        let res = Command::new("explorer").arg(&abs).spawn();
        #[cfg(target_os = "macos")]
        let res = Command::new("open").arg(&abs).spawn();
        #[cfg(all(unix, not(target_os = "macos")))]
        let res = Command::new("xdg-open").arg(&abs).spawn();

        if let Err(e) = res {
            self.show_message("Error", format!("Could not open logs folder: {}", e), true);
        }
    }

    fn handle_dropped_files(&mut self, ctx: &Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if dropped.is_empty() {
            return;
        }

        let mut imported = 0usize;
        let mut last_err: Option<String> = None;

        for file in dropped {
            if let Some(path) = file.path {
                let is_conf = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("conf"))
                    .unwrap_or(false);

                let res = if is_conf {
                    self.profile_service.import_from_file(&path)
                } else if is_image_path(&path) {
                    self.profile_service.import_from_qr_path(&path)
                } else {
                    Err(format!("Unsupported file type: {}", path.display()))
                };

                match res {
                    Ok(_) => imported += 1,
                    Err(e) => last_err = Some(e),
                }
            } else if let Some(bytes) = file.bytes {
                if let Some(qr_text) = self.profile_service.decode_qr_from_bytes(&bytes) {
                    let res = if is_http_url(&qr_text) {
                        self.profile_service.import_from_url(&qr_text)
                    } else if qr_text.starts_with("wireguard://") {
                        self.profile_service.import_from_wireguard_url(&qr_text)
                    } else {
                        self.profile_service.import_from_text("dropped_qr", &qr_text)
                    };
                    match res {
                        Ok(_) => imported += 1,
                        Err(e) => last_err = Some(e),
                    }
                }
            }
        }

        if imported > 0 {
            self.set_banner(format!("Imported {} profile(s) via drag & drop.", imported), false);
        } else if let Some(err) = last_err {
            self.set_banner(err, true);
        }
    }

    fn render_modals(&mut self, ctx: &Context) {
        let mut next_modal: Option<ModalState> = None;

        match &mut self.modal {
            ModalState::None => {}
            ModalState::Edit(dialog) => match dialog.show(ctx) {
                EditDialogAction::None => {}
                EditDialogAction::Cancel => {
                    next_modal = Some(ModalState::None);
                }
                EditDialogAction::Save {
                    old_name,
                    new_name,
                    new_content,
                } => {
                    match self
                        .profile_service
                        .update_profile(&old_name, &new_name, &new_content)
                    {
                        Ok(msg) => {
                            self.set_banner(msg, false);
                            next_modal = Some(ModalState::None);
                        }
                        Err(err) => {
                            next_modal = Some(ModalState::Message {
                                title: "Error".to_string(),
                                body: err,
                                is_error: true,
                            });
                        }
                    }
                }
            },
            ModalState::EnterPort {
                profile_name,
                port_input,
            } => {
                let p_name = profile_name.clone();
                let mut open = true;
                let mut submitted = None;
                Window::new("Choose Port")
                    .open(&mut open)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                    .show(ctx, |ui| {
                        ui.label(format!("Enter a port number for '{}':", p_name));
                        ui.add(
                            egui::DragValue::new(port_input)
                                .range(PORT_RANGE_START..=PORT_RANGE_END),
                        );
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.button("Connect").clicked() {
                                submitted = Some(*port_input);
                            }
                            if ui.button("Cancel").clicked() {
                                next_modal = Some(ModalState::None);
                            }
                        });
                    });
                if !open {
                    next_modal = Some(ModalState::None);
                }
                if let Some(port) = submitted {
                    self.modal = ModalState::None;
                    self.request_connect_specific_port(p_name, port, ctx);
                    return;
                }
            }
            ModalState::ConfirmPortOverride {
                profile_name,
                other_profile,
                port,
            } => {
                let p_name = profile_name.clone();
                let other_name = other_profile.clone();
                let target_port = *port;
                let mut open = true;
                let mut confirmed = false;

                Window::new("Port In Use")
                    .open(&mut open)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                    .show(ctx, |ui| {
                        ui.label(format!(
                            "Port {} is used by '{}'.\nDisconnect it and connect '{}'?",
                            target_port, other_name, p_name
                        ));
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.button("Yes").clicked() {
                                confirmed = true;
                            }
                            if ui.button("No").clicked() {
                                next_modal = Some(ModalState::None);
                            }
                        });
                    });
                if !open {
                    next_modal = Some(ModalState::None);
                }
                if confirmed {
                    self.modal = ModalState::None;
                    self.wireproxy_service.stop_profile(&other_name);
                    self.launch_connect_specific_port(p_name, target_port, true, ctx);
                    return;
                }
            }
            ModalState::ConfirmDelete { profile_names } => {
                let names = profile_names.clone();
                let mut open = true;
                let mut confirmed = false;

                let msg = if names.len() == 1 {
                    format!("Delete '{}'?", names[0])
                } else {
                    format!("Delete {} selected profiles?", names.len())
                };

                Window::new("Delete Profile(s)")
                    .open(&mut open)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                    .show(ctx, |ui| {
                        ui.label(msg);
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.button("OK").clicked() {
                                confirmed = true;
                            }
                            if ui.button("Cancel").clicked() {
                                next_modal = Some(ModalState::None);
                            }
                        });
                    });
                if !open {
                    next_modal = Some(ModalState::None);
                }
                if confirmed {
                    for name in &names {
                        self.wireproxy_service.stop_profile(name);
                        self.profile_service.delete_profile(name);
                    }
                    self.selected_rows.clear();
                    self.set_banner(format!("Deleted {} profile(s).", names.len()), false);
                    next_modal = Some(ModalState::None);
                }
            }
            ModalState::Message {
                title,
                body,
                is_error,
            } => {
                let mut open = true;
                Window::new(title.as_str())
                    .open(&mut open)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                    .show(ctx, |ui| {
                        let text = if *is_error {
                            RichText::new(body.as_str()).color(Color32::from_rgb(230, 90, 90))
                        } else {
                            RichText::new(body.as_str())
                        };
                        ui.label(text);
                        ui.add_space(8.0);
                        if ui.button("OK").clicked() {
                            next_modal = Some(ModalState::None);
                        }
                    });
                if !open {
                    next_modal = Some(ModalState::None);
                }
            }
        }

        if let Some(m) = next_modal {
            self.modal = m;
        }
    }
}

impl eframe::App for MainWindow {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.drain_events();
        self.handle_dropped_files(ctx);

        // Poll process liveness every 2 seconds
        if self.last_status_poll.elapsed() >= Duration::from_secs(2) {
            self.sync_process_statuses();
            self.last_status_poll = Instant::now();
        }
        ctx.request_repaint_after(Duration::from_secs(2));

        let profiles: Vec<Profile> = self.state_service.with_state(|s| s.profiles.clone());

        // Handle Delete key when no modal is open
        if matches!(self.modal, ModalState::None)
            && ctx.input(|i| i.key_pressed(egui::Key::Delete))
            && !self.selected_rows.is_empty()
        {
            self.prompt_delete_selected(&profiles);
        }

        // Top controls bar
        egui::TopBottomPanel::top("top_controls").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let (mut port_limit, mut proxy_type, mut logging_enabled) =
                    self.state_service.with_state(|s| {
                        (s.port_limit, s.proxy_type.clone(), s.logging_enabled)
                    });

                ui.label("Active ports limit (0 = unlimited):");
                let old_limit = port_limit;
                ui.add(egui::DragValue::new(&mut port_limit).range(0..=10000));
                if port_limit != old_limit {
                    self.state_service.with_state_mut(|s| s.port_limit = port_limit);
                    self.state_service.save_state();
                }

                ui.add_space(16.0);
                ui.label("Proxy type:");
                let is_http = proxy_type.eq_ignore_ascii_case("http");
                let selected_label = if is_http { "HTTP" } else { "SOCKS5" };
                let old_proxy_type = proxy_type.clone();
                egui::ComboBox::from_id_salt("proxy_type_combo")
                    .selected_text(selected_label)
                    .width(85.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut proxy_type, "socks".to_string(), "SOCKS5");
                        ui.selectable_value(&mut proxy_type, "http".to_string(), "HTTP");
                    });
                if proxy_type != old_proxy_type {
                    self.state_service.with_state_mut(|s| s.proxy_type = proxy_type);
                    self.state_service.save_state();
                }

                ui.add_space(16.0);
                if ui.checkbox(&mut logging_enabled, "Logging").changed() {
                    self.state_service
                        .with_state_mut(|s| s.logging_enabled = logging_enabled);
                    self.state_service.save_state();
                    set_logging_enabled(logging_enabled);
                }

                if self.auto_connect_service.is_running() {
                    ui.add_space(16.0);
                    ui.spinner();
                    ui.label(RichText::new("Auto-connecting...").color(Color32::from_rgb(235, 180, 60)));
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                            .small()
                            .color(Color32::GRAY),
                    );
                });
            });
            ui.add_space(4.0);
        });

        // Bottom bar
        egui::TopBottomPanel::bottom("bottom_bar").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if let Some((ref msg, is_err, since)) = self.status_banner {
                    if since.elapsed() < Duration::from_secs(8) {
                        let color = if is_err {
                            Color32::from_rgb(230, 90, 90)
                        } else {
                            Color32::from_rgb(100, 200, 120)
                        };
                        ui.label(RichText::new(msg).color(color));
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .button("Import from Clipboard")
                        .on_hover_text("Import wireguard:// URLs or config from clipboard")
                        .clicked()
                    {
                        self.on_import_clipboard();
                    }
                    if ui
                        .button("Import from File...")
                        .on_hover_text("Import .conf or QR image file")
                        .clicked()
                    {
                        self.on_import_file();
                    }
                });
            });
            ui.add_space(4.0);
        });

        // Deferred actions from table context menus
        let mut action_disconnect: Option<String> = None;
        let mut action_connect_auto: Option<Profile> = None;
        let mut action_connect_specific: Option<(String, u16)> = None;
        let mut action_enter_port: Option<String> = None;
        let mut action_edit: Option<Profile> = None;
        let mut action_delete = false;
        let mut action_auto_from: Option<usize> = None;
        let mut action_auto_all = false;
        let mut action_import_file = false;
        let mut action_import_clipboard = false;
        let mut action_config_wp = false;
        let mut action_open_logs = false;

        let auto_running = self.auto_connect_service.is_running();
        let ports_menu = self.get_ports_for_menu(20);

        // Main table panel
        egui::CentralPanel::default().show(ctx, |ui| {
            let table_rect = ui.available_rect_before_wrap();

            TableBuilder::new(ui)
                .striped(true)
                .resizable(true)
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .column(Column::initial(155.0).at_least(80.0))
                .column(Column::initial(150.0).at_least(80.0))
                .column(Column::initial(160.0).at_least(80.0))
                .column(Column::initial(80.0).at_least(50.0))
                .column(Column::initial(90.0).at_least(60.0))
                .column(Column::remainder().at_least(85.0))
                .sense(Sense::click())
                .header(24.0, |mut header| {
                    header.col(|ui| { ui.strong("Profile Name"); });
                    header.col(|ui| { ui.strong("Host"); });
                    header.col(|ui| { ui.strong("Location"); });
                    header.col(|ui| { ui.strong("ZIP"); });
                    header.col(|ui| { ui.strong("Proxy Port"); });
                    header.col(|ui| { ui.strong("Status"); });
                })
                .body(|body| {
                    body.rows(24.0, profiles.len(), |mut row| {
                        let row_idx = row.index();
                        let profile = &profiles[row_idx];
                        let is_selected = self.selected_rows.contains(&row_idx);
                        row.set_selected(is_selected);

                        let host = self
                            .profile_service
                            .get_profile_host(&profile.name)
                            .unwrap_or_else(|| "—".to_string());

                        let (loc_text, zip_text) = if host == "—" {
                            ("—".to_string(), "—".to_string())
                        } else if let Some(info) = self.geoip_service.get_location(&host, ctx) {
                            let z = if info.zip.is_empty() { "—".to_string() } else { info.zip };
                            (info.location, z)
                        } else {
                            ("Loading…".to_string(), "…".to_string())
                        };

                        let port_text = if profile.running {
                            profile
                                .proxy_port
                                .map(|p| p.to_string())
                                .unwrap_or_else(|| "—".to_string())
                        } else if let Some(lp) = profile.last_port {
                            lp.to_string()
                        } else {
                            "—".to_string()
                        };

                        let (status_text, status_color) =
                            if let Some(ts) = self.transient_status.get(&profile.name) {
                                (ts.clone(), Color32::from_rgb(235, 180, 60))
                            } else if profile.running {
                                ("Running".to_string(), Color32::from_rgb(90, 200, 110))
                            } else {
                                ("Stopped".to_string(), Color32::GRAY)
                            };

                        row.col(|ui| { ui.label(&profile.name); });
                        row.col(|ui| { ui.label(&host); });
                        row.col(|ui| { ui.label(&loc_text); });
                        row.col(|ui| { ui.label(&zip_text); });
                        row.col(|ui| { ui.label(&port_text); });
                        row.col(|ui| { ui.label(RichText::new(&status_text).color(status_color)); });

                        let resp = row.response();
                        if resp.clicked() {
                            let modifiers = ctx.input(|i| i.modifiers);
                            if modifiers.ctrl || modifiers.command {
                                if is_selected {
                                    self.selected_rows.remove(&row_idx);
                                } else {
                                    self.selected_rows.insert(row_idx);
                                }
                                self.last_selected_row = Some(row_idx);
                            } else if modifiers.shift {
                                if let Some(last) = self.last_selected_row {
                                    let (a, b) = if last <= row_idx {
                                        (last, row_idx)
                                    } else {
                                        (row_idx, last)
                                    };
                                    for i in a..=b {
                                        self.selected_rows.insert(i);
                                    }
                                } else {
                                    self.selected_rows.insert(row_idx);
                                    self.last_selected_row = Some(row_idx);
                                }
                            } else {
                                self.selected_rows.clear();
                                self.selected_rows.insert(row_idx);
                                self.last_selected_row = Some(row_idx);
                            }
                        }

                        if resp.secondary_clicked() && !is_selected {
                            self.selected_rows.clear();
                            self.selected_rows.insert(row_idx);
                            self.last_selected_row = Some(row_idx);
                        }

                        resp.context_menu(|ui| {
                            if profile.running {
                                if ui.button("Disconnect").clicked() {
                                    action_disconnect = Some(profile.name.clone());
                                    ui.close_menu();
                                }
                            } else {
                                if ui.button("Connect (auto-pick port)").clicked() {
                                    action_connect_auto = Some(profile.clone());
                                    ui.close_menu();
                                }

                                ui.menu_button("Connect (pick port)", |ui| {
                                    if ports_menu.is_empty() {
                                        ui.add_enabled(false, egui::Button::new("No ports available in limit"));
                                    } else {
                                        for &(port, is_used) in &ports_menu {
                                            let label = if is_used {
                                                format!("Port {} (in use)", port)
                                            } else {
                                                format!("Port {}", port)
                                            };
                                            if ui.button(label).clicked() {
                                                action_connect_specific =
                                                    Some((profile.name.clone(), port));
                                                ui.close_menu();
                                            }
                                        }
                                    }
                                });

                                if ui.button("Connect (enter port)").clicked() {
                                    action_enter_port = Some(profile.name.clone());
                                    ui.close_menu();
                                }
                            }

                            ui.separator();

                            if ui.button("Edit").clicked() {
                                action_edit = Some(profile.clone());
                                ui.close_menu();
                            }
                            if ui.button("Delete").clicked() {
                                action_delete = true;
                                ui.close_menu();
                            }

                            ui.separator();

                            if ui
                                .add_enabled(!auto_running, egui::Button::new("Auto-connect from here"))
                                .clicked()
                            {
                                action_auto_from = Some(row_idx);
                                ui.close_menu();
                            }
                        });
                    });
                });

            // Empty area right-click context menu
            let remaining = ui.available_rect_before_wrap();
            let empty_rect = if remaining.height() > 20.0 {
                remaining
            } else if profiles.is_empty() {
                table_rect
            } else {
                egui::Rect::NOTHING
            };

            if empty_rect != egui::Rect::NOTHING {
                let empty_resp = ui.allocate_rect(empty_rect, Sense::click());
                if profiles.is_empty() {
                    ui.painter().text(
                        empty_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "Drag & drop .conf or QR image here, or right-click to import",
                        egui::FontId::proportional(14.0),
                        Color32::GRAY,
                    );
                }
                empty_resp.context_menu(|ui| {
                    if ui
                        .add_enabled(!auto_running, egui::Button::new("Auto-connect up to limit"))
                        .clicked()
                    {
                        action_auto_all = true;
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.button("Import Profile...").clicked() {
                        action_import_file = true;
                        ui.close_menu();
                    }
                    if ui.button("Import from Clipboard").clicked() {
                        action_import_clipboard = true;
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.button("Configure WireProxy Path...").clicked() {
                        action_config_wp = true;
                        ui.close_menu();
                    }
                    if ui.button("Open Logs Folder...").clicked() {
                        action_open_logs = true;
                        ui.close_menu();
                    }
                });
            }
        });

        // Execute deferred actions
        if let Some(name) = action_disconnect {
            self.wireproxy_service.stop_profile(&name);
            self.set_banner(format!("Disconnected '{}'.", name), false);
        }
        if let Some(prof) = action_connect_auto {
            self.start_auto_pick_connect(prof, ctx);
        }
        if let Some((name, port)) = action_connect_specific {
            self.request_connect_specific_port(name, port, ctx);
        }
        if let Some(name) = action_enter_port {
            self.modal = ModalState::EnterPort {
                profile_name: name,
                port_input: PORT_RANGE_START,
            };
        }
        if let Some(prof) = action_edit {
            self.open_edit_dialog(&prof);
        }
        if action_delete {
            self.prompt_delete_selected(&profiles);
        }
        if let Some(start_row) = action_auto_from {
            let indices: Vec<usize> = (start_row..profiles.len()).collect();
            self.auto_connect_service.start(Some(indices), ctx.clone());
        }
        if action_auto_all {
            self.auto_connect_service.start(None, ctx.clone());
        }
        if action_import_file {
            self.on_import_file();
        }
        if action_import_clipboard {
            self.on_import_clipboard();
        }
        if action_config_wp {
            self.on_configure_wireproxy_path();
        }
        if action_open_logs {
            self.on_open_logs_folder();
        }

        // Visual overlay when hovering files over window
        if !ctx.input(|i| i.raw.hovered_files.is_empty()) {
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("file_drop_overlay"),
            ));
            let screen_rect = ctx.screen_rect();
            painter.rect_filled(screen_rect, 0.0, Color32::from_black_alpha(170));
            painter.text(
                screen_rect.center(),
                egui::Align2::CENTER_CENTER,
                "Drop .conf or QR image to import",
                egui::FontId::proportional(20.0),
                Color32::WHITE,
            );
        }

        self.render_modals(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.wireproxy_service.stop_all_running();
        self.wireproxy_service.cleanup_temp_files();
    }
}

pub fn viewport_options() -> eframe::NativeOptions {
    eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("WireProxy GUI Manager v{}", env!("CARGO_PKG_VERSION")))
            .with_inner_size(Vec2::new(860.0, 520.0))
            .with_min_inner_size(Vec2::new(640.0, 360.0))
            .with_drag_and_drop(true),
        ..Default::default()
    }
}
