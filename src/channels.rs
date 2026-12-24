//! Channels tab: the radio's channel list (0x2C0000) as a spreadsheet. One
//! row per channel, dropdowns for closed choices, copy / paste as
//! tab-separated text (Excel), CSV, .bin files, and Read / Write in burn
//! mode through the Flash tab's job runner (one cable, one job at a time).
//! A switch shows the zones (`zones.rs`, 0x380000) in the same sheet instead:
//! one zone of 100 fixed slots at a time.

use crate::chlist::{self, Channel, List, DMR, DSTAR, FM, M17, NXDN, P25, TETRA, YSF};
use crate::flash::FlashTab;
use crate::zones::{self, Zones};
use eframe::egui::{self, Color32, Id, Rect, RichText, Sense, Stroke, vec2};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

type Sites = [(String, Vec<u32>)];

#[derive(Clone, Copy, PartialEq)]
enum Col {
    Name,
    Mode,
    Rx,
    Tx,
    Bw,
    TxOk,
    RxTone,
    TxTone,
    DmrTg,
    DmrCc,
    DmrTs,
    DmrCall,
    DmrKey,
    NxdnRan,
    NxdnTg,
    NxdnLcn,
    P25Nac,
    P25Tg,
    P25Site,
    YsfDg,
    YsfTxDg,
    Power,
    M17Can,
}

/// Column, header (also the CSV header), width, hover hint. The channel list
/// uses the first 21; zones add the last two. Rows as text keep this order
/// in both views, so rows paste from one into the other.
const COLS: [(Col, &str, f32, &str); 23] = [
    (Col::Name, "Name", 130.0, "Plain ASCII; the main screen shows 12 characters."),
    (Col::Mode, "Mode", 86.0, "Changing the mode sets that mode's defaults, as the radio's channel editor does."),
    (Col::Rx, "RX MHz", 92.0, "Receive frequency in MHz. 108 to 137 MHz is the airband (AM, in FM mode): the channel becomes RX only."),
    (Col::Tx, "TX MHz", 92.0, "Transmit frequency in MHz; empty = same as RX."),
    (Col::Bw, "Bandwidth", 92.0, "FM channel width."),
    (Col::TxOk, "TX", 92.0, "Allowed, or RX only (the radio will not transmit on this channel)."),
    (Col::RxTone, "RX tone", 84.0, "FM: CTCSS tone or DCS code the squelch opens on."),
    (Col::TxTone, "TX tone", 84.0, "FM: CTCSS tone or DCS code sent."),
    (Col::DmrTg, "DMR TG", 80.0, "DMR: talkgroup (or ID for a private call); empty = the radio's default."),
    (Col::DmrCc, "DMR CC", 64.0, "DMR: colour code; Auto = the radio's default."),
    (Col::DmrTs, "DMR TS", 64.0, "DMR: timeslot."),
    (Col::DmrCall, "Call type", 76.0, "DMR: group or private call."),
    (Col::DmrKey, "DMR key", 100.0, "DMR: Enhanced Privacy key, 1 to 10 hex digits; empty = none."),
    (Col::NxdnRan, "NXDN RAN", 72.0, "NXDN: 0 to 63; empty = the radio's default."),
    (Col::NxdnTg, "NXDN TG", 72.0, "NXDN: talkgroup 1 to 65535; empty = the radio's default."),
    (Col::NxdnLcn, "NXDN LCN", 72.0, "NXDN: trunked logical channel number; empty = none."),
    (Col::P25Nac, "P25 NAC", 64.0, "P25: network access code, hex 000 to FFF; empty = any."),
    (Col::P25Tg, "P25 TX TG", 76.0, "P25: talkgroup to transmit on; empty = TG 10."),
    (Col::P25Site, "P25 site", 100.0, "P25: a trunked site from this list (sets the frequencies), or None."),
    (Col::YsfDg, "YSF DG-ID", 76.0, "YSF: receive DG-ID filter, 0 to 99 (0 = any)."),
    (Col::YsfTxDg, "YSF TX DG-ID", 92.0, "YSF: DG-ID sent, 0 to 99; empty = the radio's setting."),
    (Col::Power, "Power", 72.0, "Transmit power."),
    (Col::M17Can, "M17 CAN", 72.0, "M17: channel access number 0 to 15, RX and TX."),
];
const LIST_COLS: [usize; 21] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20];
/// Zones: no DMR key or P25 site (the record has no field for them); power after bandwidth
const ZONE_COLS: [usize; 21] = [0, 1, 2, 3, 4, 21, 5, 6, 7, 8, 9, 10, 11, 13, 14, 15, 16, 17, 19, 20, 22];
/// Extra CSV columns of the zones file
const PLACE: [&str; 3] = ["Zone", "Zone name", "Slot"];

fn shown(zones: bool) -> &'static [usize] {
    if zones { &ZONE_COLS } else { &LIST_COLS }
}

/// How many COLS rows as text carry
fn ncols(zones: bool) -> usize {
    if zones { COLS.len() } else { LIST_COLS.len() }
}

const ROW_H: f32 = 24.0;
const NUM_W: f32 = 46.0;
const GRID: Color32 = Color32::from_rgb(48, 54, 66);
const NA_FILL: Color32 = Color32::from_rgb(26, 28, 33);

// ---- One cell: text in, text out ----

fn mode_name(m: u8) -> String {
    chlist::MODES.iter().find(|x| x.0 == m).map_or(format!("mode {m}"), |x| x.1.to_string())
}

fn is_site(ch: &Channel) -> bool {
    ch.mode == P25 && ch.tflags & chlist::P25_SITE != 0
}

/// Modes that can transmit (the browser editor's TX_CAPABLE_MODES)
fn can_tx(ch: &Channel) -> bool {
    matches!(ch.mode, FM | DMR | P25 | YSF | DSTAR | NXDN) && !is_site(ch)
}

/// The airband (firmware v2.6.0, `core/airband.h`): AM in FM mode, never transmitted in
fn airband(hz: u32) -> bool {
    (108_000_000..137_000_000).contains(&hz)
}

/// Does the column mean anything for this row's mode? `zones`: a zone slot.
fn applies(ch: &Channel, col: Col, zones: bool) -> bool {
    match col {
        Col::Name | Col::Mode => true,
        Col::Rx => !is_site(ch),
        Col::Tx => can_tx(ch) && (zones || ch.mode != DMR),
        Col::TxOk => can_tx(ch),
        Col::Bw | Col::RxTone | Col::TxTone => ch.mode == FM,
        Col::DmrTg | Col::DmrCc | Col::DmrTs | Col::DmrCall => ch.mode == DMR,
        Col::DmrKey => !zones && ch.mode == DMR,
        Col::NxdnRan | Col::NxdnTg | Col::NxdnLcn => ch.mode == NXDN,
        Col::P25Nac | Col::P25Tg => ch.mode == P25 && !is_site(ch),
        Col::P25Site => !zones && ch.mode == P25,
        Col::YsfDg | Col::YsfTxDg => ch.mode == YSF,
        Col::Power => zones && can_tx(ch),
        Col::M17Can => zones && ch.mode == M17,
    }
}

/// 146520000 -> "146.5200" (at least 4 decimals, as the browser editor)
fn mhz(hz: u32) -> String {
    let frac = format!("{:06}", hz % 1_000_000);
    let frac = frac.trim_end_matches('0');
    format!("{}.{frac:0<4}", hz / 1_000_000)
}

fn parse_mhz(t: &str) -> Result<u32, String> {
    let v: f64 = t.trim().replace(',', ".").parse().map_err(|_| format!("{t:?} is not a frequency in MHz"))?;
    if !(v > 0.0 && v <= 4294.0) {
        return Err("must be above 0 and at most 4294 MHz".into());
    }
    let hz = (v * 1e6).round() as u32;
    if hz == 0 {
        return Err("must be above 0 MHz".into());
    }
    Ok(hz)
}

fn num(t: &str, max: u32) -> Result<u32, String> {
    match t.trim().parse::<u32>() {
        Ok(n) if n <= max => Ok(n),
        _ => Err(format!("a whole number from 0 to {max}")),
    }
}

fn blank_or(n: u32) -> String {
    if n == 0 { String::new() } else { n.to_string() }
}

fn tone_text(byte: u8, dcs: bool, inv: bool) -> String {
    let i = (byte & 0x7F) as usize;
    match (byte & chlist::TONE_ON != 0, dcs) {
        (true, true) if i < chlist::DCS.len() => format!("D{}{}", chlist::DCS[i], if inv { "I" } else { "N" }),
        (true, false) if i < chlist::CTCSS.len() => format!("{}.{}", chlist::CTCSS[i] / 10, chlist::CTCSS[i] % 10),
        _ => "None".into(),
    }
}

/// "None", "88.5", "D023N" -> (byte, dcs, inverted)
fn parse_tone(t: &str) -> Result<(u8, bool, bool), String> {
    let t = t.trim().to_uppercase();
    if ["", "NONE", "OFF", "0", "-"].contains(&t.as_str()) {
        return Ok((0, false, false));
    }
    if let Some(code) = t.strip_prefix('D') {
        let (code, inv) = match code.strip_suffix('I') {
            Some(c) => (c, true),
            None => (code.strip_suffix('N').unwrap_or(code), false),
        };
        let i = chlist::DCS.iter().position(|c| *c == code).ok_or(format!("D{code} is not a standard DCS code"))?;
        return Ok((chlist::TONE_ON | i as u8, true, inv));
    }
    // 88.5 (Hz), or 885 (tenths, as the radio's .h files)
    let tenths = match t.parse::<u16>() {
        Ok(n) if chlist::CTCSS.contains(&n) => n,
        Ok(n) => n.saturating_mul(10),
        Err(_) => t.parse::<f64>().map(|f| (f * 10.0).round() as u16).map_err(|_| format!("{t:?} is not a tone"))?,
    };
    let i = chlist::CTCSS.iter().position(|&c| c == tenths).ok_or(format!("{t} Hz is not a CTCSS tone"))?;
    Ok((chlist::TONE_ON | i as u8, false, false))
}

