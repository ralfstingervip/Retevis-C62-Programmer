//! APRS tab: frames the radio hears (RX) go to APRS-IS / aprs.fi, and
//! packets written here are transmitted by the radio (TX).
//!
//! The radio side is the PC link: `@A 1|0` turns its APRS mode on / off,
//! `@x <base64>` queues an AX.25 frame (no FCS) for transmit, the info
//! packet's `ax` / `axn` fields report the last `@x` result, and
//! `Event::Aprs` carries each frame heard. Only a send button transmits.
//! `ok` only means queued: the info's `atx` counts frames really keyed.
//!
//! The Station card is the radio's own APRS settings (`call` `assid` `alat`
//! `alon` `asym` `apath` `acmt`, pclink_settings_c62.c): the radio's settings
//! packet fills it, a finished change goes back with `@s key value`.

use crate::map::Marker;
use crate::pclink::{Event, Fields, Link};
use crate::{ACCENT, ERR, MUTED, OK, WARN};
use base64::prelude::{BASE64_STANDARD, Engine};
use eframe::egui;
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, RichText, TextEdit};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

/// Our destination ("tocall"): experimental range, as c62_kiss.py uses.
const TOCALL: &str = "APZ062";
/// The radio takes at most this many bytes in an `@x` frame.
const MAX_FRAME: usize = 330;
const LOG_MAX: usize = 3000;
/// Stations on the map; the oldest goes first
const STATIONS_MAX: usize = 1000;
/// How long to wait for `axn` to move after an `@x`, and how many tries.
/// Measured: 1.0 s for a short frame, 2.0 s for a 330-byte one (0.9 s to
/// write the line, then the once-a-second info); 5 s rides out a lost info
/// packet, after which a resend would put the frame on the air twice.
const CONFIRM: Duration = Duration::from_secs(5);
const TRIES: u32 = 3;
/// APRS-IS servers send a `#` keepalive every ~20 s: this much silence is a dead link.
const IS_SILENCE: Duration = Duration::from_secs(60);
/// The log keeps at least this height; the cards above it scroll instead.
const LOG_MIN: f32 = 160.0;
/// The same for the map, which needs more room to be any use
const MAP_MIN: f32 = 320.0;
/// Width of the label column of the cards' forms.
const LABEL_W: f32 = 72.0;
/// Frames addressed to my callsign in the log
const ME: Color32 = Color32::from_rgb(255, 205, 90);
const ME_BG: Color32 = Color32::from_rgb(62, 50, 22);

/// The radio's symbols, by `asym` (aprs.c `symbolPresets`).
const SYMBOLS: [(&str, &str); 8] = [
    ("/[", "Walker"),
    ("/>", "Car"),
    ("/-", "House"),
    ("/k", "Truck"),
    ("/b", "Bike"),
    ("/<", "Moto"),
    ("/;", "Camp"),
    ("/#", "Digi"),
];
/// The radio's paths, by `apath` (aprs.c `pathPresets`); "" is Direct.
const PATHS: [&str; 5] = ["WIDE1-1", "WIDE1-1,WIDE2-1", "WIDE2-1", "ARISS", ""];
/// The radio keeps at most this many characters of comment (`acmt`).
const COMMENT_MAX: usize = 15;
/// A value sent with `@s` beats the radio's for this long; then `@g`, and the radio's wins.
const HOLD: Duration = Duration::from_secs(2);
/// The longest the radio is on the air with one frame (TX_MAX_MS in OpMode_APRS.cpp)
const KEYED_MAX: Duration = Duration::from_secs(4);
/// A queued frame the radio has not keyed in this long was dropped
/// (OpMode_APRS.cpp CSMA_GIVEUP_MS is 30 s; the info comes once a second).
const ON_AIR: Duration = Duration::from_secs(35);

// ---------- pure functions ----------

/// AX.25 UI frame (no FCS) to TNC2 text `SRC>DEST,DIGI1*,DIGI2:info`;
/// `None` for anything that is not an APRS UI frame.
pub fn tnc2(frame: &[u8]) -> Option<String> {
    let mut n = 0; // addresses
    loop {
        if frame.len() < (n + 1) * 7 || n == 10 {
            return None;
        }
        n += 1;
        if frame[n * 7 - 1] & 1 == 1 {
            break;
        }
    }
    let rest = &frame[n * 7..];
    if n < 2 || rest.len() < 2 || rest[0] & !0x10 != 0x03 || rest[1] != 0xF0 {
        return None;
    }
    let call = |i: usize| -> Option<String> {
        let a = &frame[i * 7..i * 7 + 7];
        let c: String = a[..6].iter().map(|b| (b >> 1) as char).collect();
        let c = c.trim_end();
        if c.is_empty() || !c.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) {
            return None;
        }
        Some(match (a[6] >> 1) & 0x0F {
            0 => c.to_string(),
            ssid => format!("{c}-{ssid}"),
        })
    };
    let mut s = format!("{}>{}", call(1)?, call(0)?);
    // TNC2 marks only the last digipeater that has repeated it
    let last_h = (2..n).rfind(|i| frame[i * 7 + 6] & 0x80 != 0);
    for i in 2..n {
        s.push(',');
        s += &call(i)?;
        if Some(i) == last_h {
            s.push('*');
        }
    }
    let info = &rest[2..];
    s.push(':');
    match std::str::from_utf8(info) {
        Ok(t) => s += t,
        Err(_) => s.extend(info.iter().map(|&b| b as char)), // Latin-1
    }
    Some(s)
}

/// A callsign valid in AX.25 (1-6 letters and digits, then `-0`..`-15`)
/// as (base, SSID), upper case.
fn parse_call(call: &str) -> Result<(String, u8), String> {
    let c = call.trim().to_uppercase();
    let (base, ssid) = c.split_once('-').unwrap_or((c.as_str(), "0"));
    if base.is_empty() || base.len() > 6 || !base.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(format!("\"{}\" is not a callsign: 1-6 letters and digits, then -SSID", call.trim()));
    }
    match ssid.parse::<u8>() {
        Ok(n) if n <= 15 && ssid.len() <= 2 && ssid.bytes().all(|b| b.is_ascii_digit()) => Ok((base.into(), n)),
        _ => Err(format!("bad SSID in \"{}\": 0 to 15", call.trim())),
    }
}

/// `CALL` or `CALL-SSID`, normalised.
fn check_call(call: &str) -> Result<String, String> {
    let (base, ssid) = parse_call(call)?;
    Ok(if ssid == 0 { base } else { format!("{base}-{ssid}") })
}

/// One 7-byte AX.25 address; `last` sets the end-of-addresses bit. A frame
/// we send has not been repeated yet, so no `*` (H bit) is taken.
fn ax25_addr(call: &str, top: u8, last: bool) -> Result<[u8; 7], String> {
    let (base, ssid) = parse_call(call)?;
    let mut a = [b' ' << 1; 7];
    for (i, b) in base.bytes().enumerate() {
        a[i] = b << 1;
    }
    a[6] = top | 0x60 | (ssid << 1) | last as u8;
    Ok(a)
}

/// The digipeaters of a comma-separated path, checked (at most 8, no `*`).
fn check_path(path: &str) -> Result<Vec<&str>, String> {
    let digis: Vec<&str> = path.split(',').map(str::trim).filter(|d| !d.is_empty()).collect();
    if digis.len() > 8 {
        return Err("at most 8 digipeaters in the path".into());
    }
    for d in &digis {
        parse_call(d).map_err(|e| format!("path: {e}"))?;
    }
    Ok(digis)
}

/// Callsign, destination, comma-separated path and info to an AX.25 UI
/// frame without FCS (control 0x03, PID 0xF0).
pub fn ax25_frame(src: &str, dest: &str, path: &str, info: &[u8]) -> Result<Vec<u8>, String> {
    let digis = check_path(path)?;
    // Destination with the AX.25 2.0 command bit, as most APRS stations send
    let mut f = ax25_addr(dest, 0x80, false)?.to_vec();
    f.extend(ax25_addr(src, 0, digis.is_empty())?);
    for (i, d) in digis.iter().enumerate() {
        f.extend(ax25_addr(d, 0, i == digis.len() - 1)?);
    }
    f.extend([0x03, 0xF0]);
    f.extend(info);
    if f.len() > MAX_FRAME {
        return Err(format!("frame too long ({} > {MAX_FRAME} bytes)", f.len()));
    }
    Ok(f)
}

/// The standard APRS-IS passcode of a callsign (SSID ignored).
pub fn passcode(call: &str) -> u16 {
    let base = call.trim().split('-').next().unwrap_or("").to_uppercase();
    let mut h: u16 = 0x73e2;
    for (i, b) in base.bytes().enumerate() {
        h ^= if i % 2 == 0 { (b as u16) << 8 } else { b as u16 };
    }
    h & 0x7fff
}

