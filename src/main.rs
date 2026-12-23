//! C62 Programmer: flash, back up, set up, channels, APRS and remote view for the
//! Retevis C62 running Ultra 62 firmware. One window, five tabs.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod aprs;
mod burn;
mod channels;
mod chlist;
mod flash;
mod map;
mod pclink;
mod remote;
mod settings;
mod zones;

use eframe::egui;
use egui::{Color32, RichText, Stroke};

// ---- The look, shared by every tab (use as `crate::card`, `crate::OK` ...) ----

pub const ACCENT: Color32 = Color32::from_rgb(76, 141, 255);
pub const OK: Color32 = Color32::from_rgb(63, 185, 80);
pub const WARN: Color32 = Color32::from_rgb(210, 153, 34);
pub const ERR: Color32 = Color32::from_rgb(248, 81, 73);
/// Secondary text: hints, units, captions
pub const MUTED: Color32 = Color32::from_rgb(139, 147, 161);
const TEXT: Color32 = Color32::from_rgb(223, 227, 234);
const BG: Color32 = Color32::from_rgb(22, 24, 29);
const BAR: Color32 = Color32::from_rgb(15, 17, 21);
const CARD: Color32 = Color32::from_rgb(30, 33, 40);
const BORDER: Color32 = Color32::from_rgb(48, 54, 66);

/// A titled box: every tab is a few of these. An empty title gives a plain box.
pub fn card<R>(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let r = egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(8)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !title.is_empty() {
                ui.label(RichText::new(title).size(16.0).strong());
                ui.add_space(4.0);
            }
            add(ui)
        });
    ui.add_space(4.0);
    r.inner
}

/// The one main action of a card (Connect, Download & flash, Send)
pub fn primary(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text).color(Color32::WHITE)).fill(Color32::from_rgb(47, 106, 214))
}

/// An action that overwrites something (Restore)
pub fn danger(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text).color(Color32::WHITE)).fill(Color32::from_rgb(176, 48, 44))
}

/// A coloured dot and a text: "● Connected"
pub fn pill(ui: &mut egui::Ui, color: Color32, text: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (rect, _) = ui.allocate_exact_size(egui::vec2(9.0, 9.0), egui::Sense::hover());
        ui.painter().circle_filled(rect.center(), 4.5, color);
        ui.label(text);
    });
}

/// What a tab shows when it has nothing to show yet (not connected)
pub fn empty_state(ui: &mut egui::Ui, title: &str, hint: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() * 0.3);
        ui.label(RichText::new(title).size(20.0).strong());
        ui.add_space(4.0);
        ui.label(RichText::new(hint).color(MUTED));
    });
}

/// Windows' own fonts when they are there, sizes, spacing and colours
fn set_look(ctx: &egui::Context) {
    use egui::{FontData, FontFamily, FontId, TextStyle};
    let mut fonts = egui::FontDefinitions::default();
    for (family, file) in [(FontFamily::Proportional, "segoeui.ttf"), (FontFamily::Monospace, "consola.ttf")] {
        if let Ok(bytes) = std::fs::read(format!("C:\\Windows\\Fonts\\{file}")) {
            fonts.font_data.insert(file.into(), FontData::from_owned(bytes).into());
            fonts.families.entry(family).or_default().insert(0, file.into());
        }
    }
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Small, FontId::proportional(12.5)),
            (TextStyle::Body, FontId::proportional(15.0)),
            (TextStyle::Button, FontId::proportional(15.0)),
            (TextStyle::Heading, FontId::proportional(21.0)),
            (TextStyle::Monospace, FontId::monospace(13.5)),
        ]
        .into();
        s.spacing.item_spacing = egui::vec2(8.0, 7.0);
        s.spacing.button_padding = egui::vec2(12.0, 5.0);
        s.spacing.interact_size.y = 28.0;
        let v = &mut s.visuals;
        *v = egui::Visuals::dark();
        v.override_text_color = Some(TEXT);
        v.panel_fill = BG;
        v.window_fill = CARD;
        v.window_stroke = Stroke::new(1.0, BORDER);
        v.extreme_bg_color = BAR; // text boxes, progress bar track
        v.faint_bg_color = Color32::from_rgb(36, 40, 48); // striped rows
        v.hyperlink_color = ACCENT;
        v.warn_fg_color = WARN;
        v.error_fg_color = ERR;
        v.selection.bg_fill = Color32::from_rgb(40, 68, 122);
        v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
        let w = &mut v.widgets;
        w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER); // separators
        w.inactive.weak_bg_fill = Color32::from_rgb(48, 54, 66); // buttons
        w.inactive.bg_fill = Color32::from_rgb(48, 54, 66); // checkbox, slider
        w.hovered.weak_bg_fill = Color32::from_rgb(62, 69, 84);
        w.hovered.bg_fill = Color32::from_rgb(62, 69, 84);
        w.hovered.bg_stroke = Stroke::new(1.0, ACCENT);
        w.active.weak_bg_fill = Color32::from_rgb(72, 80, 97);
        for wv in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
            wv.corner_radius = 6.into();
        }
    });
}

