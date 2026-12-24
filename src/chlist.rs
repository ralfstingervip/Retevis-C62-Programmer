//! The radio's channel list image ("OCHL" v2, then optional "DMRC" v2 and
//! "P25X" v1), kept in flash at 0x2C0000. No UI. Port of the reference
//! `docs/chlist.js` / `scripts/chlist.py`, output byte-identical.
//!
//! Channels are decoded into their raw 20-byte record fields, so every mode
//! and every field survives a read and write. Everything else is kept as
//! bytes: TETRA records (only their name offsets are redone), the DMR / NXDN
//! contacts (the per-channel DMR keys are rebuilt, they hold channel
//! numbers) and the whole P25X block (channels point into it by site index).

use std::collections::HashMap;

pub const ADDR: u32 = 0x2C0000;
pub const SIZE: usize = 0x10000;

pub const FM: u8 = 1;
pub const DMR: u8 = 2;
pub const M17: u8 = 3;
pub const TETRA: u8 = 4;
pub const NXDN: u8 = 5;
pub const P25: u8 = 7;
pub const YSF: u8 = 8;
pub const DSTAR: u8 = 9;
/// In the order the browser editor lists them
pub const MODES: [(u8, &str); 8] = [
    (FM, "FM"),
    (DMR, "DMR"),
    (P25, "P25"),
    (YSF, "YSF"),
    (DSTAR, "D-STAR"),
    (TETRA, "TETRA"),
    (NXDN, "NXDN"),
    (M17, "M17"),
];

pub const RX_ONLY: u8 = 0x01; // flags
pub const TONE_ON: u8 = 0x80; // rxt / txt in FM
pub const RX_DCS: u8 = 0x01; // tflags in FM
pub const TX_DCS: u8 = 0x02;
pub const RX_DCS_INV: u8 = 0x04;
pub const TX_DCS_INV: u8 = 0x08;
pub const P25_SITE: u8 = 0x01; // tflags in P25
pub const P25_TXTG: u8 = 0x02;
pub const P25_NO_SITE: u8 = 0xFF; // res in P25

/// CTCSS tones in tenths of Hz, index = tone number
pub const CTCSS: [u16; 50] = [
    670, 693, 719, 744, 770, 797, 825, 854, 885, 915, 948, 974, 1000, 1035, 1072, 1109, 1148, 1188, 1230, 1273, 1318,
    1365, 1413, 1462, 1514, 1567, 1598, 1622, 1655, 1679, 1713, 1738, 1773, 1799, 1835, 1862, 1899, 1928, 1966, 1995,
    2035, 2065, 2107, 2181, 2257, 2291, 2336, 2418, 2503, 2541,
];
/// DCS codes (octal digits), index = code number
pub const DCS: [&str; 104] = [
    "023", "025", "026", "031", "032", "036", "043", "047", "051", "053", "054", "065", "071", "072", "073", "074", "114",
    "115", "116", "122", "125", "131", "132", "134", "143", "145", "152", "155", "156", "162", "165", "172", "174", "205",
    "212", "223", "225", "226", "243", "244", "245", "246", "251", "252", "255", "261", "263", "265", "266", "271", "274",
    "306", "311", "315", "325", "331", "332", "343", "346", "351", "356", "364", "365", "371", "411", "412", "413", "423",
    "431", "432", "445", "446", "452", "454", "455", "462", "464", "465", "466", "503", "506", "516", "523", "526", "532",
    "546", "565", "606", "612", "624", "627", "631", "632", "654", "662", "664", "703", "712", "723", "731", "732", "734",
    "743", "754",
];

const HEADER: usize = 32;
const EXT_HEADER: usize = 20; // DMRC and P25X
/// TETRA filters, IDs, location areas, ranges: (record size, name offset at)
const TETRA_RECS: [(usize, usize); 4] = [(4, 0), (12, 4), (8, 4), (20, 8)];

