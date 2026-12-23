//! CSK6 burn-mode protocol (cskburn): SLIP frames, RAM burner, flash
//! write / read / MD5. No UI in here. Port of the reference docs/cskburn.js;
//! block sizes, timeouts and retry counts are tuned to real hardware.

use md5::{Digest, Md5};
use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// Serial speed for the boot ROM and the RAM burner (hardware tuning knob).
pub const BAUD: u32 = 115_200;

// Flash map
pub const FIRMWARE_ADDR: u32 = 0x000000;
pub const DSP_ADDR: u32 = 0x100000;
pub const SETTINGS_ADDR: u32 = 0x2B0000;
pub const CALIBRATION_ADDR: u32 = 0x3B0000;
pub const REGION_SIZE: usize = 0x010000; // settings / calibration: 64 KB
pub const IMAGE_MAX: usize = 0x100000; // firmware / DSP slot: 1 MB
pub const FULL_SIZE: usize = 0x400000; // 4 MB

const FLASH_BEGIN: u8 = 0x02;
const FLASH_DATA: u8 = 0x03;
const FLASH_END: u8 = 0x04;
const MEM_BEGIN: u8 = 0x05;
const MEM_END: u8 = 0x06;
const MEM_DATA: u8 = 0x07;
const SYNC: u8 = 0x08;
const FLASH_READ: u8 = 0x0E;
const SET_BAUD: u8 = 0x0F;
const FLASH_MD5: u8 = 0x13;

const MEM_BLOCK: usize = 2048;
const FLASH_BLOCK: usize = 4096;
const READ_CHUNK: usize = 64;
const MAX_FRAME: usize = 65536;
const MAX_RETRIES: usize = 3;

const END: u8 = 0xC0;
const ESC: u8 = 0xDB;
const ESC_END: u8 = 0xDC;
const ESC_ESC: u8 = 0xDD;

const SYNC_TIMEOUT: &str = "Timed out syncing with radio.";
const LINK_LOST: &str = "USB connection was lost. Make sure the 2-pin cable is pushed all the way in and do not press PTT while flashing.";

