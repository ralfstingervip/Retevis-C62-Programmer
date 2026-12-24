//! Settings tab: read the radio's settings, change them, save / load a file.
//! Keys and ranges: `pclink_settings_c62.c`; value names: the firmware's own
//! menus (`ui_menu.c`, `roger_beep.c`, `aprs.c`, `vox.h`); groups: the
//! settings panel in `docs/app.js`.

use crate::pclink::{Event, Fields, Link};
use eframe::egui::{self, Color32, RichText};
use std::time::{Duration, Instant};

enum Kind {
    Check,
    Num(i64, i64),
    /// Values 0, 1, 2 ... named
    Pick(&'static [&'static str]),
    /// As Pick, listed in this order of values
    Order(&'static [&'static str], &'static [usize]),
    /// Degrees, sent in 1/10000 degree; the limit in degrees
    Coord(f64),
    /// Printable ASCII text of at most this many characters
    Text(usize),
}
use Kind::*;

/// A key the radio has and this app does not know (newer firmware)
const UNKNOWN: Kind = Text(64);

/// Keys the radio still sends that do nothing since v2.2.0: not shown, not
/// loaded from a file (`ntxran`: TX uses the channel's RAN, `nran` on the VFO)
const DEAD: &[&str] = &["ntxran"];

/// (key, label, hint, kind)
type Item = (&'static str, &'static str, &'static str, Kind);

const TIMERS: &[&str] = &[
    "Off", "5 s", "10 s", "15 s", "20 s", "25 s", "30 s", "1 min", "2 min", "3 min", "4 min",
    "5 min", "15 min", "30 min", "45 min", "1 hr",
];

/// aprs_effectiveSsid(): 0 is 7, 16 is none
const SSIDS: &[&str] = &[
    "7 (default)", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15",
    "None",
];

/// Every key the firmware knows, grouped as on the reference's panel. Since
/// v2.2.0 the routing keys ("VFO" here) are the VFO's: set in VFO mode they
/// change it at once (`_ui_takeSettingsChange` in `ui.c`), else they seed the
/// VFO's next block of that mode; memory channels keep their own.
const GROUPS: &[(&str, &[Item])] = &[
    ("Display", &[
        ("bri", "Brightness", "5-100 %", Num(5, 100)),
        ("tmr", "Backlight timer", "", Pick(TIMERS)),
        ("dimt", "Dim timer", "", Pick(TIMERS)),
        ("diml", "Dim level", "0 = default (20 %), else 5-90 %", Num(0, 90)),
        ("bat", "Battery display", "", Pick(&["Icon + %", "Icon", "Percent", "% in icon"])),
    ]),
    ("Radio and FM", &[
        ("sql", "Squelch", "0-15", Num(0, 15)),
        ("tot", "TX timeout", "", Pick(&["180 s", "60 s", "120 s", "Off"])),
        ("bcl", "Busy channel lockout", "FM", Pick(&["Off", "Carrier", "Diff tone"])),
        ("kbeep", "Key beep", "", Check),
        ("ssnd", "Mute startup sound", "", Check),
        ("tp", "Talk permit tone", "",
            Pick(&["Off", "Beep", "Double", "Motorola", "Triple", "Melody", "Chime"])),
        ("rog", "Roger beep", "",
            Pick(&["Off", "Classic", "Single", "Double", "Chirp", "Bloop", "Morse K", "Sweep", "Moto MDC"])),
        ("vox", "VOX level", "0 = off, 1 (loud voice) to 10 (sensitive)", Num(0, 10)),
        ("voxd", "VOX delay", "", Pick(&["0.5 s", "1 s", "1.5 s", "2 s", "3 s"])),
        ("scanr", "Scan resume", "After stopping on a signal: go on when it ends, after a time, or stay",
            Order(&["Carrier", "5 s", "Stop", "2 s", "10 s", "15 s", "30 s"], &[0, 3, 1, 4, 5, 6, 2])),
        ("scansp", "Scan speed", "How long each channel is listened to: 90 / 250 / 500 ms", Pick(&["Fast", "Normal", "Slow"])),
        ("scanall", "Scan all modes", "Off: the current mode only", Check),
        ("hash", "# key while transmitting", "", Pick(&["DTMF #", "1750 Hz tone"])),
        ("fmsave", "Save FM calls", "", Check),
    ]),
    ("APRS", &[
        ("call", "Callsign", "Also used by M17; up to 9 characters", Text(9)),
        ("assid", "SSID", "", Pick(SSIDS)),
        ("amsg", "Beacon message", "",
            Pick(&["Ultra 62 handheld", "QRV VFO MHz", "Monitoring APRS", "Portable / SOTA", "Mobile", "Custom comment"])),
        ("aint", "Auto beacon", "", Pick(&["Off", "10 min", "20 min", "30 min", "60 min"])),
        ("asym", "Symbol", "",
            Pick(&["/[ Walker", "/> Car", "/- House", "/k Truck", "/b Bike", "/< Moto", "/; Camp", "/# Digi"])),
        ("apath", "Path", "", Pick(&["WIDE1-1", "WIDE1-1,WIDE2-1", "WIDE2-1", "ARISS", "Direct"])),
        ("alat", "Latitude", "Degrees, south is negative", Coord(90.0)),
        ("alon", "Longitude", "Degrees, west is negative", Coord(180.0)),
        ("acmt", "Comment", "Beacon message \"Custom comment\"; up to 15 characters", Text(15)),
    ]),
    ("M17", &[
        ("can", "CAN", "0-15: the current channel's while the radio is in M17 mode, else the VFO's", Num(0, 15)),
        ("canrx", "Check CAN on receive", "", Check),
        ("meta", "Meta text", "Up to 52 characters", Text(52)),
        ("m17save", "Save M17 calls", "", Check),
    ]),
    ("DMR", &[
        ("slot", "VFO timeslot", "Memory channels have their own", Pick(&["Both", "TS1", "TS2"])),
        ("cc", "VFO RX colour code", "0 = any, 1-16 = CC 0-15", Num(0, 16)),
        ("dtxcc", "VFO TX colour code", "0 = the RX one; unused while RX is any", Num(0, 16)),
        ("dtxtg", "VFO TX talkgroup", "0 = built-in", Num(0, 16_777_215)),
        ("dtxid", "Radio ID", "0 = built-in", Num(0, 16_777_215)),
        ("dsave", "Save DMR calls", "", Check),
    ]),
    ("NXDN", &[
        ("nran", "VFO RAN", "RX and TX: 0 = any (sends RAN 0), 1-64 = RAN 0-63", Num(0, 64)),
        ("nfol", "Follow trunked grants", "", Check),
        ("nhide", "Hide encrypted calls", "", Check),
        ("ntxtg", "VFO TX talkgroup", "0 = 1", Num(0, 65535)),
        ("ntxid", "Unit ID", "0 = 1", Num(0, 65535)),
        ("nsave", "Save NXDN calls", "", Check),
    ]),
    ("P25 and YSF", &[
        ("pnac", "P25 VFO NAC", "RX and TX: 0 = any (sends 293), else NAC + 1 (1-4096)", Num(0, 4096)),
        ("pfol", "P25 follow trunk grants", "", Check),
        ("penc", "P25 show encrypted calls", "", Check),
        ("ydgid", "YSF VFO RX DG-ID", "0 = any, 1-99", Num(0, 99)),
    ]),
    ("TETRA", &[
        ("tfol", "Follow calls", "", Check),
        ("tjoin", "Late entry join", "", Check),
        ("troam", "Cell roaming", "", Check),
        ("talarm", "Alarm beep", "", Check),
        ("tkeep", "Keep talkgroup filter", "", Check),
        ("tlast", "Show last call", "", Check),
        ("tafc", "AFC", "Automatic frequency correction", Check),
        ("tsave", "Save calls", "", Pick(&["Off", "All", "Marked", "In filter"])),
    ]),
    ("Accessibility", &[
        ("latch", "Auto-latch side shortcuts", "", Check),
        ("vp", "Voice prompts", "Low to High need the voice prompt file on the radio",
            Pick(&["Off", "Beep", "Low", "Medium", "High"])),
        ("phon", "Phonetic spelling", "", Check),
    ]),
];

const LABEL_W: f32 = 200.0;
const EDIT_W: f32 = 220.0;
/// The radio has had a command this long after its last byte went out
const GRACE: Duration = Duration::from_millis(500);

fn item(key: &str) -> Option<&'static Item> {
    GROUPS.iter().flat_map(|g| g.1.iter()).find(|i| i.0 == key)
}