/// One channel record as the firmware reads it. What `rxt`..`extra` mean
/// depends on the mode (see `channels.rs`).
#[derive(Clone, Debug, PartialEq)]
pub struct Channel {
    pub name: String,
    pub rx_hz: u32,
    pub tx_hz: u32,
    pub mode: u8,
    /// 0 = 12.5 kHz, 1 = 25 kHz
    pub bw: u8,
    pub flags: u8,
    pub rxt: u8,
    pub txt: u8,
    pub tflags: u8,
    pub res: u8,
    pub extra: u8,
    /// DMR channels only: key ID and the 5-byte key (kept in DMRC)
    pub key: Option<[u8; 6]>,
    /// TX power in hundreds of mW. Zones only (`zones.rs`): the list has no
    /// field for it and the radio gives its channels full power, 50
    pub power: u8,
}

#[derive(Clone, Default)]
pub struct List {
    pub channels: Vec<Channel>,
    /// P25 trunked sites: name and control channels (read from the P25X block)
    pub sites: Vec<(String, Vec<u32>)>,
    /// Each TETRA record kind: the record's bytes and its name
    tetra: [Vec<(Vec<u8>, String)>; 4],
    /// DMRC without its keys: contact count, contact records, their names
    dmr: Option<(u16, Vec<u8>, Vec<u8>)>,
    /// The whole P25X block
    p25: Option<Vec<u8>>,
    /// The channels came from a list made for the Super62 firmware: their mode
    /// or talkgroup can be wrong. `compile` drops that list's own blocks, so
    /// the sign is only in the image it was read from.
    pub super62: bool,
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

fn rd16(d: &[u8], at: usize) -> usize {
    u16::from_le_bytes([d[at], d[at + 1]]) as usize
}

fn rd32(d: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]])
}

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

/// NUL-terminated string at `base + off`, which must end before `limit`.
fn cstr(d: &[u8], base: usize, off: u32, limit: usize) -> Result<String, String> {
    let start = base + off as usize;
    let len = d.get(start..limit).and_then(|s| s.iter().position(|&b| b == 0));
    let len = len.ok_or(format!("string at {off} is out of bounds"))?;
    Ok(d[start..start + len].iter().map(|&b| b as char).collect())
}

/// Checks a block's header fields shared by DMRC and P25X; returns its size.
fn ext_block(d: &[u8], at: usize, magic: &[u8], version: usize) -> Result<Option<usize>, String> {
    if at + 4 > d.len() || &d[at..at + 4] != magic {
        return Ok(None);
    }
    let name = String::from_utf8_lossy(magic);
    if at + EXT_HEADER > d.len() {
        return Err(format!("damaged {name} block"));
    }
    let size = rd32(d, at + 8) as usize;
    if rd16(d, at + 4) != version || size < EXT_HEADER || at.checked_add(size).is_none_or(|e| e > d.len()) || d[at + size - 1] != 0 {
        return Err(format!("damaged {name} block"));
    }
    if crc32(&d[at + EXT_HEADER..at + size]) != rd32(d, at + 12) {
        return Err(format!("bad {name} checksum"));
    }
    Ok(Some(size))
}