/// A passcode is empty (receive-only) or a number.
fn passcode_ok(p: &str) -> bool {
    let p = p.trim();
    p.is_empty() || (p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Symbol table (`/`, `\` or an overlay 0-9 / A-Z) and code.
fn check_symbol(s: &str) -> Result<(char, char), String> {
    let mut c = s.chars();
    match (c.next(), c.next(), c.next()) {
        (Some(t), Some(k), None)
            if (t == '/' || t == '\\' || t.is_ascii_digit() || t.is_ascii_uppercase()) && ('!'..='~').contains(&k) =>
        {
            Ok((t, k))
        }
        _ => Err("the symbol is two characters: table (/ or \\) then code".into()),
    }
}

/// Position report with a UTC timestamp, `/HHMMSShDDMM.mmN/DDDMM.mmE[comment`
/// (APRS 1.01, no messaging: the app does not ack), symbol table and code
/// from the two characters of `symbol`. 0, 0 means "not set". The time makes
/// each press a new packet: digipeaters and APRS-IS drop a copy within 30 s.
pub fn position(lat: f64, lon: f64, symbol: &str, comment: &str, (h, m, s): (u32, u32, u32)) -> Result<String, String> {
    if lat == 0.0 && lon == 0.0 {
        return Err("position not set".into());
    }
    if !(lat.abs() <= 90.0 && lon.abs() <= 180.0) {
        return Err("position out of range".into());
    }
    let (table, code) = check_symbol(symbol)?;
    let dm = |v: f64, width: usize, pos: char, neg: char| {
        let h = (v.abs() * 6000.0).round() as u64; // hundredths of a minute: 59.999' rounds to the next degree
        let hemi = if v < 0.0 && h > 0 { neg } else { pos };
        format!("{:0width$}{:02}.{:02}{hemi}", h / 6000, h % 6000 / 100, h % 100)
    };
    let comment: String = comment.chars().take(43).collect(); // the spec's limit after a position
    Ok(format!("/{h:02}{m:02}{s:02}h{}{table}{}{code}{comment}", dm(lat, 2, 'N', 'S'), dm(lon, 3, 'E', 'W')))
}

/// Degrees to the 4 decimals the radio keeps (`alat` / `alon` are 1/10000 degree).
fn round4(v: f64) -> f64 {
    (v * 1e4).round() / 1e4
}

/// What the radio takes as a comment: printable ASCII, at most 15.
fn clean_comment(s: &str) -> String {
    s.chars().filter(|c| (' '..='~').contains(c)).take(COMMENT_MAX).collect()
}

/// The radio's `call` and `assid` as `CALL-SSID`, as aprs.c `resolveSsid()`
/// means it: SSID 0 is the default -7 unless `call` holds one, 1-15 that
/// SSID, 16 none. A `call` that is no APRS callsign comes back as it is.
fn radio_call(call: &str, assid: i64) -> String {
    let Ok((base, own)) = parse_call(call) else { return call.trim().to_string() };
    let ssid = match assid {
        0 if call.contains('-') => own,
        1..=15 => assid as u8,
        16 => 0,
        _ => 7,
    };
    if ssid == 0 { base } else { format!("{base}-{ssid}") }
}

/// The radio's APRS settings in a settings packet into `cfg`, except the
/// groups `keep` holds (a change of ours the radio has not taken yet).
fn from_radio(cfg: &mut Config, f: &Fields, keep: impl Fn(&str) -> bool) {
    let num = |k: &str| f.get(k).and_then(|v| v.parse::<i64>().ok());
    if !keep("call")
        && let (Some(c), Some(s)) = (f.get("call"), num("assid"))
    {
        cfg.callsign = radio_call(c, s);
    }
    if !keep("alat")
        && let (Some(a), Some(o)) = (num("alat"), num("alon"))
    {
        (cfg.lat, cfg.lon) = (a as f64 / 1e4, o as f64 / 1e4);
    }
    if !keep("asym")
        && let Some(s) = num("asym").and_then(|i| SYMBOLS.get(usize::try_from(i).ok()?))
    {
        cfg.symbol = s.0.into();
    }
    if !keep("apath")
        && let Some(p) = num("apath").and_then(|i| PATHS.get(usize::try_from(i).ok()?))
    {
        cfg.path = p.to_string();
    }
    if !keep("acmt")
        && let Some(c) = f.get("acmt")
    {
        cfg.comment = c.clone();
    }
}

/// The `@s` lines that put a group of `cfg` on the radio, `cfg` tidied to
/// what the radio keeps; none when the value cannot go. The callsign goes
/// without SSID, the SSID as `assid` (16: none).
fn to_radio(cfg: &mut Config, group: &str) -> Vec<String> {
    match group {
        "call" => match parse_call(&cfg.callsign) {
            Ok((base, ssid)) if base != "N0CALL" => {
                cfg.callsign = if ssid == 0 { base.clone() } else { format!("{base}-{ssid}") };
                vec![format!("@s call {base}"), format!("@s assid {}", if ssid == 0 { 16 } else { ssid })]
            }
            _ => vec![],
        },
        "alat" => {
            (cfg.lat, cfg.lon) = (round4(cfg.lat), round4(cfg.lon));
            let e4 = |v: f64| (v * 1e4).round() as i32;
            vec![format!("@s alat {}", e4(cfg.lat)), format!("@s alon {}", e4(cfg.lon))]
        }
        "asym" => SYMBOLS.iter().position(|s| s.0 == cfg.symbol).map(|i| vec![format!("@s asym {i}")]).unwrap_or_default(),
        "apath" => PATHS.iter().position(|p| *p == cfg.path).map(|i| vec![format!("@s apath {i}")]).unwrap_or_default(),
        "acmt" => {
            cfg.comment = clean_comment(&cfg.comment);
            vec![format!("@s acmt {}", cfg.comment)] // empty clears it: the value is the rest of the line
        }
        _ => vec![],
    }
}

/// A saved Config from an older version, made one the radio can take.
fn normalise(mut cfg: Config) -> Config {
    if !SYMBOLS.iter().any(|s| s.0 == cfg.symbol) {
        cfg.symbol = SYMBOLS[0].0.into();
    }
    let path = cfg.path.replace(' ', "").to_uppercase();
    cfg.path = if PATHS.contains(&path.as_str()) { path } else { PATHS[1].into() };
    cfg.comment = clean_comment(&cfg.comment);
    (cfg.lat, cfg.lon) = (round4(cfg.lat), round4(cfg.lon));
    cfg
}

pub fn status(text: &str) -> String {
    format!(">{}", text.chars().take(62).collect::<String>())
}

/// `:ADDRESSEE:text{id`, the addressee padded to 9 characters.
pub fn message(to: &str, text: &str, id: u32) -> Result<String, String> {
    let to = to.trim().to_uppercase();
    if to.is_empty() || to.len() > 9 || !to.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err("the addressee is a callsign of at most 9 characters".into());
    }
    let text: String = text.chars().filter(|c| !"{|~".contains(*c)).take(67).collect();
    if text.trim().is_empty() {
        return Err("write a message first".into());
    }
    Ok(format!(":{to:<9}:{text}{{{id}"))
}

/// The iGate rule and the gated form: `SRC>DEST,PATH,qAR,MYCALL:info`, or
/// `None` when this RF packet must not go to APRS-IS.
pub fn gate_line(tnc2: &str, mycall: &str) -> Option<String> {
    let (head, info) = tnc2.split_once(':')?;
    if head.bytes().any(|b| b <= 0x20 || b >= 0x7F) {
        return None;
    }
    let info = info.split(['\r', '\n', '\0']).next().unwrap_or("");
    let path = head.split_once('>')?.1;
    let blocked = |p: &str| {
        let base = p.trim_end_matches('*').split('-').next().unwrap_or("");
        base.eq_ignore_ascii_case("TCPIP")
            || base.eq_ignore_ascii_case("TCPXX")
            || base.eq_ignore_ascii_case("NOGATE")
            || base.eq_ignore_ascii_case("RFONLY")
            || (base.len() == 3 && (base.starts_with("qA") || base.starts_with("qI")))
    };
    if info.is_empty() || info.starts_with('?') || info.starts_with('}') || path.split(',').any(blocked) {
        return None;
    }
    Some(format!("{head},qAR,{mycall}:{info}"))
}

/// Is this TNC2 line an APRS message addressed to `mycall`?
fn to_me(tnc2: &str, mycall: &str) -> bool {
    let info = tnc2.split_once(':').map_or("", |x| x.1);
    !mycall.is_empty()
        && info.starts_with(':')
        && info.get(1..10).is_some_and(|a| a.trim().eq_ignore_ascii_case(mycall))
}

/// Where a TNC2 line puts a station, object or item: (name, latitude,
/// longitude). Plain, compressed and Mic-E positions; `None` for the rest.
pub fn parse_position(tnc2: &str) -> Option<(String, f64, f64)> {
    let (head, info) = tnc2.split_once(':')?;
    let (src, path) = head.split_once('>')?;
    let dest = path.split(',').next()?;
    let b = info.as_bytes(); // by bytes: info may hold multi-byte characters
    let name = |n: &[u8]| String::from_utf8_lossy(n).trim().to_string();
    let (name, (lat, lon)) = match *b.first()? {
        b'!' | b'=' => (src.to_string(), aprs_pos(&b[1..])?),
        b'/' | b'@' => (src.to_string(), aprs_pos(b.get(8..)?)?), // after a 7-character timestamp
        b'`' | b'\'' => (src.to_string(), mic_e(dest, &b[1..])?),
        // `;NAME_____*DDHHMMz` then the position; `_` instead of `*` is a killed object
        b';' if b.get(10) == Some(&b'*') => (name(&b[1..10]), aprs_pos(b.get(18..)?)?),
        // `)NAME!` (3-9 characters) then the position; `_` instead of `!` is a killed item
        b')' => {
            let end = (4..b.len().min(11)).find(|&i| b[i] == b'!' || b[i] == b'_')?;
            if b[end] == b'_' {
                return None;
            }
            (name(&b[1..end]), aprs_pos(&b[end + 1..])?)
        }
        _ => return None,
    };
    let ok = lat.abs() <= 90.0 && lon.abs() <= 180.0 && !(lat == 0.0 && lon == 0.0) && !name.is_empty();
    ok.then_some((name, lat, lon))
}

/// A plain `DDMM.hhN/DDDMM.hhW` or a compressed `/YYYYXXXX` position.
fn aprs_pos(p: &[u8]) -> Option<(f64, f64)> {
    if p.first()?.is_ascii_digit() {
        return Some((dm(p.get(..8)?, 2, b'N', b'S')?, dm(p.get(9..18)?, 3, b'E', b'W')?));
    }
    // Compressed: symbol table, then 4 + 4 base-91 digits (13 bytes in all)
    if p.len() < 13 || !matches!(p[0], b'/' | b'\\' | b'A'..=b'Z' | b'a'..=b'j') {
        return None;
    }
    let b91 = |s: &[u8]| s.iter().try_fold(0.0, |v, &c| (33..=123).contains(&c).then(|| v * 91.0 + f64::from(c - 33)));
    Some((90.0 - b91(&p[1..5])? / 380926.0, -180.0 + b91(&p[5..9])? / 190463.0))
}

/// `DDMM.hhN` (`deg` digits of degrees) in degrees. Spaces (position
/// ambiguity) count as 0.
fn dm(s: &[u8], deg: usize, pos: u8, neg: u8) -> Option<f64> {
    if s[deg + 2] != b'.' {
        return None;
    }
    let mut v = 0.0; // DDMMhh as one number
    for &c in s[..deg + 2].iter().chain(&s[deg + 3..deg + 5]) {
        v = v * 10.0 + if c == b' ' { 0.0 } else { f64::from(c.is_ascii_digit().then(|| c - b'0')?) };
    }
    let (d, m) = ((v / 10000.0).floor(), v % 10000.0 / 100.0);
    let sign = match s[deg + 5].to_ascii_uppercase() {
        c if c == pos => 1.0,
        c if c == neg => -1.0,
        _ => return None,
    };
    (m < 60.0).then_some(sign * (d + m / 60.0))
}

/// Mic-E: the latitude and the N/S, +100 and W/E flags are in the
/// destination, the longitude in the first three info bytes.
fn mic_e(dest: &str, info: &[u8]) -> Option<(f64, f64)> {
    let d = dest.split('-').next()?.as_bytes();
    if d.len() != 6 || info.len() < 8 || !(28..=127).contains(&info[0]) || !(28..=127).contains(&info[1]) || !(28..=127).contains(&info[2]) {
        return None;
    }
    let mut v = 0.0; // DDMMhh
    for &c in d {
        let digit = match c {
            b'0'..=b'9' => c - b'0',
            b'A'..=b'J' => c - b'A',
            b'P'..=b'Y' => c - b'P',
            b'K' | b'L' | b'Z' => 0, // ambiguity
            _ => return None,
        };
        v = v * 10.0 + f64::from(digit);
    }
    let (lat, m) = ((v / 10000.0).floor(), v % 10000.0 / 100.0);
    let flag = |i: usize| (b'P'..=b'Z').contains(&d[i]);
    let mut deg = i32::from(info[0]) - 28 + if flag(4) { 100 } else { 0 };
    if (180..=189).contains(&deg) {
        deg -= 80;
    } else if (190..=199).contains(&deg) {
        deg -= 190;
    }
    let raw_min = i32::from(info[1]) - 28;
    let min = if raw_min >= 60 { raw_min - 60 } else { raw_min };
    let hun = i32::from(info[2]) - 28;
    if m >= 60.0 || !(0..=179).contains(&deg) || !(0..60).contains(&min) || !(0..100).contains(&hun) {
        return None;
    }
    let lat = lat + m / 60.0;
    let lon = f64::from(deg) + (f64::from(min) + f64::from(hun) / 100.0) / 60.0;
    Some((if flag(3) { lat } else { -lat }, if flag(5) { -lon } else { lon }))
}

/// The APRS-IS filter when the Filter box is empty: messages to me, and
/// once home is set the stations within 50 km of it, for the map. Two
/// decimals (about 1 km): the server need not know the house.
fn default_filter(call: &str, lat: f64, lon: f64) -> String {
    match lat == 0.0 && lon == 0.0 {
        true => format!("g/{call}"),
        false => format!("g/{call} r/{lat:.2}/{lon:.2}/50"),
    }
}

/// `# logresp CALL verified, server T2XYZ`: was the passcode accepted?
fn logresp(line: &str) -> Option<bool> {
    let r = line.strip_prefix("# logresp ")?;
    Some(r.split([' ', ',']).nth(1) == Some("verified"))
}

/// The radio's last `@x` result in words.
fn ax_words(ax: &str) -> &str {
    match ax {
        "ok" => "accepted, waiting for a clear channel to transmit",
        "off" => "refused: APRS mode is off",
        "band" => "refused: frequency outside the amateur bands",
        "full" => "refused: queue full",
        "bad" => "rejected (damaged)",
        "" => "none yet",
        other => other,
    }
}

/// The radio keys a frame only while its signal level is at or below this, in
/// dBm: the level of its FM squelch setting, never under -97 (OpMode_APRS.cpp
/// CSMA, `sql_levelToDbm` in utils.h). Above it the channel counts as busy.
fn clear_at(sql: i32) -> i32 {
    (-109 + 3 * sql.clamp(0, 15)).max(-97)
}

/// The lowest squelch setting whose level is 6 dB over a channel reading.
fn squelch_over(dbm: i32) -> Option<i32> {
    (1..=15).find(|&s| clear_at(s) >= dbm + 6)
}

/// An APRS frequency typed in MHz, in Hz, if the radio takes it for `@s af`:
/// the bands of `aprs_txAllowed()` (aprs.c). The radio's 0 (its default) is
/// not offered: the user types the frequency.
fn af_hz(mhz: &str) -> Option<u32> {
    let hz = (mhz.trim().parse::<f64>().ok()? * 1e6).round();
    ((144e6..=148e6).contains(&hz) || (420e6..=450e6).contains(&hz)).then_some(hz as u32)
}

// ---------- APRS-IS client ----------

enum IsMsg {
    Line(String),
    Status(String),
    /// The server answered the login: verified (passcode accepted) and its words
    LoggedIn(bool, String),
    Closed(String),
}

/// A connection to APRS-IS: a thread owns the socket. Dropping this ends it.
struct Is {
    tx: Sender<String>,
    rx: Receiver<IsMsg>,
}

// ponytail: no auto-reconnect; the user presses Connect again. Add a retry
// loop with backoff in is_run's caller if unattended gating matters.
fn is_connect(server: String, login: String, ctx: egui::Context) -> Is {
    let (to_ui, rx) = mpsc::sync_channel(512);
    let (tx, from_ui) = mpsc::channel();
    std::thread::spawn(move || {
        let say = |m: IsMsg| {
            match m {
                IsMsg::Line(_) => {
                    let _ = to_ui.try_send(m);
                }
                other => {
                    let _ = to_ui.send(other);
                }
            }
            ctx.request_repaint();
        };
        let why = is_run(&server, login, &from_ui, &say);
        say(IsMsg::Closed(why));
    });
    Is { tx, rx }
}

/// Moves what the UI queued into `out`; false once the UI dropped the connection.
fn take(from_ui: &Receiver<String>, out: &mut Vec<String>) -> bool {
    loop {
        match from_ui.try_recv() {
            Ok(line) => out.push(line),
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => return false,
        }
    }
}

/// Runs the connection until it ends; returns why it ended. Every wait is
/// bounded, so a Disconnect ends the thread within seconds.
fn is_run(server: &str, login: String, from_ui: &Receiver<String>, say: &dyn Fn(IsMsg)) -> String {
    let server = if server.contains(':') { server.to_string() } else { format!("{server}:14580") };
    let addrs: Vec<_> = match server.to_socket_addrs() {
        Ok(a) => a.collect(),
        Err(e) => return format!("Cannot find {server}: {e}"),
    };
    let mut out = vec![login];
    let mut why = format!("Cannot find {server}");
    let mut stream = None;
    for a in addrs {
        if !take(from_ui, &mut out) {
            return "Disconnected".into();
        }
        match TcpStream::connect_timeout(&a, Duration::from_secs(5)) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => why = format!("Cannot connect to {server}: {e}"),
        }
    }
    let Some(stream) = stream else { return why };
    say(IsMsg::Status("Connected, logging in...".into()));
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let mut reader = BufReader::new(&stream);
    let mut buf = Vec::new();
    let mut discarding = false;
    let mut heard = Instant::now();
    loop {
        if !take(from_ui, &mut out) {
            return "Disconnected".into();
        }
        for line in out.drain(..) {
            if let Err(e) = (&stream).write_all(format!("{line}\r\n").as_bytes()) {
                return format!("Connection lost: {e}");
            }
        }
        if heard.elapsed() > IS_SILENCE {
            return "Connection lost: the server stopped answering".into();
        }
        let limit = 4097usize.saturating_sub(buf.len()).max(1) as u64;
        match reader.by_ref().take(limit).read_until(b'\n', &mut buf) {
            Ok(0) => return "Connection lost: the server closed it".into(),
            Ok(_) if buf.ends_with(b"\n") => {
                heard = Instant::now();
                if !discarding {
                    let line = String::from_utf8_lossy(&buf).trim_end().to_string();
                    if let Some(ok) = logresp(&line) {
                        say(IsMsg::LoggedIn(ok, line["# logresp ".len()..].to_string()));
                    } else if !line.starts_with('#') && !line.is_empty() {
                        say(IsMsg::Line(line));
                    }
                }
                buf.clear();
                discarding = false;
            }
            Ok(_) => {
                if buf.len() > 4096 {
                    buf.clear();
                    discarding = true; // drop remainder of oversized line until next LF
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) => return format!("Connection lost: {e}"),
        }
    }
}

// ---------- the tab ----------

/// Saved between runs (callsign, passcode, server, position...). The
/// station fields are the radio's own while it is connected.
#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Config {
    callsign: String,
    passcode: String,
    server: String,
    filter: String,
    lat: f64,
    lon: f64,
    comment: String,
    symbol: String,
    path: String,
    /// Gate what the radio hears to APRS-IS
    gate: bool,
    /// Send routes
    via_rf: bool,
    via_is: bool,
    /// The bottom card shows the map, not the log
    map: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            callsign: String::new(),
            passcode: String::new(),
            server: "rotate.aprs2.net:14580".into(),
            filter: String::new(), // empty: default_filter() on Connect
            lat: 0.0,
            lon: 0.0,
            comment: String::new(),
            symbol: "/[".into(),
            path: "WIDE1-1,WIDE2-1".into(),
            gate: false,
            via_rf: true,
            via_is: false,
            map: false,
        }
    }
}

