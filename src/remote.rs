//! Remote view tab: the radio's 160x128 screen, mirrored, and a keypad.
//! The renderer is a port of `RadioScreenRenderer` in `docs/pclink.js`.

use crate::pclink::{Event, Fields, Link};
use crate::{MUTED, OK, WARN};
use base64::Engine;
use eframe::egui;
use egui::{Color32, Rect, RichText, Sense, Stroke, vec2};
use std::sync::OnceLock;
use std::time::Instant;

const W: i32 = 160;
const H: i32 = 128;

/// The radio's fonts (Adafruit GFX), in the firmware's order
struct Font {
    first: u8,
    last: u8,
    bitmap: Vec<u8>,
    /// Per glyph: bitmap offset, width, height, x advance, x offset, y offset
    glyphs: Vec<i32>,
}

fn fonts() -> &'static [Font] {
    static FONTS: OnceLock<Vec<Font>> = OnceLock::new();
    FONTS.get_or_init(|| {
        #[derive(serde::Deserialize)]
        struct Raw {
            first: u8,
            last: u8,
            bitmap: String,
            glyphs: Vec<i32>,
        }
        let raw: Vec<Raw> = serde_json::from_str(include_str!("../assets/radio_fonts.json"))
            .expect("assets/radio_fonts.json");
        raw.into_iter()
            .map(|r| Font {
                first: r.first,
                last: r.last,
                bitmap: base64::engine::general_purpose::STANDARD
                    .decode(&r.bitmap)
                    .expect("font bitmap"),
                glyphs: r.glyphs,
            })
            .collect()
    })
}

/// The mirrored screen: an RGBA framebuffer
struct Screen {
    fb: Vec<u8>,
    /// PCLINK_DRAW frame being put together: frame, its parts
    draw_frame: Option<u16>,
    parts: Vec<Option<Vec<u8>>>,
}

fn le16(b: &[u8], i: usize) -> i32 {
    i32::from(u16::from_le_bytes([b[i], b[i + 1]]))
}

fn les16(b: &[u8], i: usize) -> i32 {
    i32::from(i16::from_le_bytes([b[i], b[i + 1]]))
}

impl Screen {
    fn new() -> Self {
        let mut s = Self { fb: vec![0; (W * H * 4) as usize], draw_frame: None, parts: Vec::new() };
        s.clear();
        s
    }

    fn clear(&mut self) {
        for px in self.fb.chunks_exact_mut(4) {
            px.copy_from_slice(&[0, 0, 0, 255]);
        }
    }