impl List {
    /// Decode an image (trailing bytes such as erased flash are ignored).
    pub fn parse(d: &[u8]) -> Result<List, String> {
        if d.len() < HEADER || &d[..4] != b"OCHL" {
            return Err("not a channel list (no OCHL at the start)".into());
        }
        let (ver, size, str_at) = (rd16(d, 4), rd32(d, 8) as usize, rd32(d, 28) as usize);
        if !(1..=2).contains(&ver) || rd16(d, 6) != HEADER {
            return Err(format!("channel list version {ver} is not supported"));
        }
        let nc = rd16(d, 16);
        let counts = [rd16(d, 18), rd16(d, 20), rd16(d, 22), rd16(d, 24)];
        if counts[1] > 30 {
            return Err("damaged channel list (too many TETRA filters)".into());
        }
        let body: usize = HEADER + nc * 20 + counts.iter().zip(TETRA_RECS).map(|(n, (sz, _))| n * sz).sum::<usize>();
        if size > d.len() || str_at != body || str_at >= size || d[size - 1] != 0 {
            return Err("damaged channel list (bad sizes)".into());
        }
        if crc32(&d[HEADER..size]) != rd32(d, 12) {
            return Err("damaged channel list (bad checksum)".into());
        }
        let mut list = List::default();
        let mut at = HEADER;
        for _ in 0..nc {
            let r = &d[at..at + 20];
            list.channels.push(Channel {
                name: cstr(d, str_at, rd32(r, 8), size)?,
                rx_hz: rd32(r, 0),
                tx_hz: rd32(r, 4),
                mode: r[12],
                bw: r[13],
                flags: r[14],
                rxt: r[15],
                txt: r[16],
                tflags: r[17],
                res: r[18],
                extra: r[19],
                key: None,
                power: 50,
            });
            at += 20;
        }
        for (k, (rec, name_at)) in TETRA_RECS.into_iter().enumerate() {
            for _ in 0..counts[k] {
                let r = d[at..at + rec].to_vec();
                let name = cstr(d, str_at, rd32(&r, name_at), size)?;
                list.tetra[k].push((r, name));
                at += rec;
            }
        }

        // Mode 6 is P25 in Super62 and never a channel here; a TGFM block is always after its DMRC
        list.super62 = list.channels.iter().any(|ch| ch.mode == 6);
        let mut ext = align4(size);
        if let Some(dsize) = ext_block(d, ext, b"DMRC", 2)? {
            let (n, nk) = (rd16(d, ext + 6), rd16(d, ext + 16));
            let contacts = ext + EXT_HEADER;
            let keys = contacts + n * 8;
            let names = keys + nk * 8;
            if names >= ext + dsize {
                return Err("damaged DMRC block (bad sizes)".into());
            }
            for i in 0..nk {
                let k = &d[keys + i * 8..keys + i * 8 + 8];
                if let Some(ch) = list.channels.get_mut(rd16(k, 0)) {
                    ch.key = Some([k[2], k[3], k[4], k[5], k[6], k[7]]);
                }
            }
            list.dmr = Some((n as u16, d[contacts..keys].to_vec(), d[names..ext + dsize].to_vec()));
            ext += align4(dsize);
            list.super62 |= d.get(ext..ext + 4) == Some(b"TGFM");
        }
        if let Some(psize) = ext_block(d, ext, b"P25X", 1)? {
            let p = &d[ext..ext + psize];
            let (ntg, nrid, nsite) = (rd16(p, 6), rd16(p, 16), rd16(p, 18));
            let sites = EXT_HEADER
                .checked_add(ntg.saturating_mul(12))
                .and_then(|v| v.checked_add(nrid.saturating_mul(8)))
                .ok_or("damaged P25X block (bad sizes)")?;
            let ccs = sites.checked_add(nsite.saturating_mul(8)).ok_or("damaged P25X block (bad sizes)")?;
            if nsite > 255 || ccs > psize {
                return Err("damaged P25X block (bad sizes)".into());
            }
            let total_ccs = (0..nsite)
                .map(|i| rd16(p, sites + i * 8 + 4) + p[sites + i * 8 + 6] as usize)
                .max()
                .unwrap_or(0);
            let strs = ccs.checked_add(total_ccs.saturating_mul(4)).ok_or("damaged P25X block (bad sizes)")?;
            if strs >= psize {
                return Err("damaged P25X block (bad sizes)".into());
            }
            for i in 0..nsite {
                let s = sites + i * 8;
                let (first, n) = (rd16(p, s + 4), p[s + 6] as usize);
                let freqs = (first..first + n).map(|j| rd32(p, ccs + j * 4)).collect();
                list.sites.push((cstr(p, strs, rd32(p, s), psize)?, freqs));
            }
            list.p25 = Some(p.to_vec());
        }
        Ok(list)
    }