/// An `@x` frame waiting for the radio to confirm it through `axn`.
struct Pending {
    frame: Vec<u8>,
    base: u64,
    at: Instant,
    tries: u32,
}

/// One log row. `tag`: RF (heard by the radio), IS (from the internet), TX (sent).
struct LogLine {
    time: String,
    tag: &'static str,
    text: String,
    me: bool,
}

/// A station, object or item with a position, for the map.
struct Station {
    name: String,
    lat: f64,
    lon: f64,
    /// Heard by the radio, not from the internet
    rf: bool,
    /// The time and the line, shown on hover
    hover: String,
}

pub struct AprsTab {
    cfg: Config,
    /// Latest radio info fields (merged: a short info keeps the old APRS ones)
    info: Fields,
    last_seq: Option<u32>,
    queue: VecDeque<Vec<u8>>,
    pending: Option<Pending>,
    is: Option<Is>,
    /// Callsign used to log in to APRS-IS (used for qAR gating even if Station changes)
    is_call: String,
    /// What the server or the connection said last
    is_status: String,
    /// Some(verified) once the server answered the login
    is_login: Option<bool>,
    /// The last connection ended by itself, not by Disconnect
    is_failed: bool,
    gated: u32,
    log: VecDeque<LogLine>,
    status_text: String,
    msg_to: String,
    msg_text: String,
    msg_id: u32,
    /// Oldest first; not saved between runs
    stations: Vec<Station>,
    map: crate::map::Map,
    /// The map was shown once (and centred on home if set)
    map_shown: bool,
    /// "Set home" is armed: the next click on the map is the position
    picking: bool,
    /// Station groups changed here: `None` not sent yet, `Some` sent at
    /// (the radio's value for them waits until HOLD has passed)
    edits: Vec<(&'static str, Option<Instant>)>,
    /// The group whose editor is in use (focused, dragged): not sent yet
    busy: Option<&'static str>,
    /// The first settings packet since Connect has been seen
    synced: bool,
    /// Frames the radio accepted and has not keyed yet, and since when
    owed: u64,
    owed_at: Instant,
    /// The Radio card's "Last send": what became of the last frame
    last_send: (String, Color32),
    /// The tab's Turn off was pressed: APRS mode going off is expected
    asked_off: bool,
    /// The radio's squelch setting, and its last signal levels on the APRS
    /// frequency (dBm): together they say whether it will key (`clear_at`)
    sql: Option<i32>,
    rssi: VecDeque<i32>,
    /// The Frequency box while typed in; the `af` sent (Hz) and when: shown
    /// until HOLD has passed, then the radio's info wins
    af_text: Option<String>,
    af_sent: Option<(u32, Instant)>,
}

impl AprsTab {
    pub fn new(cfg: Config) -> Self {
        // Message ids start somewhere new each run: receivers drop a repeated id as a duplicate
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        Self {
            cfg: normalise(cfg),
            info: Fields::new(),
            last_seq: None,
            queue: VecDeque::new(),
            pending: None,
            is: None,
            is_call: String::new(),
            is_status: String::new(),
            is_login: None,
            is_failed: false,
            gated: 0,
            log: VecDeque::new(),
            status_text: String::new(),
            msg_to: String::new(),
            msg_text: String::new(),
            msg_id: (secs % 99999) as u32,
            stations: Vec::new(),
            map: crate::map::Map::new(),
            map_shown: false,
            picking: false,
            edits: Vec::new(),
            busy: None,
            synced: false,
            owed: 0,
            owed_at: Instant::now(),
            last_send: ("none yet".into(), MUTED),
            asked_off: false,
            sql: None,
            rssi: VecDeque::new(),
            af_text: None,
            af_sent: None,
        }
    }