/// The window icon, drawn here so no image file is needed: a beacon
fn icon() -> egui::IconData {
    let mut rgba = Vec::with_capacity(32 * 32 * 4);
    for i in 0..32 * 32 {
        let (x, y) = ((i % 32) as f32 - 15.5, (i / 32) as f32 - 15.5);
        let d = (x * x + y * y).sqrt();
        let c = match d {
            d if d < 4.0 || (8.0..11.0).contains(&d) => Color32::WHITE,
            d if d < 15.5 => Color32::from_rgb(47, 106, 214),
            _ => Color32::TRANSPARENT,
        };
        rgba.extend_from_slice(&c.to_array());
    }
    egui::IconData { rgba, width: 32, height: 32 }
}

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Flash,
    Settings,
    Channels,
    Aprs,
    Remote,
}

struct App {
    tab: Tab,
    ports: Vec<String>,
    port: String,
    link: Option<pclink::Link>,
    link_error: String,
    flash: flash::FlashTab,
    settings: settings::SettingsTab,
    channels: channels::ChannelsTab,
    aprs: aprs::AprsTab,
    remote: remote::RemoteTab,
}

fn list_ports() -> Vec<String> {
    serialport::available_ports()
        .map(|v| v.into_iter().map(|p| p.port_name).collect())
        .unwrap_or_default()
}