    /// Build the image, as `compileChannelList` does.
    pub fn compile(&self) -> Result<Vec<u8>, String> {
        let mut strs: Vec<u8> = Vec::new();
        let mut seen: HashMap<String, u32> = HashMap::new();
        // Deduplicated, in first-use order, as the reference does
        let mut name_ref = |s: &str, what: String| -> Result<u32, String> {
            if let Some(&off) = seen.get(s) {
                return Ok(off);
            }
            if s.bytes().any(|b| b == 0 || b > 0x7F) {
                return Err(format!("{what}: {s:?}: use ASCII characters only"));
            }
            let off = strs.len() as u32;
            strs.extend_from_slice(s.as_bytes());
            strs.push(0);
            seen.insert(s.to_string(), off);
            Ok(off)
        };
        let mut body = Vec::new();
        let mut keys = Vec::new();
        for (i, ch) in self.channels.iter().enumerate() {
            let off = name_ref(&ch.name, format!("channel {}", i + 1))?;
            body.extend_from_slice(&ch.rx_hz.to_le_bytes());
            body.extend_from_slice(&ch.tx_hz.to_le_bytes());
            body.extend_from_slice(&off.to_le_bytes());
            body.extend_from_slice(&[ch.mode, ch.bw, ch.flags, ch.rxt, ch.txt, ch.tflags, ch.res, ch.extra]);
            if let (DMR, Some(k)) = (ch.mode, ch.key) {
                keys.extend_from_slice(&(i as u16).to_le_bytes());
                keys.extend_from_slice(&k);
            }
        }
        for (k, (_, name_at)) in TETRA_RECS.into_iter().enumerate() {
            for (rec, name) in &self.tetra[k] {
                let mut r = rec.clone();
                let off = name_ref(name, "TETRA name".into())?;
                r[name_at..name_at + 4].copy_from_slice(&off.to_le_bytes());
                body.extend_from_slice(&r);
            }
        }
        if strs.is_empty() {
            strs.push(0);
        }

        let mut rest = body;
        rest.extend_from_slice(&strs);
        let n = |k: usize| (self.tetra[k].len() as u16).to_le_bytes();
        let mut out = b"OCHL".to_vec();
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&(HEADER as u16).to_le_bytes());
        out.extend_from_slice(&((HEADER + rest.len()) as u32).to_le_bytes());
        out.extend_from_slice(&crc32(&rest).to_le_bytes());
        out.extend_from_slice(&(self.channels.len() as u16).to_le_bytes());
        for k in 0..4 {
            out.extend_from_slice(&n(k));
        }
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&((HEADER + rest.len() - strs.len()) as u32).to_le_bytes());
        out.extend_from_slice(&rest);

        let (nc, contacts, names) = self.dmr.clone().unwrap_or((0, Vec::new(), vec![0]));
        if nc > 0 || !keys.is_empty() {
            let mut rest = contacts;
            rest.extend_from_slice(&keys);
            rest.extend_from_slice(&names);
            out.resize(align4(out.len()), 0);
            out.extend_from_slice(b"DMRC");
            out.extend_from_slice(&2u16.to_le_bytes());
            out.extend_from_slice(&nc.to_le_bytes());
            out.extend_from_slice(&((EXT_HEADER + rest.len()) as u32).to_le_bytes());
            out.extend_from_slice(&crc32(&rest).to_le_bytes());
            out.extend_from_slice(&((keys.len() / 8) as u16).to_le_bytes());
            out.extend_from_slice(&[0, 0]);
            out.extend_from_slice(&rest);
        }
        if let Some(p) = &self.p25 {
            out.resize(align4(out.len()), 0);
            out.extend_from_slice(p);
        }
        if out.len() > SIZE {
            return Err(format!("the list is {} bytes, more than the radio's 65,536", out.len()));
        }
        Ok(out)
    }

    /// What else the list holds besides channels, for the tab: "3 DMR contacts, ..."
    pub fn others(&self) -> String {
        let mut v = Vec::new();
        let tetra: usize = self.tetra.iter().map(|t| t.len()).sum();
        if let Some((n @ 1.., ..)) = &self.dmr {
            v.push(format!("{n} DMR / NXDN contacts"));
        }
        if let Some(p) = &self.p25 {
            v.push(format!("{} P25 talkgroups, {} radio IDs, {} sites", rd16(p, 6), rd16(p, 16), rd16(p, 18)));
        }
        if tetra > 0 {
            v.push(format!("{tetra} TETRA entries"));
        }
        v.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `scripts/chlist.py` output for the reference `scripts/c62/channels/example.h`
    /// plus two lines: `DMR_CHANNEL("DMR Key", 441000000, "0A1B2C3D4E", 91, 3, 2,
    /// PRIVATE, TX)` and `FM_CHANNEL("Dispatch", 145175000, 145175000, 25000, D754I,
    /// 2541)`: every mode, a DMR key, contacts, a P25 site, TETRA names shared.
    pub const FIXTURE: &[u8] = include_bytes!("../assets/channels_test.bin");

    #[test]
    fn parse_compile_byte_identical_and_edit() {
        let list = List::parse(FIXTURE).unwrap();
        assert_eq!(list.channels.len(), 21);
        assert_eq!(list.sites, vec![("Metro P25".to_string(), vec![439_125_000, 439_137_500])]);
        assert_eq!(list.channels[19].key, Some([1, 0x0A, 0x1B, 0x2C, 0x3D, 0x4E]));
        assert_eq!(list.compile().unwrap(), FIXTURE);
        // Erased flash after the image is ignored
        let mut padded = FIXTURE.to_vec();
        padded.resize(SIZE, 0xFF);
        assert_eq!(List::parse(&padded).unwrap().compile().unwrap(), FIXTURE);

        // Edit one field, move the key channel: the key follows it
        let mut list = list;
        list.channels[0].name = "Renamed".into();
        let key_ch = list.channels.remove(19);
        list.channels.insert(0, key_ch);
        let again = List::parse(&list.compile().unwrap()).unwrap();
        assert_eq!(again.channels[1].name, "Renamed");
        assert_eq!(again.channels, list.channels);
        assert_eq!(again.others(), list.others());

        // A Super62 list: a TGFM block after DMRC (over the P25X block here), or a mode 6 channel
        assert!(!again.super62);
        let mut other = FIXTURE.to_vec();
        let p25x = other.windows(4).position(|w| w == b"P25X").unwrap();
        other[p25x..p25x + 4].copy_from_slice(b"TGFM");
        assert!(List::parse(&other).unwrap().super62);
        list.channels[1].mode = 6;
        assert!(List::parse(&list.compile().unwrap()).unwrap().super62);

        // Truncated DMRC header (4..19 bytes) must error, not silently drop contacts
        let mut trunc = FIXTURE.to_vec();
        let ochl_end = align4(rd32(&trunc, 8) as usize);
        trunc.truncate(ochl_end + 8);
        assert!(List::parse(&trunc).is_err());

        // Malformed P25X block with oversized ntg/nrid/nsite must return Err, never panic
        let mut bad_p25 = List::default().compile().unwrap();
        while bad_p25.len() % 4 != 0 {
            bad_p25.push(0);
        }
        let mut p25 = vec![0u8; 24];
        p25[0..4].copy_from_slice(b"P25X");
        p25[4..6].copy_from_slice(&1u16.to_le_bytes()); // version 1
        p25[6..8].copy_from_slice(&100u16.to_le_bytes()); // ntg = 100 (exceeds psize!)
        p25[8..12].copy_from_slice(&24u32.to_le_bytes()); // size = 24
        p25[18..20].copy_from_slice(&1u16.to_le_bytes()); // nsite = 1
        let crc = crc32(&p25[EXT_HEADER..]);
        p25[12..16].copy_from_slice(&crc.to_le_bytes());
        bad_p25.extend_from_slice(&p25);
        assert!(List::parse(&bad_p25).is_err());
    }
}