    /// The channel never read clear lately: (its lowest level, the level the
    /// radio keys at). The radio then holds a frame 30 s and drops it.
    fn busy(&self) -> Option<(i32, i32)> {
        if self.rssi.len() < 3 {
            return None;
        }
        let (low, limit) = (*self.rssi.iter().min()?, clear_at(self.sql?));
        (low > limit).then_some((low, limit))
    }

    /// The busy channel in words, for the log; empty when it is clear.
    fn busy_note(&self) -> String {
        let Some((low, limit)) = self.busy() else { return String::new() };
        let fix = match squelch_over(low) {
            Some(s) => format!("Squelch {s} or more clears it for the next send (button on the Radio card; it drops a frame still waiting)"),
            None => "No squelch setting is above that".into(),
        };
        format!(". The radio reads {low} dBm on the channel and transmits only at {limit} dBm or below, the level of its squelch setting. {fix}")
    }

    /// A Station group was changed here: it goes to the radio once its editor is let go.
    fn mark(&mut self, group: &'static str) {
        self.edits.retain(|e| e.0 != group);
        self.edits.push((group, None));
    }

    /// Put a Station group on the radio if the value can go. Not connected:
    /// the change stays marked and goes over on Connect.
    fn push(&mut self, link: Option<&Link>, group: &'static str) {
        let lines = to_radio(&mut self.cfg, group);
        let Some(link) = link else { return };
        self.edits.retain(|e| e.0 != group);
        if lines.is_empty() {
            return;
        }
        for l in &lines {
            link.send(l);
        }
        self.edits.push((group, Some(Instant::now())));
    }

    /// A line about the radio's transmit, also shown as the Radio card's "Last send".
    fn tx_log(&mut self, text: String, state: &str, colour: Color32) {
        self.last_send = (state.into(), colour);
        self.log("TX", text);
    }

    /// A setting was just sent while a frame waited in the radio: since v2.5.0 that drops the frame
    fn dropped_by(&mut self, what: &str) {
        if std::mem::take(&mut self.owed) > 0 {
            self.tx_log(format!("radio: the waiting frame is dropped by the {what} change, NOT transmitted. Send it again"), "NOT transmitted: a setting was changed", ERR);
        }
    }

    /// Home (my position), if set.
    fn home(&self) -> Option<(f64, f64)> {
        (self.cfg.lat != 0.0 || self.cfg.lon != 0.0).then_some((self.cfg.lat, self.cfg.lon))
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    fn call(&self) -> Result<String, String> {
        if self.cfg.callsign.trim().is_empty() {
            return Err("set your callsign first".into());
        }
        match check_call(&self.cfg.callsign)? {
            c if c.split('-').next() == Some("N0CALL") => Err("N0CALL is a placeholder: set your callsign".into()),
            c => Ok(c),
        }
    }

    fn axn(&self) -> Option<u64> {
        self.info.get("axn")?.parse().ok()
    }

    fn log(&mut self, tag: &'static str, text: String) {
        let (_, _, _, h, m, s) = crate::utc_now();
        // Stations for the map: what the radio hears and what APRS-IS sends. Parsed
        // before the control characters go: Mic-E has them in its longitude.
        let station = if matches!(tag, "RF" | "IS") { parse_position(&text) } else { None };
        // One row each: control characters (a CR at the end of a frame) become spaces
        let text: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        let me = to_me(&text, &self.call().unwrap_or_default());
        let time = format!("{h:02}:{m:02}:{s:02}");
        if let Some((name, lat, lon)) = station {
            let was_rf = self.stations.iter().any(|s| s.name == name && s.rf);
            self.stations.retain(|s| s.name != name);
            let rf = tag == "RF" || was_rf;
            let from = if tag == "RF" { "heard by the radio" } else { "from the internet" };
            let hover = format!("{time} UTC, {from}\n{text}");
            self.stations.push(Station { name, lat, lon, rf, hover });
            if self.stations.len() > STATIONS_MAX {
                self.stations.remove(0);
            }
        }
        self.log.push_back(LogLine { time, tag, text, me });
        while self.log.len() > LOG_MAX {
            self.log.pop_front();
        }
    }

    /// Take what APRS-IS sent. Lines from the internet are only shown.
    fn poll_is(&mut self) {
        let Some(is) = &self.is else { return };
        let msgs: Vec<IsMsg> = is.rx.try_iter().collect();
        for m in msgs {
            match m {
                IsMsg::Line(l) => self.log("IS", l),
                IsMsg::Status(s) => self.is_status = s,
                IsMsg::LoggedIn(ok, s) => {
                    self.is_login = Some(ok);
                    self.is_status = s;
                }
                IsMsg::Closed(why) => {
                    self.is = None;
                    self.is_call.clear();
                    self.is_login = None;
                    self.is_failed = true;
                    self.is_status = why;
                }
            }
        }
    }

    /// Called for every radio event, also while the tab is not shown.
    pub fn on_event(&mut self, ev: &Event) {
        self.poll_is();
        match ev {
            Event::Aprs { seq, frame } => {
                let seq = *seq;
                if self.last_seq == Some(seq) {
                    return; // seen already
                }
                if let Some(last) = self.last_seq
                    && seq > last.saturating_add(1)
                {
                    self.log("RF", format!("({} frames missed)", seq - last - 1));
                }
                self.last_seq = Some(seq);
                let Some(text) = tnc2(frame) else { return };
                self.log("RF", text.clone());
                // Only RF to internet, only with a verified login: never the other way
                if self.cfg.gate
                    && self.is_login == Some(true)
                    && let Some(is) = &self.is
                    && !self.is_call.is_empty()
                    && let Some(line) = gate_line(&text, &self.is_call)
                {
                    let _ = is.tx.send(line);
                    self.gated += 1;
                }
            }
            Event::Status(f) => {
                // The level is the APRS frequency's only while APRS mode has the radio
                if self.info.get("aprs").is_some_and(|v| v == "1")
                    && let Some(r) = f.get("r").and_then(|v| v.parse().ok())
                {
                    self.rssi.push_back(r);
                    if self.rssi.len() > 8 {
                        self.rssi.pop_front();
                    }
                }
            }
            Event::Settings(f) => {
                self.sql = f.get("sql").and_then(|v| v.parse().ok()).or(self.sql);
                // First packet since Connect: the radio wins, but where it has
                // no callsign or no position and the tab has, the tab's goes over
                if !self.synced {
                    self.synced = true;
                    let no_call = f.get("call").is_some_and(|c| parse_call(c).map_or(c.trim().is_empty(), |(b, _)| b == "N0CALL"));
                    if no_call && self.call().is_ok() {
                        self.mark("call");
                    }
                    let zero = |k| f.get(k).map(String::as_str) == Some("0");
                    if zero("alat") && zero("alon") && self.home().is_some() {
                        self.mark("alat");
                    }
                }
                let edits = &self.edits;
                from_radio(&mut self.cfg, f, |g| edits.iter().any(|e| e.0 == g && e.1.is_none_or(|t| t.elapsed() < HOLD)));
            }
            Event::Info(f) => {
                let atx = |i: &Fields| i.get("atx").and_then(|v| v.parse::<u64>().ok());
                let (was_on, atx_was) = (self.info.get("aprs").is_some_and(|v| v == "1"), atx(&self.info));
                let af_was = self.info.get("af").cloned();
                self.info.extend(f.iter().map(|(k, v)| (k.clone(), v.clone())));
                let axn = self.axn();
                let mut result = None;
                if let Some(p) = &mut self.pending
                    && let Some(n) = axn
                    && n != p.base
                {
                    let ax = self.info.get("ax").cloned().unwrap_or_default();
                    if ax == "bad" && p.tries < TRIES {
                        p.base = n; // retry immediately on next tick
                        p.at = Instant::now().checked_sub(CONFIRM).unwrap_or(p.at);
                    } else {
                        result = Some(ax);
                    }
                }
                if let Some(ax) = result {
                    self.pending = None;
                    if ax == "ok" {
                        // Queued only: it waits for a clear channel, atx says when it is keyed
                        if self.owed == 0 {
                            self.owed_at = Instant::now(); // a later frame does not restart the first one's wait
                        }
                        self.owed += 1;
                    }
                    let note = if ax == "ok" { self.busy_note() } else { String::new() };
                    let colour = if ax == "ok" { WARN } else { ERR };
                    self.tx_log(format!("radio: {}{note}", ax_words(&ax)), ax_words(&ax), colour);
                }
                // ponytail: a rise is put to our frames first; the radio's own
                // beacon keyed while ours waits is taken for ours. Fine for a log.
                if let (Some(a), Some(b)) = (atx_was, atx(&self.info))
                    && b > a
                {
                    let ours = (b - a).min(self.owed);
                    self.owed -= ours;
                    self.owed_at = Instant::now(); // the next queued frame's 30 s start now
                    if ours > 0 {
                        self.tx_log("radio: transmitted, the frame is on the air".into(), "on the air", OK);
                    }
                    if b - a > ours {
                        self.log("TX", format!("radio: transmitted {} frame(s) of its own (its beacon or a message ack)", b - a - ours));
                    }
                }
                let on = self.info.get("aprs").is_some_and(|v| v == "1");
                if on != was_on || self.info.get("af") != af_was.as_ref() {
                    self.rssi.clear(); // the levels were another frequency's
                }
                if was_on && !on {
                    if !self.asked_off {
                        self.log(
                            "TX",
                            "radio: APRS mode went off on the radio: a key, PTT or low battery takes it off its APRS screens. \
                             Turn it on again to send"
                                .into(),
                        );
                    }
                    if self.owed > 0 {
                        let n = std::mem::take(&mut self.owed);
                        self.tx_log(format!("radio: {n} frame(s) waiting to transmit are gone, NOT transmitted"), "NOT transmitted: APRS mode off", ERR);
                    }
                }
                if !on {
                    self.asked_off = false;
                }
            }
            _ => {}
        }
    }

    /// Runs every frame (main.rs `logic`). Takes APRS-IS lines, sends queued
    /// `@x` frames one at a time, and resends one the radio did not confirm
    /// (its UART is polled and can drop characters).
    pub fn tick(&mut self, link: Option<&Link>) {
        self.poll_is();
        // Station changes go to the radio once their editor is let go (on Connect if not connected),
        // and not while it has a frame to transmit: since v2.5.0 a changed setting drops that frame,
        // also on the air (`atx` rises when it is keyed, `owed_at` with it)
        let sending = self.pending.is_some() || self.owed > 0 || self.owed_at.elapsed() < KEYED_MAX;
        let ready: Vec<_> =
            self.edits.iter().filter(|e| !sending && e.1.is_none() && Some(e.0) != self.busy).map(|e| e.0).collect();
        for g in ready {
            self.push(link, g);
        }
        self.busy = None; // the Station card sets it again while shown
        let Some(link) = link else {
            // Disconnected (by the button or the cable): nothing is left to send to
            if self.pending.is_some() || !self.queue.is_empty() {
                self.tx_log("radio disconnected, not sent".into(), "not sent: radio disconnected", ERR);
            }
            if self.owed > 0 {
                let n = std::mem::take(&mut self.owed);
                let text = format!("radio disconnected: {n} frame(s) were waiting for a clear channel; whether they went out is not known");
                self.tx_log(text, "unknown: radio disconnected", WARN);
            }
            self.pending = None;
            self.queue.clear();
            self.info.clear();
            self.rssi.clear();
            self.sql = None;
            self.last_seq = None;
            self.edits.retain(|e| e.1.is_none());
            self.synced = false;
            self.asked_off = false;
            self.af_text = None;
            self.af_sent = None;
            return;
        };
        // The radio's info has had time to show a new frequency
        if let Some((hz, at)) = self.af_sent
            && at.elapsed() > HOLD
        {
            self.af_sent = None;
            if self.info.get("af").and_then(|v| v.parse().ok()) != Some(hz) {
                let text = format!("radio: APRS frequency {:.4} MHz not taken (it needs Ultra 62 v2.2.0 or later)", hz as f64 / 1e6);
                self.log("TX", text);
            }
        }
        if let Some(p) = &self.pending
            && p.at.elapsed() >= CONFIRM
        {
            let p = self.pending.take().unwrap();
            if p.tries >= TRIES {
                self.tx_log(format!("radio: no answer after {TRIES} tries, not sent"), "not sent: no answer from the radio", ERR);
            } else {
                self.log("TX", format!("radio: no answer yet, sending the frame again (try {} of {TRIES})", p.tries + 1));
                self.radio_send(link, p.frame, p.tries);
            }
        }
        // A frame right behind a setting could be dropped by it: it waits HOLD
        if self.pending.is_none()
            && self.edits.iter().all(|e| e.1.is_none())
            && let Some(f) = self.queue.pop_front()
        {
            self.radio_send(link, f, 0);
        }
        if self.owed > 0 && self.owed_at.elapsed() > ON_AIR {
            self.owed -= 1;
            self.owed_at = Instant::now();
            // Dropped frames are not in the info packet: this is a deduction from atx
            let text = "radio: no transmit seen for 35 s, so probably NOT transmitted: no clear channel for 30 s \
                        (a signal above the squelch level; a higher squelch setting raises that level), \
                        a setting was changed while it waited, or transmit is disabled. The radio's screen says \"Ch busy - dropped\" when it drops a frame";
            self.tx_log(format!("{text}{}", self.busy_note()), "probably NOT transmitted (see the log)", ERR);
        }
        // A change the radio had time to take: ask, and its answer wins
        let n = self.edits.len();
        self.edits.retain(|e| e.1.is_none_or(|t| t.elapsed() < HOLD));
        if self.edits.len() < n {
            link.send("@g");
        }
    }

    fn radio_send(&mut self, link: &Link, frame: Vec<u8>, tries: u32) {
        let Some(base) = self.axn() else {
            self.tx_log(
                "radio: has not reported its APRS state (axn) yet, not sent".into(),
                "not sent: waiting for radio APRS state",
                ERR,
            );
            return;
        };
        link.send(&format!("@x {}", BASE64_STANDARD.encode(&frame)));
        self.pending = Some(Pending { frame, base, at: Instant::now(), tries: tries + 1 });
    }

    /// Why the radio cannot transmit now, if it cannot.
    fn rf_ready(&self, link: Option<&Link>) -> Result<(), &'static str> {
        match (link, self.info.get("aprs").map(String::as_str)) {
            (None, _) => Err("connect to the radio first"),
            (_, Some("1")) => Ok(()),
            _ => Err("turn the radio's APRS mode on first"),
        }
    }