fn get(ch: &Channel, col: Col, sites: &Sites) -> String {
    let p25_tg = ch.tflags & chlist::P25_TXTG != 0;
    match col {
        Col::Name => ch.name.clone(),
        Col::Mode => mode_name(ch.mode),
        Col::Rx => mhz(ch.rx_hz),
        Col::Tx => mhz(ch.tx_hz),
        Col::Bw => if ch.bw == 0 { "12.5 kHz" } else { "25 kHz" }.into(),
        Col::TxOk => if ch.flags & chlist::RX_ONLY != 0 { "RX only" } else { "Allowed" }.into(),
        Col::RxTone => tone_text(ch.rxt, ch.tflags & chlist::RX_DCS != 0, ch.tflags & chlist::RX_DCS_INV != 0),
        Col::TxTone => tone_text(ch.txt, ch.tflags & chlist::TX_DCS != 0, ch.tflags & chlist::TX_DCS_INV != 0),
        Col::DmrTg => blank_or(ch.rxt as u32 | (ch.txt as u32) << 8 | (ch.tflags as u32) << 16),
        Col::DmrCc => match ch.res & 0x1F {
            cc @ 1..=16 => (cc - 1).to_string(),
            _ => "Auto".into(),
        },
        Col::DmrTs => match (ch.res >> 5) & 3 {
            1 => "TS1",
            2 => "TS2",
            _ => "Auto",
        }
        .into(),
        Col::DmrCall => if ch.res & 0x80 != 0 { "Private" } else { "Group" }.into(),
        Col::DmrKey => ch.key.map(|k| k[1..].iter().map(|b| format!("{b:02X}")).collect()).unwrap_or_default(),
        Col::NxdnRan => if (1..=64).contains(&ch.rxt) { (ch.rxt - 1).to_string() } else { String::new() },
        Col::NxdnTg => blank_or(ch.txt as u32 | (ch.tflags as u32) << 8),
        Col::NxdnLcn => blank_or(ch.res as u32 | (ch.extra as u32) << 8),
        Col::P25Nac => match ch.rxt as u32 | (ch.txt as u32) << 8 {
            0 => String::new(),
            n => format!("{:03X}", n - 1),
        },
        Col::P25Tg => if p25_tg { blank_or(ch.res as u32 | (ch.extra as u32) << 8) } else { String::new() },
        Col::P25Site if is_site(ch) => sites.get(ch.res as usize).map_or(format!("site {}", ch.res), |s| s.0.clone()),
        Col::P25Site => "None".into(),
        Col::YsfDg => if ch.rxt <= 99 { ch.rxt } else { 0 }.to_string(),
        Col::YsfTxDg => if (1..=100).contains(&ch.txt) { (ch.txt - 1).to_string() } else { String::new() },
        Col::Power => format!("{} W", ch.power as f32 / 10.0),
        Col::M17Can => (ch.rxt & 0x0F).to_string(),
    }
}

/// The dropdown's choices; None for a text cell.
fn choices(col: Col, sites: &Sites) -> Option<Vec<String>> {
    let v = |a: &[&str]| Some(a.iter().map(|s| s.to_string()).collect());
    match col {
        Col::Mode => Some(chlist::MODES.iter().map(|m| m.1.to_string()).collect()),
        Col::Bw => v(&["12.5 kHz", "25 kHz"]),
        Col::TxOk => v(&["Allowed", "RX only"]),
        Col::RxTone | Col::TxTone => Some(
            std::iter::once("None".to_string())
                .chain(chlist::CTCSS.iter().map(|c| format!("{}.{}", c / 10, c % 10)))
                .chain(chlist::DCS.iter().map(|c| format!("D{c}N")))
                .chain(chlist::DCS.iter().map(|c| format!("D{c}I")))
                .collect(),
        ),
        Col::DmrCc => Some(std::iter::once("Auto".to_string()).chain((0..16).map(|n| n.to_string())).collect()),
        Col::DmrTs => v(&["Auto", "TS1", "TS2"]),
        Col::DmrCall => v(&["Group", "Private"]),
        Col::P25Site => Some(std::iter::once("None".to_string()).chain(sites.iter().map(|s| s.0.clone())).collect()),
        Col::Power => v(&["1 W", "2.5 W", "5 W"]), // the radio's own choices
        _ => None,
    }
}

/// The browser editor's `applyModeToChannel`: the new mode's defaults.
fn set_mode(ch: &mut Channel, mode: u8) {
    if ch.mode == mode {
        return;
    }
    let was_tx = can_tx(ch);
    ch.mode = mode;
    let rx_only = if was_tx && can_tx(ch) {
        ch.flags & chlist::RX_ONLY != 0
    } else {
        matches!(mode, P25 | YSF | NXDN | TETRA | M17)
    };
    ch.flags = (ch.flags & !chlist::RX_ONLY) | rx_only as u8;
    ch.bw = matches!(mode, FM | TETRA | M17) as u8;
    (ch.rxt, ch.txt, ch.tflags, ch.extra) = (0, 0, 0, 0);
    ch.res = if mode == P25 { chlist::P25_NO_SITE } else { 0 };
    if matches!(mode, DMR | TETRA | M17) || ch.tx_hz == 0 {
        ch.tx_hz = ch.rx_hz;
    }
    if mode != DMR {
        ch.key = None;
    }
}

fn set(ch: &mut Channel, col: Col, t: &str, sites: &Sites) -> Result<(), String> {
    let lower = t.trim().to_lowercase();
    let empty = lower.is_empty();
    match col {
        Col::Name => {
            if t.bytes().any(|b| !(0x20..0x7F).contains(&b)) {
                return Err("plain ASCII characters only".into());
            }
            ch.name = t.to_string();
        }
        Col::Mode => {
            let m = chlist::MODES.iter().find(|m| m.1.eq_ignore_ascii_case(t.trim()) || (m.0 == DSTAR && lower == "dstar"));
            set_mode(ch, m.ok_or(format!("{t:?} is not a mode"))?.0);
        }
        Col::Rx => {
            let hz = parse_mhz(t)?;
            if airband(hz) && !airband(ch.rx_hz) {
                ch.flags |= chlist::RX_ONLY; // as the radio's channel editor saves it
                ch.tx_hz = hz;
            } else if ch.tx_hz == ch.rx_hz {
                ch.tx_hz = hz; // a simplex channel stays simplex
            }
            ch.rx_hz = hz;
        }
        Col::Tx => ch.tx_hz = if empty || lower == "0" { ch.rx_hz } else { parse_mhz(t)? },
        Col::Bw => {
            ch.bw = match lower.trim_end_matches("khz").trim() {
                "12.5" | "12,5" | "12500" => 0,
                "25" | "25000" => 1,
                _ => return Err("12.5 kHz or 25 kHz".into()),
            }
        }
        Col::TxOk => {
            let rx_only = match lower.as_str() {
                "allowed" | "tx" | "yes" => false,
                "rx only" | "rx" | "no" => true,
                _ => return Err("Allowed or RX only".into()),
            };
            ch.flags = (ch.flags & !chlist::RX_ONLY) | rx_only as u8;
        }
        Col::RxTone | Col::TxTone => {
            let (byte, dcs, inv) = parse_tone(t)?;
            let (dcs_bit, inv_bit) = if col == Col::RxTone {
                ch.rxt = byte;
                (chlist::RX_DCS, chlist::RX_DCS_INV)
            } else {
                ch.txt = byte;
                (chlist::TX_DCS, chlist::TX_DCS_INV)
            };
            ch.tflags &= !(dcs_bit | inv_bit);
            ch.tflags |= if dcs { dcs_bit } else { 0 } | if inv { inv_bit } else { 0 };
        }
        Col::DmrTg => {
            let tg = if empty { 0 } else { num(t, 0xFF_FFFF)? };
            (ch.rxt, ch.txt, ch.tflags) = (tg as u8, (tg >> 8) as u8, (tg >> 16) as u8);
        }
        Col::DmrCc => {
            let cc = if empty || lower == "auto" { 0 } else { num(t, 15)? as u8 + 1 };
            ch.res = (ch.res & !0x1F) | cc;
            ch.extra = 0; // a zone's own TX colour code: TX = RX, as the radio's editor
        }
        Col::DmrTs => {
            let ts = match lower.as_str() {
                "auto" | "" | "0" => 0,
                "ts1" | "1" => 1,
                "ts2" | "2" => 2,
                _ => return Err("Auto, TS1 or TS2".into()),
            };
            ch.res = (ch.res & !0x60) | ts << 5;
        }
        Col::DmrCall => {
            let private = match lower.as_str() {
                "group" | "" => false,
                "private" => true,
                _ => return Err("Group or Private".into()),
            };
            ch.res = (ch.res & !0x80) | if private { 0x80 } else { 0 };
        }
        Col::DmrKey => {
            if empty {
                ch.key = None;
            } else {
                let h = t.trim();
                if h.len() > 10 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err("1 to 10 hex digits".into());
                }
                let v = u64::from_str_radix(h, 16).unwrap_or(0).to_be_bytes();
                let id = ch.key.map_or(1, |k| k[0]); // key ID 1 unless the list had another
                ch.key = Some([id, v[3], v[4], v[5], v[6], v[7]]);
            }
        }
        Col::NxdnRan => ch.rxt = if empty || lower == "auto" { 0 } else { num(t, 63)? as u8 + 1 },
        Col::NxdnTg => {
            let tg = if empty { 0 } else { num(t, 0xFFFF)? };
            (ch.txt, ch.tflags) = (tg as u8, (tg >> 8) as u8);
        }
        Col::NxdnLcn => {
            let lcn = if empty { 0 } else { num(t, 0xFFFF)? };
            (ch.res, ch.extra) = (lcn as u8, (lcn >> 8) as u8);
        }
        Col::P25Nac => {
            let h = lower.trim_start_matches("0x");
            let nac = match u16::from_str_radix(h, 16) {
                _ if empty => 0,
                Ok(n) if n <= 0xFFF && h.len() <= 3 => n + 1,
                _ => return Err("hex 000 to FFF, or empty for any".into()),
            };
            (ch.rxt, ch.txt) = (nac as u8, (nac >> 8) as u8);
        }
        Col::P25Tg => match if empty { 0 } else { num(t, 0xFFFF)? } {
            0 => {
                ch.tflags &= !chlist::P25_TXTG;
                (ch.res, ch.extra) = (chlist::P25_NO_SITE, 0);
            }
            tg => {
                ch.tflags |= chlist::P25_TXTG;
                (ch.res, ch.extra) = (tg as u8, (tg >> 8) as u8);
            }
        },
        Col::P25Site => {
            if empty || lower == "none" {
                if is_site(ch) {
                    (ch.rxt, ch.txt, ch.tflags, ch.res, ch.extra) = (0, 0, 0, chlist::P25_NO_SITE, 0);
                }
            } else {
                let i = sites
                    .iter()
                    .position(|s| s.0.eq_ignore_ascii_case(t.trim()))
                    .or_else(|| lower.strip_prefix("site ").and_then(|n| n.parse().ok()))
                    .filter(|&i| i < sites.len() && i < 255)
                    .ok_or(format!("no P25 site {t:?} in this list"))?;
                (ch.rxt, ch.txt, ch.extra) = (0, 0, 0);
                (ch.tflags, ch.res) = (chlist::P25_SITE, i as u8);
                ch.rx_hz = sites[i].1.first().copied().unwrap_or(ch.rx_hz);
                ch.tx_hz = ch.rx_hz;
                ch.flags |= chlist::RX_ONLY;
            }
        }
        Col::YsfDg => ch.rxt = if empty { 0 } else { num(t, 99)? as u8 },
        Col::YsfTxDg => ch.txt = if empty { 0 } else { num(t, 99)? as u8 + 1 },
        Col::Power => {
            let w: f64 = lower.trim_end_matches('w').trim().replace(',', ".").parse().map_err(|_| "watts: 1, 2.5 or 5".to_string())?;
            if !(0.0..=5.0).contains(&w) {
                return Err("watts: 0.1 to 5.0 W (1, 2.5 or 5)".into());
            }
            ch.power = (w * 10.0).round() as u8;
        }
        Col::M17Can => {
            let can = num(t, 15)? as u8;
            ch.rxt = can | can << 4;
        }
    }
    Ok(())
}