    fn set(&mut self, x: i32, y: i32, c: [u8; 4]) {
        if x < 0 || x >= W || y < 0 || y >= H {
            return;
        }
        let i = ((y * W + x) * 4) as usize;
        let a = u32::from(c[3]);
        if a >= 255 {
            self.fb[i..i + 3].copy_from_slice(&c[..3]);
        } else if a > 0 {
            for k in 0..3 {
                self.fb[i + k] = (((255 - a) * u32::from(self.fb[i + k]) + a * u32::from(c[k])) / 255) as u8;
            }
        }
        self.fb[i + 3] = 255;
    }

    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, fill: bool, c: [u8; 4]) {
        if w == 0 || h == 0 {
            return;
        }
        let (x_max, y_max) = (x + w - 1, y + h - 1);
        if fill {
            for py in y.max(0)..=y_max.min(H - 1) {
                for px in x.max(0)..=x_max.min(W - 1) {
                    self.set(px, py, c);
                }
            }
            return;
        }
        for px in x..=x_max {
            self.set(px, y, c);
            self.set(px, y_max, c);
        }
        for py in y + 1..y_max {
            self.set(x, py, c);
            self.set(x_max, py, c);
        }
    }

    /// Bresenham, as openrtx/src/core/graphics.c
    fn line(&mut self, mut x0: i32, mut y0: i32, mut x1: i32, mut y1: i32, c: [u8; 4]) {
        let steep = (y1 - y0).abs() > (x1 - x0).abs();
        if steep {
            std::mem::swap(&mut x0, &mut y0);
            std::mem::swap(&mut x1, &mut y1);
        }
        if x0 > x1 {
            std::mem::swap(&mut x0, &mut x1);
            std::mem::swap(&mut y0, &mut y1);
        }
        let dx = x1 - x0;
        let dy = (y1 - y0).abs();
        let mut err = dx >> 1;
        let ystep = if y0 < y1 { 1 } else { -1 };
        while x0 <= x1 {
            if steep {
                self.set(y0, x0, c);
            } else {
                self.set(x0, y0, c);
            }
            err -= dy;
            if err < 0 {
                y0 += ystep;
                err += dx;
            }
            x0 += 1;
        }
    }

    /// Midpoint circle, as openrtx/src/core/graphics.c
    fn circle(&mut self, cx: i32, cy: i32, r: i32, c: [u8; 4]) {
        let (mut f, mut dd_fx, mut dd_fy, mut x, mut y) = (1 - r, 1, -2 * r, 0, r);
        self.set(cx, cy + r, c);
        self.set(cx, cy - r, c);
        self.set(cx + r, cy, c);
        self.set(cx - r, cy, c);
        while x < y {
            if f >= 0 {
                y -= 1;
                dd_fy += 2;
                f += dd_fy;
            }
            x += 1;
            dd_fx += 2;
            f += dd_fx;
            for (px, py) in [(x, y), (-x, y), (x, -y), (-x, -y), (y, x), (-y, x), (y, -x), (-y, -x)] {
                self.set(cx + px, cy + py, c);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn text(&mut self, font: usize, x: i32, y: i32, clip_top: i32, clip_bot: i32, max_x: i32, c: [u8; 4], s: &[u8]) {
        let Some(f) = fonts().get(font) else { return };
        let mut cur_x = x;
        for &ch in s {
            if ch < f.first || ch > f.last {
                continue;
            }
            let at = (ch - f.first) as usize * 6;
            let Some(g) = f.glyphs.get(at..at + 6) else { continue };
            let (mut bo, gw, gh, x_adv, xo, yo) = (g[0] as usize, g[1], g[2], g[3], g[4], g[5]);
            let (mut bits, mut bit) = (0u8, 0u32);
            for yy in 0..gh {
                for xx in 0..gw {
                    if bit & 7 == 0 {
                        bits = f.bitmap.get(bo).copied().unwrap_or(0);
                        bo += 1;
                    }
                    bit += 1;
                    if bits & 0x80 != 0 {
                        let (px, py) = (cur_x + xo + xx, y + yo + yy);
                        if py >= clip_top && py <= clip_bot && py >= 0 && px >= 0 && px < max_x {
                            self.set(px, py, c);
                        }
                    }
                    bits <<= 1;
                }
            }
            cur_x += x_adv;
        }
    }

    /// A PCLINK_DRAW part; the frame is drawn once all its parts are in.
    /// Returns true when it drew.
    fn draw_part(&mut self, p: &[u8]) -> bool {
        if p.len() < 4 {
            return false;
        }
        let frame = u16::from_le_bytes([p[0], p[1]]);
        let (part, parts) = (p[2] as usize, p[3] as usize);
        if parts == 0 || part >= parts {
            return false;
        }
        if self.draw_frame != Some(frame) || self.parts.len() != parts {
            self.draw_frame = Some(frame);
            self.parts = vec![None; parts];
        }
        self.parts[part] = Some(p[4..].to_vec());
        if self.parts.iter().any(Option::is_none) {
            return false;
        }
        let dl: Vec<u8> = self.parts.iter().flatten().flatten().copied().collect();
        self.display_list(&dl);
        true
    }

    fn display_list(&mut self, dl: &[u8]) {
        self.clear();
        let col = |o: usize| [dl[o], dl[o + 1], dl[o + 2], dl[o + 3]];
        let mut o = 0;
        while o < dl.len() {
            let op = dl[o];
            o += 1;
            let need = match op {
                1 => 13,
                2 => 12,
                3 | 4 => 10,
                5 => 19,
                _ => break,
            };
            if o + need > dl.len() {
                break;
            }
            match op {
                1 => self.rect(les16(dl, o), les16(dl, o + 2), le16(dl, o + 4), le16(dl, o + 6), dl[o + 8] != 0, col(o + 9)),
                2 => self.line(les16(dl, o), les16(dl, o + 2), les16(dl, o + 4), les16(dl, o + 6), col(o + 8)),
                3 => self.circle(les16(dl, o), les16(dl, o + 2), le16(dl, o + 4), col(o + 6)),
                4 => {
                    let (x, y, c) = (les16(dl, o), les16(dl, o + 2), col(o + 6));
                    for k in 0..le16(dl, o + 4) {
                        self.set(x + k, y, c);
                    }
                }
                _ => {
                    // font, align, x, y, width, clip top, clip bottom, max x, colour, n
                    let n = dl[o + 18] as usize;
                    if o + need + n > dl.len() {
                        break;
                    }
                    let s = &dl[o + need..o + need + n];
                    self.text(dl[o] as usize, les16(dl, o + 2), les16(dl, o + 4), les16(dl, o + 8), les16(dl, o + 10), le16(dl, o + 12), col(o + 14), s);
                    o += n;
                }
            }
            o += need;
        }
    }

    /// A PCLINK_SCREEN packet: changed rows, run-length, RGB565 palette.
    /// Returns true when it changed rows.
    fn screen_rle(&mut self, p: &[u8]) -> bool {
        if p.len() < 4 {
            return false;
        }
        let (wide, width, npal) = (p[0] & 1 != 0, i32::from(p[1]), p[3] as usize);
        let mut i = 4;
        if i + npal * 2 > p.len() {
            return false;
        }
        let pal: Vec<[u8; 4]> = (0..npal)
            .map(|k| {
                let c = u16::from_le_bytes([p[4 + 2 * k], p[5 + 2 * k]]);
                let (r, g, b) = ((c >> 11) as u8 & 0x1F, (c >> 5) as u8 & 0x3F, c as u8 & 0x1F);
                [r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2, 255]
            })
            .collect();
        i += npal * 2;
        let mut rows = 0;
        while i < p.len() {
            let row = i32::from(p[i]);
            i += 1;
            let mut x = 0;
            while x < width && i < p.len() {
                let (len, idx) = if wide {
                    if i + 2 > p.len() {
                        i = p.len();
                        break;
                    }
                    i += 2;
                    (i32::from(p[i - 2]) + 1, p[i - 1] as usize)
                } else {
                    i += 1;
                    (i32::from(p[i - 1] & 0x0F) + 1, (p[i - 1] >> 4) as usize)
                };
                let c = pal.get(idx).copied().unwrap_or([0, 0, 0, 255]);
                if row < H {
                    for px in x..(x + len).min(width).min(W) {
                        let o = ((row * W + px) * 4) as usize;
                        self.fb[o..o + 4].copy_from_slice(&c);
                    }
                }
                x += len;
            }
            rows += 1;
        }
        rows > 0
    }
}

// ---- The tab ----

/// Keypad geometry, in points: key height, gap, digit key width, side key width
const KH: f32 = 30.0;
const GAP: f32 = 5.0;
const KW: f32 = 56.0;
const SIDE_W: f32 = 100.0;
/// Digits, a gap, the side keys; the navigation row spans it all
const PAD_W: f32 = 3.0 * KW + 2.0 * GAP + 16.0 + SIDE_W;
const PAD_H: f32 = 5.0 * KH + 4.0 * GAP;
const BEZEL: i8 = 10;
/// The screen card's height above the keypad besides the screen (card
/// margin, bezel, live row, spacing), and below it; measured on screenshots
const ABOVE_PAD: f32 = 90.0;
const BELOW_PAD: f32 = 20.0;

const GREEN: Color32 = Color32::from_rgb(35, 134, 54);
const RED: Color32 = Color32::from_rgb(176, 48, 44);
const SIDE_FILL: Color32 = Color32::from_rgb(36, 41, 51);

/// The navigation row: key name for "@k", label ("" = an arrow), hint
const NAV: [(&str, &str, &str); 4] = [
    ("green", "Menu", "Green key: menu / OK"),
    ("up", "", "Up"),
    ("down", "", "Down"),
    ("red", "Back", "Red key: back / exit"),
];
/// The number keys, 3 x 4 as on the radio: key name, label
const DIGITS: [(&str, &str); 12] = [
    ("1", "1"), ("2", "2"), ("3", "3"),
    ("4", "4"), ("5", "5"), ("6", "6"),
    ("7", "7"), ("8", "8"), ("9", "9"),
    ("star", "*"), ("0", "0"), ("hash", "#"),
];
/// The keys on the radio's side: key name, label, hint
const SIDE: [(&str, &str, &str); 3] = [
    ("p1", "P1", "Side key P1: torch; long press: monitor while held. Can be changed on the radio in Settings > Radio"),
    ("p2", "P2", "Side key P2: zone scan (band scan in VFO mode); long press: replay. Can be changed on the radio in Settings > Radio"),
    ("side", "Side", "Side key: the function menu while held"),
];

/// Status fields the firmware documents (pclink_c62.c), in the order shown
const LABELS: [(&str, &str); 34] = [
    ("txf", "TX frequency"), ("bw", "Bandwidth"), ("pw", "Power"), ("st", "Step"),
    ("tt", "TX tone"), ("rt", "RX tone"), ("ro", "Receive only"),
    ("sl", "Signal level"), ("dec", "Decoding"), ("sync", "Synced"), ("lock", "Locked"),
    ("src", "From"), ("srcn", "From (name)"), ("dst", "To"), ("dstn", "To (name)"),
    ("g", "Group call"), ("enc", "Encrypted"), ("emg", "Emergency"), ("alarm", "Alarm"),
    ("voice", "Voice"), ("cid", "Call ID"), ("prio", "Priority"),
    ("cc", "Colour code"), ("slot", "Time slot"), ("ran", "RAN"),
    ("dgid", "DG-ID"), ("dt", "Data type"), ("up", "Uplink"), ("dn", "Downlink"),
    ("mcc", "Country (MCC)"), ("mnc", "Network (MNC)"), ("la", "Location area"), ("lan", "Area name"),
    ("t", "Uptime"),
];
/// Status fields shown in the headline, or folded into another row
const HEADLINE: [&str; 12] = ["m", "f", "r", "ch", "cn", "vm", "rx", "tx", "call", "tte", "rte", "tdcs"];

/// "145500000" (Hz) as "145.5000 MHz": at least 4 decimals, more if needed
fn mhz(hz: &str) -> String {
    let Ok(hz) = hz.parse::<u64>() else { return hz.to_string() };
    let mut s = format!("{}.{:06}", hz / 1_000_000, hz % 1_000_000);
    while s.ends_with('0') && s.len() - s.find('.').unwrap_or(0) > 5 {
        s.pop();
    }
    s + " MHz"
}

/// The status packet's mode letter in words. FM is AM in the airband
/// (openrtx/include/core/airband.h).
fn mode_name(s: &Fields) -> &str {
    match s.get("m").map_or("?", String::as_str) {
        "F" if s.get("f").and_then(|f| f.parse().ok()).is_some_and(|f: u32| (108_000_000..137_000_000).contains(&f)) => "AM",
        "F" => "FM",
        "D" => "DMR",
        "M" => "M17",
        "T" => "TETRA",
        "N" => "NXDN",
        "P" => "P25",
        "Y" => "YSF",
        "S" => "D-STAR",
        " " => "APRS",
        "G" => "PAGER",
        m => m,
    }
}

/// A documented field's value with its unit
fn value(k: &str, v: &str, s: &Fields) -> String {
    let num = |div: f64, unit: &str| v.parse::<f64>().map_or(v.to_string(), |n| format!("{} {unit}", n / div));
    let tone = |enabled: &str| if s.get(enabled).is_some_and(|e| e == "0") { "off".to_string() } else { v.to_string() };
    match k {
        "txf" => mhz(v),
        "bw" => num(10.0, "kHz"),
        "pw" => num(1000.0, "W"),
        "st" => num(1000.0, "kHz"),
        "tt" => {
            let t = tone("tte");
            if t != "off" && s.get("tdcs").is_some_and(|d| d == "1") {
                format!("DCS {t}")
            } else {
                t
            }
        }
        "rt" => tone("rte"),
        "sl" => format!("{v} / 11"),
        "dec" => v.parse::<u32>().map_or(v.to_string(), |n| format!("{} %", u64::from(n.min(255)) * 100 / 255)),
        "t" => {
            let Ok(ms) = v.parse::<u64>() else { return v.to_string() };
            let s = ms / 1000;
            match s {
                3600.. => format!("{} h {:02} min", s / 3600, s / 60 % 60),
                60.. => format!("{} min {:02} s", s / 60, s % 60),
                _ => format!("{s} s"),
            }
        }
        "ro" | "sync" | "lock" | "g" | "enc" | "emg" | "alarm" | "voice" => (if v == "1" { "yes" } else { "no" }).into(),
        _ => v.to_string(),
    }
}

/// Label, value
type Rows = Vec<(String, String)>;

/// The status card's rows: documented fields with names and units, then
/// the rest as they came (key, value).
fn rows(status: &Fields, info: &Fields) -> (Rows, Rows) {
    let mut known = Vec::new();
    if let Some(b) = info.get("bat") {
        known.push(("Battery".to_string(), format!("{b} %")));
    }
    for (k, label) in LABELS {
        if let Some(v) = status.get(k) {
            known.push((label.to_string(), value(k, v, status)));
        }
    }
    if let Some(v) = info.get("ver") {
        known.push(("Firmware".to_string(), v.clone()));
    }
    let other = status
        .iter()
        .filter(|(k, _)| !HEADLINE.contains(&k.as_str()) && !LABELS.iter().any(|(l, _)| l == k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    (known, other)
}

fn grid(ui: &mut egui::Ui, id: &str, rows: &[(String, String)]) {
    egui::Grid::new(id).num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
        for (k, v) in rows {
            ui.label(RichText::new(k).color(MUTED));
            ui.add(egui::Label::new(v).truncate());
            ui.end_row();
        }
    });
}

/// One keypad key at `rect`; true when clicked
fn key(ui: &mut egui::Ui, rect: Rect, label: &str, fill: Option<Color32>, hint: &str) -> bool {
    let text = RichText::new(label).strong();
    let b = match fill {
        Some(f) => egui::Button::new(text.color(Color32::WHITE)).fill(f),
        None => egui::Button::new(text),
    };
    let mut r = ui.put(rect, b);
    if !hint.is_empty() {
        r = r.on_hover_text(hint);
    }
    r.clicked()
}

pub struct RemoteTab {
    screen: Screen,
    texture: Option<egui::TextureHandle>,
    /// The framebuffer changed since the texture was made
    dirty: bool,
    /// A screen packet has been drawn since connecting
    shown: bool,
    long_press: bool,
    status: Fields,
    info: Fields,
    /// When the radio last sent anything
    last_rx: Option<Instant>,
}

impl RemoteTab {
    pub fn new() -> Self {
        Self {
            screen: Screen::new(),
            texture: None,
            dirty: true,
            shown: false,
            long_press: false,
            status: Fields::new(),
            info: Fields::new(),
            last_rx: None,
        }
    }

    pub fn on_event(&mut self, ev: &Event) {
        self.last_rx = Some(Instant::now());
        match ev {
            Event::Draw(p) => self.drew(Screen::draw_part, p),
            Event::Screen(p) => self.drew(Screen::screen_rle, p),
            Event::Status(f) => self.status = f.clone(),
            Event::Info(f) => self.info = f.clone(),
            Event::Closed(_) => self.reset(),
            _ => {}
        }
    }

    fn drew(&mut self, apply: fn(&mut Screen, &[u8]) -> bool, p: &[u8]) {
        if apply(&mut self.screen, p) {
            self.dirty = true;
            self.shown = true;
        }
    }

    /// Back to "waiting", for the next connection (Long press stays as set)
    fn reset(&mut self) {
        *self = Self { long_press: self.long_press, ..Self::new() };
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, link: Option<&Link>) {
        let Some(link) = link else {
            if self.last_rx.is_some() {
                self.reset();
            }
            crate::empty_state(
                ui,
                "Not connected",
                "Turn the radio on normally, pick its port at the top and press Connect.",
            );
            return;
        };
        // The texture is only made again when the screen changed
        if self.dirty || self.texture.is_none() {
            let image = egui::ColorImage::from_rgba_unmultiplied([W as usize, H as usize], &self.screen.fb);
            match &mut self.texture {
                Some(t) => t.set(image, egui::TextureOptions::NEAREST),
                None => self.texture = Some(ui.ctx().load_texture("radio-screen", image, egui::TextureOptions::NEAREST)),
            }
            self.dirty = false;
        }
        // Keeps "No data for n s" counting when the radio goes quiet
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));

        let view_h = ui.available_height();
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let gap = ui.spacing().item_spacing.x;
            let avail = ui.available_width() - 8.0; // room for the scroll bar
            let side_w = (avail * 0.36).clamp(260.0, 380.0);
            let left_w = avail - side_w - gap;
            // The biggest whole number of screen pixels per radio pixel that fits
            // the column, and the window's height with the whole keypad; in a
            // window too low for a 2 pixel screen that way, with the keypad's
            // first row (the rest scrolls)
            let ppp = ui.pixels_per_point();
            let fit = |h: f32| (h / H as f32 * ppp).floor();
            let fit_w = ((left_w - 60.0) / W as f32 * ppp).floor();
            let mut fit_h = fit(view_h - ABOVE_PAD - PAD_H - BELOW_PAD);
            if fit_h < 2.0 {
                fit_h = fit(view_h - ABOVE_PAD - KH - 12.0);
            }
            let scale = fit_h.min(fit_w).max(1.0) / ppp;
            ui.horizontal_top(|ui| {
                let top = egui::Layout::top_down(egui::Align::Min);
                ui.allocate_ui_with_layout(vec2(left_w, 0.0), top, |ui| self.screen_card(ui, link, scale));
                ui.allocate_ui_with_layout(vec2(side_w, 0.0), top, |ui| self.status_cards(ui));
            });
        });
    }

    fn screen_card(&mut self, ui: &mut egui::Ui, link: &Link, scale: f32) {
        crate::card(ui, "", |ui| {
            ui.vertical_centered(|ui| {
                let size = vec2(W as f32, H as f32) * scale;
                egui::Frame::new()
                    .fill(Color32::from_rgb(9, 10, 13))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(64, 71, 86)))
                    .corner_radius(16)
                    .inner_margin(BEZEL)
                    .show(ui, |ui| {
                        use egui::emath::GuiRounding;
                        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                        let rect = Rect::from_min_size(rect.min.round_to_pixels(ui.pixels_per_point()), size);
                        let p = ui.painter();
                        match &self.texture {
                            Some(t) if self.shown => {
                                let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                                p.image(t.id(), rect, uv, Color32::WHITE);
                            }
                            _ => {
                                p.rect_filled(rect, 2, Color32::from_rgb(17, 19, 24));
                                let c = rect.center();
                                let font = |s| egui::FontId::proportional(s);
                                p.text(c - vec2(0.0, 10.0), egui::Align2::CENTER_CENTER, "Waiting for the screen…", font(15.0), MUTED);
                                p.text(c + vec2(0.0, 12.0), egui::Align2::CENTER_CENTER, "The radio sends it within seconds", font(12.5), MUTED);
                            }
                        }
                    });
                ui.allocate_ui_with_layout(
                    vec2((size.x + 2.0 * f32::from(BEZEL)).max(PAD_W), 26.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        let (colour, text) = match self.last_rx.map(|t| t.elapsed().as_secs()) {
                            None => (MUTED, "Waiting for the radio".to_string()),
                            Some(s) if s < 3 => (OK, "Live".to_string()),
                            Some(s) => (WARN, format!("No data for {s} s")),
                        };
                        crate::pill(ui, colour, &text);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let r = ui.small_button("Refresh screen");
                            if r.on_hover_text("Ask the radio for the whole screen again").clicked() {
                                link.send("@v");
                            }
                        });
                    },
                );
                ui.add_space(6.0);
                self.keypad(ui, link);
            });
        });
    }

    /// The keys laid out as on the radio: navigation row, number block,
    /// side keys apart on the right with the Long press toggle under them.
    fn keypad(&mut self, ui: &mut egui::Ui, link: &Link) {
        let (area, _) = ui.allocate_exact_size(vec2(PAD_W, PAD_H), Sense::hover());
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(area));
        let cell = |x: f32, row: usize, w: f32| {
            Rect::from_min_size(area.min + vec2(x, row as f32 * (KH + GAP)), vec2(w, KH))
        };
        let mut pressed = None;

        let nav_w = (PAD_W - 3.0 * GAP) / 4.0;
        for (i, (name, label, hint)) in NAV.into_iter().enumerate() {
            let fill = match name {
                "green" => Some(GREEN),
                "red" => Some(RED),
                _ => None,
            };
            let rect = cell(i as f32 * (nav_w + GAP), 0, nav_w);
            if key(&mut ui, rect, label, fill, hint) {
                pressed = Some(name);
            }
            if label.is_empty() {
                // An arrow, drawn: the fonts may not have one
                let (c, d) = (rect.center(), if name == "up" { -1.0 } else { 1.0 });
                let pts = vec![c + vec2(-7.0, -3.5 * d), c + vec2(7.0, -3.5 * d), c + vec2(0.0, 4.5 * d)];
                let colour = ui.visuals().text_color();
                ui.painter().add(egui::Shape::convex_polygon(pts, colour, Stroke::NONE));
            }
        }
        for (i, (name, label)) in DIGITS.into_iter().enumerate() {
            if key(&mut ui, cell((i % 3) as f32 * (KW + GAP), 1 + i / 3, KW), label, None, "") {
                pressed = Some(name);
            }
        }
        let side_x = PAD_W - SIDE_W;
        for (i, (name, label, hint)) in SIDE.into_iter().enumerate() {
            if key(&mut ui, cell(side_x, 1 + i, SIDE_W), label, Some(SIDE_FILL), hint) {
                pressed = Some(name);
            }
        }
        let toggle = egui::Button::new("Long press").selected(self.long_press);
        let hint = "On: every key you click is held 0.9 s (a long press), until you turn this off";
        if ui.put(cell(side_x, 4, SIDE_W), toggle).on_hover_text(hint).clicked() {
            self.long_press = !self.long_press;
        }

        if let Some(name) = pressed {
            let l = if self.long_press { " l" } else { "" };
            link.send(&format!("@k {name}{l}"));
        }
    }

    fn status_cards(&self, ui: &mut egui::Ui) {
        let s = &self.status;
        let (known, other) = rows(s, &self.info);
        crate::card(ui, "Radio", |ui| {
            if s.is_empty() {
                ui.label(RichText::new("Waiting for the radio's status…").color(MUTED));
                return;
            }
            let get = |k: &str| s.get(k).map(String::as_str);
            ui.horizontal(|ui| {
                egui::Frame::new()
                    .fill(Color32::from_rgb(40, 68, 122))
                    .corner_radius(4)
                    .inner_margin(egui::Margin::symmetric(8, 1))
                    .show(ui, |ui| ui.label(RichText::new(mode_name(s)).strong().color(Color32::WHITE)));
                let (colour, text) = if get("tx") == Some("1") {
                    (crate::ERR, "Transmitting")
                } else if get("rx") == Some("1") || get("call") == Some("1") {
                    (OK, "Receiving")
                } else {
                    (MUTED, "Idle")
                };
                crate::pill(ui, colour, text);
            });
            if let Some(f) = get("f") {
                ui.label(RichText::new(mhz(f)).monospace().size(28.0).strong());
            }
            let vfo = get("vm") == Some("0");
            let ch_name = get("ch").filter(|s| !s.is_empty());
            let name = ch_name.unwrap_or(if vfo { "VFO" } else { "Memory channel" });
            let line = match (get("cn").filter(|&cn| !vfo && cn != "0"), ch_name) {
                (Some(cn), Some(n)) => format!("Channel {cn} · {n}"),
                (Some(cn), None) => format!("Channel {cn}"),
                _ => name.to_string(),
            };
            // APRS and the pager have a frequency of their own, no channel
            if !matches!(get("m"), Some(" " | "G")) {
                ui.label(RichText::new(line).color(MUTED));
            }
            if let Some(r) = get("r").and_then(|r| r.parse::<f32>().ok()) {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Signal").color(MUTED));
                    let (bar, _) = ui.allocate_exact_size(vec2((ui.available_width() - 80.0).max(40.0), 8.0), Sense::hover());
                    ui.painter().rect_filled(bar, 4, Color32::from_rgb(15, 17, 21));
                    // -130 dBm empty, -50 dBm full, as the web page
                    let full = ((r + 130.0) / 80.0).clamp(0.0, 1.0);
                    if full > 0.0 {
                        let fill = Rect::from_min_size(bar.min, vec2(bar.width() * full, bar.height()));
                        ui.painter().rect_filled(fill, 4, OK);
                    }
                    ui.label(RichText::new(format!("{r} dBm")).monospace());
                });
            }
            if !known.is_empty() {
                ui.separator();
                grid(ui, "radio-status", &known);
            }
        });
        if !other.is_empty() {
            crate::card(ui, "More fields", |ui| grid(ui, "radio-status-more", &other));
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn px(s: &Screen, x: i32, y: i32) -> [u8; 4] {
        let i = ((y * W + x) * 4) as usize;
        s.fb[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn screen_rle_and_draw_rect() {
        let mut s = Screen::new();
        // Narrow runs, palette black + pure red (0xF800): row 3, 10 black, 5 red, 145 black
        let mut p = vec![0, 160, 128, 2, 0x00, 0x00, 0x00, 0xF8, 3, 0x09, 0x14];
        p.extend([0x0F; 9]); // 9 x 16 = 144
        p.push(0x00); // 1 more
        assert!(s.screen_rle(&p));
        assert_eq!(px(&s, 9, 3), [0, 0, 0, 255]);
        assert_eq!(px(&s, 10, 3), [255, 0, 0, 255]);
        assert_eq!(px(&s, 14, 3), [255, 0, 0, 255]);
        assert_eq!(px(&s, 15, 3), [0, 0, 0, 255]);

        // Display list in two parts: a filled green rect at (20,30) 4x2
        let mut dl = vec![1];
        for v in [20i16, 30, 4, 2] {
            dl.extend(v.to_le_bytes());
        }
        dl.extend([1, 0, 255, 0, 255]);
        let (a, b) = dl.split_at(5);
        let mut p0 = vec![7, 0, 0, 2];
        p0.extend(a);
        let mut p1 = vec![7, 0, 1, 2];
        p1.extend(b);
        assert!(!s.draw_part(&p0));
        assert!(s.draw_part(&p1));
        assert_eq!(px(&s, 20, 30), [0, 255, 0, 255]);
        assert_eq!(px(&s, 23, 31), [0, 255, 0, 255]);
        assert_eq!(px(&s, 24, 31), [0, 0, 0, 255]);
        assert_eq!(px(&s, 20, 32), [0, 0, 0, 255]);
        assert_eq!(px(&s, 10, 3), [0, 0, 0, 255], "a frame starts black");

        // Wide runs (p[0] == 1): 2 bytes per run (count-1, idx), multi-row
        let mut s2 = Screen::new();
        let p_wide = vec![1, 160, 128, 2, 0x00, 0x00, 0x1F, 0x00, 4, 9, 0, 4, 1, 144, 0, 5, 159, 1];
        assert!(s2.screen_rle(&p_wide));
        assert_eq!(px(&s2, 10, 4), [0, 0, 255, 255]);
        assert_eq!(px(&s2, 14, 4), [0, 0, 255, 255]);
        assert_eq!(px(&s2, 15, 4), [0, 0, 0, 255]);
        assert_eq!(px(&s2, 0, 5), [0, 0, 255, 255]);
        assert_eq!(px(&s2, 159, 5), [0, 0, 255, 255]);

        // Text: fonts parse and draw something
        s.text(1, 0, 10, 0, 127, 160, [255, 255, 255, 255], b"A");
        assert!(s.fb.chunks_exact(4).any(|c| c == [255, 255, 255, 255]));
    }

    #[test]
    fn malformed_packets_do_not_panic() {
        // Pseudo-random payloads, every length up to 600, through both decoders
        let mut x = 0x1234_5678u32;
        let mut s = Screen::new();
        for len in 0..600 {
            let p: Vec<u8> = (0..len)
                .map(|_| {
                    x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (x >> 24) as u8
                })
                .collect();
            s.screen_rle(&p);
            s.draw_part(&p);
            s.display_list(&p);
            // Every byte a valid op: lists cut off in every field
            s.display_list(&p.iter().map(|b| 1 + b % 5).collect::<Vec<u8>>());
        }
    }

    #[test]
    fn status_rows() {
        assert_eq!(mhz("145500000"), "145.5000 MHz");
        assert_eq!(mhz("433006250"), "433.00625 MHz");
        let f = |kv: &[(&str, &str)]| kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Fields>();
        let status = f(&[("m", "F"), ("f", "145500000"), ("bw", "125"), ("pw", "500"), ("tte", "0"), ("tt", "88.5"), ("t", "3723000"), ("zz", "7")]);
        let (known, other) = rows(&status, &f(&[("bat", "87")]));
        let get = |k: &str| known.iter().find(|r| r.0 == k).map(|r| r.1.as_str());
        assert_eq!(get("Battery"), Some("87 %"));
        assert_eq!(get("Bandwidth"), Some("12.5 kHz"));
        assert_eq!(get("Power"), Some("0.5 W"));
        assert_eq!(get("TX tone"), Some("off"));
        assert_eq!(get("Uptime"), Some("1 h 02 min"));
        assert_eq!(other, [("zz".to_string(), "7".to_string())]);

        let mode = |m, hz| mode_name(&f(&[("m", m), ("f", hz)])).to_string();
        assert_eq!(mode("F", "107999999"), "FM");
        assert_eq!(mode("F", "108000000"), "AM");
        assert_eq!(mode("F", "136999999"), "AM");
        assert_eq!(mode("F", "137000000"), "FM");
        assert_eq!(mode("D", "120000000"), "DMR");
        assert_eq!(mode(" ", "144800000"), "APRS");
    }
}
