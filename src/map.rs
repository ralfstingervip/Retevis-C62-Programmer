//! A slippy map: OpenStreetMap tiles, drag to pan, wheel or + / − to zoom,
//! markers with labels. Knows nothing of APRS.
//!
//! One background thread loads the tiles (OSM's policy: at most 2
//! connections), from `tiles/{z}/{x}/{y}.png` when it is there, else from
//! OSM, then saves it there: OSM asks for caching, and the map works offline.

use eframe::egui;
use egui::{Align2, Color32, ColorImage, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, TextureHandle, Vec2, pos2, vec2};
use std::collections::HashMap;
use std::f64::consts::PI;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

const TILE: f64 = 256.0;
const MIN_ZOOM: u8 = 2;
const MAX_ZOOM: u8 = 18;
/// A tile that failed is asked for again after this long, not every frame
const RETRY: Duration = Duration::from_secs(30);
/// Wheel travel for one zoom step (one notch is 40 points in egui)
const WHEEL_STEP: f32 = 30.0;
// ponytail: at most ~300 tiles in memory (256 KB each, ~80 MB); over that all
// but the visible ones go. An LRU if panning back reloads too often.
const MAX_TEXTURES: usize = 300;
/// Outside the world, and a tile not loaded yet
const VOID: Color32 = Color32::from_rgb(18, 20, 24);
const BLANK: Color32 = Color32::from_rgb(38, 42, 50);

/// (zoom, x, y) of a tile
type Key = (u8, u32, u32);

pub struct Marker<'a> {
    pub lat: f64,
    pub lon: f64,
    pub label: &'a str,
    pub colour: Color32,
    /// Shown when the pointer is on the marker
    pub hover: &'a str,
}

pub struct Map {
    /// Web Mercator world units, 0..1 eastward and southward
    centre: (f64, f64),
    zoom: u8,
    /// Wheel travel not turned into a zoom step yet
    wheel: f32,
    tiles: HashMap<Key, TextureHandle>,
    failed: HashMap<Key, Instant>,
    /// The list the fetch thread has, so a new one is sent only when it changes
    asked: Vec<Key>,
    /// To and from the fetch thread, started by the first `show`
    fetch: Option<(Sender<Vec<Key>>, Receiver<(Key, Option<ColorImage>)>)>,
}

impl Map {
    /// The whole world until `centre` is called.
    pub fn new() -> Self {
        Self {
            centre: (0.5, 0.5),
            zoom: MIN_ZOOM,
            wheel: 0.0,
            tiles: HashMap::new(),
            failed: HashMap::new(),
            asked: Vec::new(),
            fetch: None,
        }
    }

    pub fn centre(&mut self, lat: f64, lon: f64, zoom: u8) {
        if lat.is_finite() && lon.is_finite() {
            self.centre = to_world(lat, lon);
        }
        self.zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
    }

    pub fn zoom(&self) -> u8 {
        self.zoom
    }

    /// Size of the world in points at the current zoom.
    fn scale(&self) -> f64 {
        TILE * f64::from(1u32 << self.zoom)
    }

    /// One zoom step in or out, keeping the point `at` (points from the map's centre) still.
    fn zoom_by(&mut self, step: i32, at: Vec2) {
        let z = (i32::from(self.zoom) + step).clamp(MIN_ZOOM.into(), MAX_ZOOM.into()) as u8;
        let old = self.scale();
        let (px, py) = (self.centre.0 + f64::from(at.x) / old, self.centre.1 + f64::from(at.y) / old);
        self.zoom = z;
        let new = self.scale();
        self.centre = ((px - f64::from(at.x) / new).clamp(0.0, 1.0), (py - f64::from(at.y) / new).clamp(0.0, 1.0));
    }