/// Soft warnings (the browser editor's `computeChannelWarnings`), shown in amber.
fn warning(ch: &Channel, col: Col) -> Option<&'static str> {
    let in_band = |hz: u32| (137_000_000..=174_000_000).contains(&hz) || (400_000_000..=480_000_000).contains(&hz);
    match col {
        Col::Name if ch.name.len() > 12 => Some("The main screen shows 12 characters; a zone slot keeps 15."),
        Col::Rx if airband(ch.rx_hz) => (ch.mode != FM).then_some("The airband (108-137 MHz, AM) is received in FM mode only."),
        Col::Rx if !in_band(ch.rx_hz) => Some("Outside the C62's bands (108-137 AM / 137-174 / 400-480 MHz)."),
        Col::TxOk if ch.flags & chlist::RX_ONLY == 0 && (airband(ch.rx_hz) || airband(ch.tx_hz)) => {
            Some("The radio skips this channel unless TX is \"RX only\": it never transmits in the airband (108-137 MHz).")
        }
        Col::Tx if airband(ch.tx_hz) => {
            (ch.flags & chlist::RX_ONLY == 0).then_some("The radio skips this channel unless TX is \"RX only\": it never transmits in the airband (108-137 MHz).")
        }
        Col::Tx if !in_band(ch.tx_hz) => Some("Outside the C62's bands (137-174 / 400-480 MHz)."),
        _ => None,
    }
}

fn new_channel(n: usize) -> Channel {
    Channel {
        name: format!("Channel {n}"),
        rx_hz: 146_520_000,
        tx_hz: 146_520_000,
        mode: FM,
        bw: 1,
        flags: 0,
        rxt: 0,
        txt: 0,
        tflags: 0,
        res: 0,
        extra: 0,
        key: None,
        power: 50,
    }
}

// ---- Rows as text: CSV (comma) and the clipboard (tab), RFC 4180 quoting ----

fn write_table(rows: &[Vec<String>], delim: char) -> String {
    let mut out = String::new();
    for row in rows {
        let cells: Vec<String> = row
            .iter()
            .map(|c| {
                if c.contains([delim, '"', '\n', '\r']) {
                    format!("\"{}\"", c.replace('"', "\"\""))
                } else {
                    c.clone()
                }
            })
            .collect();
        out += &cells.join(&delim.to_string());
        out += "\r\n";
    }
    out
}

fn parse_table(text: &str, delim: char) -> Vec<Vec<String>> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let (mut rows, mut row, mut cell) = (Vec::new(), Vec::new(), String::new());
    let (mut quoted, mut chars) = (false, text.chars().peekable());
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cell.push('"');
                chars.next();
            }
            '"' if quoted => quoted = false,
            '"' if cell.is_empty() => quoted = true,
            '\r' if !quoted => {}
            '\n' if !quoted => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
            }
            c if c == delim && !quoted => row.push(std::mem::take(&mut cell)),
            c => cell.push(c),
        }
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(cell);
        rows.push(row);
    }
    rows.retain(|r: &Vec<String>| r.iter().any(|c| !c.trim().is_empty()));
    rows
}

fn cells(ch: &Channel, sites: &Sites, zones: bool) -> Vec<String> {
    COLS[..ncols(zones)].iter().map(|c| if applies(ch, c.0, zones) { get(ch, c.0, sites) } else { String::new() }).collect()
}

fn header(zones: bool) -> Vec<String> {
    COLS[..ncols(zones)].iter().map(|c| c.1.to_string()).collect()
}

fn to_text(chs: &[Channel], sites: &Sites, delim: char, with_header: bool, zones: bool) -> String {
    let mut rows = Vec::new();
    if with_header {
        rows.push(header(zones));
    }
    for ch in chs {
        rows.push(cells(ch, sites, zones));
    }
    write_table(&rows, delim)
}

/// The zones as one CSV: Zone, Zone name, Slot, then the channel columns.
/// Named zones with 0 channels get a single row with empty Slot/channel cells
/// so their names survive a CSV round-trip.
fn zones_to_csv(z: &Zones) -> String {
    let mut rows = vec![PLACE.iter().map(|s| s.to_string()).chain(header(true)).collect()];
    for (zi, zone) in z.slots.iter().enumerate() {
        let mut any = false;
        for (si, ch) in zone.iter().enumerate() {
            if let Some(ch) = ch {
                any = true;
                rows.push([(zi + 1).to_string(), z.names[zi].clone(), (si + 1).to_string()].into_iter().chain(cells(ch, &[], true)).collect());
            }
        }
        if !any && !z.names[zi].is_empty() {
            rows.push(
                [(zi + 1).to_string(), z.names[zi].clone(), String::new()]
                    .into_iter()
                    .chain(std::iter::repeat_n(String::new(), ncols(true)))
                    .collect(),
            );
        }
    }
    write_table(&rows, ',')
}