    /// Why APRS-IS will not take a packet now, if it will not.
    fn is_ready(&self) -> Result<(), &'static str> {
        match (&self.is, self.is_login) {
            (None, _) => Err("connect to APRS-IS first"),
            (_, None) => Err("APRS-IS is still logging in"),
            (_, Some(false)) => Err("APRS-IS takes packets only with a valid passcode"),
            (_, Some(true)) => Ok(()),
        }
    }

    /// Why no send button works now: no callsign, no route, or no route ready.
    fn send_block(&self, link: Option<&Link>) -> Option<String> {
        if let Err(e) = self.call() {
            return Some(e);
        }
        let mut why = Vec::new();
        for (on, r) in [(self.cfg.via_rf, self.rf_ready(link)), (self.cfg.via_is, self.is_ready())] {
            match r {
                Ok(()) if on => return None,
                Err(e) if on => why.push(e),
                _ => {}
            }
        }
        Some(match why.is_empty() {
            true => "tick Radio or Internet".into(),
            false => why.join("; "),
        })
    }

    /// The user pressed a send button: route `info` as ticked.
    fn send(&mut self, info: String, link: Option<&Link>) {
        let call = match self.call() {
            Ok(c) => c,
            Err(e) => return self.log("TX", format!("not sent: {e}")),
        };
        let info = info.replace(['\r', '\n', '\0'], " ");
        if self.cfg.via_rf {
            match self.rf_ready(link).map_err(String::from).and_then(|_| ax25_frame(&call, TOCALL, &self.cfg.path, info.as_bytes())) {
                Ok(f) => {
                    let text = tnc2(&f).unwrap_or_default();
                    match self.queue.len() + usize::from(self.pending.is_some()) {
                        0 => self.log("TX", format!("{text} (radio)")),
                        n => self.log("TX", format!("{text} (radio, queued here behind {n} frame(s) the radio has not confirmed)")),
                    }
                    self.queue.push_back(f);
                }
                Err(e) => self.log("TX", format!("not sent by radio: {e}")),
            }
        }
        if self.cfg.via_is {
            let line = format!("{call}>{TOCALL},TCPIP*:{info}");
            match (self.is_ready(), &self.is) {
                (Ok(()), Some(is)) => {
                    let _ = is.tx.send(line.clone());
                    self.log("TX", format!("{line} (internet)"));
                }
                (Err(e), _) => self.log("TX", format!("not sent to the internet: {e}")),
                _ => {}
            }
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, link: Option<&Link>) {
        if self.pending.is_some() || !self.queue.is_empty() || !self.edits.is_empty() || self.owed > 0 || self.af_sent.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(300));
        }
        // Cards on top, the log below with the height left (never under LOG_MIN):
        // a short window scrolls the whole page once.
        let view_h = ui.available_height();
        egui::ScrollArea::vertical().id_salt("aprs_page").auto_shrink(false).show(ui, |ui| {
            let s = ui.spacing_mut(); // denser than the other tabs: five cards share this one
            s.item_spacing.y = 4.0;
            s.interact_size.y = 24.0;
            s.button_padding.y = 3.0;
            let top = ui.cursor().top();
            ui.columns_const::<2, _>(|[left, right]| {
                self.station_card(left, link.is_some());
                self.send_card(left, link);
                self.radio_card(right, link);
                self.internet_card(right);
            });
            let min = if self.cfg.map { MAP_MIN } else { LOG_MIN };
            self.log_card(ui, (view_h - (ui.cursor().top() - top)).max(min));
        });
    }

    /// The radio's own APRS settings: a change is marked here and sent by tick() once let go.
    fn station_card(&mut self, ui: &mut egui::Ui, connected: bool) {
        let (symbol, path) = (self.cfg.symbol.clone(), self.cfg.path.clone());
        let mut changed = Vec::new();
        let mut busy = None;
        let mut watch = |r: egui::Response, group: &'static str| {
            if r.changed() {
                changed.push(group);
            }
            if r.has_focus() || r.dragged() {
                busy = Some(group);
            }
            r
        };
        crate::card(ui, "Station", |ui| {
            let w = (ui.available_width() - LABEL_W - 12.0).max(120.0); // editor column
            form(ui, "aprs_station", |ui| {
                ui.label("Callsign");
                ui.horizontal(|ui| {
                    let r = ui.add(TextEdit::singleline(&mut self.cfg.callsign).char_limit(9).hint_text("CALL-SSID").desired_width(110.0));
                    watch(r, "call").on_hover_text("CALL-SSID. Without -SSID the radio's SSID becomes None");
                    match self.call() {
                        Ok(c) => {
                            ui.hyperlink_to("aprs.fi", format!("https://aprs.fi/#!call=a%2F{c}"))
                                .on_hover_text("Show this station on aprs.fi");
                        }
                        Err(_) if self.cfg.callsign.trim().is_empty() => {
                            ui.label(RichText::new("needed to send").color(MUTED).small());
                        }
                        Err(e) => {
                            ui.label(RichText::new("invalid").color(ERR).small()).on_hover_text(e);
                        }
                    }
                });
                ui.end_row();

                ui.label("Position");
                ui.horizontal(|ui| {
                    ui.spacing_mut().button_padding.x = 6.0; // two numbers and Map in the narrowest window
                    for (v, max, hint) in [
                        (&mut self.cfg.lat, 90.0, "Latitude, decimal degrees: south is negative"),
                        (&mut self.cfg.lon, 180.0, "Longitude, decimal degrees: west is negative"),
                    ] {
                        let d = egui::DragValue::new(v).range(-max..=max).speed(0.0001).max_decimals(4).suffix("°");
                        watch(ui.add(d), "alat").on_hover_text(hint);
                    }
                    if ui.small_button("Map").on_hover_text("Pick the position on the map below").clicked() {
                        self.cfg.map = true;
                        self.picking = true;
                    }
                    if self.home().is_none() && w >= 300.0 {
                        ui.label(RichText::new("not set").color(MUTED).small());
                    }
                });
                ui.end_row();

                ui.label("Symbol");
                let name = SYMBOLS.iter().find(|s| s.0 == self.cfg.symbol).map_or("?", |s| s.1);
                let text = format!("{name}   {}", self.cfg.symbol);
                egui::ComboBox::from_id_salt("aprs_symbol").selected_text(text).width(w.min(150.0)).show_ui(ui, |ui| {
                    for (code, name) in SYMBOLS {
                        ui.selectable_value(&mut self.cfg.symbol, code.to_string(), format!("{name}   {code}"));
                    }
                });
                ui.end_row();

                ui.label("Path");
                let name = |p: &str| if p.is_empty() { "Direct (no digipeater)".to_string() } else { p.to_string() };
                egui::ComboBox::from_id_salt("aprs_path").selected_text(name(&self.cfg.path)).width(w.min(180.0)).show_ui(ui, |ui| {
                    for path in PATHS {
                        ui.selectable_value(&mut self.cfg.path, path.to_string(), name(path));
                    }
                });
                ui.end_row();

                ui.label("Comment");
                let r = ui.add(TextEdit::singleline(&mut self.cfg.comment).char_limit(COMMENT_MAX).hint_text("sent with the position").desired_width(w));
                watch(r, "acmt").on_hover_text("At most 15 characters, plain ASCII: what the radio keeps");
                ui.end_row();
            });
            let note = match connected {
                true => "The radio's own APRS settings: a change is saved in the radio.",
                false => "Kept here. A change made now goes to the radio on Connect.",
            };
            ui.label(RichText::new(note).color(MUTED).small());
        });
        // A pick in the radio's lists is a finished change
        if self.cfg.symbol != symbol {
            changed.push("asym");
        }
        if self.cfg.path != path {
            changed.push("apath");
        }
        for g in changed {
            self.mark(g);
        }
        self.busy = busy;
    }

    fn send_card(&mut self, ui: &mut egui::Ui, link: Option<&Link>) {
        let mut to_send = None;
        crate::card(ui, "", |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Send").size(16.0).strong());
                ui.add_space(12.0);
                ui.checkbox(&mut self.cfg.via_rf, "Radio (RF)").on_hover_text("The radio transmits it on its APRS frequency");
                ui.checkbox(&mut self.cfg.via_is, "Internet (APRS-IS)");
            });
            let w = (ui.available_width() - LABEL_W - 12.0).max(160.0);
            let block = self.send_block(link);
            let (_, _, _, h, m, s) = crate::utc_now();
            let pos = position(self.cfg.lat, self.cfg.lon, &self.cfg.symbol, &self.cfg.comment, (h, m, s));
            let msg = message(&self.msg_to, &self.msg_text, self.msg_id % 99999 + 1);
            // A send button: enabled only when it can go somewhere, saying why not on hover
            let mut send = |ui: &mut egui::Ui, text: &str, what: Result<String, String>| {
                let why = block.clone().or(what.as_ref().err().cloned());
                let r = ui.add_enabled(why.is_none(), egui::Button::new(text)).on_disabled_hover_text(why.unwrap_or_default());
                if r.clicked() {
                    to_send = what.ok();
                }
            };
            form(ui, "aprs_send", |ui| {
                ui.label("Position");
                ui.horizontal(|ui| {
                    send(ui, "Send position", pos.clone());
                    // The time as its format: a preview that does not tick every second
                    let (text, colour) = match &pos {
                        Ok(p) => (format!("/HHMMSSh{}", &p[8..]), MUTED),
                        Err(e) => (e.clone(), WARN),
                    };
                    ui.add(egui::Label::new(RichText::new(text).color(colour).small()).truncate());
                });
                ui.end_row();

                ui.label("Status");
                ui.horizontal(|ui| {
                    ui.add(TextEdit::singleline(&mut self.status_text).char_limit(62).hint_text("status text").desired_width(w - 72.0));
                    let st = match self.status_text.trim() {
                        "" => Err("write a status first".into()),
                        t => Ok(status(t)),
                    };
                    send(ui, "Send", st);
                });
                ui.end_row();

                ui.label("Message");
                ui.horizontal(|ui| {
                    ui.add(TextEdit::singleline(&mut self.msg_to).char_limit(9).hint_text("to").desired_width(80.0));
                    ui.add(TextEdit::singleline(&mut self.msg_text).char_limit(67).hint_text("message").desired_width(w - 160.0));
                    send(ui, "Send", msg.clone());
                });
                ui.end_row();
            });
            // Where a press goes, in words
            let line = match &block {
                Some(why) => RichText::new(format!("Cannot send: {why}")).color(WARN),
                None => {
                    let mut to = Vec::new();
                    if self.cfg.via_rf && self.rf_ready(link).is_ok() {
                        let path = match self.cfg.path.as_str() {
                            "" => "direct".to_string(),
                            p => format!("via {p}"),
                        };
                        to.push(format!("transmitted by the radio on {} MHz once the channel is clear, {path}", self.mhz()));
                    }
                    if self.cfg.via_is && self.is_ready().is_ok() {
                        to.push("sent to APRS-IS".into());
                    }
                    RichText::new(format!("A press is {}.", to.join(" and "))).color(MUTED)
                }
            };
            ui.label(line.small());
        });
        if let Some(info) = to_send {
            if info.starts_with(':') {
                self.msg_id = self.msg_id % 99999 + 1;
            }
            self.send(info, link);
            self.tick(link);
        }
    }

    /// The radio's APRS frequency in MHz, or "?"
    fn mhz(&self) -> String {
        let hz = self.info.get("af").and_then(|v| v.parse::<f64>().ok());
        hz.map_or("?".into(), |hz| format!("{:.4}", hz / 1e6))
    }

    /// The radio's APRS frequency (`af`), editable: a finished entry in its
    /// bands goes over as `@s af <Hz>` (firmware v2.2.0), then the info wins.
    fn freq_editor(&mut self, ui: &mut egui::Ui, link: &Link) {
        let radio = self.info.get("af").and_then(|v| v.parse::<u32>().ok());
        let sent = self.af_sent.map(|s| format!("{:.4}", s.0 as f64 / 1e6));
        let mut text = self.af_text.clone().or(sent).unwrap_or_else(|| self.mhz());
        ui.horizontal(|ui| {
            let hint = "The radio's APRS frequency: 144-148 or 420-450 MHz. Enter to send, Esc to undo";
            let r = ui.add(TextEdit::singleline(&mut text).desired_width(80.0)).on_hover_text(hint);
            ui.label("MHz");
            if r.changed() {
                self.af_text = Some(text.clone());
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.af_text = None;
            }
            let Some(typed) = &self.af_text else { return };
            match af_hz(typed) {
                Some(hz) if r.lost_focus() => {
                    if Some(hz) != radio {
                        link.send(&format!("@s af {hz}"));
                        self.af_sent = Some((hz, Instant::now()));
                        self.dropped_by("frequency");
                    }
                    self.af_text = None;
                }
                Some(_) => {}
                None => {
                    ui.label(RichText::new("144-148 or 420-450 MHz").color(ERR).small());
                }
            }
        });
    }

    fn radio_card(&mut self, ui: &mut egui::Ui, link: Option<&Link>) {
        crate::card(ui, "Radio", |ui| {
            let Some(link) = link else {
                crate::pill(ui, MUTED, "Radio not connected");
                ui.label(RichText::new("Connect it with the Connect button at the top right.").color(MUTED).small());
                return;
            };
            let on = self.info.get("aprs").cloned();
            let on = on.as_deref();
            ui.horizontal(|ui| {
                let (colour, text) = match on {
                    _ if self.info.is_empty() => (WARN, "Waiting for the radio..."),
                    Some("1") => (OK, "APRS mode on"),
                    Some("0") => (MUTED, "APRS mode off"),
                    _ => (WARN, "APRS mode unknown"),
                };
                crate::pill(ui, colour, text);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let hint = "The radio listens on its APRS frequency. It transmits when you press Send, and by itself \
                                to acknowledge messages to you and if Auto beacon is on (Settings tab)";
                    if on == Some("1") {
                        if ui.button("Turn off").clicked() {
                            link.send("@A 0");
                            self.asked_off = true;
                        }
                    } else if ui.add(crate::primary("Turn on")).on_hover_text(hint).clicked() {
                        link.send("@A 1");
                        self.asked_off = false;
                    }
                });
            });
            let get = |k: &str| self.info.get(k).map_or("?", String::as_str);
            let frames = format!("{} heard, {} transmitted", get("arx"), get("atx"));
            form(ui, "aprs_radio", |ui| {
                let muted = |ui: &mut egui::Ui, t: &str| ui.label(RichText::new(t).color(MUTED));
                muted(ui, "Frequency");
                self.freq_editor(ui, link);
                ui.end_row();
                // Whether the radio will key: it holds a frame while the channel reads busy
                if let (Some("1"), Some(&low), Some(limit)) = (on, self.rssi.iter().min(), self.sql.map(clear_at)) {
                    muted(ui, "Channel");
                    ui.vertical(|ui| {
                        if low <= limit {
                            ui.label(format!("clear: {low} dBm (busy above {limit} dBm)"));
                            return;
                        }
                        let text = format!("busy: {low} dBm. The radio transmits only at {limit} dBm or below, so a send waits 30 s and is dropped");
                        ui.add(egui::Label::new(RichText::new(text).color(WARN)).wrap());
                        if let Some(s) = squelch_over(low) {
                            let hint = "The radio takes its Squelch setting as the busy level. It is the FM squelch too: \
                                        weaker FM signals will no longer open it. It can be changed back on the Settings tab. \
                                        A frame still waiting is dropped: send it again";
                            if ui.button(format!("Set squelch to {s}")).on_hover_text(hint).clicked() {
                                link.send(&format!("@s sql {s}"));
                                self.sql = Some(s);
                                link.send("@g");
                                self.dropped_by("squelch");
                            }
                        }
                    });
                    ui.end_row();
                }
                muted(ui, "Frames");
                ui.label(frames);
                ui.end_row();
                muted(ui, "Last send");
                let (text, colour) = match self.owed {
                    0 => (self.last_send.0.clone(), self.last_send.1),
                    n => (format!("queued in the radio ({n}), waiting for a clear channel"), WARN),
                };
                ui.add(egui::Label::new(RichText::new(text).color(colour)).wrap());
                ui.end_row();
            });
        });
    }

    fn internet_card(&mut self, ui: &mut egui::Ui) {
        crate::card(ui, "Internet (APRS-IS)", |ui| {
            let w = (ui.available_width() - LABEL_W - 12.0).max(120.0);
            let idle = self.is.is_none();
            let call = self.call();
            form(ui, "aprs_is", |ui| {
                ui.label("Server");
                ui.add_enabled(idle, TextEdit::singleline(&mut self.cfg.server).desired_width(w));
                ui.end_row();
                ui.label("Passcode");
                ui.horizontal(|ui| {
                    let pass = TextEdit::singleline(&mut self.cfg.passcode).password(true).hint_text("none").desired_width(80.0);
                    ui.add_enabled(idle, pass).on_hover_text("APRS-IS passcode. Without one the login is receive-only.");
                    if ui
                        .add_enabled(idle && call.is_ok(), egui::Button::new("Compute"))
                        .on_hover_text("The standard passcode of your callsign")
                        .on_disabled_hover_text(if idle { "Set your callsign first" } else { "Disconnect first" })
                        .clicked()
                        && let Ok(c) = &call
                    {
                        self.cfg.passcode = passcode(c).to_string();
                    }
                    if !passcode_ok(&self.cfg.passcode) {
                        ui.label(RichText::new("digits only").color(ERR).small());
                    }
                });
                ui.end_row();
                ui.label("Filter");
                let hint = default_filter(call.as_deref().unwrap_or("CALL"), self.cfg.lat, self.cfg.lon);
                ui.add_enabled(idle, TextEdit::singleline(&mut self.cfg.filter).hint_text(hint).desired_width(w))
                    .on_hover_text(
                        "APRS-IS server filter. Empty: messages to your callsign (g/CALL) \
                         and, once your position is set, stations within 50 km of it (r/LAT/LON/50)",
                    );
                ui.end_row();
            });
            ui.horizontal(|ui| {
                if !idle {
                    if ui.button("Disconnect").clicked() {
                        self.is = None; // the thread sees its channel gone and closes
                        self.is_call.clear();
                        self.is_login = None;
                        self.is_failed = false;
                        self.is_status.clear();
                    }
                } else {
                    let why = match &call {
                        Err(e) => Some(e.clone()),
                        Ok(_) if !passcode_ok(&self.cfg.passcode) => Some("the passcode is digits only".to_string()),
                        Ok(_) => None,
                    };
                    let r = ui.add_enabled(why.is_none(), crate::primary("Connect")).on_disabled_hover_text(why.unwrap_or_default());
                    if r.clicked()
                        && let Ok(c) = &call
                    {
                        self.is_open(c, ui.ctx().clone());
                    }
                }
                let (colour, text) = match (&self.is, self.is_login) {
                    (None, _) if self.is_failed => (ERR, "Not connected"),
                    (None, _) => (MUTED, "Not connected"),
                    (Some(_), None) => (WARN, "Connecting"),
                    (Some(_), Some(true)) => (OK, "Logged in"),
                    (Some(_), Some(false)) => (WARN, "Logged in, receive-only"),
                };
                crate::pill(ui, colour, text);
            });
            let detail = match self.is_login {
                Some(false) if self.cfg.passcode.trim().is_empty() => {
                    "No passcode: you see traffic but cannot send or gate.".to_string()
                }
                Some(false) => "Passcode not accepted: you see traffic but cannot send or gate.".to_string(),
                _ => self.is_status.clone(),
            };
            if !detail.is_empty() {
                let colour = if self.is_failed { ERR } else { MUTED };
                ui.label(RichText::new(detail).color(colour).small());
            }
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.cfg.gate, "Gate what the radio hears")
                    .on_hover_text("Forward frames heard on RF to APRS-IS, so they show on aprs.fi. Never internet to RF.");
                let note = match (self.cfg.gate, self.is_login) {
                    (true, Some(true)) => format!("{} gated", self.gated),
                    (true, _) => "needs a login with a passcode".into(),
                    _ => String::new(),
                };
                ui.label(RichText::new(note).color(MUTED).small());
            });
        });
    }

    /// Connect to APRS-IS as `call`.
    fn is_open(&mut self, call: &str, ctx: egui::Context) {
        let pass = match self.cfg.passcode.trim() {
            "" => "-1",
            p => p,
        };
        let filter = match self.cfg.filter.trim() {
            "" => default_filter(call, self.cfg.lat, self.cfg.lon),
            f => f.replace(['\r', '\n', '\0'], " "),
        };
        let server = self.cfg.server.trim().to_string();
        let login = format!("user {call} pass {pass} vers C62Programmer {} filter {filter}", env!("CARGO_PKG_VERSION"));
        self.is_call = call.to_string();
        self.is_status = format!("Connecting to {server}...");
        self.is_login = None;
        self.is_failed = false;
        self.is = Some(is_connect(server, login, ctx));
    }

    /// The log / map card, `h` high in all (it sits in a scroll area: heights are given, not taken).
    fn log_card(&mut self, ui: &mut egui::Ui, h: f32) {
        crate::card(ui, "", |ui| {
            let inner = h - 2.0 * 13.0 - 8.0; // card margins, stroke, item spacing and space after it
            let bottom = ui.cursor().top() + inner;
            ui.set_min_height(inner);
            ui.horizontal(|ui| {
                for (map, name) in [(false, "Log"), (true, "Map")] {
                    if ui.selectable_label(self.cfg.map == map, RichText::new(name).size(16.0).strong()).clicked() {
                        self.cfg.map = map;
                        self.picking &= map;
                    }
                }
                if self.cfg.map {
                    return self.map_header(ui);
                }
                ui.label(RichText::new(format!("{} lines, times in UTC", self.log.len())).color(MUTED).small());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(!self.log.is_empty(), egui::Button::new("Clear")).clicked() {
                        self.log.clear();
                    }
                    for (tag, what) in [("TX", "sent"), ("IS", "internet"), ("RF", "heard")] {
                        ui.label(RichText::new(what).color(MUTED).small());
                        ui.label(RichText::new(tag).color(tag_colour(tag)).monospace());
                    }
                });
            });
            let rest = (bottom - ui.cursor().top()).max(40.0);
            if self.cfg.map {
                return self.map_view(ui, rest);
            }
            if self.log.is_empty() {
                ui.vertical_centered(|ui| {
                    ui.add_space(rest * 0.3);
                    ui.label(RichText::new("Nothing yet").size(18.0).strong());
                    let hint = "Frames the radio hears, APRS-IS traffic and what you send appear here.";
                    ui.label(RichText::new(hint).color(MUTED));
                });
                return;
            }
            ui.spacing_mut().item_spacing.y = 2.0;
            let row_h = ui.text_style_height(&egui::TextStyle::Monospace);
            let mono = egui::TextStyle::Monospace.resolve(ui.style());
            let text = ui.visuals().text_color();
            egui::ScrollArea::vertical()
                .id_salt("aprs_log")
                .max_height(rest)
                .auto_shrink(false)
                .stick_to_bottom(true)
                .show_rows(ui, row_h, self.log.len(), |ui, rows| {
                    for l in self.log.range(rows) {
                        let f = |c| TextFormat::simple(mono.clone(), c);
                        let mut job = LayoutJob::default();
                        job.append(&l.time, 0.0, f(MUTED));
                        job.append(l.tag, 12.0, f(tag_colour(l.tag)));
                        let mut body = f(if l.me { ME } else { text });
                        if l.me {
                            body.background = ME_BG;
                        }
                        job.append(&l.text, 12.0, body);
                        ui.add(egui::Label::new(job).truncate());
                    }
                });
        });
    }

    /// The rest of the card's header in map view: count, legend, buttons.
    fn map_header(&mut self, ui: &mut egui::Ui) {
        let text = match self.picking {
            true => RichText::new("Click the map to set home").color(WARN),
            false => RichText::new(match self.stations.len() {
                1 => "1 station".to_string(),
                n => format!("{n} stations"),
            })
            .color(MUTED),
        };
        ui.label(text.small());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add_enabled(!self.stations.is_empty(), egui::Button::new("Clear")).on_hover_text("Forget the stations").clicked() {
                self.stations.clear();
            }
            let set = egui::Button::new("Set home").selected(self.picking);
            if ui.add(set).on_hover_text("Then click the map: that spot becomes your position").clicked() {
                self.picking = !self.picking;
            }
            let home = self.home();
            if ui.add_enabled(home.is_some(), egui::Button::new("Home")).on_disabled_hover_text("Set your position first").clicked()
                && let Some((lat, lon)) = home
            {
                self.map.centre(lat, lon, self.map.zoom().max(10));
            }
            if self.picking {
                return; // the hint takes the legend's room in a narrow window
            }
            ui.add_space(4.0);
            for (colour, what) in [(ACCENT, "internet"), (OK, "RF heard"), (ME, "home")] {
                ui.label(RichText::new(what).color(MUTED).small());
                let (r, _) = ui.allocate_exact_size(egui::vec2(9.0, 9.0), egui::Sense::hover());
                ui.painter().circle_filled(r.center(), 4.5, colour);
            }
        });
    }

    /// The map, `h` high: stations, home on top. A click sets home only while "Set home" is armed.
    fn map_view(&mut self, ui: &mut egui::Ui, h: f32) {
        let home = self.home();
        if !self.map_shown {
            self.map_shown = true;
            if let Some((lat, lon)) = home {
                self.map.centre(lat, lon, 10);
            }
        }
        let label = self.call().unwrap_or_else(|_| "Home".into());
        let home_hover = format!("Home: {:.4}, {:.4}", self.cfg.lat, self.cfg.lon);
        let mut markers: Vec<Marker> = self
            .stations
            .iter()
            .map(|s| Marker { lat: s.lat, lon: s.lon, label: &s.name, colour: if s.rf { OK } else { ACCENT }, hover: &s.hover })
            .collect();
        if let Some((lat, lon)) = home {
            markers.push(Marker { lat, lon, label: &label, colour: ME, hover: &home_hover });
        }
        let size = egui::vec2(ui.available_width(), h);
        if let Some((lat, lon)) = self.map.show(ui, size, &markers, self.picking)
            && self.picking
        {
            (self.cfg.lat, self.cfg.lon) = (round4(lat), round4(lon));
            self.picking = false;
            self.mark("alat");
        }
    }
}