fn kind_of(key: &str) -> &'static Kind {
    item(key).map_or(&UNKNOWN, |i| &i.3)
}

/// Would the radio take this value? (`pclink_settingsSet()`)
fn valid(key: &str, kind: &Kind, v: &str) -> bool {
    let num = v.parse::<i64>().ok();
    match kind {
        Check => v == "0" || v == "1",
        Num(min, max) => num.is_some_and(|n| (*min..=*max).contains(&n) && !(key == "diml" && (1..5).contains(&n))),
        Pick(names) | Order(names, _) => num.is_some_and(|n| (0..names.len() as i64).contains(&n)),
        Coord(limit) => num.is_some_and(|n| n.unsigned_abs() <= (*limit as u64) * 10_000),
        // Printable ASCII, no tab; the callsign not empty
        Text(max) => {
            v.len() <= *max && v.bytes().all(|b| (0x20..=0x7e).contains(&b)) && (key != "call" || !v.is_empty())
        }
    }
}

/// A value as a person reads it: the name of a picked value
fn shown(key: &str, v: &str) -> String {
    match (kind_of(key), v.parse::<usize>()) {
        (Pick(names) | Order(names, _), Ok(i)) if i < names.len() => names[i].to_string(),
        _ => v.to_string(),
    }
}

fn label_of(key: &str) -> &str {
    item(key).map_or(key, |i| i.1)
}