    /// Draws the map `size` big. Returns where the user clicked (lat, lon), a
    /// click being a press without a drag. `crosshair`: pick mode cursor.
    pub fn show(&mut self, ui: &mut egui::Ui, size: Vec2, markers: &[Marker], crosshair: bool) -> Option<(f64, f64)> {
        let ctx = ui.ctx().clone();
        let (_, done_rx) = self.fetch.get_or_insert_with(|| start(ctx.clone()));
        for (key, image) in done_rx.try_iter() {
            match image {
                Some(i) => {
                    let t = ctx.load_texture(format!("tile {key:?}"), i, egui::TextureOptions::LINEAR);
                    self.tiles.insert(key, t);
                }
                None => {
                    self.failed.insert(key, Instant::now());
                }
            }
        }

        let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
        if resp.dragged() {
            let (d, s) = (resp.drag_delta(), self.scale());
            self.centre.0 = (self.centre.0 - f64::from(d.x) / s).clamp(0.0, 1.0);
            self.centre.1 = (self.centre.1 - f64::from(d.y) / s).clamp(0.0, 1.0);
        }
        if resp.hovered() {
            // The wheel zooms the map; taking it here keeps the page around it
            // from scrolling (the page's ScrollArea reads it after this).
            self.wheel += ui.input_mut(|i| std::mem::take(&mut i.smooth_scroll_delta).y);
            if self.wheel.abs() >= WHEEL_STEP
                && let Some(p) = ui.input(|i| i.pointer.hover_pos())
            {
                self.zoom_by(self.wheel.signum() as i32, p - rect.center());
                self.wheel = 0.0;
            }
        }
        if resp.dragged() {
            ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        } else if crosshair && resp.hovered() {
            ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
        }

        // Screen position of a world point. Kept in f64 until the offset from
        // the centre (zoom 18 is 67 million points wide); the centre sits on
        // whole pixels so the tiles meet without seams.
        let scale = self.scale();
        let ppp = f64::from(ctx.pixels_per_point());
        let (ox, oy) = ((self.centre.0 * scale * ppp).round() / ppp, (self.centre.1 * scale * ppp).round() / ppp);
        let c = rect.center();
        let to_screen = |wx: f64, wy: f64| pos2(c.x + (wx * scale - ox) as f32, c.y + (wy * scale - oy) as f32);
        let clicked = resp.clicked().then(|| resp.interact_pointer_pos()).flatten().and_then(|p| {
            let (wx, wy) = ((ox + f64::from(p.x - c.x)) / scale, (oy + f64::from(p.y - c.y)) / scale);
            ((0.0..=1.0).contains(&wx) && (0.0..=1.0).contains(&wy)).then(|| from_world(wx, wy))
        });

        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, VOID);
        let n = 1u32 << self.zoom;
        let span = |o: f64, half: f32| {
            let first = ((o - f64::from(half)) / TILE).floor().max(0.0) as u32;
            let last = ((o + f64::from(half)) / TILE).floor().clamp(0.0, f64::from(n - 1)) as u32;
            first..=last
        };
        let mut visible = Vec::new();
        for y in span(oy, rect.height() / 2.0) {
            for x in span(ox, rect.width() / 2.0) {
                visible.push((self.zoom, x, y));
            }
        }
        let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        for &(z, x, y) in &visible {
            let r = Rect::from_min_size(to_screen(f64::from(x) / f64::from(n), f64::from(y) / f64::from(n)), Vec2::splat(TILE as f32));
            if let Some(t) = self.tiles.get(&(z, x, y)) {
                painter.image(t.id(), r, full, Color32::WHITE);
            } else if let Some(t) = self.tiles.get(&(z - 1, x / 2, y / 2)) {
                // The parent tile's quarter, scaled up, until this one comes
                let uv = Rect::from_min_size(pos2((x % 2) as f32 * 0.5, (y % 2) as f32 * 0.5), Vec2::splat(0.5));
                painter.image(t.id(), r, uv, Color32::WHITE);
            } else {
                painter.rect_filled(r.shrink(1.0), 0.0, BLANK);
            }
        }

