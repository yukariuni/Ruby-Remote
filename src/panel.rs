//! The window, same on both systems: this device's number, who comes in, and the number to control.

use crate::net::{self, Host, LAYOUTS};
use crate::theme::{self, bold, muted};
use eframe::egui::{self, Color32, Ui, ViewportCommand, vec2};
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Home,
    Settings,
}

struct Panel {
    page: Page,
    gradient: egui::TextureHandle,
    host: Result<Arc<Host>, String>,
    new_password: String,
    number: String,
    password: String,
    layout: String,
    viewer: Option<(Child, Receiver<String>)>,
    message: String,
    asked: bool,
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    theme::open(|cc| {
        let saved = |key| cc.storage.and_then(|s| s.get_string(key));
        let ctx = cc.egui_ctx.clone();
        Panel {
            page: Page::Home,
            gradient: theme::gradient(&cc.egui_ctx),
            host: net::host(move || ctx.request_repaint()).map_err(|e| e.to_string()),
            new_password: String::new(),
            number: saved("number").unwrap_or_default(),
            password: String::new(),
            layout: saved("layout").unwrap_or("fr".into()),
            viewer: None,
            message: String::new(),
            asked: false,
        }
    })
}

fn set_allowed(allowed: bool) -> std::io::Result<()> {
    if allowed {
        return std::fs::remove_file(net::refuse_file());
    }
    std::fs::create_dir_all(net::config_dir())?;
    std::fs::write(net::refuse_file(), "")
}

impl Panel {
    fn connect(&mut self) -> Result<(), String> {
        let number = net::parse_number(&self.number).ok_or("The number must have 10 digits.")?;
        let mut viewer = std::env::current_exe()
            .and_then(|exe| {
                Command::new(exe)
                    .args(["view", &number.to_string(), &self.layout])
                    .stdin(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
            })
            .map_err(|e| e.to_string())?;
        // Not an argument: other programs can read those.
        let _ = viewer.stdin.take().unwrap().write_all(self.password.as_bytes());
        self.password.clear();
        let mut stderr = viewer.stderr.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stderr.read_to_end(&mut bytes);
            let _ = tx.send(String::from_utf8_lossy(&bytes).trim().to_owned());
        });
        self.viewer = Some((viewer, rx));
        Ok(())
    }

    fn check_viewer(&mut self) {
        let Some((viewer, log)) = &mut self.viewer else { return };
        if let Ok(Some(status)) = viewer.try_wait() {
            if !status.success() {
                self.message = log.recv_timeout(Duration::from_secs(1)).unwrap_or_default();
                if self.message.is_empty() {
                    self.message = "The connection ended.".into();
                }
            }
            self.viewer = None;
        }
    }

    /// Someone asks to control this PC.
    fn request(&mut self, ctx: &egui::Context) {
        let Ok(host) = &self.host else { return };
        let mut visitors = host.visitors.lock().unwrap();
        // Only once per request, or the window would keep stealing the focus.
        if visitors.request.is_some() && !self.asked {
            ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(egui::UserAttentionType::Critical));
        }
        self.asked = visitors.request.is_some();
        let Some(request) = &visitors.request else { return };
        let mut answer = None;
        let frame = egui::Frame::window(&ctx.global_style()).inner_margin(26.0);
        egui::Modal::new(egui::Id::unique("request")).frame(frame).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.label(bold("Allow remote control?", 21.0));
            ui.label(bold(&request.from, 15.0));
            ui.label(muted("They will see your screen and use your mouse and keyboard."));
            ui.add_space(8.0);
            if theme::main_button(ui, "Accept") {
                answer = Some(true);
            }
            if ui.add_sized([ui.available_width(), 42.0], egui::Button::new("Decline")).clicked() {
                answer = Some(false);
            }
        });
        if let Some(answer) = answer {
            let _ = request.answer.send(answer);
            visitors.request = None;
        }
    }

    fn navigation(&mut self, ui: &mut Ui) {
        for (page, name) in [(Page::Home, "Remote control"), (Page::Settings, "Settings")] {
            let chosen = self.page == page;
            let text = if chosen { bold(name, 15.0) } else { muted(name) };
            let fill = if chosen { theme::RUBY.gamma_multiply(0.22) } else { Color32::TRANSPARENT };
            let button = egui::Button::new(text).fill(fill).stroke(egui::Stroke::NONE).min_size(vec2(172.0, 40.0));
            if ui.add(button).clicked() {
                self.page = page;
                self.message.clear();
            }
        }
    }

    fn home(&mut self, ui: &mut Ui) {
        match &self.host {
            Ok(host) => theme::gradient_card(ui, &self.gradient, |ui| {
                let soft = Color32::from_white_alpha(200);
                ui.label(muted("Your number").color(soft));
                let number = net::show_number(host.number);
                ui.horizontal_wrapped(|ui| {
                    ui.add(egui::Label::new(bold(&number, 42.0).color(Color32::WHITE)).selectable(true));
                    ui.add_space(8.0);
                    let copy = egui::Button::new("Copy").fill(Color32::from_black_alpha(70)).stroke(egui::Stroke::NONE);
                    if ui.add(copy).clicked() {
                        ui.ctx().copy_text(number);
                    }
                });
                ui.label(muted("Share it with the person who should control this PC.").color(soft));
            }),
            Err(e) => theme::notice(ui, &format!("This PC cannot be controlled: {e}")),
        }
        if let Ok(host) = &self.host
            && let Some((from, link)) = &host.visitors.lock().unwrap().session
        {
            theme::card(ui, "Someone controls this PC", |ui| {
                ui.label(muted(from));
                if theme::main_button(ui, "End session") {
                    link.close();
                }
            });
        }
        theme::card(ui, "Control another PC", |ui| {
            let connected = self.viewer.is_some();
            let mut enter = false;
            ui.add_enabled_ui(!connected, |ui| {
                let number = theme::field(ui, "Number", &mut self.number, "1 234 567 890", false);
                if number.lost_focus()
                    && let Some(n) = net::parse_number(&self.number)
                {
                    self.number = net::show_number(n);
                }
                let password =
                    theme::field(ui, "Password", &mut self.password, "Empty: the other PC is asked to accept", true);
                enter = (number.lost_focus() || password.lost_focus())
                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
            });
            ui.add_space(4.0);
            if connected {
                if theme::main_button(ui, "Disconnect")
                    && let Some((mut viewer, _)) = self.viewer.take()
                {
                    let _ = viewer.kill();
                }
                ui.label(muted("The other PC may have to accept. F11 toggles full screen."));
            } else if theme::main_button(ui, "Connect") || enter {
                self.message = self.connect().err().unwrap_or_default();
            }
        });
    }

    fn settings(&mut self, ui: &mut Ui) {
        theme::card(ui, "Access to this PC", |ui| {
            let mut allowed = !net::refuse_file().exists();
            if theme::switch(ui, &mut allowed, "Allow remote control") {
                self.message = set_allowed(allowed).err().map_or(String::new(), |e| e.to_string());
                if !allowed
                    && let Ok(host) = &self.host
                    && let Some((_, link)) = &host.visitors.lock().unwrap().session
                {
                    link.close();
                }
            }
        });
        theme::card(ui, "Unattended access", |ui| {
            let active = net::has_password();
            ui.label(muted("With a password, you can connect without anyone accepting on this PC."));
            theme::status(ui, if active { "Password set" } else { "No password" }, active);
            let hint = format!("At least {} characters", net::MIN_PASSWORD);
            theme::field(ui, "New password", &mut self.new_password, &hint, true);
            ui.horizontal(|ui| {
                let save = ui.add_enabled(!self.new_password.is_empty(), egui::Button::new("Save")).clicked();
                let remove = ui.add_enabled(active, egui::Button::new("Remove")).clicked();
                if save || remove {
                    let password = if remove { "" } else { &self.new_password };
                    self.message = net::set_password(password).err().map_or(String::new(), |e| e.to_string());
                    if self.message.is_empty() {
                        self.new_password.clear();
                    }
                }
            });
        });
        theme::card(ui, "My keyboard", |ui| {
            ui.label(muted("Used when you control a Linux PC."));
            let name = LAYOUTS.iter().find(|l| l.0 == self.layout).map_or("?", |l| l.1);
            let combo = egui::ComboBox::from_id_salt("layout").width(ui.available_width()).selected_text(name);
            combo.show_ui(ui, |ui| {
                for (code, name) in LAYOUTS {
                    ui.selectable_value(&mut self.layout, code.into(), name);
                }
            });
        });
        ui.label(muted(concat!("Ruby Remote ", env!("CARGO_PKG_VERSION"))).size(13.0));
    }
}