pub struct SettingsTab {
    /// What the radio last said
    radio: Fields,
    /// The editors' values: the radio's, or an edit in progress
    edit: Fields,
    /// Values sent and not yet seen back: (value, when the radio has had it)
    pending: std::collections::BTreeMap<String, (String, Instant)>,
    /// When the last command queued goes out (2 ms a byte, pclink.rs)
    queue_end: Instant,
    /// Last "@g" sent because an answer was late
    asked: Instant,
    message: (String, Color32),
    filter: String,
}

impl SettingsTab {
    pub fn new() -> Self {
        Self {
            radio: Fields::new(),
            edit: Fields::new(),
            pending: Default::default(),
            queue_end: Instant::now(),
            asked: Instant::now(),
            message: (String::new(), crate::MUTED),
            filter: String::new(),
        }
    }

    /// Clear radio/edit/pending state on disconnect (preserving search filter).
    fn reset(&mut self) {
        self.radio.clear();
        self.edit.clear();
        self.pending.clear();
        self.message.0.clear();
    }

    pub fn on_event(&mut self, ev: &Event) {
        if matches!(ev, Event::Closed(_)) {
            self.reset();
            return;
        }
        let Event::Settings(f) = ev else { return };
        // The radio answers every "@s" with its settings, taken or not. A
        // packet from before the command had gone out says nothing yet.
        let now = Instant::now();
        let mut refused = Vec::new();
        let mut refused_lines = Vec::new();
        self.pending.retain(|k, (v, due)| match f.get(k) {
            Some(r) if r == v => false,
            _ if now < *due => true,
            r => {
                refused.push(k.clone());
                let has = r.map_or("nothing".into(), |r| shown(k, r));
                refused_lines.push(format!("{} {} (the radio has {has})", label_of(k), shown(k, v)));
                false
            }
        });
        if !refused_lines.is_empty() {
            let n = refused_lines.len();
            refused_lines.truncate(3);
            let more = if n > 3 { format!(" (+{} more)", n - 3) } else { String::new() };
            self.message = (format!("Not taken by the radio: {}{more}", refused_lines.join("; ")), crate::ERR);
        }
        // Editors follow the radio, except an edit in progress or on its way
        let old = std::mem::replace(&mut self.radio, f.clone());
        for (k, v) in f {
            let editing = !refused.contains(k) && self.edit.get(k).is_some_and(|e| old.get(k) != Some(e));
            if !self.pending.contains_key(k) && !editing {
                self.edit.insert(k.clone(), v.clone());
            }
        }
        self.edit.retain(|k, _| f.contains_key(k));
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, link: Option<&Link>) {
        let Some(link) = link else {
            if !self.radio.is_empty() || !self.pending.is_empty() {
                self.reset();
            }
            crate::empty_state(
                ui,
                "Not connected",
                "Boot the radio normally, pick its port at the top and press Connect.",
            );
            return;
        };
        if link.tx_queued() > 0 {
            // Still draining queued commands on the serial thread: keep pending
            // deadlines ahead so Windows timer granularity cannot cause false "Not taken".
            let floor = Instant::now() + GRACE;
            for (_, due) in self.pending.values_mut() {
                if *due < floor {
                    *due = floor;
                }
            }
        }
        self.ask_if_late(link, ui.ctx());
        let have = !self.radio.is_empty();

        // The toolbar stays put; only the list below scrolls
        ui.horizontal(|ui| {
            if ui.add(crate::primary("Read from radio")).clicked() {
                link.send("@g");
            }
            if ui.add_enabled(have, egui::Button::new("Save to file…")).clicked()
                && let Some(m) = self.save()
            {
                self.message = m;
            }
            if ui.add_enabled(have, egui::Button::new("Load from file…")).clicked()
                && let Some(m) = self.load(link)
            {
                self.message = m;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text("Find a setting").desired_width(170.0));
            });
        });
        let (text, colour) = if self.pending.is_empty() {
            (self.message.0.clone(), self.message.1)
        } else {
            (format!("Sending {} change(s) to the radio…", self.pending.len()), crate::MUTED)
        };
        ui.add(egui::Label::new(RichText::new(text).color(colour)).truncate());

        if !have {
            crate::empty_state(
                ui,
                "Waiting for the radio's settings",
                "They come a moment after Connect. Press Read from radio to ask again.",
            );
            return;
        }

        // The rows to show: the table's keys the radio has, then keys new to
        // this app as plain text, so newer firmware keeps working
        let find = self.filter.trim().to_lowercase();
        let hit = |group: &str, key: &str, label: &str, hint: &str| {
            find.is_empty() || [group, key, label, hint].iter().any(|s| s.to_lowercase().contains(&find))
        };
        let mut groups: Vec<(&str, Vec<(String, &str, &str)>)> = GROUPS
            .iter()
            .map(|(g, items)| {
                let rows = items
                    .iter()
                    .filter(|i| self.radio.contains_key(i.0) && hit(g, i.0, i.1, i.2))
                    .map(|i| (i.0.to_string(), i.1, i.2))
                    .collect();
                (*g, rows)
            })
            .collect();
        let other = self
            .radio
            .keys()
            .filter(|k| item(k).is_none() && !DEAD.contains(&k.as_str()) && hit("Other", k, "", ""))
            .map(|k| (k.clone(), "", "Not known to this app"))
            .collect();
        groups.push(("Other", other));
        groups.retain(|g| !g.1.is_empty());
        if groups.is_empty() {
            crate::empty_state(ui, "No setting matches", "Clear the search box to see them all.");
            return;
        }

        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for (title, rows) in groups {
                crate::card(ui, title, |ui| {
                    egui::Grid::new(title).num_columns(3).min_col_width(LABEL_W).spacing([12.0, 6.0]).show(ui, |ui| {
                        for (key, label, hint) in rows {
                            ui.label(if label.is_empty() { key.as_str() } else { label });
                            let kind = kind_of(&key);
                            if let Some(v) = self.editor(ui, &key, kind) {
                                self.send(link, &key, v);
                            }
                            let value = self.edit.get(&key).map_or("", |v| v.as_str());
                            if self.pending.contains_key(&key) {
                                ui.add(egui::Spinner::new().size(14.0));
                            } else if self.radio.get(&key).is_some_and(|r| r != value) {
                                let (t, c) = if valid(&key, kind, value) {
                                    ("Enter to send, Esc to undo", crate::WARN)
                                } else {
                                    ("Not a valid value", crate::ERR)
                                };
                                ui.label(RichText::new(t).color(c).small());
                            } else {
                                ui.label(RichText::new(hint).color(crate::MUTED).small());
                            }
                            ui.end_row();
                        }
                    });
                });
            }
        });
    }

    /// The editor of one setting; the value to send when it was changed
    fn editor(&mut self, ui: &mut egui::Ui, key: &str, kind: &Kind) -> Option<String> {
        let radio = self.radio.get(key).cloned().unwrap_or_default();
        let value = self.edit.entry(key.to_string()).or_default();
        let num = value.parse::<i64>().ok();
        let size = [EDIT_W, ui.spacing().interact_size.y];
        match (kind, num) {
            (Check, _) => {
                let mut on = value == "1";
                ui.checkbox(&mut on, "").changed().then(|| u8::from(on).to_string())
            }
            (Pick(names), Some(n)) if (0..names.len() as i64).contains(&n) => {
                let mut i = n as usize;
                egui::ComboBox::from_id_salt(key)
                    .width(EDIT_W)
                    .show_index(ui, &mut i, names.len(), |i| names[i])
                    .changed()
                    .then(|| i.to_string())
            }
            (Order(names, order), Some(n)) if (0..names.len() as i64).contains(&n) => {
                let mut i = order.iter().position(|&v| v == n as usize).unwrap_or(0);
                egui::ComboBox::from_id_salt(key)
                    .width(EDIT_W)
                    .show_index(ui, &mut i, order.len(), |i| names[order[i]])
                    .changed()
                    .then(|| order[i].to_string())
            }
            (Num(min, max), Some(mut n)) => {
                let prev = n;
                let r = ui.add_sized(size, egui::DragValue::new(&mut n).range(*min..=*max).update_while_editing(false));
                if key == "diml" && (1..5).contains(&n) {
                    n = if n > prev { 5 } else { 0 };
                }
                *value = n.to_string();
                (r.drag_stopped() || r.lost_focus()).then(|| value.clone()).filter(|v| *v != radio && valid(key, kind, v))
            }
            (Coord(limit), Some(n)) => {
                let mut deg = n as f64 / 10000.0;
                let r = ui.add_sized(
                    size,
                    egui::DragValue::new(&mut deg)
                        .range(-limit..=*limit)
                        .speed(0.001)
                        .fixed_decimals(4)
                        .suffix("°")
                        .update_while_editing(false),
                );
                *value = ((deg * 10000.0).round() as i64).to_string();
                (r.drag_stopped() || r.lost_focus()).then(|| value.clone()).filter(|v| *v != radio)
            }
            // Text, and a number the radio sent out of the table's range
            _ => {
                let max = if let Text(m) = kind { *m } else { 64 };
                let r = ui.add(egui::TextEdit::singleline(value).char_limit(max).desired_width(EDIT_W));
                // Only what an "@s" line can carry and the radio takes
                value.retain(|c| (' '..='~').contains(&c));
                if key == "call" {
                    value.make_ascii_uppercase(); // M17 and APRS: capitals only
                }
                if !r.lost_focus() {
                    return None;
                }
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    *value = radio;
                    return None;
                }
                Some(value.clone()).filter(|v| *v != radio && valid(key, kind, v))
            }
        }
    }

    /// Send "@s key value" and wait for the radio's answer
    fn send(&mut self, link: &Link, key: &str, value: String) {
        let line = format!("@s {key} {value}");
        let now = Instant::now();
        // Leading + trailing LF = line.len() + 2 bytes, paced in pclink.rs
        self.queue_end = self.queue_end.max(now) + Duration::from_millis(3 * (line.len() as u64 + 2));
        link.send(&line);
        self.message.0.clear(); // an old "Not taken" is not about this one
        self.edit.insert(key.to_string(), value.clone());
        self.pending.insert(key.to_string(), (value, self.queue_end + GRACE));
    }

    /// The radio's answer came before the command had surely gone out: ask
    /// again (on the radio the answer comes 80-210 ms after the send)
    fn ask_if_late(&mut self, link: &Link, ctx: &egui::Context) {
        let Some(due) = self.pending.values().map(|p| p.1).max() else { return };
        let now = Instant::now();
        if now > due && now > self.asked + Duration::from_secs(2) {
            link.send("@g");
            self.asked = now;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    fn save(&self) -> Option<(String, Color32)> {
        let path = rfd::FileDialog::new()
            .add_filter("JSON", &["json"])
            .set_file_name("c62_settings.json")
            .save_file()?;
        let clean: Fields = self.radio.iter().filter(|(k, _)| !DEAD.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
        let json = serde_json::to_string_pretty(&clean).unwrap_or_default();
        Some(match std::fs::write(&path, json) {
            Ok(()) => (format!("Saved {}", path.display()), crate::OK),
            Err(e) => (format!("Could not save {}: {e}", path.display()), crate::ERR),
        })
    }

    /// Send what differs; keys this radio does not have and values it
    /// would refuse are skipped and named
    fn load(&mut self, link: &Link) -> Option<(String, Color32)> {
        let path = rfd::FileDialog::new().add_filter("JSON", &["json"]).pick_file()?;
        let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let map: serde_json::Map<String, serde_json::Value> = match std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|s| serde_json::from_str(&s).map_err(|e| e.to_string()))
        {
            Ok(m) => m,
            Err(e) => return Some((format!("Could not load {name}: {e}"), crate::ERR)),
        };
        let (mut sent, mut skipped) = (0, Vec::new());
        for (k, v) in map.into_iter().filter(|(k, _)| !DEAD.contains(&k.as_str())) {
            let Some(mut v) = (match v {
                serde_json::Value::String(s) => Some(s),
                serde_json::Value::Number(n) => Some(n.to_string()),
                _ => None,
            }) else {
                skipped.push(k);
                continue;
            };
            if k == "call" {
                v.make_ascii_uppercase();
            }
            match self.radio.get(&k) {
                Some(r) if valid(&k, kind_of(&k), &v) => {
                    if *r != v {
                        self.send(link, &k, v);
                        sent += 1;
                    }
                }
                _ => skipped.push(k),
            }
        }
        Some(if skipped.is_empty() {
            (format!("Loaded {name}: {sent} change(s) sent to the radio"), crate::OK)
        } else {
            let n = skipped.len();
            skipped.truncate(6);
            let more = if n > 6 { ", …" } else { "" };
            let list = skipped.join(", ");
            (format!("Loaded {name}: {sent} change(s) sent; {n} skipped (not on this radio or not valid: {list}{more})"), crate::WARN)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_and_values() {
        let keys: Vec<&str> = GROUPS.iter().flat_map(|g| g.1.iter()).map(|i| i.0).collect();
        for (i, k) in keys.iter().enumerate() {
            assert!(!keys[..i].contains(k), "{k} twice");
        }
        assert_eq!(keys.len() + DEAD.len(), 60); // pclink_settings_c62.c: 57 items, call, meta, acmt
        assert!(valid("bri", kind_of("bri"), "5") && !valid("bri", kind_of("bri"), "4"));
        assert!(valid("asym", kind_of("asym"), "7") && !valid("asym", kind_of("asym"), "8"));
        assert!(valid("alat", kind_of("alat"), "-900000") && !valid("alat", kind_of("alat"), "900001"));
        assert!(valid("meta", kind_of("meta"), "") && !valid("call", kind_of("call"), ""));
        assert!(!valid("acmt", kind_of("acmt"), "a\tb") && !valid("acmt", kind_of("acmt"), "sixteen chars!!!"));
        assert!(valid("kbeep", kind_of("kbeep"), "1") && !valid("kbeep", kind_of("kbeep"), "2"));
        assert_eq!(shown("aint", "1"), "10 min");
        assert!(valid("scanr", kind_of("scanr"), "6") && !valid("scanr", kind_of("scanr"), "7"));
        assert_eq!(shown("scanr", "3"), "2 s");
    }
}
