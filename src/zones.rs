//! Channel zones: the radio's memory channels as 20 named zones x 100 slots,
//! kept in flash at 0x380000 (192 KiB). No UI. Layout: `zones_design.md` in
//! the firmware project; the 32-byte record is `memch_read()` /
//! `memch_save()` in `nvmem_c62.c`.
//!
//! A slot decodes into a `chlist::Channel` with the channel list's field
//! meanings, so the Channels tab's sheet edits both. Zones add `power`; an
//! M17 slot keeps its CAN byte (rx | tx << 4) in `rxt`, and a DMR slot its TX
//! colour code + 1 in `extra` when it is not the RX one (0 = same).

use crate::chlist::{self, Channel, DMR, DSTAR, FM, M17, NXDN, P25, TETRA, YSF, crc32};

pub const ADDR: u32 = 0x380000;
pub const SIZE: usize = 0x30000;
pub const ZONES: usize = 20;
pub const SLOTS: usize = 100;
const SECTOR: usize = 0x1000;
const NAMES_AT: usize = 0x28000;
const REC: usize = 32;
const NAMES_BODY: usize = 336;

// Record flags
const USED: u8 = 0x01;
const WIDE: u8 = 0x02;
const RX_TONE: u8 = 0x04; // DMR: CC set
const TX_TONE: u8 = 0x08; // DMR: private call
const RX_DCS: u8 = 0x10; // DMR: TS set
const TX_DCS: u8 = 0x20;
const RX_INV: u8 = 0x40;
const TX_INV: u8 = 0x80;
const RX_ONLY: u8 = 0x80; // in m0

#[derive(Clone, Debug, PartialEq)]
pub struct Zones {
    /// Empty = "Zone N" on the radio
    pub names: Vec<String>,
    /// [zone][slot], None = empty slot
    pub slots: Vec<Vec<Option<Channel>>>,
    /// The radio's current zone, kept as read
    pub current: u8,
}

impl Default for Zones {
    fn default() -> Self {
        Zones { names: vec![String::new(); ZONES], slots: vec![vec![None; SLOTS]; ZONES], current: 0 }
    }
}

fn rd32(d: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]])
}

/// NUL-padded ASCII, printable characters only
fn text(b: &[u8]) -> String {
    b.iter().take_while(|&&c| c != 0).filter(|c| (0x20..0x7F).contains(*c)).map(|&c| c as char).collect()
}

/// The body of the valid bank with the higher seq (serial compare), if any.
fn pick<'a>(d: &'a [u8], at: usize, magic: &[u8], id: &[u8], body: usize) -> Option<&'a [u8]> {
    let mut best: Option<(u32, &[u8])> = None;
    for b in 0..2 {
        let s = &d[at + b * SECTOR..at + b * SECTOR + 16 + body];
        let seq = rd32(s, 8);
        if &s[..4] != magic || &s[4..4 + id.len()] != id || crc32(&s[16..]) != rd32(s, 12) {
            continue;
        }
        if best.is_none_or(|(bs, _)| seq.wrapping_sub(bs) as i32 > 0) {
            best = Some((seq, &s[16..]));
        }
    }
    best.map(|b| b.1)
}

fn sector(out: &mut [u8], magic: &[u8], id: [u8; 4], seq: u32, body: &[u8]) {
    out[..4].copy_from_slice(magic);
    out[4..8].copy_from_slice(&id);
    out[8..12].copy_from_slice(&seq.to_le_bytes());
    out[12..16].copy_from_slice(&crc32(body).to_le_bytes());
    out[16..16 + body.len()].copy_from_slice(body);
}