fn logo(ui: &mut Ui) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(bold("Ruby", 22.0).color(theme::RUBY));
        ui.label(bold("Remote", 22.0));
    });
}

impl eframe::App for Panel {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        ui.ctx().request_repaint_after(Duration::from_millis(500));
        self.check_viewer();
        self.request(&ui.ctx().clone());
        let ready = self.host.is_ok() && !net::refuse_file().exists();
        let status = if ready { "Ready on your network" } else { "Remote control is off" };
        let wide = ui.available_width() > 700.0;
        if wide {
            let frame = egui::Frame::new().fill(theme::SIDE).inner_margin(20.0);
            egui::Panel::left("side").exact_size(212.0).resizable(false).frame(frame).show(ui, |ui| {
                logo(ui);
                ui.add_space(18.0);
                self.navigation(ui);
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| theme::status(ui, status, ready));
            });
        }
        let frame = egui::Frame::new().fill(theme::BG).inner_margin(26.0);
        egui::CentralPanel::default().frame(frame).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 14.0;
                if !wide {
                    logo(ui);
                    ui.horizontal_wrapped(|ui| self.navigation(ui));
                    theme::status(ui, status, ready);
                }
                if !self.message.is_empty() {
                    theme::notice(ui, &self.message);
                }
                match self.page {
                    Page::Home => self.home(ui),
                    Page::Settings => self.settings(ui),
                }
            });
        });
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        storage.set_string("number", self.number.clone());
        storage.set_string("layout", self.layout.clone());
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        if let Some((viewer, _)) = &mut self.viewer {
            let _ = viewer.kill();
        }
    }
}