        // Ask for the missing ones, nearest the centre first; the thread drops its old list
        self.failed.retain(|_, at| at.elapsed() < RETRY);
        let mut want: Vec<Key> =
            visible.iter().filter(|k| !self.tiles.contains_key(k) && !self.failed.contains_key(k)).copied().collect();
        let dist = |&(_, x, y): &Key| (f64::from(x) + 0.5 - ox / TILE).powi(2) + (f64::from(y) + 0.5 - oy / TILE).powi(2);
        want.sort_by(|a, b| dist(a).total_cmp(&dist(b)));
        if want != self.asked
            && let Some((want_tx, _)) = &self.fetch
        {
            let _ = want_tx.send(want.clone());
            self.asked = want;
        }
        if visible.iter().any(|k| self.failed.contains_key(k)) {
            ctx.request_repaint_after(RETRY);
        }
        if self.tiles.len() > MAX_TEXTURES {
            self.tiles.retain(|k, _| visible.contains(k));
        }

        // Markers: a dot, the label beside it on a dark pill; the last one is on top
        let pointer = resp.hover_pos();
        let mut hover = None;
        let font = FontId::proportional(12.5);
        for m in markers {
            let (wx, wy) = to_world(m.lat, m.lon);
            let p = to_screen(wx, wy);
            if !rect.expand(120.0).contains(p) {
                continue;
            }
            painter.circle(p, 5.0, m.colour, Stroke::new(1.5, Color32::from_black_alpha(220)));
            if !m.label.is_empty() {
                let g = painter.layout_no_wrap(m.label.to_string(), font.clone(), Color32::WHITE);
                let at = p + vec2(10.0, -g.size().y / 2.0);
                painter.rect_filled(Rect::from_min_size(at, g.size()).expand2(vec2(4.0, 1.0)), 4.0, Color32::from_black_alpha(170));
                painter.galley(at, g, Color32::WHITE);
            }
            if pointer.is_some_and(|q| q.distance(p) <= 8.0) {
                hover = Some(m.hover);
            }
        }

        // + and − in the top left corner
        for (i, (text, step)) in [("+", 1), ("−", -1)].into_iter().enumerate() {
            let r = Rect::from_min_size(rect.left_top() + vec2(8.0, 8.0 + 32.0 * i as f32), Vec2::splat(28.0));
            let b = ui.interact(r, resp.id.with(i), Sense::click_and_drag());
            let fill = if b.hovered() { Color32::from_rgb(62, 69, 84) } else { Color32::from_rgb(30, 33, 40) };
            painter.rect(r, 6.0, fill, Stroke::new(1.0, Color32::from_rgb(70, 78, 94)), StrokeKind::Inside);
            painter.text(r.center(), Align2::CENTER_CENTER, text, FontId::proportional(18.0), Color32::WHITE);
            if b.clicked() {
                self.zoom_by(step, Vec2::ZERO);
                ctx.request_repaint();
            }
        }

        // The licence wants this always in sight
        let g = painter.layout_no_wrap("© OpenStreetMap contributors".into(), FontId::proportional(11.5), Color32::from_gray(230));
        let at: Pos2 = rect.right_bottom() - g.size() - vec2(6.0, 3.0);
        painter.rect_filled(Rect::from_min_size(at, g.size()).expand2(vec2(5.0, 2.0)), 4.0, Color32::from_black_alpha(170));
        painter.galley(at, g, Color32::WHITE);

        if let Some(h) = hover {
            resp.on_hover_text_at_pointer(h);
        }
        clicked
    }
}