/// Zones from `zones_to_csv` text (the radio's current zone kept), and the rows not read
fn zones_from_csv(text: &str, current: u8) -> (Zones, Vec<String>) {
    let mut table = parse_table(text, ',');
    let mut z = Zones { current, ..Zones::default() };
    let mut filtered = Vec::new();
    // Separate empty-slot zone-name rows before channel parsing
    if let Some(hdr) = table.first()
        && hdr.iter().any(|c| c.trim().eq_ignore_ascii_case("RX MHz"))
    {
        let zcol = hdr.iter().position(|c| c.trim().eq_ignore_ascii_case("Zone"));
        let ncol = hdr.iter().position(|c| c.trim().eq_ignore_ascii_case("Zone name"));
        let scol = hdr.iter().position(|c| c.trim().eq_ignore_ascii_case("Slot"));
        let rxcol = hdr.iter().position(|c| c.trim().eq_ignore_ascii_case("RX MHz"));
        filtered.push(table.remove(0));
        for row in table {
            let slot_empty = scol.and_then(|i| row.get(i)).is_none_or(|s| s.trim().is_empty());
            let rx_empty = rxcol.and_then(|i| row.get(i)).is_none_or(|s| s.trim().is_empty());
            if slot_empty && rx_empty
                && let Some(Ok(zi @ 1..=zones::ZONES)) = zcol.and_then(|i| row.get(i)).map(|s| s.trim().parse::<usize>())
                && let Some(zn) = ncol.and_then(|i| row.get(i))
                && !zn.trim().is_empty()
            {
                z.names[zi - 1] = zone_name(zn);
                continue;
            }
            filtered.push(row);
        }
    } else {
        filtered = table;
    }
    let text_for_channels = write_table(&filtered, ',');
    let (rows, mut errors) = from_text(&text_for_channels, ',', &[], true);
    for (ch, [zone, zname, slot]) in rows {
        match (zone.trim().parse::<usize>(), slot.trim().parse::<usize>()) {
            (Ok(zi @ 1..=zones::ZONES), Ok(si @ 1..=zones::SLOTS)) => {
                if z.slots[zi - 1][si - 1].is_some() {
                    errors.push(format!("{:?}: Zone {zi} Slot {si} twice, the first row kept", ch.name));
                    continue;
                }
                if !zname.trim().is_empty() {
                    z.names[zi - 1] = zone_name(&zname);
                }
                z.slots[zi - 1][si - 1] = Some(ch);
            }
            _ => errors.push(format!("{:?}: Zone must be 1 to 20 and Slot 1 to 100", ch.name)),
        }
    }
    (z, errors)
}

/// A zone name as the radio keeps it: printable ASCII, 15 characters
fn zone_name(s: &str) -> String {
    s.chars().filter(|c| (' '..='~').contains(c)).take(15).collect()
}

/// Channels from CSV / pasted rows, each with its PLACE cells (empty when
/// absent), and one line per row that could not be read. A header row (ours,
/// in any column order) is recognised and maps the columns.
fn from_text(text: &str, delim: char, sites: &Sites, zones: bool) -> (Vec<(Channel, [String; 3])>, Vec<String>) {
    let mut rows = parse_table(text, delim);
    let is_header = rows.first().is_some_and(|r| r.iter().any(|c| c.trim().eq_ignore_ascii_case("RX MHz")));
    let mut place = [None; 3];
    let map: Vec<Option<usize>> = if is_header {
        let h = rows.remove(0);
        place = PLACE.map(|p| h.iter().position(|c| c.trim().eq_ignore_ascii_case(p)));
        h.iter().map(|c| COLS.iter().position(|col| col.1.eq_ignore_ascii_case(c.trim()))).collect()
    } else {
        (0..COLS.len()).map(Some).collect()
    };
    let (mut out, mut errors) = (Vec::new(), Vec::new());
    for (n, row) in rows.iter().enumerate() {
        let line = n + 1 + is_header as usize;
        let cell = |ci: usize| map.iter().position(|m| *m == Some(ci)).and_then(|i| row.get(i)).map(|s| s.as_str());
        let mut ch = new_channel(0);
        ch.name.clear();
        // Mode first (it sets defaults), then the columns left to right
        let order = std::iter::once(1).chain((0..COLS.len()).filter(|&i| i != 1));
        let mut result = Ok(());
        for ci in order {
            let (col, name) = (COLS[ci].0, COLS[ci].1);
            let Some(t) = cell(ci) else { continue };
            if applies(&ch, col, zones) && (!t.trim().is_empty() || col == Col::Name) {
                result = set(&mut ch, col, t, sites).map_err(|e| format!("{name}: {e}"));
                if result.is_err() {
                    break;
                }
            }
        }
        // A P25 site row has its frequency from the site
        if result.is_ok() && !is_site(&ch) && cell(2).is_none_or(|t| t.trim().is_empty()) {
            result = Err("RX MHz is empty".to_string());
        }
        match result {
            Ok(()) => out.push((ch, place.map(|p| p.and_then(|i| row.get(i)).cloned().unwrap_or_default()))),
            Err(e) => errors.push(format!("Line {line}: {e}")),
        }
    }
    (out, errors)
}

// ---- The tab ----

const SUPER62: &str = "This list was made for the Super62 firmware. Channels can show the wrong mode or talkgroup: check every one before writing.";

pub struct ChannelsTab {
    list: List,
    /// Where the list came from
    source: String,
    sel: BTreeSet<usize>,
    anchor: usize,
    /// The text cell being typed in: (row, column, text)
    edit: Option<(usize, usize, String)>,
    /// Cells holding a value that was not taken: text and why
    bad: BTreeMap<(usize, usize), (String, String)>,
    msg: Option<(Color32, String)>,
    have_backup: bool,
    ran_job: bool,
    /// A Read job's result
    incoming: Arc<Mutex<Option<Vec<u8>>>>,
    /// Showing the zones (the radio's memory channels), not the list
    zones_view: bool,
    zones: Zones,
    /// The zone in the sheet
    zone: usize,
    zsource: String,
    zincoming: Arc<Mutex<Option<Vec<u8>>>>,
}

fn unbase64(s: Option<String>) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(s?).ok()
}

impl ChannelsTab {
    /// `saved` / `zsaved`: the working list and zones from the last run (base64 images)
    pub fn new(saved: Option<String>, zsaved: Option<String>) -> Self {
        let list = unbase64(saved).and_then(|b| {
            let mut l = List::parse(&b).ok()?;
            l.super62 |= b.ends_with(b"TGFM"); // see `saved`
            Some(l)
        });
        let zones = unbase64(zsaved).and_then(|b| Zones::parse(&b).ok());
        Self {
            zones_view: false,
            zsource: if zones.is_some() { "the last run" } else { "" }.into(),
            zones: zones.unwrap_or_default(),
            zone: 0,
            zincoming: Arc::default(),
            source: if list.is_some() { "the last run" } else { "" }.into(),
            list: list.unwrap_or_default(),
            sel: BTreeSet::new(),
            anchor: 0,
            edit: None,
            bad: BTreeMap::new(),
            msg: None,
            have_backup: false,
            ran_job: false,
            incoming: Arc::default(),
        }
    }

    /// The working list for the saved state (an emptied one too, or the old one comes back)
    pub fn saved(&self) -> Option<String> {
        use base64::Engine;
        let mut img = self.list.compile().ok()?;
        if self.list.super62 {
            img.extend(b"TGFM"); // keeps the warning; an image itself ends in a NUL
        }
        Some(base64::engine::general_purpose::STANDARD.encode(img))
    }