fn tag_colour(tag: &str) -> Color32 {
    match tag {
        "RF" => OK,
        "IS" => ACCENT,
        _ => WARN,
    }
}

/// A two-column form: labels, then editors.
fn form(ui: &mut egui::Ui, id: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Grid::new(id).num_columns(2).min_col_width(LABEL_W).spacing([12.0, 3.0]).show(ui, add);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aprs_pure_functions() {
        // The radio's busy level follows its squelch setting; 10 and 13 as measured on the radio
        assert_eq!([0, 1, 4, 10, 13, 15, 99].map(clear_at), [-97, -97, -97, -79, -70, -64, -64]);
        assert_eq!((squelch_over(-77), squelch_over(-110), squelch_over(-60)), (Some(13), Some(1), None));
        // @s af: Hz, only in the radio's TX bands
        assert_eq!(["145.175", " 144 ", "448.0000004", "450", "420.0"].map(af_hz).map(Option::unwrap), [145_175_000, 144_000_000, 448_000_000, 450_000_000, 420_000_000]);
        assert!(["0", "143.999", "148.001", "439,125", "nan", "", "-145"].iter().all(|m| af_hz(m).is_none()));

        // frame -> text -> frame
        let mut f = ax25_frame("mycall-9", "APZ062", "WIDE1-1,WIDE2-1", b"!3455.71S/13836.04E[hi").unwrap();
        let text = tnc2(&f).unwrap();
        assert_eq!(text, "MYCALL-9>APZ062,WIDE1-1,WIDE2-1:!3455.71S/13836.04E[hi");
        let (src, rest) = text.split_once('>').unwrap();
        let (head, info) = rest.split_once(':').unwrap();
        let (dest, path) = head.split_once(',').unwrap();
        assert_eq!(ax25_frame(src, dest, path, info.as_bytes()).unwrap(), f);
        f[20] |= 0x80; // WIDE1-1 has repeated it
        assert_eq!(tnc2(&f).unwrap(), "MYCALL-9>APZ062,WIDE1-1*,WIDE2-1:!3455.71S/13836.04E[hi");
        // no path, and not a UI frame
        let g = ax25_frame("N0CALL", "APZ062", "", b">x").unwrap();
        assert_eq!(tnc2(&g).unwrap(), "N0CALL>APZ062:>x");
        let mut not_ui = g.clone();
        not_ui[14] = 0x3F;
        assert_eq!(tnc2(&not_ui), None);
        assert_eq!(tnc2(&g[..10]), None);
        for bad in ["TOOLONGCALL", "N0CALL-16", "N0CALL-", "N0CALL-+5", "N0CALL*", "N0-CALL-1", ""] {
            assert!(ax25_frame(bad, "APZ062", "", b"").is_err(), "{bad}");
        }
        assert!(ax25_frame("N0CALL", "APZ062", "WIDE1-1*", b"").is_err());
        assert!(ax25_frame("N0CALL", "APZ062", "A,B,C,D,E,F,G,H,I", b"").is_err());
        assert_eq!(check_call(" mycall-09 ").unwrap(), "MYCALL-9");
        assert_eq!(check_call("mycall-0").unwrap(), "MYCALL");

        assert_eq!(passcode("N0CALL"), 13023);
        assert_eq!(passcode("n0call-7"), 13023);
        assert!(passcode_ok("") && passcode_ok("13023") && !passcode_ok("-1") && !passcode_ok("abc"));

        let t = (9, 5, 7);
        let pos = |lat, lon, sym| position(lat, lon, sym, "C62", t);
        assert_eq!(pos(-34.9285, 138.6007, "/[").unwrap(), "/090507h3455.71S/13836.04E[C62");
        assert_eq!(position(51.5, -0.1278, "/>", "", (23, 59, 0)).unwrap(), "/235900h5130.00N/00007.67W>");
        assert_eq!(position(-0.99999, 0.0, "/[", "", t).unwrap(), "/090507h0100.00S/00000.00E[");
        assert_eq!(position(-0.000001, 10.0, "\\>", "", t).unwrap(), "/090507h0000.00N\\01000.00E>");
        assert!(pos(0.0, 0.0, "/[").is_err());
        assert!(pos(1.0, 1.0, "/").is_err() && pos(1.0, 1.0, "x[").is_err() && pos(1.0, 1.0, "/[x").is_err());
        assert_eq!(position(1.0, 1.0, "/[", &"x".repeat(50), t).unwrap().len(), 27 + 43);
        // and the map reads it back
        let line = format!("MYCALL>APZ062:{}", pos(-34.9285, 138.6007, "/[").unwrap());
        let (_, la, lo) = parse_position(&line).unwrap();
        assert!((la + 34.9285).abs() < 1e-4 && (lo - 138.6007).abs() < 1e-4);

        assert_eq!(status("on air"), ">on air");
        assert_eq!(message("vk5abc", "hello", 7).unwrap(), ":VK5ABC   :hello{7");
        assert_eq!(message("vk5abc", "a{b|c~", 7).unwrap(), ":VK5ABC   :abc{7");
        assert!(message("", "hello", 1).is_err() && message("TOOLONGCALL", "hi", 1).is_err());
        assert!(message("A:B", "hi", 1).is_err() && message("VK5ABC", "  ", 1).is_err());

        assert_eq!(logresp("# logresp N0CALL verified, server T2TEST"), Some(true));
        assert_eq!(logresp("# logresp N0CALL unverified, server T2TEST"), Some(false));
        assert_eq!(logresp("# aprsc 2.1"), None);

        let me = "MYCALL-1";
        assert_eq!(
            gate_line("N0CALL>APRS,WIDE1-1*:>hi\r", me).as_deref(),
            Some("N0CALL>APRS,WIDE1-1*,qAR,MYCALL-1:>hi")
        );
        assert_eq!(gate_line("N0CALL>APRS,TCPIP*:>hi", me), None);
        assert_eq!(gate_line("N0CALL>APRS,NOGATE:>hi", me), None);
        assert_eq!(gate_line("N0CALL>APRS,RFONLY:>hi", me), None);
        assert_eq!(gate_line("N0CALL>APRS,TCPXX*:>hi", me), None);
        assert_eq!(gate_line("N0CALL>APRS:?APRS?", me), None);
        assert_eq!(gate_line("N0CALL>APRS:}X>Y,TCPIP,N0CALL*:>hi", me), None);

        assert!(to_me("N0CALL>APZ062::MYCALL-1 :hi{1", me));
        assert!(!to_me("N0CALL>APZ062::MYCALL   :hi{1", me));

        // Positions. Spec (APRS 1.01) examples: plain 49°03.50' N 72°01.75' W
        let at = |line: &str| parse_position(line).map(|(n, la, lo)| (n, (la * 1e5).round() / 1e5, (lo * 1e5).round() / 1e5));
        let p = |name: &str, lat, lon| Some((name.to_string(), lat, lon));
        assert_eq!(at("N0CALL>APRS:!4903.50N/07201.75W-Test"), p("N0CALL", 49.05833, -72.02917));
        assert_eq!(at("N0CALL>APRS:@092345z4903.50N/07201.75W>"), p("N0CALL", 49.05833, -72.02917));
        assert_eq!(at("N0CALL>APRS:=4903.  N/07201.  W-"), p("N0CALL", 49.05, -72.01667)); // ambiguity
        // compressed: "5L!!" = 15427503 / 380926 = 40.5 -> 49.5 N; "<*e7" = 20427156 / 190463 = 107.25 -> 72.75 W
        assert_eq!(at("N0CALL>APRS:=/5L!!<*e7>7P["), p("N0CALL", 49.5, -72.75));
        // Mic-E: S32U6T is 33°25.64' N, no +100, W; "(_f" is 12° 7.74' (40-28, 95-28-60, 102-28).
        // The 112° of the spec's longitude example needs the +100 flag: S32UVT.
        assert_eq!(at("N0CALL>S32U6T,WIDE1-1:`(_f n\"Oj/"), p("N0CALL", 33.42733, -12.129));
        assert_eq!(at("N0CALL>S32UVT-2:`(_f n\"Oj/"), p("N0CALL", 33.42733, -112.129));
        assert_eq!(at("N0CALL>S32U6T:`\x1c_f n\"Oj/"), p("N0CALL", 33.42733, -0.129)); // 0° is a control character
        assert_eq!(at("N0CALL>APRS:;LEADER   *092345z4903.50N/07201.75W>"), p("LEADER", 49.05833, -72.02917));
        assert_eq!(at("N0CALL>APRS:;LEADER   _092345z4903.50N/07201.75W>"), None); // killed
        assert_eq!(at("N0CALL>APRS:)AID #2!4903.50N/07201.75WA"), p("AID #2", 49.05833, -72.02917));
        assert_eq!(at("N0CALL>APRS:)AID #2_4903.50N/07201.75WA"), None);
        assert_eq!(at("N0CALL>APRS:!0000.00N/00000.00E-"), None);
        assert_eq!(at("N0CALL>APRS:!9500.00N/07201.75W-"), None);
        assert_eq!(at("N0CALL>APRS:!4963.00N/07201.75W-"), None);
        for bad in ["", "N0CALL", "N0CALL>APRS:", "N0CALL>APRS:!", "N0CALL>APRS:!49é3.50N", "N0CALL>APRS:;é", "N0CALL>APRS:)é!é",
            "N0CALL>APRS:/é", "N0CALL>S3é:`(_f", "N0CALL>S32U6T:`é", "N0CALL>APRS:=/5L!!<*", "N0CALL>APRS:>status"]
        {
            assert_eq!(at(bad), None, "{bad}");
        }

        assert_eq!(default_filter("N0CALL", 0.0, 0.0), "g/N0CALL");
        assert_eq!(default_filter("N0CALL", -34.9285, 138.6007), "g/N0CALL r/-34.93/138.60/50");
    }

    #[test]
    fn station_settings_and_radio() {
        // SSID: 0 is the default -7 unless the call holds one, 1-15 that one, 16 none
        assert_eq!(radio_call("MYCALL", 0), "MYCALL-7");
        assert_eq!(radio_call("mycall", 7), "MYCALL-7");
        assert_eq!(radio_call("MYCALL", 16), "MYCALL");
        assert_eq!(radio_call("MYCALL-5", 0), "MYCALL-5");
        assert_eq!(radio_call("MYCALL-5", 3), "MYCALL-3");
        assert_eq!(radio_call("MYCALL-5", 16), "MYCALL");
        assert_eq!(radio_call("TOO/LONG", 0), "TOO/LONG"); // shown as it is, marked invalid

        let f: Fields = [
            ("call", "MYCALL"), ("assid", "9"), ("alat", "-349285"), ("alon", "1386007"),
            ("asym", "5"), ("apath", "4"), ("acmt", "hello"), ("bri", "50"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let mut cfg = Config::default();
        from_radio(&mut cfg, &f, |g| g == "acmt");
        assert_eq!((cfg.callsign.as_str(), cfg.lat, cfg.lon), ("MYCALL-9", -34.9285, 138.6007));
        assert_eq!((cfg.symbol.as_str(), cfg.path.as_str(), cfg.comment.as_str()), ("/<", "", ""));
        // and back: what went in comes out
        // The Station card's groups, each named by its first radio key
        let lines: Vec<String> = ["call", "alat", "asym", "apath", "acmt"].iter().flat_map(|g| to_radio(&mut cfg, g)).collect();
        assert_eq!(lines, ["@s call MYCALL", "@s assid 9", "@s alat -349285", "@s alon 1386007", "@s asym 5", "@s apath 4", "@s acmt "]);

        cfg.callsign = "mycall".into();
        cfg.comment = "a\tlong comment é with more".into();
        (cfg.lat, cfg.lon) = (51.123456, -0.00004);
        assert_eq!(to_radio(&mut cfg, "call"), ["@s call MYCALL", "@s assid 16"]);
        assert_eq!(to_radio(&mut cfg, "acmt"), ["@s acmt along comment  "]);
        assert_eq!(to_radio(&mut cfg, "alat"), ["@s alat 511235", "@s alon 0"]);
        for bad in ["N0CALL-7", "", "TOO/LONG"] {
            cfg.callsign = bad.into();
            assert!(to_radio(&mut cfg, "call").is_empty(), "{bad}");
        }

        // An old saved config becomes one the radio can take
        let old: Config = serde_json::from_str(r#"{"symbol":"/Y","path":"WIDE2-2","comment":"0123456789abcdefgh","lat":1.234567}"#).unwrap();
        let cfg = normalise(old);
        assert_eq!((cfg.symbol.as_str(), cfg.path.as_str(), cfg.comment.as_str(), cfg.lat), ("/[", "WIDE1-1,WIDE2-1", "0123456789abcde", 1.2346));
        assert_eq!(normalise(serde_json::from_str(r#"{"path":"wide1-1, wide2-1"}"#).unwrap()).path, "WIDE1-1,WIDE2-1");
        assert_eq!(normalise(serde_json::from_str(r#"{"path":""}"#).unwrap()).path, "");

        // Security: AX.25 callsign containing CR/LF or non-alphanumeric bytes must be rejected
        let mut bad_frame = ax25_frame("VK5URD-7", "APZ062", "WIDE1-1", b">hi").unwrap();
        bad_frame[7] = b'\n' << 1; // inject LF in source callsign
        assert!(tnc2(&bad_frame).is_none());
        assert!(gate_line("VK5URD\r\n>APZ062:>hi", "MYCALL").is_none());
        assert!(gate_line("VK5URD>APZ062,nogate-1:>hi", "MYCALL").is_none());
        assert!(gate_line("VK5URD>APZ062,qAR,OTHER:>hi", "MYCALL").is_none());
    }
}