/// UTC now as (year, month, day, hour, minute, second). No chrono needed.
pub fn utc_now() -> (i64, u32, u32, u32, u32, u32) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400) as u32);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d, rem / 3600, rem / 60 % 60, rem % 60)
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        set_look(&cc.egui_ctx);
        let get = |key: &str| cc.storage.and_then(|s| s.get_string(key));
        let ports = list_ports();
        let port = get("port")
            .filter(|p| ports.contains(p))
            .or_else(|| ports.first().cloned())
            .unwrap_or_default();
        let aprs_cfg = get("aprs")
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        Self {
            tab: Tab::Flash,
            ports,
            port,
            link: None,
            link_error: String::new(),
            flash: flash::FlashTab::new(),
            settings: settings::SettingsTab::new(),
            channels: channels::ChannelsTab::new(get("channels"), get("zones")),
            aprs: aprs::AprsTab::new(aprs_cfg),
            remote: remote::RemoteTab::new(),
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("C62 Programmer").size(17.0).strong());
            ui.label(RichText::new("Retevis C62 · Ultra 62").color(MUTED));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let busy = self.flash.busy();
                if self.link.is_some() {
                    if ui.button("Disconnect").clicked() {
                        self.link = None;
                        self.link_error.clear();
                        let ev = pclink::Event::Closed(String::new());
                        self.settings.on_event(&ev);
                        self.aprs.on_event(&ev);
                        self.remote.on_event(&ev);
                    }
                } else if ui
                    .add_enabled(!self.port.is_empty() && !busy, primary("Connect"))
                    .on_disabled_hover_text(if busy {
                        "Wait for the burn-mode job to finish."
                    } else {
                        "Pick the cable's serial port first."
                    })
                    .clicked()
                {
                    match pclink::Link::open(&self.port, ui.ctx().clone()) {
                        Ok(l) => {
                            self.link_error.clear();
                            self.link = Some(l);
                        }
                        Err(e) => self.link_error = e,
                    }
                }
                // The port stays as picked while connected or running a burn job
                ui.add_enabled_ui(self.link.is_none() && !busy, |ui| {
                    let text = if self.port.is_empty() { "no port" } else { self.port.as_str() };
                    let prev = self.port.clone();
                    let combo = egui::ComboBox::from_id_salt("port").selected_text(text).show_ui(ui, |ui| {
                        for p in &self.ports {
                            ui.selectable_value(&mut self.port, p.clone(), p);
                        }
                        if self.ports.is_empty() {
                            ui.label(RichText::new("No serial ports found").color(MUTED));
                        }
                    });
                    if self.port != prev {
                        self.link_error.clear();
                    }
                    if combo.response.clicked() {
                        self.ports = list_ports(); // a fresh list every time it opens
                    }
                });
                ui.label("Port");
            });
        });
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().button_padding = egui::vec2(14.0, 6.0);
            for (t, name) in [
                (Tab::Flash, "Flash & Backup"),
                (Tab::Settings, "Settings"),
                (Tab::Channels, "Channels"),
                (Tab::Aprs, "APRS"),
                (Tab::Remote, "Remote view"),
            ] {
                let on = self.tab == t;
                let text = RichText::new(name).color(if on { Color32::WHITE } else { MUTED });
                let r = ui.selectable_label(on, text);
                if on {
                    ui.painter().hline(r.rect.x_range(), r.rect.bottom() + 1.0, Stroke::new(2.0, ACCENT));
                }
                if r.clicked() {
                    self.tab = t;
                }
            }
        });
    }

    fn status_bar(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if self.link.is_some() {
                pill(ui, OK, &format!("Connected on {} (radio booted normally)", self.port));
            } else if !self.link_error.is_empty() {
                pill(ui, ERR, &self.link_error);
            } else {
                pill(ui, MUTED, "Not connected");
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new(concat!("v", env!("CARGO_PKG_VERSION"))).color(MUTED).small());
            });
        });
    }
}

impl eframe::App for App {
    /// Runs every frame, also while the window is hidden: the radio's
    /// packets are handled here so APRS keeps gating when minimised.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.flash.busy() && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.link_error = "Wait for the burn-mode job to finish before closing.".into();
        }
        let events = self.link.as_ref().map(|l| l.poll()).unwrap_or_default();
        for ev in &events {
            if let pclink::Event::Closed(why) = ev {
                self.link = None;
                self.link_error = why.clone();
            }
            self.settings.on_event(ev);
            self.aprs.on_event(ev);
            self.remote.on_event(ev);
        }
        // Queued APRS frames go out (and are retried) on any tab: the radio's
        // info packet wakes this about once a second while connected.
        self.aprs.tick(self.link.as_ref());
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let bar = egui::Frame::new().fill(BAR).inner_margin(egui::Margin::symmetric(14, 8));
        egui::Panel::top("top").frame(bar).show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("status").frame(bar).show(ui, |ui| self.status_bar(ui));
        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG).inner_margin(14)).show(ui, |ui| {
            let link = self.link.as_ref();
            match self.tab {
                Tab::Flash => self.flash.ui(ui, &self.port, link.is_some()),
                Tab::Settings => self.settings.ui(ui, link),
                Tab::Channels => self.channels.ui(ui, &self.port, link.is_some(), &self.flash),
                Tab::Aprs => self.aprs.ui(ui, link),
                Tab::Remote => self.remote.ui(ui, link),
            }
        });
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if !self.port.is_empty() {
            storage.set_string("port", self.port.clone());
        }
        if let Some(s) = self.channels.saved() {
            storage.set_string("channels", s);
        }
        storage.set_string("zones", self.channels.saved_zones());
        if let Ok(s) = serde_json::to_string(self.aprs.config()) {
            storage.set_string("aprs", s);
        }
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([980.0, 740.0])
            .with_min_inner_size([760.0, 520.0])
            .with_icon(icon()),
        ..Default::default()
    };
    eframe::run_native(
        "C62 Programmer",
        options,
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    )
}