    /// The working zones for the saved state (emptied ones too, or the old ones come back)
    pub fn saved_zones(&self) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(self.zones.build())
    }

    fn zones_used(&self) -> usize {
        (0..zones::ZONES).map(|z| self.zones.used(z)).sum()
    }

    fn zones_ok_to_replace(&self) -> bool {
        let n = self.zones_used();
        n == 0
            || rfd::MessageDialog::new()
                .set_title("Replace the zones")
                .set_description(format!("Replace the {n} channels in the 20 zones?"))
                .set_buttons(rfd::MessageButtons::YesNo)
                .show()
                == rfd::MessageDialogResult::Yes
    }

    /// The zone region: a 192 KB .bin, a 4 MB full backup (its 0x380000 slice), or flash read from the radio.
    fn load_zones(&mut self, bytes: &[u8], source: &str) {
        let at = zones::ADDR as usize;
        let region = match bytes.len() {
            crate::burn::FULL_SIZE => &bytes[at..at + zones::SIZE],
            zones::SIZE => bytes,
            n => return self.say(crate::ERR, format!("{source} is {n} bytes: a zones file is 196,608 bytes, a full backup 4,194,304.")),
        };
        match Zones::parse(region) {
            Ok(z) => {
                self.zones = z;
                self.zsource = source.to_string();
                if self.zones_view {
                    self.sel.clear();
                    self.anchor = 0;
                    self.reshaped();
                }
                self.say(crate::OK, format!("Loaded {} channels in 20 zones from {source}.", self.zones_used()));
            }
            Err(e) => self.say(crate::WARN, format!("{source}: {e}.")),
        }
    }

    fn open_zones(&mut self) {
        let Some(path) = rfd::FileDialog::new().add_filter("Zones .bin, full backup or CSV", &["bin", "csv"]).pick_file() else {
            return;
        };
        if !self.zones_ok_to_replace() {
            return;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        match std::fs::read(&path) {
            Err(e) => self.say(crate::ERR, format!("Could not read {}: {e}", path.display())),
            Ok(b) if is_csv(&path) => {
                let (z, errors) = zones_from_csv(&String::from_utf8_lossy(&b), self.zones.current);
                if z.names.iter().all(String::is_empty) && (0..zones::ZONES).all(|i| z.used(i) == 0) {
                    return self.report(&format!("{name} holds no zone channels (it needs Zone and Slot columns); the table is unchanged"), &errors);
                }
                self.zones = z;
                self.zsource = name.clone();
                self.sel.clear();
                self.anchor = 0;
                self.reshaped();
                self.report(&format!("Loaded {} channels from {name}", self.zones_used()), &errors);
            }
            Ok(b) => self.load_zones(&b, &name),
        }
    }

    fn save_zones(&mut self, csv: bool) {
        let (ext, what) = if csv { ("csv", "CSV") } else { ("bin", "Zones") };
        let Some(path) = rfd::FileDialog::new().add_filter(what, &[ext]).set_file_name(format!("zones.{ext}")).save_file() else {
            return;
        };
        let data = if csv { zones_to_csv(&self.zones).into_bytes() } else { self.zones.build() };
        match std::fs::write(&path, data) {
            Ok(()) => self.say(crate::OK, format!("Saved {}.", path.display())),
            Err(e) => self.say(crate::ERR, format!("Could not save {}: {e}", path.display())),
        }
    }

    /// Clear / move the selected slots of the zone in the sheet
    fn zone_tools(&mut self, ui: &mut egui::Ui) {
        let slots = &mut self.zones.slots[self.zone];
        let sel: Vec<usize> = self.sel.iter().copied().collect();
        let (first, last) = (sel.first().copied(), sel.last().copied());
        let tools: [(&str, bool, &str); 3] = [
            ("Clear", first.is_some(), "Empty the selected slots."),
            ("Move up", first.is_some_and(|f| f > 0), "Move the selected slots up one."),
            ("Move down", last.is_some_and(|l| l + 1 < zones::SLOTS), "Move the selected slots down one."),
        ];
        let mut clicked = None;
        for (i, (label, on, tip)) in tools.into_iter().enumerate() {
            let r = ui.add_enabled(on, egui::Button::new(label)).on_hover_text(tip);
            if r.on_disabled_hover_text("Select slots first: click the slot numbers.").clicked() {
                clicked = Some(i);
            }
        }
        match clicked {
            Some(0) => sel.iter().for_each(|&i| slots[i] = None),
            Some(1) => {
                sel.iter().for_each(|&i| slots.swap(i - 1, i));
                self.sel = sel.iter().map(|i| i - 1).collect();
            }
            Some(_) => {
                sel.iter().rev().for_each(|&i| slots.swap(i, i + 1));
                self.sel = sel.iter().map(|i| i + 1).collect();
            }
            None => return,
        }
        self.anchor = self.sel.first().copied().unwrap_or(0);
        self.reshaped();
    }

    fn say(&mut self, colour: Color32, text: impl Into<String>) {
        self.msg = Some((colour, text.into()));
    }

    /// Rows moved, added or removed: per-cell state no longer fits.
    fn reshaped(&mut self) {
        self.bad.clear();
        self.edit = None;
    }

    fn ok_to_replace(&self) -> bool {
        self.list.channels.is_empty()
            || rfd::MessageDialog::new()
                .set_title("Replace the channel list")
                .set_description(format!("Replace the {} channels in the table?", self.list.channels.len()))
                .set_buttons(rfd::MessageButtons::YesNo)
                .show()
                == rfd::MessageDialogResult::Yes
    }

    /// A channel image: a .bin, a 4 MB full backup (its 0x2C0000 slice), or flash read from the radio.
    fn load_image(&mut self, bytes: &[u8], source: &str) {
        let slot = if bytes.len() == crate::burn::FULL_SIZE {
            &bytes[chlist::ADDR as usize..chlist::ADDR as usize + chlist::SIZE]
        } else {
            bytes
        };
        if slot.iter().all(|&b| b == 0xFF) {
            return self.say(crate::WARN, format!("{source} holds no channel list (the slot is empty)."));
        }
        match List::parse(slot) {
            Ok(list) => {
                self.list = list;
                self.source = source.to_string();
                if !self.zones_view {
                    self.sel.clear();
                    self.anchor = 0;
                    self.reshaped();
                }
                self.say(crate::OK, format!("Loaded {} channels from {source}.", self.list.channels.len()));
            }
            Err(e) => self.say(crate::ERR, format!("{source}: {e}.")),
        }
    }

    fn open_file(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Channel list, full backup or CSV", &["bin", "csv"])
            .pick_file()
        else {
            return;
        };
        if !self.ok_to_replace() {
            return;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        match std::fs::read(&path) {
            Err(e) => self.say(crate::ERR, format!("Could not read {}: {e}", path.display())),
            Ok(b) if is_csv(&path) => {
                let (rows, errors) = from_text(&String::from_utf8_lossy(&b), ',', &self.list.sites, false);
                if rows.is_empty() && !errors.is_empty() {
                    return self.report(&format!("{name} holds no readable channels; the table is unchanged"), &errors);
                }
                self.list.channels = rows.into_iter().map(|r| r.0).collect();
                self.list.super62 = false;
                self.source = name.clone();
                self.sel.clear();
                self.anchor = 0;
                self.reshaped();
                self.report(&format!("Loaded {} channels from {name}", self.list.channels.len()), &errors);
            }
            Ok(b) => self.load_image(&b, &name),
        }
    }

    /// "Loaded N", plus the lines that were not read
    fn report(&mut self, done: &str, errors: &[String]) {
        if errors.is_empty() {
            self.say(crate::OK, format!("{done}."));
        } else {
            let more = if errors.len() > 5 { format!("\n...and {} more", errors.len() - 5) } else { String::new() };
            let list = errors.iter().take(5).cloned().collect::<Vec<_>>().join("\n");
            self.say(crate::WARN, format!("{done}; {} not read:\n{list}{more}", errors.len()));
        }
    }

    fn save_file(&mut self, csv: bool) {
        let (ext, what) = if csv { ("csv", "CSV") } else { ("bin", "Channel list") };
        let Some(path) = rfd::FileDialog::new()
            .add_filter(what, &[ext])
            .set_file_name(format!("channels.{ext}"))
            .save_file()
        else {
            return;
        };
        let data = if csv {
            Ok(to_text(&self.list.channels, &self.list.sites, ',', true, false).into_bytes())
        } else {
            self.list.compile()
        };
        match data.and_then(|d| std::fs::write(&path, d).map_err(|e| e.to_string())) {
            Ok(()) => self.say(crate::OK, format!("Saved {}.", path.display())),
            Err(e) => self.say(crate::ERR, format!("Could not save {}: {e}", path.display())),
        }
    }

    fn copy(&mut self, ctx: &egui::Context) {
        if self.sel.is_empty() {
            return self.say(crate::WARN, "Select rows first: click the row numbers (Shift = range, Ctrl = add).");
        }
        let z = self.zones_view;
        let rows: Vec<Channel> = if z {
            self.sel.iter().filter_map(|&i| self.zones.slots[self.zone][i].clone()).collect()
        } else {
            self.sel.iter().map(|&i| self.list.channels[i].clone()).collect()
        };
        if rows.is_empty() {
            return self.say(crate::WARN, "No used slots in the selection to copy.");
        }
        ctx.copy_text(to_text(&rows, &self.list.sites, '\t', false, z));
        self.say(crate::OK, format!("Copied {} rows. They paste into Excel or back into either table.", rows.len()));
    }

    fn paste(&mut self, text: &str) {
        let (rows, errors) = from_text(text, '\t', &self.list.sites, self.zones_view);
        let chs: Vec<Channel> = rows.into_iter().map(|r| r.0).collect();
        if chs.is_empty() {
            if !errors.is_empty() {
                self.report("Nothing pasted", &errors);
            }
            return;
        }
        if self.zones_view {
            // Over the slots from the first selected one (else the first empty one)
            let slots = &mut self.zones.slots[self.zone];
            let Some(at) = self.sel.first().copied().or_else(|| slots.iter().position(|s| s.is_none())) else {
                return self.say(crate::WARN, "This zone is full (all 100 slots used). Select a slot first to overwrite it.");
            };
            let n = chs.len().min(zones::SLOTS - at);
            let occupied = slots[at..at + n].iter().filter(|s| s.is_some()).count();
            if occupied > 0 {
                let ok = rfd::MessageDialog::new()
                    .set_title("Overwrite zone slots")
                    .set_description(format!(
                        "Pasting {n} row(s) from slot {} will overwrite {occupied} existing channel(s). Continue?",
                        at + 1
                    ))
                    .set_buttons(rfd::MessageButtons::YesNo)
                    .show()
                    == rfd::MessageDialogResult::Yes;
                if !ok {
                    return;
                }
            }
            let lost = chs.len() - n;
            for (i, ch) in chs.into_iter().take(n).enumerate() {
                slots[at + i] = Some(ch);
            }
            self.sel = (at..at + n).collect();
            self.anchor = at;
            self.reshaped();
            let more = if lost > 0 { format!(" ({lost} did not fit: slot 100 is the last)") } else { String::new() };
            return self.report(&format!("Pasted {n} rows from slot {}{more}", at + 1), &errors);
        }
        let at = self.sel.last().map_or(self.list.channels.len(), |&i| i + 1);
        let n = chs.len();
        self.list.channels.splice(at..at, chs);
        self.sel = (at..at + n).collect();
        self.anchor = at;
        self.reshaped();
        self.report(&format!("Pasted {n} rows"), &errors);
    }

    fn row_tools(&mut self, ui: &mut egui::Ui) {
        let chs = &mut self.list.channels;
        let (first, last) = (self.sel.first().copied(), self.sel.last().copied());
        let some = first.is_some();
        let tools: [(&str, bool, &str); 6] = [
            ("Add", true, "Add a channel at the end."),
            ("Insert", some, "Insert a channel above the selected row."),
            ("Duplicate", some, "Copy the selected rows below them."),
            ("Delete", some, "Delete the selected rows."),
            ("Move up", first.is_some_and(|f| f > 0), "Move the selected rows up one."),
            ("Move down", last.is_some_and(|l| l + 1 < chs.len()), "Move the selected rows down one."),
        ];
        let mut clicked = None;
        for (i, (label, on, tip)) in tools.into_iter().enumerate() {
            let r = ui.add_enabled(on, egui::Button::new(label)).on_hover_text(tip);
            if r.on_disabled_hover_text("Select rows first: click the row numbers.").clicked() {
                clicked = Some(i);
            }
        }
        let Some(tool) = clicked else { return };
        let sel: Vec<usize> = self.sel.iter().copied().collect();
        match tool {
            0 => {
                chs.push(new_channel(chs.len() + 1));
                self.sel = [chs.len() - 1].into();
            }
            1 => {
                let at = sel[0];
                chs.insert(at, new_channel(chs.len() + 1));
                self.sel = [at].into();
            }
            2 => {
                let copies: Vec<Channel> = sel.iter().map(|&i| chs[i].clone()).collect();
                let at = sel[sel.len() - 1] + 1;
                chs.splice(at..at, copies);
                self.sel = (at..at + sel.len()).collect();
            }
            3 => {
                for &i in sel.iter().rev() {
                    chs.remove(i);
                }
                self.list.super62 &= !chs.is_empty();
                self.sel.clear();
            }
            4 => {
                for &i in &sel {
                    chs.swap(i - 1, i);
                }
                self.sel = sel.iter().map(|i| i - 1).collect();
            }
            _ => {
                for &i in sel.iter().rev() {
                    chs.swap(i, i + 1);
                }
                self.sel = sel.iter().map(|i| i + 1).collect();
            }
        }
        self.anchor = self.sel.first().copied().unwrap_or(0);
        self.reshaped();
    }

    /// `port`: the top bar's port. `link_open`: the PC link holds it.
    /// `jobs`: the Flash tab, whose job runner and log this tab shares.
    pub fn ui(&mut self, ui: &mut egui::Ui, port: &str, link_open: bool, jobs: &FlashTab) {
        let ctx = ui.ctx().clone();
        let read = self.incoming.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(bytes) = read {
            self.load_image(&bytes, "the radio");
        }
        let read = self.zincoming.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(bytes) = read {
            self.load_zones(&bytes, "the radio");
        }
        // Ctrl+C / Ctrl+V are the table's unless a text cell has the keyboard
        if !ctx.text_edit_focused() {
            for ev in ctx.input(|i| i.events.clone()) {
                match ev {
                    egui::Event::Copy => self.copy(&ctx),
                    egui::Event::Paste(text) => self.paste(&text),
                    _ => {}
                }
            }
        }

        let busy = jobs.busy();
        let backup_ok = self.have_backup || crate::flash::latest_full_backup().is_some();
        let no_radio = if busy {
            Some("Wait for the running job to finish.")
        } else if link_open {
            Some("The PC link holds the port: click Disconnect in the top bar.")
        } else if port.is_empty() {
            Some("Pick the cable's serial port in the top bar.")
        } else {
            None
        };
        let p = port.to_string();

        // The job box, once this tab ran a job (its Clear button hides it)
        if self.ran_job && jobs.has_log() {
            egui::Panel::bottom("ch_job")
                .frame(egui::Frame::new().inner_margin(egui::Margin { top: 6, ..Default::default() }))
                .show_separator_line(false)
                .resizable(false)
                .exact_size(130.0)
                .show(ui, |ui| jobs.job_ui(ui));
        }

        ui.horizontal(|ui| {
            let views = [
                (false, "Channel list (0x2C0000)", "The list made on a PC: every mode, DMR contacts, P25 sites, TETRA. Shown first in memory mode."),
                (true, "Zones (radio memory)", "The radio's own memory channels: 20 named zones of 100, also edited on the radio (0x380000)."),
            ];
            for (z, label, tip) in views {
                if ui.selectable_label(self.zones_view == z, label).on_hover_text(tip).clicked() && self.zones_view != z {
                    self.zones_view = z;
                    self.sel.clear();
                    self.anchor = 0;
                    self.reshaped();
                    self.msg = None;
                }
            }
        });
        if self.zones_view {
            return self.zones_ui(ui, &ctx, no_radio, backup_ok, port, jobs);
        }

        let image = self.list.compile();
        let no_save = if !self.bad.is_empty() {
            Some("Fix the red cells first.")
        } else {
            image.as_ref().err().map(|e| e.as_str())
        };
        let no_write = no_radio
            .or(no_save)
            .or((!backup_ok).then_some("Locked until a full 4 MB backup exists (Flash & Backup tab)."));

        crate::card(ui, "", |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if ui.button("Open file…").on_hover_text("A channel list .bin, a 4 MB full backup, or a CSV.").clicked() {
                    self.open_file();
                }
                if ui.add_enabled(no_save.is_none(), egui::Button::new("Save .bin…")).on_disabled_hover_text(no_save.unwrap_or_default()).clicked() {
                    self.save_file(false);
                }
                if ui
                    .add_enabled(self.bad.is_empty(), egui::Button::new("Export CSV…"))
                    .on_hover_text("All rows, with a header row. Opens in Excel.")
                    .on_disabled_hover_text("Fix the red cells first.")
                    .clicked()
                {
                    self.save_file(true);
                }
                ui.separator();
                let r = ui
                    .add_enabled(no_radio.is_none(), egui::Button::new("Read from radio"))
                    .on_hover_text("Burn mode: read the channel list (0x2C0000, 64 KB) into the table.")
                    .on_disabled_hover_text(no_radio.unwrap_or_default());
                if r.clicked() && self.ok_to_replace() {
                    let incoming = self.incoming.clone();
                    jobs.start(&ctx, "Read channel list", move |j| read_job(j, &p, &incoming));
                    self.ran_job = true;
                }
                let r = ui
                    .add_enabled(no_write.is_none(), crate::danger("Write to radio"))
                    .on_hover_text(
                        "Burn mode: write this list over the radio's channel list (0x2C0000, 64 KB) and verify it. Nothing else \
                         is touched. The radio loads the list when it starts: turn it off and on afterwards.",
                    )
                    .on_disabled_hover_text(no_write.unwrap_or_default());
                if let (true, Ok(mut img)) = (r.clicked(), image.clone()) {
                    let n = self.list.channels.len();
                    let desc = if n == 0 {
                        "This channel list is EMPTY (0 channels). Writing it will erase the radio's channel list at 0x2C0000. Continue?".to_string()
                    } else {
                        let warn = if self.list.super62 { format!("{SUPER62}\n\n") } else { String::new() };
                        format!("{warn}Write these {n} channels over the radio's channel list (0x2C0000)?")
                    };
                    let ok = rfd::MessageDialog::new()
                        .set_title("Write channel list")
                        .set_description(desc)
                        .set_buttons(rfd::MessageButtons::YesNo)
                        .show()
                        == rfd::MessageDialogResult::Yes;
                    if ok {
                        img.resize(chlist::SIZE, 0xFF); // no older list's tail may survive behind it
                        let p = port.to_string();
                        jobs.start(&ctx, "Write channel list", move |j| write_job(j, &p, chlist::ADDR, &img, &format!("{n} channels")));
                        self.ran_job = true;
                    }
                }
                if !backup_ok {
                    ui.checkbox(&mut self.have_backup, "I have a full backup elsewhere");
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                self.row_tools(ui);
                ui.separator();
                if ui.button("Copy").on_hover_text("Ctrl+C: the selected rows, tab-separated (Excel).").clicked() {
                    self.copy(&ctx);
                }
                if ui.button("Paste").on_hover_text("Ctrl+V: rows from Excel or this table, below the selection.").clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
                }
            });
            ui.horizontal_wrapped(|ui| {
                let size = match &image {
                    Ok(b) => format!("{} bytes of 65,536", b.len()),
                    Err(e) => e.clone(),
                };
                let mut about = format!("{} channels · {size}", self.list.channels.len());
                let others = self.list.others();
                if !others.is_empty() {
                    about += &format!(" · also {others} (kept as they are)");
                }
                if !self.source.is_empty() {
                    about += &format!(" · from {}", self.source);
                }
                ui.add(egui::Label::new(RichText::new(about).color(if image.is_ok() { crate::MUTED } else { crate::ERR })).wrap());
            });
            // Its own line, for as long as the list is in the table: messages come and go
            if self.list.super62 {
                ui.label(RichText::new(SUPER62).color(crate::WARN));
            }
            if let Some((colour, text)) = &self.msg {
                ui.label(RichText::new(text).color(*colour));
            }
        });

        if self.list.channels.is_empty() {
            crate::empty_state(ui, "No channels", "Read from radio (burn mode), open a file, paste rows from Excel, or click Add.");
            return;
        }
        self.table(ui);
    }

    /// The Zones view: its toolbar card and the zone's 100 slots
    fn zones_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, no_radio: Option<&str>, backup_ok: bool, port: &str, jobs: &FlashTab) {
        let no_write = no_radio
            .or((!self.bad.is_empty()).then_some("Fix the red cells first."))
            .or((!backup_ok).then_some("Locked until a full 4 MB backup exists (Flash & Backup tab)."));
        crate::card(ui, "", |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if ui.button("Open file…").on_hover_text("A zones .bin (192 KB), a 4 MB full backup, or a zones CSV.").clicked() {
                    self.open_zones();
                }
                if ui
                    .add_enabled(self.bad.is_empty(), egui::Button::new("Save .bin…"))
                    .on_hover_text("The 192 KB zone memory, as written to the radio.")
                    .on_disabled_hover_text("Fix the red cells first.")
                    .clicked()
                {
                    self.save_zones(false);
                }
                if ui
                    .add_enabled(self.bad.is_empty(), egui::Button::new("Export CSV…"))
                    .on_hover_text("Every used slot of every zone, with Zone, Zone name and Slot columns.")
                    .on_disabled_hover_text("Fix the red cells first.")
                    .clicked()
                {
                    self.save_zones(true);
                }
                ui.separator();
                let r = ui
                    .add_enabled(no_radio.is_none(), egui::Button::new("Read from radio"))
                    .on_hover_text("Burn mode: read the zones (0x380000, 192 KB, about 35 s) into the table.")
                    .on_disabled_hover_text(no_radio.unwrap_or_default());
                if r.clicked() && self.zones_ok_to_replace() {
                    let (p, incoming) = (port.to_string(), self.zincoming.clone());
                    jobs.start(ctx, "Read zones", move |j| read_zones_job(j, &p, &incoming));
                    self.ran_job = true;
                }
                let r = ui
                    .add_enabled(no_write.is_none(), crate::danger("Write to radio"))
                    .on_hover_text(
                        "Burn mode: write all 20 zones over the radio's zone memory (0x380000, 192 KB) and verify it. Needs \
                         firmware with zones (older firmware keeps saved calls there). Channels saved on the radio since the \
                         last Read are lost. Turn the radio off and on afterwards.",
                    )
                    .on_disabled_hover_text(no_write.unwrap_or_default());
                let sure = || {
                    rfd::MessageDialog::new()
                        .set_title("Write the zones")
                        .set_description(format!(
                            "Write these {} channels over all 20 zones of the radio? Channels saved on the radio since \
                             the last Read are lost. Only for firmware with zones: older firmware keeps saved TETRA \
                             calls there.",
                            self.zones_used()
                        ))
                        .set_buttons(rfd::MessageButtons::YesNo)
                        .show()
                        == rfd::MessageDialogResult::Yes
                };
                if r.clicked() && sure() {
                    let (p, img, n) = (port.to_string(), self.zones.build(), self.zones_used());
                    jobs.start(ctx, "Write zones", move |j| write_job(j, &p, zones::ADDR, &img, &format!("{n} channels in 20 zones")));
                    self.ran_job = true;
                }
                if !backup_ok {
                    ui.checkbox(&mut self.have_backup, "I have a full backup elsewhere");
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let mut zone = self.zone;
                egui::ComboBox::from_id_salt("zone_pick")
                    .width(200.0)
                    .height(480.0)
                    .selected_text(format!("{} {} ({} used)", zone + 1, self.zones.label(zone), self.zones.used(zone)))
                    .show_ui(ui, |ui| {
                        for z in 0..zones::ZONES {
                            let text = format!("{} {} ({} used)", z + 1, self.zones.label(z), self.zones.used(z));
                            ui.selectable_value(&mut zone, z, text);
                        }
                    });
                if zone != self.zone {
                    self.zone = zone;
                    self.sel.clear();
                    self.anchor = 0;
                    self.reshaped();
                }
                ui.label("Name");
                let name = &mut self.zones.names[self.zone];
                let r = ui.add(egui::TextEdit::singleline(name).char_limit(15).desired_width(130.0).hint_text(format!("Zone {}", self.zone + 1)));
                if r.changed() {
                    *name = zone_name(name);
                }
                r.on_hover_text("Up to 15 characters, plain ASCII. Empty = \"Zone N\" on the radio.");
                ui.separator();
                self.zone_tools(ui);
                ui.separator();
                if ui.button("Copy").on_hover_text("Ctrl+C: the selected slots, tab-separated (Excel).").clicked() {
                    self.copy(ctx);
                }
                if ui.button("Paste").on_hover_text("Ctrl+V: rows from Excel or either table, over the slots from the selected one.").clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
                }
            });
            let current = self.zones.current as usize;
            let mut about = format!(
                "{} channels in 20 zones · the radio's zone: {} {}",
                self.zones_used(),
                current + 1,
                self.zones.label(current)
            );
            if !self.zsource.is_empty() {
                about += &format!(" · from {}", self.zsource);
            }
            ui.add(egui::Label::new(RichText::new(about).color(crate::MUTED)).wrap());
            if let Some((colour, text)) = &self.msg {
                ui.label(RichText::new(text).color(*colour));
            }
        });
        self.table(ui);
    }

    fn table(&mut self, ui: &mut egui::Ui) {
        let cols = shown(self.zones_view);
        let total_w = NUM_W + cols.iter().map(|&c| COLS[c].2).sum::<f32>();
        ui.spacing_mut().item_spacing.y = 0.0;
        let (head, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
        ui.spacing_mut().interact_size.y = ROW_H - 4.0;
        ui.spacing_mut().button_padding = vec2(4.0, 0.0);
        // Flat cells: no button fill, no text box fill
        let v = ui.visuals_mut();
        v.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        v.widgets.inactive.bg_stroke = Stroke::NONE;
        v.extreme_bg_color = Color32::TRANSPARENT;
        for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
            w.corner_radius = 0.into();
        }
        let n = if self.zones_view { zones::SLOTS } else { self.list.channels.len() };
        let out = egui::ScrollArea::both()
            .id_salt(("ch_table", self.zones_view, self.zone))
            .auto_shrink(false)
            .show_rows(ui, ROW_H, n, |ui, rows| {
                let mut left = 0.0;
                for r in rows {
                    let (rect, _) = ui.allocate_exact_size(vec2(total_w, ROW_H), Sense::hover());
                    self.row(ui, r, rect);
                    left = rect.left();
                }
                left
            });

        // The header stays put and follows the table sideways
        let painter = ui.painter_at(head);
        painter.rect_filled(head, 0, Color32::from_rgb(15, 17, 21));
        let mut x = out.inner + NUM_W; // where the rows were drawn
        for &ci in cols {
            let (_, name, w, tip) = &COLS[ci];
            let cell = Rect::from_min_size(egui::pos2(x, head.top()), vec2(*w, ROW_H));
            painter.text(cell.left_center() + vec2(6.0, 0.0), egui::Align2::LEFT_CENTER, *name, egui::FontId::proportional(13.0), crate::MUTED);
            painter.vline(x, head.y_range(), Stroke::new(1.0, GRID));
            if cell.intersects(head) {
                ui.interact(cell.intersect(head), Id::unique(("ch_head", ci)), Sense::hover()).on_hover_text(*tip);
            }
            x += w;
        }
        painter.hline(head.x_range(), head.bottom() - 0.5, Stroke::new(1.0, GRID));
    }

    fn row(&mut self, ui: &mut egui::Ui, r: usize, rect: Rect) {
        let zones = self.zones_view;
        let selected = self.sel.contains(&r);
        let fill = if selected {
            ui.visuals().selection.bg_fill.gamma_multiply(0.6)
        } else if r % 2 == 1 {
            ui.visuals().faint_bg_color
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, 0, fill);

        // Row number: click selects, Shift = range, Ctrl = toggle
        let num = Rect::from_min_size(rect.min, vec2(NUM_W, ROW_H));
        let resp = ui.interact(num, Id::unique(("ch_num", r)), Sense::click());
        let colour = if selected { Color32::WHITE } else { crate::MUTED };
        ui.painter().text(num.right_center() - vec2(8.0, 0.0), egui::Align2::RIGHT_CENTER, (r + 1).to_string(), egui::FontId::proportional(13.0), colour);
        if resp.clicked() {
            let m = ui.input(|i| i.modifiers);
            if m.shift {
                // The anchor may be from the other view or a longer list
                let n = if zones { zones::SLOTS } else { self.list.channels.len() };
                let a = self.anchor.min(n - 1);
                self.sel = (a.min(r)..=a.max(r)).collect();
            } else if m.command {
                if !self.sel.remove(&r) {
                    self.sel.insert(r);
                }
                self.anchor = r;
            } else {
                self.sel = [r].into();
                self.anchor = r;
            }
            ui.memory_mut(|m| m.stop_text_input()); // so Ctrl+C copies rows
        }

        // An empty zone slot: one button to fill it
        if zones && self.zones.slots[self.zone][r].is_none() {
            let cell = Rect::from_min_size(rect.min + vec2(NUM_W, 0.0), vec2(COLS[0].2, ROW_H)).shrink2(vec2(2.0, 1.0));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(cell).layout(egui::Layout::left_to_right(egui::Align::Center)));
            let add = egui::Button::new(RichText::new("+ Add").color(crate::MUTED)).frame(false);
            if child.add(add).on_hover_text("Put a new FM channel in this slot.").clicked() {
                self.zones.slots[self.zone][r] = Some(new_channel(r + 1));
            }
            ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, GRID));
            return;
        }

        let sites = std::mem::take(&mut self.list.sites);
        let mut x = rect.left() + NUM_W;
        for &ci in shown(zones) {
            let (col, _, w, _) = COLS[ci];
            let cell = Rect::from_min_size(egui::pos2(x, rect.top()), vec2(w, ROW_H));
            x += w;
            ui.painter().vline(cell.left(), cell.y_range(), Stroke::new(1.0, GRID));
            let ch = match zones {
                true => self.zones.slots[self.zone][r].as_mut().expect("empty slots return above"),
                false => &mut self.list.channels[r],
            };
            if !applies(ch, col, zones) {
                ui.painter().rect_filled(cell.shrink(0.5), 0, NA_FILL);
                continue;
            }
            let inner = cell.shrink2(vec2(2.0, 1.0));
            let value = get(ch, col, &sites);
            let warn = warning(ch, col);
            if is_choice(col) {
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::left_to_right(egui::Align::Center)));
                let mut picked = None;
                let mut selected = RichText::new(&value);
                if warn.is_some() {
                    selected = selected.color(crate::WARN);
                }
                let combo = egui::ComboBox::from_id_salt(("ch_combo", zones, self.zone, r, ci))
                    .width(inner.width())
                    .truncate()
                    .height(320.0)
                    .selected_text(selected)
                    .show_ui(&mut child, |ui| {
                        for o in choices(col, &sites).unwrap_or_default() {
                            if ui.selectable_label(o == value, o.as_str()).clicked() {
                                picked = Some(o);
                            }
                        }
                    });
                if let Some(w) = warn {
                    combo.response.on_hover_text(w);
                }
                if let Some(o) = picked {
                    let _ = set(ch, col, &o, &sites);
                    self.bad.retain(|&(br, bc), _| br != r || (col != Col::Mode && applies(ch, COLS[bc].0, zones)));
                }
                continue;
            }
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::centered_and_justified(egui::Direction::TopDown)));
            let id = Id::unique(("ch_cell", zones, self.zone, r, ci));
            let focused = ui.memory(|m| m.has_focus(id));
            let mut text = match (&self.edit, self.bad.get(&(r, ci))) {
                (Some((er, ec, t)), _) if focused && (*er, *ec) == (r, ci) => t.clone(),
                (_, Some((t, _))) => t.clone(),
                _ => value,
            };
            let bad = self.bad.get(&(r, ci)).map(|b| b.1.clone());
            let colour = match (&bad, warn) {
                (Some(_), _) => crate::ERR,
                (_, Some(_)) => crate::WARN,
                _ => ui.visuals().text_color(),
            };
            let resp = child.add(
                egui::TextEdit::singleline(&mut text)
                    .id(id)
                    .frame(egui::Frame::NONE)
                    .margin(vec2(4.0, 2.0))
                    .text_color(colour),
            );
            if resp.changed() {
                match set(ch, col, &text, &sites) {
                    Ok(()) => {
                        self.bad.remove(&(r, ci));
                    }
                    Err(e) => {
                        self.bad.insert((r, ci), (text.clone(), e));
                    }
                }
            }
            if resp.has_focus() {
                self.edit = Some((r, ci, text));
                ui.painter().rect_stroke(cell.shrink(1.0), 0, Stroke::new(1.5, crate::ACCENT), egui::StrokeKind::Inside);
            }
            if let Some(why) = self.bad.get(&(r, ci)).map(|b| b.1.clone()) {
                ui.painter().rect_stroke(cell.shrink(1.0), 0, Stroke::new(1.5, crate::ERR), egui::StrokeKind::Inside);
                resp.on_hover_text(why);
            } else if let Some(w) = warn {
                resp.on_hover_text(w);
            }
        }
        self.list.sites = sites;
        ui.painter().vline(x, rect.y_range(), Stroke::new(1.0, GRID));
        ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, GRID));
    }
}