/// Latitude, longitude to Web Mercator world units: 0..1 eastward from 180° W,
/// 0..1 southward from 85.05° N.
fn to_world(lat: f64, lon: f64) -> (f64, f64) {
    if !lat.is_finite() || !lon.is_finite() {
        return (0.5, 0.5);
    }
    let lat = lat.clamp(-85.05112878, 85.05112878).to_radians();
    let x = ((lon.clamp(-180.0, 180.0) + 180.0) / 360.0).clamp(0.0, 1.0);
    let y = ((1.0 - lat.tan().asinh() / PI) / 2.0).clamp(0.0, 1.0);
    (x, y)
}

fn from_world(x: f64, y: f64) -> (f64, f64) {
    ((PI * (1.0 - 2.0 * y)).sinh().atan().to_degrees(), x * 360.0 - 180.0)
}

// ponytail: cached tiles never expire (OSM sends a 7-day max-age); delete
// tiles/ to refresh. Honour the cache headers if stale maps are a bother.
/// The fetch thread: takes the newest list of wanted tiles and loads them
/// in order, one at a time. It ends when the map is dropped.
fn start(ctx: egui::Context) -> (Sender<Vec<Key>>, Receiver<(Key, Option<ColorImage>)>) {
    let (want_tx, want_rx) = mpsc::channel::<Vec<Key>>();
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let tls = ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls).build();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .user_agent(concat!("C62Programmer/", env!("CARGO_PKG_VERSION")))
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(Duration::from_secs(20)))
            .build()
            .into();
        let mut want = Vec::new();
        loop {
            if want.is_empty() {
                match want_rx.recv() {
                    Ok(w) => want = w,
                    Err(_) => return,
                }
            }
            loop {
                match want_rx.try_recv() {
                    Ok(w) => want = w,
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => return,
                }
            }
            if want.is_empty() {
                continue;
            }
            let key = want.remove(0);
            if done_tx.send((key, load(&agent, key))).is_err() {
                return;
            }
            ctx.request_repaint();
        }
    });
    (want_tx, done_rx)
}

/// A tile from the disk cache, else from OSM (then saved to the cache).
fn load(agent: &ureq::Agent, (z, x, y): Key) -> Option<ColorImage> {
    let path = format!("tiles/{z}/{x}/{y}.png");
    if let Ok(png) = std::fs::read(&path)
        && let Some(i) = decode(&png)
    {
        return Some(i);
    }
    let url = format!("https://tile.openstreetmap.org/{z}/{x}/{y}.png");
    let png = agent.get(url).call().ok()?.body_mut().read_to_vec().ok()?;
    let i = decode(&png)?;
    let _ = std::fs::create_dir_all(format!("tiles/{z}/{x}"));
    let _ = std::fs::write(&path, &png);
    Some(i)
}

fn decode(png: &[u8]) -> Option<ColorImage> {
    let reader = image::ImageReader::with_format(std::io::Cursor::new(png), image::ImageFormat::Png);
    let (w, h) = reader.into_dimensions().ok()?;
    if w == 0 || h == 0 || w > 512 || h > 512 {
        return None;
    }
    let i = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?.to_rgba8();
    Some(ColorImage::from_rgba_unmultiplied([i.width() as usize, i.height() as usize], i.as_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_maths() {
        let tile = |lat, lon, z: u32| {
            let (x, y) = to_world(lat, lon);
            ((x * f64::from(1 << z)) as u32, (y * f64::from(1 << z)) as u32)
        };
        assert_eq!(tile(0.0, 0.0, 1), (1, 1));
        assert_eq!(tile(51.5074, -0.1278, 10), (511, 340)); // London, per the OSM wiki formula
        assert_eq!(tile(-34.9285, 138.6007, 10), (906, 618)); // Adelaide
        for (lat, lon) in [(-34.9285, 138.6007), (51.5074, -0.1278), (0.0, 0.0), (80.0, -179.9)] {
            let (x, y) = to_world(lat, lon);
            let (la, lo) = from_world(x, y);
            assert!((la - lat).abs() < 1e-9 && (lo - lon).abs() < 1e-9, "{lat} {lon}");
        }
    }
}