/// `memch_read()`, into the channel list's field meanings. Values out of
/// range become the default, as the radio reads them.
fn decode(r: &[u8]) -> Option<Channel> {
    let f = r[24];
    if f & USED == 0 {
        return None;
    }
    let on = |bit: u8| f & bit != 0;
    let mode = match r[28] & 0x7F {
        m @ (FM | DMR | M17 | TETRA | NXDN | P25 | YSF | DSTAR) => m,
        _ => FM,
    };
    let (t1, t2, m1, m2, m3) = (r[25], r[26], r[29], r[30], r[31]);
    let mut ch = Channel {
        name: text(&r[..16]),
        rx_hz: rd32(r, 16),
        tx_hz: rd32(r, 20),
        mode,
        bw: on(WIDE) as u8,
        flags: (r[28] & RX_ONLY != 0) as u8 * chlist::RX_ONLY,
        rxt: 0,
        txt: 0,
        tflags: 0,
        res: 0,
        extra: 0,
        key: None,
        power: r[27].min(50),
    };
    match mode {
        FM => {
            ch.rxt = t1 & 0x7F | if on(RX_TONE) { chlist::TONE_ON } else { 0 };
            ch.txt = t2 & 0x7F | if on(TX_TONE) { chlist::TONE_ON } else { 0 };
            for (bit, to) in [(RX_DCS, chlist::RX_DCS), (TX_DCS, chlist::TX_DCS), (RX_INV, chlist::RX_DCS_INV), (TX_INV, chlist::TX_DCS_INV)] {
                if on(bit) {
                    ch.tflags |= to;
                }
            }
        }
        DMR => {
            (ch.rxt, ch.txt, ch.tflags) = (t1, t2, m3);
            let (mut cc_set, private, mut ts_set) = (on(RX_TONE), on(TX_TONE), on(RX_DCS));
            if !cc_set && !private && !ts_set && (1..=2).contains(&m2) {
                (cc_set, ts_set) = (true, true); // an old record
            }
            ch.res = if cc_set { (m1 & 0x0F) + 1 } else { 0 }
                | if ts_set && (1..=2).contains(&m2) { m2 << 5 } else { 0 }
                | if private { 0x80 } else { 0 };
            // A TX colour code other than RX (the radio's DMR TX CC setting), + 1
            if cc_set && m1 >> 4 != m1 & 0x0F {
                ch.extra = (m1 >> 4) + 1;
            }
        }
        NXDN => (ch.rxt, ch.txt, ch.tflags, ch.res, ch.extra) = (if m1 <= 64 { m1 } else { 0 }, m2, m3, t1, t2),
        P25 => {
            if u16::from_le_bytes([m1, m2]) <= 4096 {
                (ch.rxt, ch.txt) = (m1, m2); // NAC + 1, else any
            }
            ch.tflags = m3 & !(chlist::P25_SITE | chlist::P25_TXTG); // no sites in a zone
            if t1 | t2 != 0 {
                ch.tflags |= chlist::P25_TXTG;
                (ch.res, ch.extra) = (t1, t2);
            } else {
                ch.res = chlist::P25_NO_SITE;
            }
        }
        YSF => (ch.rxt, ch.txt) = (if m1 <= 99 { m1 } else { 0 }, if m2 <= 100 { m2 } else { 0 }),
        M17 => ch.rxt = m1,
        _ => {}
    }
    Some(ch)
}

/// `memch_save()`, from the channel list's field meanings
fn encode(ch: &Channel) -> [u8; REC] {
    let mut r = [0u8; REC];
    let name = match ch.name.as_str() {
        "" => format!("{}.{:05}", ch.rx_hz / 1_000_000, ch.rx_hz % 1_000_000 / 10),
        n => n.to_string(),
    };
    for (i, b) in name.bytes().filter(|b| (0x20..=0x7E).contains(b)).take(15).enumerate() {
        r[i] = b;
    }
    r[16..20].copy_from_slice(&ch.rx_hz.to_le_bytes());
    r[20..24].copy_from_slice(&ch.tx_hz.to_le_bytes());
    let mut f = USED | if ch.bw != 0 { WIDE } else { 0 };
    r[27] = ch.power.min(50);
    r[28] = ch.mode & 0x7F | if ch.flags & chlist::RX_ONLY != 0 { RX_ONLY } else { 0 };
    match ch.mode {
        FM => {
            (r[25], r[26]) = (ch.rxt & 0x7F, ch.txt & 0x7F);
            let has = |b: u8, bit: u8, to: u8| if b & bit != 0 { to } else { 0 };
            f |= has(ch.rxt, chlist::TONE_ON, RX_TONE) | has(ch.txt, chlist::TONE_ON, TX_TONE);
            f |= has(ch.tflags, chlist::RX_DCS, RX_DCS) | has(ch.tflags, chlist::TX_DCS, TX_DCS);
            f |= has(ch.tflags, chlist::RX_DCS_INV, RX_INV) | has(ch.tflags, chlist::TX_DCS_INV, TX_INV);
        }
        DMR => {
            (r[25], r[26], r[31]) = (ch.rxt, ch.txt, ch.tflags);
            if let cc @ 1..=16 = ch.res & 0x1F {
                f |= RX_TONE;
                let tx = if (1..=16).contains(&ch.extra) { ch.extra - 1 } else { cc - 1 };
                r[29] = (cc - 1) | tx << 4; // RX and TX colour code
            }
            if let ts @ 1..=2 = (ch.res >> 5) & 3 {
                f |= RX_DCS;
                r[30] = ts;
            }
            if ch.res & 0x80 != 0 {
                f |= TX_TONE;
            }
        }
        NXDN => (r[29], r[30], r[31], r[25], r[26]) = (ch.rxt, ch.txt, ch.tflags, ch.res, ch.extra),
        P25 => {
            (r[29], r[30], r[31]) = (ch.rxt, ch.txt, ch.tflags & !(chlist::P25_SITE | chlist::P25_TXTG));
            if ch.tflags & chlist::P25_TXTG != 0 {
                (r[25], r[26]) = (ch.res, ch.extra);
            }
        }
        YSF => (r[29], r[30]) = (ch.rxt, ch.txt),
        M17 => r[29] = ch.rxt,
        _ => {}
    }
    r[24] = f;
    r
}