fn is_choice(col: Col) -> bool {
    use Col::*;
    matches!(col, Mode | Bw | TxOk | RxTone | TxTone | DmrCc | DmrTs | DmrCall | P25Site | Power)
}

fn is_csv(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("csv"))
}

fn read_job(j: &crate::flash::Job, port: &str, incoming: &Mutex<Option<Vec<u8>>>) -> Result<String, String> {
    let stub = j.stub()?;
    let mut b = j.connect(port, &stub)?;
    let (data, _md5) = b.read_and_verify(chlist::ADDR, chlist::SIZE, &mut |d, t| j.progress(d, t))?;
    if data.iter().all(|&x| x == 0xFF) {
        return Ok("The radio has no channel list yet (the slot is empty). Re-enter burn mode before the next job.".into());
    }
    let n = List::parse(&data).map_err(|e| format!("The radio's channel list could not be read: {e}."))?.channels.len();
    *incoming.lock().unwrap_or_else(|e| e.into_inner()) = Some(data);
    Ok(format!("Read {n} channels into the table. Re-enter burn mode before the next job."))
}

fn read_zones_job(j: &crate::flash::Job, port: &str, incoming: &Mutex<Option<Vec<u8>>>) -> Result<String, String> {
    let stub = j.stub()?;
    let mut b = j.connect(port, &stub)?;
    let (data, _md5) = b.read_and_verify(zones::ADDR, zones::SIZE, &mut |d, t| j.progress(d, t))?;
    let z = Zones::parse(&data).map_err(|e| format!("The radio's zone memory holds {e}. Re-enter burn mode before the next job."))?;
    let n: usize = (0..zones::ZONES).map(|i| z.used(i)).sum();
    *incoming.lock().unwrap_or_else(|e| e.into_inner()) = Some(data);
    Ok(format!("Read {n} channels in 20 zones into the table. Re-enter burn mode before the next job."))
}