pub fn md5(data: &[u8]) -> [u8; 16] {
    Md5::digest(data).into()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn pack(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn xor_checksum(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0xEF, |c, b| c ^ b) as u32
}

pub fn slip_encode(payload: &[u8]) -> Vec<u8> {
    let mut out = vec![END];
    for &b in payload {
        match b {
            END => out.extend([ESC, ESC_END]),
            ESC => out.extend([ESC, ESC_ESC]),
            _ => out.push(b),
        }
    }
    out.push(END);
    out
}

/// Streaming SLIP decoder: feed bytes, get whole frames.
#[derive(Default)]
struct Slip {
    buf: Vec<u8>,
    in_frame: bool,
    escaped: bool,
}

impl Slip {
    fn feed(&mut self, b: u8) -> Option<Vec<u8>> {
        if b == END {
            let frame = (self.in_frame && !self.escaped && !self.buf.is_empty()).then(|| std::mem::take(&mut self.buf));
            self.buf.clear();
            self.escaped = false;
            self.in_frame = true;
            return frame;
        }
        if !self.in_frame {
            return None;
        }
        if self.escaped {
            self.escaped = false;
            match b {
                ESC_END => self.buf.push(END),
                ESC_ESC => self.buf.push(ESC),
                _ => {
                    // malformed escape: drop the partial frame
                    self.buf.clear();
                    self.in_frame = false;
                    return None;
                }
            }
        } else if b == ESC {
            self.escaped = true;
        } else {
            self.buf.push(b);
        }
        if self.buf.len() > MAX_FRAME {
            *self = Self::default();
        }
        None
    }
}

const NORMAL_MODE_ERR: &str = "The radio is switched on normally, not in burn mode. Turn it off, hold the lower side key (below PTT), turn it on (the screen must stay dark), release after 1 second, and try again.";

/// Streaming detector for PC link packet magic (DA A5 BE C3). Link bytes are
/// all >= 0x80 and ASCII debug text can land between them, so skip < 0x80.
#[derive(Default)]
struct PclinkSniffer {
    win: [u8; 4],
    len: usize,
}

impl PclinkSniffer {
    fn feed(&mut self, bytes: &[u8]) -> bool {
        for &b in bytes {
            if b < 0x80 {
                continue;
            }
            if self.len < 4 {
                self.win[self.len] = b;
                self.len += 1;
            } else {
                self.win.copy_within(1..4, 0);
                self.win[3] = b;
            }
            if self.len == 4 && self.win == [0xDA, 0xA5, 0xBE, 0xC3] {
                return true;
            }
        }
        false
    }
}

/// Request packet: [0x00, cmd, len u16 LE, checksum u32 LE, payload...]
fn request(cmd: u8, payload: &[u8], checksum: u32) -> Vec<u8> {
    let mut p = vec![0x00, cmd];
    p.extend((payload.len() as u16).to_le_bytes());
    p.extend(checksum.to_le_bytes());
    p.extend(payload);
    p
}

pub struct Burner {
    port: Box<dyn serialport::SerialPort>,
    slip: Slip,
    sniffer: PclinkSniffer,
    detect_normal: bool,
    frames: VecDeque<Vec<u8>>,
    log: Box<dyn FnMut(&str) + Send>,
}

impl Burner {
    /// Open the port and sync with the boot ROM (10 s).
    pub fn connect(port_name: &str, log: Box<dyn FnMut(&str) + Send>) -> Result<Self, String> {
        let mut log = log;
        log(&format!("Opening {port_name} at {BAUD} baud..."));
        let mut port = serialport::new(port_name, BAUD)
            .timeout(Duration::from_millis(20))
            .dtr_on_open(true)
            .open()
            .map_err(|e| format!("Could not open the serial port ({e}). Close any other apps using the cable (such as CHIRP, CPS, or the PC link), unplug and re-plug the cable, and try again."))?;
        // Web Serial (the reference) asserts DTR and RTS on open; do the same.
        let _ = port.write_data_terminal_ready(true);
        let _ = port.write_request_to_send(true);
        let mut b = Burner {
            port,
            slip: Slip::default(),
            sniffer: PclinkSniffer::default(),
            detect_normal: true,
            frames: VecDeque::new(),
            log,
        };
        b.say("Waiting for radio in Burn Mode...");
        b.refuse_normal_mode()?;
        b.sync(10_000).map_err(|e| {
            if e == SYNC_TIMEOUT {
                "Radio did not respond in Burn Mode. Turn the radio OFF, hold the lower side key (below PTT), turn it ON (screen must stay dark), release after 1 second, and try again.".to_string()
            } else {
                e
            }
        })?;
        b.detect_normal = false;
        b.say("Connected to radio bootloader.");
        Ok(b)
    }

    /// A radio switched on normally takes a 0x00 byte on this line as PTT,
    /// and every request starts with one: listen before sending anything.
    /// In normal mode the radio sends a PC link status at least once a
    /// second; in burn mode it stays silent until synced.
    fn refuse_normal_mode(&mut self) -> Result<(), String> {
        let mut buf = [0u8; 1024];
        let deadline = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < deadline {
            match self.port.read(&mut buf) {
                Ok(n) if n > 0 => {
                    if self.sniffer.feed(&buf[..n]) {
                        return Err(NORMAL_MODE_ERR.into());
                    }
                }
                Ok(_) => {}
                Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                Err(e) => {
                    self.say(&format!("Serial read error: {e}"));
                    return Err(LINK_LOST.into());
                }
            }
        }
        Ok(())
    }

    fn say(&mut self, msg: &str) {
        (self.log)(msg);
    }

    /// Drop everything received so far (decoded frames and unread bytes).
    fn clear_frames(&mut self) {
        let _ = self.port.clear(serialport::ClearBuffer::Input);
        self.frames.clear();
        self.slip = Slip::default();
    }

    /// Write a whole SLIP frame. On Windows `serialport` shares the 20 ms read
    /// timeout with `WriteFile`, while a 4 KB block needs ~360-715 ms to drain
    /// at 115200 baud, so retry `Ok(0)` / `TimedOut` up to a generous deadline.
    fn write_frame(&mut self, mut buf: &[u8]) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !buf.is_empty() {
            match self.port.write(buf) {
                Ok(0) => {
                    if Instant::now() >= deadline {
                        self.say("Serial write timed out (TX buffer full).");
                        return Err(LINK_LOST.into());
                    }
                    sleep(Duration::from_millis(2));
                }
                Ok(n) => buf = &buf[n..],
                Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::Interrupted | ErrorKind::WouldBlock) => {
                    if Instant::now() >= deadline {
                        self.say(&format!("Serial write timed out: {e}"));
                        return Err(LINK_LOST.into());
                    }
                    sleep(Duration::from_millis(2));
                }
                Err(e) => {
                    self.say(&format!("Serial write error: {e}"));
                    return Err(LINK_LOST.into());
                }
            }
        }
        Ok(())
    }

    fn next_frame(&mut self, deadline: Instant) -> Result<Option<Vec<u8>>, String> {
        let mut buf = [0u8; 1024];
        loop {
            if let Some(f) = self.frames.pop_front() {
                return Ok(Some(f));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            match self.port.read(&mut buf) {
                Ok(n) => {
                    if self.detect_normal && self.sniffer.feed(&buf[..n]) {
                        return Err(NORMAL_MODE_ERR.into());
                    }
                    for &b in &buf[..n] {
                        if let Some(f) = self.slip.feed(b) {
                            self.frames.push_back(f);
                        }
                    }
                }
                Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                Err(e) => {
                    self.say(&format!("Serial read error: {e}"));
                    return Err(LINK_LOST.into());
                }
            }
        }
    }

    /// Send a command; return the response data (after the 8-byte header)
    /// of the first response with the same command, or None on timeout.
    fn send_raw(&mut self, cmd: u8, payload: &[u8], chk: u32, timeout_ms: u64) -> Result<Option<Vec<u8>>, String> {
        let encoded = slip_encode(&request(cmd, payload, chk));
        self.write_frame(&encoded)?;
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        while let Some(f) = self.next_frame(deadline)? {
            if f.len() >= 8 && f[0] == 0x01 && f[1] == cmd {
                return Ok(Some(f[8..].to_vec()));
            }
        }
        Ok(None)
    }

    /// Send a command and require an OK status (data[0] == 0).
    fn command(&mut self, cmd: u8, payload: &[u8], chk: u32, timeout_ms: u64, label: &str) -> Result<Vec<u8>, String> {
        let d = self
            .send_raw(cmd, payload, chk, timeout_ms)?
            .ok_or_else(|| format!("{label} timed out waiting for radio response."))?;
        if d.len() < 2 {
            return Err(format!("{label} returned a malformed response ({} bytes).", d.len()));
        }
        if d[0] != 0 {
            return Err(format!("{label} failed (status={}, error={}).", d[0], d[1]));
        }
        Ok(d)
    }

    fn sync(&mut self, timeout_ms: u64) -> Result<(), String> {
        let mut payload = vec![0x07, 0x07, 0x12, 0x20];
        payload.extend([0x55; 32]);
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        while Instant::now() < deadline {
            if let Some(d) = self.send_raw(SYNC, &payload, 0, 100)? {
                if d.len() >= 2 && d[0] == 0 {
                    sleep(Duration::from_millis(50));
                    self.clear_frames();
                    return Ok(());
                }
            }
        }
        Err(SYNC_TIMEOUT.into())
    }

    /// Upload and start the RAM flasher stub, then confirm the baud rate.
    pub fn load_burner(&mut self, stub: &[u8], progress: &mut dyn FnMut(usize, usize)) -> Result<(), String> {
        if stub.is_empty() {
            return Err("Burner stub binary is empty.".into());
        }
        let total = stub.len();
        let blocks = total.div_ceil(MEM_BLOCK);
        self.say(&format!("Loading RAM burner ({total} bytes)..."));
        self.command(MEM_BEGIN, &pack(&[total as u32, blocks as u32, MEM_BLOCK as u32, 0]), 0, 200, "MEM_BEGIN")?;
        for (seq, block) in stub.chunks(MEM_BLOCK).enumerate() {
            let mut payload = pack(&[block.len() as u32, seq as u32, 0, 0]);
            payload.extend(block);
            self.command(MEM_DATA, &payload, xor_checksum(block), 500, &format!("MEM_DATA #{seq}"))?;
            progress(seq * MEM_BLOCK + block.len(), total);
        }
        self.command(MEM_END, &pack(&[0, 0]), 0, 200, "MEM_END")?;
        sleep(Duration::from_millis(500));
        self.sync(2000)?;
        self.command(SET_BAUD, &pack(&[BAUD, BAUD]), 0, 1000, "SET_BAUD")?;
        sleep(Duration::from_millis(200));
        self.sync(2000)?;
        self.say("RAM burner is ready.");
        Ok(())
    }

    /// Write `data` to flash at a 4096-byte-aligned address.
    pub fn flash_write(&mut self, addr: u32, data: &[u8], progress: &mut dyn FnMut(usize, usize)) -> Result<(), String> {
        if addr as usize % FLASH_BLOCK != 0 {
            return Err(format!("Flash address 0x{addr:x} must be aligned to {FLASH_BLOCK} bytes."));
        }
        if data.is_empty() {
            return Err("Cannot write empty data to flash.".into());
        }
        if (addr as usize).checked_add(data.len()).is_none_or(|end| end > FULL_SIZE) {
            return Err(format!("Write at 0x{addr:x} ({} bytes) exceeds 4 MB flash boundary.", data.len()));
        }
        let total = data.len();
        let blocks = total.div_ceil(FLASH_BLOCK);
        self.say(&format!("Writing {total} bytes to 0x{addr:06x}..."));
        self.command(FLASH_BEGIN, &pack(&[total as u32, blocks as u32, FLASH_BLOCK as u32, addr]), 0, 200, "FLASH_BEGIN")?;
        for (seq, block) in data.chunks(FLASH_BLOCK).enumerate() {
            let offset = seq * FLASH_BLOCK;
            let mut payload = pack(&[block.len() as u32, seq as u32, 0, 0]);
            payload.extend(block);
            let chk = xor_checksum(block);
            let n = seq + 1;
            for attempt in 0..=MAX_RETRIES {
                let resp = self.send_raw(FLASH_DATA, &payload, chk, 2000)?;
                match &resp {
                    Some(d) if d.len() >= 2 && d[0] == 0 => break,
                    None if attempt < MAX_RETRIES => self.say(&format!("Retrying block {n}/{blocks} (timeout)...")),
                    Some(d) if d.first() == Some(&10) && attempt < MAX_RETRIES => {
                        self.say(&format!("Retrying block {n}/{blocks} (busy status 10)..."))
                    }
                    None => {
                        return Err(format!(
                            "Flash write timed out at block {n}/{blocks} (0x{:x}).",
                            addr as usize + offset
                        ));
                    }
                    Some(d) => {
                        return Err(format!(
                            "Flash write failed at block {n}/{blocks} (status={}, error={}).",
                            d.first().copied().unwrap_or(0),
                            d.get(1).copied().unwrap_or(0)
                        ));
                    }
                }
                sleep(Duration::from_millis(250));
                self.clear_frames();
            }
            progress(offset + block.len(), total);
        }
        self.command(FLASH_END, &pack(&[0xFF]), 0, 2000, "FLASH_END")?;
        Ok(())
    }

    /// The radio's own MD5 of a flash region.
    pub fn flash_md5(&mut self, addr: u32, len: usize) -> Result<[u8; 16], String> {
        if len == 0 || (addr as usize).checked_add(len).is_none_or(|end| end > FULL_SIZE) {
            return Err(format!("MD5 range 0x{addr:x} ({len} bytes) is outside 4 MB flash."));
        }
        let timeout = len.div_ceil(1 << 20).max(1) as u64 * 1500;
        let d = self.command(FLASH_MD5, &pack(&[addr, len as u32, 0, 0]), 0, timeout, "FLASH_MD5")?;
        if d.len() < 18 {
            return Err(format!("FLASH_MD5 returned incomplete digest ({} bytes).", d.len()));
        }
        Ok(d[2..18].try_into().unwrap())
    }

    /// Read `len` bytes from flash in 64-byte chunks.
    pub fn flash_read(&mut self, addr: u32, len: usize, progress: &mut dyn FnMut(usize, usize)) -> Result<Vec<u8>, String> {
        if len == 0 {
            return Err("Read length must be positive.".into());
        }
        if (addr as usize).checked_add(len).is_none_or(|end| end > FULL_SIZE) {
            return Err(format!("Read at 0x{addr:x} ({len} bytes) exceeds 4 MB flash boundary."));
        }
        let mut out = Vec::with_capacity(len);
        let mut reported = 0;
        self.say(&format!("Reading {len} bytes from 0x{addr:06x}..."));
        for offset in (0..len).step_by(READ_CHUNK) {
            let n = READ_CHUNK.min(len - offset);
            let at = addr + offset as u32;
            let payload = pack(&[at, n as u32]);
            for attempt in 0..=MAX_RETRIES {
                let resp = self.send_raw(FLASH_READ, &payload, 0, 1000)?;
                match &resp {
                    Some(d) if d.len() == 2 + n && d[0] == 0 => {
                        out.extend(&d[2..]);
                        break;
                    }
                    _ if attempt < MAX_RETRIES => {
                        sleep(Duration::from_millis(100));
                        self.clear_frames();
                    }
                    None => return Err(format!("Flash read timed out at 0x{at:06x}.")),
                    Some(d) => {
                        return Err(format!(
                            "Flash read failed at 0x{at:06x} (status={}, len={}).",
                            d.first().copied().unwrap_or(0),
                            d.len()
                        ));
                    }
                }
            }
            let done = offset + n;
            if done - reported >= 4096 || done == len {
                reported = done;
                progress(done, len);
            }
        }
        Ok(out)
    }

    /// Write, then check the radio's MD5 against ours. Returns the MD5 hex.
    pub fn write_and_verify(&mut self, addr: u32, data: &[u8], progress: &mut dyn FnMut(usize, usize)) -> Result<String, String> {
        self.flash_write(addr, data, progress)?;
        self.say(&format!("Verifying MD5 at 0x{addr:06x}..."));
        let (expected, actual) = (md5(data), self.flash_md5(addr, data.len())?);
        if expected != actual {
            return Err(format!(
                "MD5 mismatch at 0x{addr:06x}! Expected {}, radio reported {}. Re-enter Burn Mode and flash again.",
                hex(&expected),
                hex(&actual)
            ));
        }
        let h = hex(&expected);
        self.say(&format!("Verified OK (MD5: {h})."));
        Ok(h)
    }

    /// Read, then check our MD5 against the radio's. Returns data and MD5 hex.
    pub fn read_and_verify(&mut self, addr: u32, len: usize, progress: &mut dyn FnMut(usize, usize)) -> Result<(Vec<u8>, String), String> {
        let data = self.flash_read(addr, len, progress)?;
        self.say("Verifying backup MD5 against radio flash...");
        let (local, radio) = (md5(&data), self.flash_md5(addr, len)?);
        if local != radio {
            return Err(format!(
                "Backup MD5 mismatch! Read {}, radio reported {}. Please re-enter Burn Mode and back up again.",
                hex(&local),
                hex(&radio)
            ));
        }
        let h = hex(&local);
        self.say(&format!("Backup verified OK (MD5: {h})."));
        Ok((data, h))
    }
}