impl Zones {
    /// Decode the 192 KiB region (a longer slice is cut). Fails only when
    /// it is too short or holds no valid zone or names sector at all.
    pub fn parse(d: &[u8]) -> Result<Zones, String> {
        if d.len() < SIZE {
            return Err(format!("zone memory is {SIZE} bytes, this is {}", d.len()));
        }
        let mut z = Zones::default();
        let mut found = false;
        for i in 0..ZONES {
            if let Some(body) = pick(d, i * 2 * SECTOR, b"OZCH", &[1, i as u8, SLOTS as u8, 0], SLOTS * REC) {
                found = true;
                for (s, r) in body.chunks(REC).enumerate() {
                    z.slots[i][s] = decode(r);
                }
            }
        }
        if let Some(b) = pick(d, NAMES_AT, b"OZNM", &[1, ZONES as u8, 0, 0], NAMES_BODY) {
            found = true;
            z.current = if (b[0] as usize) < ZONES { b[0] } else { 0 };
            for i in 0..ZONES {
                z.names[i] = text(&b[16 + i * 16..31 + i * 16]); // the radio ends each at 15
            }
        }
        if !found {
            return Err("no zones in it (firmware without zones, or none saved yet)".into());
        }
        Ok(z)
    }

    /// The whole region as PC tools write it: bank 0 with seq 1, bank 1 erased.
    pub fn build(&self) -> Vec<u8> {
        let mut out = vec![0xFF; SIZE];
        for i in 0..ZONES {
            let body: Vec<u8> = self.slots[i].iter().flat_map(|s| s.as_ref().map_or([0; REC], encode)).collect();
            sector(&mut out[i * 2 * SECTOR..], b"OZCH", [1, i as u8, SLOTS as u8, 0], 1, &body);
        }
        let mut body = vec![0u8; NAMES_BODY];
        body[0] = self.current.min((ZONES - 1) as u8);
        for (i, n) in self.names.iter().enumerate() {
            for (j, b) in n.bytes().filter(|b| (0x20..=0x7E).contains(b)).take(15).enumerate() {
                body[16 + i * 16 + j] = b;
            }
        }
        sector(&mut out[NAMES_AT..], b"OZNM", [1, ZONES as u8, 0, 0], 1, &body);
        out
    }

    pub fn used(&self, z: usize) -> usize {
        self.slots[z].iter().flatten().count()
    }