/// `what`: "12 channels", for the log
fn write_job(j: &crate::flash::Job, port: &str, addr: u32, img: &[u8], what: &str) -> Result<String, String> {
    let stub = j.stub()?;
    let mut b = j.connect(port, &stub)?;
    j.log(&format!("Writing {what} at 0x{addr:06X} ({} KB)...", img.len() / 1024));
    b.write_and_verify(addr, img, &mut |d, t| j.progress(d, t))?;
    Ok("Written and verified. Turn the radio off, unplug the cable and turn it on again: it loads them at start-up.".into())
}

#[test]
fn rows_as_text_round_trip() {
    let list = List::parse(include_bytes!("../assets/channels_test.bin")).unwrap();
    let firsts = |rows: Vec<(Channel, [String; 3])>| rows.into_iter().map(|r| r.0).collect::<Vec<_>>();
    // Every channel of every mode survives CSV and tab-separated text
    for delim in [',', '\t'] {
        let text = to_text(&list.channels, &list.sites, delim, true, false);
        let (back, errors) = from_text(&text, delim, &list.sites, false);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(firsts(back), list.channels);
    }
    // Quotes, commas, a header in another order, a bad row reported
    let mut ch = new_channel(1);
    set(&mut ch, Col::Name, "A, \"b\"", &[]).unwrap();
    set(&mut ch, Col::RxTone, "D023I", &[]).unwrap();
    let csv = to_text(std::slice::from_ref(&ch), &[], ',', false, false);
    assert!(csv.starts_with("\"A, \"\"b\"\"\",FM,146.5200,"));
    assert_eq!(firsts(from_text(&csv, ',', &[], false).0), vec![ch]);
    let (chs, errors) = from_text("Mode\tRX MHz\tName\r\nDMR\t439.125\tX\r\nFM\t\tY\r\n", '\t', &[], false);
    let chs = firsts(chs);
    assert_eq!((chs.len(), chs[0].mode, chs[0].rx_hz, chs[0].name.as_str()), (1, DMR, 439_125_000, "X"));
    assert_eq!(errors, vec!["Line 3: RX MHz is empty"]);

    // Airband: moving in makes the channel RX only and simplex; later cells of a row still win
    let mut air = new_channel(1);
    air.tx_hz = 147_120_000;
    set(&mut air, Col::Rx, "118.008333", &[]).unwrap();
    assert_eq!((air.rx_hz, air.tx_hz, air.flags), (118_008_333, 118_008_333, chlist::RX_ONLY));
    assert!([Col::Rx, Col::Tx, Col::TxOk].iter().all(|&c| warning(&air, c).is_none()));
    let mut odd = Channel { tx_hz: 145_000_000, flags: 0, ..air.clone() };
    let csv = to_text(&[air.clone(), odd.clone()], &[], ',', true, false);
    assert_eq!(firsts(from_text(&csv, ',', &[], false).0), vec![air, odd.clone()]);
    assert!(warning(&odd, Col::TxOk).is_some());
    odd.mode = DMR;
    assert!(warning(&odd, Col::Rx).is_some());

    // Zones: every mode, power and CAN survive the zones CSV
    let z = Zones::parse(include_bytes!("../assets/zones_test.bin")).unwrap();
    let (back, errors) = zones_from_csv(&zones_to_csv(&z), z.current);
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(back, z);
    // A slot twice: the first row kept, the second reported; 0 W (a radio value) is read
    let csv = "Zone,Slot,Name,RX MHz,Power\r\n1,1,A,146.5,0 W\r\n1,1,B,146.5,5 W\r\n";
    let (back, errors) = zones_from_csv(csv, 0);
    let a = back.slots[0][0].as_ref().unwrap();
    assert_eq!((a.name.as_str(), a.power, errors.len()), ("A", 0, 1));

    // UTF-8 BOM from Excel does not break Channel List or Zones CSV import
    let bom_csv = format!("\u{FEFF}{}", zones_to_csv(&z));
    let (back_bom, errors_bom) = zones_from_csv(&bom_csv, z.current);
    assert!(errors_bom.is_empty(), "{errors_bom:?}");
    assert_eq!(back_bom, z);

    // Emptied tables are saved as empty, so the old ones do not come back at the next start
    let tab = ChannelsTab::new(None, None);
    let mut full = ChannelsTab::new(None, None);
    full.zones = z.clone();
    assert_ne!(full.saved_zones(), tab.saved_zones());
    let again = ChannelsTab::new(tab.saved(), Some(tab.saved_zones()));
    assert!(tab.saved().is_some() && again.zones == Zones::default() && again.list.channels.is_empty());

    // A Super62 list keeps its warning over a restart
    full.list.super62 = true;
    assert!(ChannelsTab::new(full.saved(), None).list.super62 && !again.list.super62);

    // Empty named zone survives CSV round-trip
    let mut z_named = z.clone();
    z_named.names[5] = "EmptyNamed".into();
    let (back_named, errors_named) = zones_from_csv(&zones_to_csv(&z_named), z_named.current);
    assert!(errors_named.is_empty(), "{errors_named:?}");
    assert_eq!(back_named.names[5], "EmptyNamed");
}