#[test]
fn slip_and_request() {
    let payload = [0x01, 0xC0, 0x02, 0xDB, 0xC0, 0xDB, 0x03];
    let pkt = request(SYNC, &payload, 0x1234_5678);
    assert_eq!(&pkt[..8], &[0x00, 0x08, 7, 0, 0x78, 0x56, 0x34, 0x12]);
    assert_eq!(&pkt[8..], &payload);

    let enc = slip_encode(&pkt);
    assert_eq!(enc[0], END);
    assert_eq!(*enc.last().unwrap(), END);
    assert_eq!(enc.iter().filter(|&&b| b == END).count(), 2);
    assert_eq!(&enc[9..13], &[0x01, ESC, ESC_END, 0x02]);

    // garbage before the frame and a back-to-back second frame
    let mut slip = Slip::default();
    let mut stream = vec![0x55, 0xAA];
    stream.extend(&enc);
    stream.extend(slip_encode(&[0xDB]));
    let frames: Vec<_> = stream.iter().filter_map(|&b| slip.feed(b)).collect();
    assert_eq!(frames, vec![pkt, vec![0xDB]]);
    assert_eq!(xor_checksum(&[0xEF]), 0);
    // malformed escape right before END must be discarded, not emitted truncated
    let mut bad_slip = Slip::default();
    let bad: Vec<_> = [END, 0x01, ESC, END, 0x02, END].iter().filter_map(|&b| bad_slip.feed(b)).collect();
    assert_eq!(bad, vec![vec![0x02]]);
}

#[test]
fn normal_mode_detected() {
    let mut s = PclinkSniffer::default();
    assert!(s.feed(b"boot\r\n\xDA\xA5dsp: ok\n\xBE\xC3\x81\x82"));
    // Split across read chunks (as during sync)
    let mut s2 = PclinkSniffer::default();
    assert!(!s2.feed(b"\xDA\xA5"));
    assert!(s2.feed(b"log\n\xBE\xC3"));
    let mut s3 = PclinkSniffer::default();
    assert!(!s3.feed(&slip_encode(&[0x01, SYNC, 2, 0, 0, 0, 0, 0, 0, 0])));
    let mut s4 = PclinkSniffer::default();
    assert!(!s4.feed(b"\xDA\xA5\xBE"));
}