    /// The name the radio shows
    pub fn label(&self, z: usize) -> String {
        match self.names[z].as_str() {
            "" => format!("Zone {}", z + 1),
            n => n.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Built by `fixture()` below; for cross-checks with the firmware and the website.
    const FIXTURE: &[u8] = include_bytes!("../assets/zones_test.bin");

    #[allow(clippy::too_many_arguments)]
    fn ch(name: &str, rx: u32, tx: u32, mode: u8, bw: u8, flags: u8, f: [u8; 5], power: u8) -> Option<Channel> {
        let [rxt, txt, tflags, res, extra] = f;
        Some(Channel { name: name.into(), rx_hz: rx, tx_hz: tx, mode, bw, flags, rxt, txt, tflags, res, extra, key: None, power })
    }

    /// Zones 1, 2 and 20: every mode, named; the radio's current zone is 2.
    fn fixture() -> Zones {
        let mut z = Zones::default();
        (z.names[0], z.names[1], z.names[19], z.current) = ("Analog".into(), "Digital".into(), "Last zone".into(), 1);
        let s = &mut z.slots;
        // FM: TX CTCSS 88.5 (index 8), 25 kHz, 5 W
        s[0][0] = ch("VK5 APRS", 145_175_000, 145_175_000, FM, 1, 0, [0, 0x80 | 8, 0, 0, 0], 50);
        // FM: RX D023N, TX D754I, 12.5 kHz, 1 W, RX only
        s[0][1] = ch("DCS rpt", 439_125_000, 434_125_000, FM, 0, 1, [0x80, 0x80 | 103, 0x01 | 0x02 | 0x08, 0, 0], 10);
        // FM: RX and TX CTCSS 254.1, slot 100
        s[0][99] = ch("Slot 100", 146_500_000, 146_500_000, FM, 1, 0, [0x80 | 49, 0x80 | 49, 0, 0, 0], 25);
        // DMR: TG 505, CC 1, TS2, group, 2.5 W, repeater offset
        s[1][0] = ch("DMR 505", 438_500_000, 431_500_000, DMR, 0, 0, [0xF9, 0x01, 0x00, 2 | 2 << 5, 0], 25);
        // DMR: private call to 3120001 (0x2F9B81), CC and TS not set
        s[1][1] = ch("DMR priv", 439_000_000, 439_000_000, DMR, 0, 0, [0x81, 0x9B, 0x2F, 0x80, 0], 50);
        // NXDN: RAN 1 (stored 2), TG 300, LCN 7
        s[1][2] = ch("NXDN", 440_000_000, 440_000_000, NXDN, 0, 0, [2, 0x2C, 0x01, 7, 0], 50);
        // P25: NAC 293 (stored 0x294), TX TG 10
        s[1][3] = ch("P25", 441_000_000, 441_000_000, P25, 0, 0, [0x94, 0x02, chlist::P25_TXTG, 10, 0], 50);
        // P25: NAC any, default TG
        s[1][4] = ch("P25 any", 441_500_000, 441_500_000, P25, 0, 1, [0, 0, 0, chlist::P25_NO_SITE, 0], 50);
        // YSF: RX DG-ID 10, TX DG-ID 20 (stored 21)
        s[1][5] = ch("YSF", 442_000_000, 442_000_000, YSF, 0, 0, [10, 21, 0, 0, 0], 50);
        // M17: CAN 5 (RX and TX)
        s[1][6] = ch("M17", 443_000_000, 443_000_000, M17, 1, 1, [0x55, 0, 0, 0, 0], 50);
        s[19][0] = ch("TETRA", 390_000_000, 390_000_000, TETRA, 1, 1, [0; 5], 50);
        s[19][49] = ch("D-STAR", 145_375_000, 145_375_000, DSTAR, 0, 0, [0; 5], 50);
        z
    }

    #[test]
    fn round_trip_and_bank_choice() {
        let z = fixture();
        let img = z.build();
        if std::env::var("WRITE_ZONES_FIXTURE").is_ok() {
            std::fs::write("assets/zones_test.bin", &img).unwrap();
        }
        assert_eq!(img, FIXTURE);
        assert_eq!(Zones::parse(&img).unwrap(), z);
        assert_eq!((z.used(1), z.label(1), z.label(2)), (7, "Digital".to_string(), "Zone 3".to_string()));

        // Zone 1 bank 1 newer: it wins, also across the seq wrap
        let mut newer = z.clone();
        newer.slots[0][0].as_mut().unwrap().name = "Newer".into();
        let mut d = img.clone();
        d[SECTOR..2 * SECTOR].copy_from_slice(&newer.build()[..SECTOR]);
        d[SECTOR + 8..SECTOR + 12].copy_from_slice(&0u32.to_le_bytes());
        d[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Zones::parse(&d).unwrap(), newer);
        // Bank 1's CRC broken: back to bank 0
        d[SECTOR + 16] ^= 1;
        assert_eq!(Zones::parse(&d).unwrap(), z);
        // Erased flash holds no zones
        assert!(Zones::parse(&vec![0xFF; SIZE]).is_err());

        // DMR: a TX colour code other than RX (RX CC 1, TX CC 2) survives
        let (mut d, z1) = (img.clone(), 2 * SECTOR + 16);
        d[z1 + 29] = 0x21; // zone 2, slot 1, m1
        let crc = crc32(&d[z1..z1 + SLOTS * REC]);
        d[z1 - 4..z1].copy_from_slice(&crc.to_le_bytes());
        assert_eq!(Zones::parse(&d).unwrap().build(), d);

        // Stored values out of range become the default; the highest ones are kept
        let stored = |mode: u8, m1: u8, m2: u8| {
            let mut r = [0u8; REC];
            (r[24], r[27], r[28], r[29], r[30]) = (USED, 200, mode, m1, m2);
            let ch = decode(&r).unwrap();
            assert_eq!(ch.power, 50);
            (ch.rxt, ch.txt)
        };
        assert_eq!((stored(NXDN, 65, 0), stored(NXDN, 64, 0)), ((0, 0), (64, 0)));
        assert_eq!((stored(P25, 0x01, 0x10), stored(P25, 0x00, 0x10)), ((0, 0), (0x00, 0x10)));
        assert_eq!((stored(YSF, 100, 101), stored(YSF, 99, 100)), ((0, 0), (99, 100)));
    }
}
