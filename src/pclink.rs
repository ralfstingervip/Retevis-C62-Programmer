//! PC link: the radio's packets and "@" commands over the programming cable
//! while the radio is booted normally (115200 baud). Wire format:
//! `pclink_c62.h` in the firmware; this is a port of `docs/pclink.js`.

use eframe::egui;
use std::collections::{BTreeMap, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// "key=value" fields of a status / info / settings packet.
pub type Fields = BTreeMap<String, String>;

/// What the radio sent, already decoded. Audio packets are dropped.
#[derive(Debug, Clone)]
pub enum Event {
    Status(Fields),
    Info(Fields),
    Settings(Fields),
    /// PCLINK_SCREEN payload (changed rows, RLE)
    Screen(Vec<u8>),
    /// PCLINK_DRAW payload (a part of a display list)
    Draw(Vec<u8>),
    /// An AX.25 frame the radio received, without FCS
    Aprs { seq: u32, frame: Vec<u8> },
    /// A line of the radio's debug text (no tab shows it yet)
    #[allow(dead_code)]
    Log(String),
    /// The link is gone (cable pulled, port error): the reason
    Closed(String),
}

/// An open link. Dropping it stops the reader thread and closes the port.
pub struct Link {
    commands: mpsc::Sender<String>,
    events: mpsc::Receiver<Event>,
    stop: Arc<AtomicBool>,
    queued: Arc<AtomicUsize>,
    thread: Option<JoinHandle<()>>,
}

impl Link {
    /// Open the port and start the reader thread. `ctx` is asked to repaint
    /// whenever events arrive.
    pub fn open(port: &str, ctx: egui::Context) -> Result<Link, String> {
        // DTR and RTS asserted, as pyserial and Web Serial (the reference
        // tools) leave them; serialport-rs on Windows would leave them low.
        let mut serial = serialport::new(port, 115200)
            .timeout(Duration::from_millis(20))
            .dtr_on_open(true)
            .open()
            .map_err(|e| format!("{port}: {e}"))?;
        let _ = serial.write_request_to_send(true);
        let (commands, cmd_rx) = mpsc::channel();
        let (ev_tx, events) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let queued = Arc::new(AtomicUsize::new(0));
        let queued2 = queued.clone();
        let thread = std::thread::spawn(move || run(serial, cmd_rx, ev_tx, stop2, queued2, ctx));
        let link = Link { commands, events, stop, queued, thread: Some(thread) };
        link.send("@g");
        link.send("@v");
        Ok(link)
    }

    /// Queue one command line, e.g. "@k up" or "@s bri 50". Never blocks.
    pub fn send(&self, line: &str) {
        self.queued.fetch_add(1, Ordering::AcqRel);
        if self.commands.send(line.to_string()).is_err() {
            self.queued.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Number of queued/in-flight command lines not yet completely written.
    pub fn tx_queued(&self) -> usize {
        self.queued.load(Ordering::Acquire)
    }

    /// Everything received since the last call. Never blocks.
    pub fn poll(&self) -> Vec<Event> {
        self.events.try_iter().collect()
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A command line as it goes on the wire: printable ASCII only, so never a
/// 0x00 (it keys the transmitter) nor any other control byte, and no CR / LF
/// inside; one LF at the end. And one LF in front: anything the radio's
/// UART picked up since the last line (a glitch at plug-in, RF on the cable
/// while it transmits) sits in its line buffer and would spoil this command;
/// the LF throws it away (pclink_cmd_c62.c: an empty line does nothing).
fn line_bytes(line: &str) -> Vec<u8> {
    let mut v = vec![b'\n'];
    v.extend(line.bytes().filter(|b| (0x20..0x7F).contains(b)));
    v.push(b'\n');
    v
}

/// The reader / writer thread. The radio polls its UART, so command bytes
/// go out one every 2 ms (as scripts/c62_remote.py does), between reads.
fn run(
    mut port: Box<dyn serialport::SerialPort>,
    commands: mpsc::Receiver<String>,
    events: mpsc::Sender<Event>,
    stop: Arc<AtomicBool>,
    queued: Arc<AtomicUsize>,
    ctx: egui::Context,
) {
    let mut demux = Demux::default();
    let mut out: VecDeque<u8> = VecDeque::new();
    let mut buf = [0u8; 4096];
    // A line half sent stays in the radio's buffer and would run, cut short,
    // when the next LF comes ("@s bri 5" of "@s bri 50", part of an "@x"
    // frame): on stop, the line being sent is finished first.
    let mut mid_line = false;
    let mut leading_lf = false;
    // The radio holds an "@k" key 150 ms (900 ms long, pclink_cmd_c62.c);
    // the next "@k" before it is let go only makes that press longer, so it
    // waits (on the radio, 100 ms apart lost a key, 170 ms did not)
    let mut key_free = Instant::now();
    let mut key_hold = None;
    let why = loop {
        let stopping = stop.load(Ordering::Relaxed);
        if stopping && !mid_line {
            return;
        }
        if !stopping {
            out.extend(commands.try_iter().flat_map(|l| line_bytes(&l)));
        }
        let key_lead = !mid_line && out.iter().take(4).eq(b"\n@k ".iter());
        let key_next = !mid_line && out.iter().take(3).eq(b"@k ".iter());
        let wait = (key_lead || key_next) && Instant::now() < key_free;
        if !wait && let Some(b) = out.pop_front() {
            if key_next {
                let end = out.iter().position(|&c| c == b'\n').unwrap_or(out.len());
                let long = end >= 2 && out[end - 2] == b' ' && out[end - 1] == b'l';
                key_hold = Some(if long { 900 } else { 150 });
            }
            if let Err(e) = port.write_all(&[b]) {
                break format!("Connection lost (writing): {e}");
            }
            if b == b'\n' {
                if mid_line {
                    // Trailing LF of a completed command line
                    let _ = queued.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1));
                } else {
                    // Leading LF: if the line was empty, the next byte is the trailing LF
                    if leading_lf {
                        let _ = queued.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1));
                        leading_lf = false;
                    } else {
                        leading_lf = true;
                    }
                }
                mid_line = false;
            } else {
                leading_lf = false;
                mid_line = true;
            }
            if let (b'\n', Some(ms)) = (b, key_hold) {
                key_free = Instant::now() + Duration::from_millis(ms + KEY_GAP_MS);
                key_hold = None;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        if stopping {
            continue;
        }
        // While a line goes out, read only what is there; else wait for data
        let want = if out.is_empty() || wait {
            buf.len()
        } else {
            match port.bytes_to_read() {
                Ok(n) => (n as usize).min(buf.len()),
                Err(e) => break format!("Connection lost: {e}"),
            }
        };
        if want == 0 {
            continue;
        }
        match port.read(&mut buf[..want]) {
            Ok(n) => {
                let evs = demux.feed(&buf[..n]);
                if !evs.is_empty() {
                    for ev in evs {
                        let _ = events.send(ev);
                    }
                    ctx.request_repaint();
                }
            }
            Err(e) if e.kind() == ErrorKind::TimedOut => {}
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => break format!("Connection lost (cable unplugged?): {e}"),
        }
    };
    let _ = events.send(Event::Closed(why));
    ctx.request_repaint();
}

/// Between one "@k" press ending and the next starting
const KEY_GAP_MS: u64 = 60;
const MAGIC: [u8; 4] = [0xDA, 0xA5, 0xBE, 0xC3];
/// INFO_MAX and SETTINGS_MAX in pclink_c62.c (900 before v2.5.0)
const MAX_PAYLOAD: usize = 1280;
const MAX_LOG_LINE: usize = 4096;

/// Splits the byte stream: below 0x80 debug text, from 0x80 up packets
/// (`PclinkDemux` in pclink.js, resync included).
#[derive(Default)]
struct Demux {
    log: Vec<u8>,
    in_packet: bool,
    magic_pos: usize,
    acc: u32,
    bits: u32,
    raw: Vec<u8>,
    /// Wire bytes of the packet so far, replayed after a bad one
    wire: Vec<u8>,
    /// Payload length, once the header is in
    len: Option<usize>,
}

impl Demux {
    fn feed(&mut self, bytes: &[u8]) -> Vec<Event> {
        let mut out = Vec::new();
        for &b in bytes {
            if b < 0x80 {
                self.ascii(b, &mut out);
            } else {
                self.binary(b, &mut out);
            }
        }
        out
    }

    fn ascii(&mut self, b: u8, out: &mut Vec<Event>) {
        match b {
            b'\n' => {
                let line = std::mem::take(&mut self.log);
                out.push(Event::Log(String::from_utf8_lossy(&line).into_owned()));
            }
            b'\r' | 0 => {}
            _ if self.log.len() < MAX_LOG_LINE => self.log.push(b),
            _ => {}
        }
    }

    fn start(&mut self) {
        self.in_packet = true;
        self.magic_pos = 0;
        self.acc = 0;
        self.bits = 0;
        self.raw.clear();
        self.wire.clear();
        self.len = None;
    }

    fn hunt(&mut self) {
        self.start();
        self.in_packet = false;
    }

    fn binary(&mut self, b: u8, out: &mut Vec<Event>) {
        if !self.in_packet {
            if b == MAGIC[self.magic_pos] {
                self.magic_pos += 1;
                if self.magic_pos == MAGIC.len() {
                    self.start();
                }
            } else {
                self.magic_pos = usize::from(b == MAGIC[0]);
            }
            return;
        }
        self.wire.push(b);
        self.acc |= u32::from(b & 0x7F) << self.bits;
        self.bits += 7;
        while self.bits >= 8 {
            self.raw.push(self.acc as u8);
            self.acc >>= 8;
            self.bits -= 8;
        }
        if self.len.is_none() && self.raw.len() >= 4 {
            let n = u16::from_le_bytes([self.raw[2], self.raw[3]]) as usize;
            if self.raw[1] != 2 || n > MAX_PAYLOAD {
                return self.resync(out);
            }
            self.len = Some(n);
        }
        if let Some(n) = self.len
            && self.raw.len() >= 4 + n + 2
        {
            let crc = u16::from_le_bytes([self.raw[4 + n], self.raw[5 + n]]);
            if crc16(&self.raw[..4 + n]) == crc {
                if let Some(ev) = to_event(self.raw[0], &self.raw[4..4 + n]) {
                    out.push(ev);
                }
                self.hunt();
            } else {
                self.resync(out);
            }
        }
    }

    /// A bad packet: look for a magic again in what it was made of. Only here:
    /// a good payload can hold the magic's bytes too. Each magic is tried once,
    /// and a replay is shorter than the one it is nested in, so this ends soon.
    fn resync(&mut self, out: &mut Vec<Event>) {
        let replay = std::mem::take(&mut self.wire);
        self.hunt();
        for b in replay {
            self.binary(b, out);
        }
    }
}

/// CRC-16/CCITT-FALSE
fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0xFFFFu16;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
    }
    crc
}

fn to_event(kind: u8, p: &[u8]) -> Option<Event> {
    Some(match kind {
        2 => Event::Status(parse_kv(p)),
        3 => Event::Info(parse_kv(p)),
        4 => Event::Settings(parse_kv(p)),
        5 => Event::Screen(p.to_vec()),
        6 => Event::Draw(p.to_vec()),
        7 if p.len() >= 4 => Event::Aprs {
            seq: u32::from_le_bytes([p[0], p[1], p[2], p[3]]),
            frame: p[4..].to_vec(),
        },
        _ => return None, // 1: audio, not used here
    })
}

/// Tab-separated "key=value" fields
fn parse_kv(p: &[u8]) -> Fields {
    let text = |b: &[u8]| b.iter().map(|&c| c as char).collect::<String>();
    p.split(|&b| b == b'\t')
        .filter_map(|e| {
            let eq = e.iter().position(|&b| b == b'=').filter(|&i| i > 0)?;
            Some((text(&e[..eq]), text(&e[eq + 1..])))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A packet as the radio sends it: magic, then 7 bits a byte, LSB first
    fn wire(kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut raw = vec![kind, 2];
        raw.extend((payload.len() as u16).to_le_bytes());
        raw.extend(payload);
        raw.extend(crc16(&raw).to_le_bytes());
        let mut w = MAGIC.to_vec();
        let (mut acc, mut bits) = (0u32, 0);
        for b in raw {
            acc |= u32::from(b) << bits;
            bits += 8;
            while bits >= 7 {
                w.push(0x80 | (acc & 0x7F) as u8);
                acc >>= 7;
                bits -= 7;
            }
        }
        if bits > 0 {
            w.push(0x80 | acc as u8);
        }
        w
    }

    #[test]
    fn demux_packets_log_and_resync() {
        let mut stream = wire(2, b"m=F\tf=145500000");
        let tail = stream.split_off(8);
        stream.extend(b"hello radio\r\n");
        stream.extend(tail);
        let mut bad = wire(4, b"bri=50");
        bad[9] ^= 0x01; // a payload bit, CRC now wrong
        stream.extend(bad);
        stream.extend(wire(4, b"bri=60\tcall=MYCALL"));

        let evs = Demux::default().feed(&stream);
        assert_eq!(evs.len(), 3, "{evs:?}");
        assert!(matches!(&evs[0], Event::Log(l) if l == "hello radio"));
        assert!(matches!(&evs[1], Event::Status(f) if f["m"] == "F" && f["f"] == "145500000"));
        assert!(matches!(&evs[2], Event::Settings(f) if f["bri"] == "60" && f["call"] == "MYCALL"));

        // The longest payload, and one whose wire bytes hold the magic
        let long = format!("bri={}", "9".repeat(MAX_PAYLOAD - 4));
        let magic = wire(2, b"x=1\xDA\x92\x6F\x08");
        assert_eq!(magic[4 + 8..][..4], MAGIC);
        let good = [wire(4, long.as_bytes()), magic.clone()].concat();
        let is_good = |evs: &[Event]| {
            matches!(evs, [Event::Settings(s), Event::Status(x)]
                if s["bri"].len() == MAX_PAYLOAD - 4 && x["x"] == "1\u{DA}\u{92}o\u{8}")
        };
        assert!(is_good(&Demux::default().feed(&good)));
        // Cut short, or with a bad bit: the good ones after it still come
        for n in 5..magic.len() {
            let evs = Demux::default().feed(&[&magic[..n], &good].concat());
            assert!(is_good(&evs), "cut at {n}: {evs:?}");
        }
        let mut bad = magic;
        bad[16] ^= 0x01;
        assert!(is_good(&Demux::default().feed(&[&bad[..], &good].concat())));
        // The worst case, headers of long packets back to back: replays nested in
        // replays, and the good ones are found once the last header's length is in
        let header = &wire(2, &[0; MAX_PAYLOAD])[..9];
        let evs = Demux::default().feed(&[header.repeat(2000), good, vec![0x80; 1500]].concat());
        assert!(is_good(&evs), "{evs:?}");

        assert_eq!(line_bytes("@s x\0y\r\né\t\x01\x7F\n"), b"\n@s xy\n");
        assert_eq!(line_bytes("@x AB+/=~"), b"\n@x AB+/=~\n");
    }
}
