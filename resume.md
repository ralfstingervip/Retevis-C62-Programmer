# Resume — C62 Programmer

Where the project stands, so the next session can pick it up. Update at the end
of every session. The spec and rules are in `CLAUDE.md`.

## Status (2026-12-24, session 12)

**Ultra 62 v2.6.0 support, app v0.4.0.** Done from the firmware's own diff v2.4.0..v2.6.0 (`cd5aff26..HEAD`)
by two Opus 5.6 agents and an independent review. `cargo test`: 13 passed, 1 ignored (the manifest test,
run separately). **Not run on a radio.** No settings key was added in v2.5.0 / v2.6.0 (P1 / P2 actions and
the Pager still have none on the PC link).

- **PC link**: packets up to 1280 bytes (v2.5.0 raised it; anything over 900 was dropped, e.g. a long TETRA
  info packet). A magic inside a packet no longer restarts it; a bad one is replayed, as in `pclink.js`.
- **APRS**: since v2.5.0 **any `@s` makes the radio drop an APRS frame that waits or is on the air**
  (`newCfg` in `OpMode_APRS.cpp`). So Station edits wait until no frame is pending, queued or up to 4 s keyed,
  and a send waits 2 s behind a Station edit. "Set squelch" and the frequency box send at once and say the
  waiting frame is dropped. The Settings tab does not hold: a change there can still drop a frame.
- **Airband** (108-137 MHz, AM in FM mode, receive only): RX there makes a channel RX only and simplex; amber
  when TX is allowed (the radio skips such a channel) or the mode is not FM. Remote view says AM.
- **Super62 lists**: warned about while in the table and before Write (mode 6, or a TGFM block after DMRC).
  A list saved as .bin from the app loses the TGFM sign.
- **Zones**: out-of-range stored values become the default, as `memch_read()`.
- **Full restore** no longer rewrites the calibration sector when it is already the same.
- Remote view: P1 / P2 / Side hints as the firmware's defaults; no channel line in APRS / Pager mode.

## Status (2026-12-23, session 11)

Committed session 10 after a read-through of the whole diff. One regression in it fixed: an emptied
channel list or an emptied set of zones was no longer saved, so the old one came back at the next
start (`saved()` / `saved_zones()`, covered in `rows_as_text_round_trip`). The new reset-vector check
in `flash_local` accepts every Ultra 62 image we have and refuses the DSP and burner files.
`cargo test`: 13 passed, 1 ignored. **Not run on a radio**, and burn-mode writes changed (`write_frame`).

## Status (2026-12-15, end of session 10)

**Session 10: 12-Subagent Full Ecosystem Audit & Surgical Remediation (uncommitted).** Strictly
offline audit and remediation pass across every module; `cargo test` passes (**13 passed, 0 failed,
1 ignored**), `cargo clippy --all-targets` exits 0 (0 new warnings), and `target\release\c62-programmer.exe`
rebuilt (`25,615,360 B`, 2026-12-15 22:16). Nothing run on a radio or against APRS-IS.

- **`src/burn.rs`**: Fixed Windows 20 ms serial write timeout aborting 4 KB SLIP writes (`write_frame()`
  with 3 s deadline retrying `Ok(0)`/`TimedOut`/`Interrupted`/`WouldBlock`); replaced `pclink_heard`
  buffer with 4-byte sliding `PclinkSniffer` active in both `refuse_normal_mode()` and `sync()`;
  hardened `Slip::feed` (`!self.escaped` on `END`), added `FULL_SIZE` `checked_add` bounds in
  `flash_write`/`flash_read`/`flash_md5`, raised `FLASH_DATA` timeout to 2000 ms, logged underlying OS
  errors; added `normal_mode_detected` unit test.
- **`src/flash.rs` & `src/main.rs`**: Guarded `FlashTab::start` against concurrent jobs and excluded
  `Connect`/port picker while burning; replaced background-thread `rfd::MessageDialog` in `restore_full`
  with in-app egui modal (`cal_prompt`) + monotonic progress bar; prevented viewport close during active
  burn jobs; added atomic temp+sync+rename writes and partial backup cleanup; hardened `flash_local`
  (rejects burner/dsp/settings/cal/magic headers & checks Cortex-M reset vector) and `restore_settings`
  (rejects channel/zone magic, blank images, and radio calibration MD5 match); cached
  `latest_full_backup()` for 2 s with invalidation; emitted `Event::Closed` and cleared `link_error` on
  manual Disconnect/port change; synced gitignored `firmware/manifest.json` to v2.4.0.
- **`src/chlist.rs`, `src/zones.rs`, `src/channels.rs`**: Checked `nsite`/`ccs` bounds before indexing
  P25 sites and `counts[1] <= 30`; errored on truncated 4..19 B `DMRC`/`P25X` headers; clamped zone
  `current`, ASCII names, and TX power to `<= 5.0 W` (50); stripped UTF-8 BOM in CSV import; fixed
  `paste()` empty/full-zone edge cases with Yes/No overwrite confirm; added Yes/No confirm on Channel
  List Write; pruned non-applicable `bad` cells on dropdown change; gated Zones `Save .bin` and CSV
  exports on `bad.is_empty()`; preserved empty named zones in CSV round-trips; guarded bad 0-channel CSV
  from wiping the list; salted table/cell IDs by `(zones_view, zone)` and prevented background Read from
  clobbering the inactive view; added regression tests.
- **`src/pclink.rs`, `src/settings.rs`, `src/remote.rs`**: Added `tx_queued()` counter so Settings
  pending deadline waits until queued `@s` lines drain; waited for `key_free` before leading `\n` on
  `@k`; added `Settings::reset()` on disconnect; skipped non-string/non-number JSON values in `load()`;
  rejected `diml` 1..4, fixed `Coord` `unsigned_abs()`, uppercased `call`, omitted `DEAD` keys on save;
  mapped `"G" => "PAGER"`, folded `"tdcs"` into `"tt"`, fixed `dec` u32 overflow, pixel-snapped only
  `rect.min`, fixed empty `ch` formatting; added wide-RLE test.
- **`src/aprs.rs` & `src/map.rs`**: Strict ASCII AX.25 callsign validation in `tnc2()` and hardened
  `gate_line()` against control chars & case/SSID bypass of `NOGATE`/`RFONLY`/`TCPIP`/`TCPXX`/`qA*`/`qI*`;
  bounded `is_run()` reads + `sync_channel(512)` backpressure; fixed `ax == "bad"` retry, squelch
  button state sync, recorded login `is_call` for `,qAR,`, tightened `mic_e()`, stripped `\0`, fixed
  repaint & `busy()` edge cases; guarded map click/Mercator bounds and PNG `<= 512×512` size before
  decode; added AX.25 injection & `gate_line` tests.

## Status (2026-12-15, end of session 9)

**Session 9: Channel Zones** (firmware feature, spec `..\20261207 Retevis C62\zones_design.md`,
flash layout fixed there). One Opus 5.5 subagent. `cargo test` passes (13 tests + 1 ignored),
release exe rebuilt. Nothing here was run on a radio; the firmware side was being written at
the same time.

- **`src/zones.rs`** (codec, no UI): the 192 KB region at 0x380000. Reads: per zone and the names
  sector, the valid bank (magic, version, zone / slots, CRC-32) with the higher seq (serial
  compare); no valid sector at all = "no zones". Writes: bank 0 with seq 1, bank 1 and the rest
  0xFF, every zone written (empty slots all zero), the radio's current zone kept. A slot decodes
  into a `chlist::Channel` with the channel list's field meanings (as `cps_io_builtin.c` maps a
  list record), so the Channels sheet edits both; `Channel` got a `power` field (hundreds of mW;
  the list's channels read as 50, the full power the radio gives them). M17 keeps its CAN byte
  in `rxt`. An empty name is written as `145.17500`, as `memch_save()`. A DMR TX colour code that
  differs from RX is kept (TX CC + 1 in `extra`; editing the CC in the sheet makes TX = RX). The
  P25 site bit is dropped (zones have no sites).
- **Fixture `assets/zones_test.bin`** (built by the codec, test `zones::tests`): Zone 1 "Analog":
  slot 1 FM 145.175 TX CTCSS 88.5 25 kHz 5 W; slot 2 FM 439.125 / 434.125 RX D023N TX D754I
  12.5 kHz 1 W RX only; slot 100 FM 146.5 CTCSS 254.1 both 2.5 W. Zone 2 "Digital": DMR 438.5 /
  431.5 TG 505 CC 1 TS2 2.5 W; DMR private 3120001 (CC / TS not set); NXDN RAN 1 TG 300 LCN 7;
  P25 NAC 293 TX TG 10; P25 NAC any RX only; YSF DG-ID 10 / TX 20; M17 CAN 5. Zone 20 "Last zone":
  slot 1 TETRA 390 MHz, slot 50 D-STAR 145.375. Current zone 2 (byte 1).
- **Channels tab**: a switch at the top, "Channel list (0x2C0000)" / "Zones (radio memory)". Zones:
  zone dropdown ("2 Digital (7 used)"), name box (15 ASCII), the same sheet with 100 fixed slots
  (empty slot = "+ Add"); columns as the list without DMR key / P25 site, plus Power (1 / 2.5 /
  5 W, any 0.1-25.5 typed) and M17 CAN; TX MHz also for DMR. Tools: Clear / Move up / Move down;
  Copy / Paste as tab-separated text (paste overwrites from the selected slot, else the first
  empty one). Rows as text keep one column order (zones add Power and M17 CAN at the end), so
  rows paste between the two views. Open (`.bin` 192 KB, a 4 MB backup's 0x380000 slice, CSV),
  Save `.bin`, Export CSV (one file: Zone, Zone name, Slot, then the channel columns). Read /
  Write in burn mode (192 KB) through the Flash tab's job runner; Write needs a full backup or
  the tick, and no red cells. Zones saved across restarts (`zones` key, base64 image).
- **Review (Opus 5.5, same session)** fixed: Shift-click past the end after switching views
  (crash on Clear / Copy / Paste); DMR TX colour code lost on a read / write round trip; a Yes / No
  confirm before writing zones (it replaces the radio's zones; on pre-zones firmware it erases
  saved TETRA calls, nothing else); power 0 accepted on import; duplicate Zone / Slot CSV rows
  reported; a CSV without Zone / Slot columns no longer empties the zones; names sector header
  and 15-char names as `memch.c`. Left: an empty named zone loses its name in a CSV round trip;
  paste overwrites occupied slots without asking.
- **Settings tab**: `scanr` 0..6 shown Carrier, 2 s, 5 s, 10 s, 15 s, 30 s, Stop (new `Order` kind:
  names by value, listed in another order); new `scansp` Fast / Normal / Slow. Both match
  `pclink_settings_c62.c` as of this session (key count now 60).
- **Flash tab** texts: the 0x2B0000 settings backup holds the old M1-M200 store (migrated once
  into Zones 1 and 2); zones are only in a full backup.
- Checked by one screenshot of the Zones view (fixture, zone 2) at the default size; dropdowns,
  "+ Add", Copy / Paste not tried with a mouse.

## Status (2026-12-14, end of session 8)

**Session 8: brought up to Ultra 62 v2.2.1, and a Channels tab.** Two Opus 5.5 subagents.
`cargo test` passes (12 tests + 1 ignored), release exe rebuilt. Nothing here was run on a radio.

- **Settings tab (v2.2.0 "VFO = channel")**: the routing keys (`slot`, `cc`, `dtxcc`, `dtxtg`,
  `nran`, `ntxtg`, `pnac`, `ydgid`) are now the **VFO's** routing: a PC-link set re-seeds the
  VFO at once in VFO mode (`ui.c` `_ui_takeSettingsChange`), memory channels keep their own.
  Labels / hints say so. `ntxran` is read by nothing now: off the tab, dropped silently from
  old settings files. `can` writes the M17 channel in use; reads show the VFO's (firmware
  known limit, so "Not taken" can show on an M17 memory channel).
- **APRS tab**: the Radio card's Frequency is an MHz box, sent as `@s af <Hz>` (new in
  v2.2.0); 144-148 / 420-450 MHz only, checked before sending; the radio's info wins after 2 s.
  The Channel row's levels are cleared when the frequency changes.
- **Channels tab** (`chlist.rs` codec, `channels.rs` tab): spreadsheet of the channel list at
  0x2C0000; dropdowns for mode, bandwidth, TX, tones, CC, TS, call type, P25 site; red cells
  with a reason. Row tools: add / insert / duplicate / delete / move. Select rows by their
  numbers (Shift, Ctrl); Ctrl+C / Ctrl+V (and buttons) as tab-separated text, so rows go to
  and from Excel. Import / Export CSV. Open `.bin`, a 4 MB backup (its 0x2C0000 slice) or
  `.csv`; Save `.bin`. Read from / Write to radio in burn mode through the Flash tab's job
  runner (one job at a time); Write needs a full backup (or the tick) and no red cells, writes
  the 64 KB slot padded with 0xFF (a stale DMRC / P25X block behind a shorter list would
  otherwise be found by the firmware). The radio loads the list only at power-up.
  Format: channel records are kept as raw fields, so every mode and hidden field round-trips;
  contacts / P25X / TETRA kept as bytes. Parse -> compile is byte-identical with `chlist.py`
  output (test fixture `assets/channels_test.bin`; also checked on `example.h`,
  `gmrs_example.h`, `ttc_tetra.h`). Working list saved across restarts (image in base64).
  Checked by screenshots only: dropdowns, Ctrl+C / V not tried with a mouse and keyboard.

## Status (2026-12-13, end of session 7)

Session 1 wrote the four tabs. Session 2 was a UI and fix-up pass. Session 3 was
the first hardware session: Opus 5.5 subagents tested the PC link side on the
owner's radio (COM18, firmware v2.1.0) with a HackRF One, and the project went to
GitHub (`ralfstingervip/Retevis-C62-Programmer`, linked from the firmware repo's README).
Session 4 added the map to the APRS tab. Session 5 published release v0.1.0.
Session 6 reworked the APRS tab after the owner's report (below); session 7 ran its
send path on the radio (next paragraph).
`cargo test` passes (10 tests + 1 ignored network test), `cargo build --release` is clean.

**Session 7 (2026-12-13): "Send position works once" found on the radio and fixed in the tab.**
The owner reported it a second time. Two things were wrong:

1. The owner runs `target\release\c62-programmer.exe`, and session 6 built its exe only as
   the release asset in another target folder, so that exe was still commit `0f35445`.
   **Rule: after any code change, `cargo build --release` in the project folder and check the exe's date.**
2. The real cause, found with a hardware test the owner asked for (COM18, HackRF, 145.175 MHz,
   1 W): **the radio thinks the channel is always busy.** It keys an APRS frame only while its
   signal level is at or below the level of its FM squelch setting (`OpMode_APRS.cpp` CSMA,
   `sql_levelToDbm`: -109 + 3 x squelch dBm, never under -97), holds the frame 30 s, then drops
   it. The owner's radio reads a steady -78 to -75 dBm on 145.175 MHz (-98 on 439.125 MHz) and
   its squelch was 10 = -79 dBm. So a frame went out only when the level dipped for a moment:
   "works once". The HackRF saw nothing on the channel, so the reading is the radio's own
   (noise it picks up on 2 m, or its level reading there): a firmware matter, not looked into.
   - Squelch 10: 11 presses, 1 transmitted (`ax=ok` every time, `atx` did not move).
   - Squelch 13 (-70 dBm): 5 of 5 on the air about 1 s after each press, all 5 decoded by the
     HackRF, FCS good. Then 3 of 3 from the release exe's own window (UI Automation).
   - **Fix (`aprs.rs`):** the tab keeps the radio's last 8 levels (status `r`, in APRS mode) and
     its `sql` setting. The Radio card has a **Channel** row: "clear" or "busy: -78 dBm. The
     radio transmits only at -79 dBm or below..." with a **Set squelch to N** button (the lowest
     setting 6 dB over the reading; `@s sql N`). The "accepted" and "probably NOT transmitted"
     log lines say the same when the channel reads busy.
   - **The radio's squelch is now 13** (set with that button during the test; it is the FM
     squelch too). Its APRS position was 0,0 and now holds the tab's saved one (the session 6
     rule for a radio on 0,0, seen working).
   - Seen and not looked into: the HackRF measured about 5.0 kHz peak deviation on 2 m (3.03 kHz
     on 70 cm in session 3); its input was close to full scale, so the figure is not sure.
   - Read in the firmware, not handled: in TETRA channel mode the info packet can pass 900
     bytes and lose `axn`; a PTT felt on the cable pad during the radio's own transmit takes it
     out of APRS mode (the tab logs "APRS mode went off").
   - Lesson: two sessions of reading code did not find this; one run on the radio did.

| Area | Files | State |
|---|---|---|
| Window, look, port picker, tabs | `src/main.rs` | done |
| Channels tab | `src/chlist.rs`, `src/channels.rs` | written (session 8), codec tested against `chlist.py`; Read / Write to radio NOT tested on hardware |
| Zones (Channels tab) | `src/zones.rs`, `src/channels.rs` | written (session 9), codec tested against its own fixture only; NOT cross-checked with the firmware or website, NOT tested on hardware |
| PC link, Settings, Remote view | `src/pclink.rs`, `src/settings.rs`, `src/remote.rs` | **tested on the radio** (session 3; the LF in front of each line in session 7, no command lost) |
| APRS over RF (RX and TX) | `src/aprs.rs` | **tested on the radio** with the HackRF: RX in session 3, Send position on 145.175 MHz in session 7. Status and message sends, and the "APRS mode went off" line, not since session 6 |
| APRS station settings shared with the radio | `src/aprs.rs` | radio to tab, and a radio on 0,0 taking the tab's position: seen in session 7. Editing each field: NOT tested |
| APRS-IS login and gating | `src/aprs.rs` | written, NOT tested on the network |
| APRS map | `src/map.rs`, `src/aprs.rs` | looked at with made-up stations; NOT tried with a mouse or live traffic |
| Full backup (burn mode) + GitHub download | `src/burn.rs`, `src/flash.rs` | **tested on the radio** |
| Flashing, restore, 64 KB backups | `src/burn.rs`, `src/flash.rs` | written, NOT tested on hardware |

### What session 6 changed: the APRS tab (owner's report)

The owner reported: the APRS tab's settings do not reach the radio's settings, and
"Send position only works once, then stops working".

- **Station card = the radio's own APRS settings.** Callsign + SSID (`call`, `assid`),
  position (`alat`, `alon`, 4 decimals), symbol (`asym`, the radio's 8), path (`apath`,
  the radio's 5) and comment (`acmt`, 15 characters). A settings packet fills the card;
  a finished edit (pick, drag let go, focus lost, map click) goes back as `@s key value`
  and beats the radio's value for 2 s, then `@g` and the radio's answer wins. First
  packet after Connect: the radio wins, except a radio still on `N0CALL` or position
  0,0 takes the tab's values. Not connected: the values are kept in the saved state,
  and a field changed then goes to the radio on the next Connect of that run.
  The free-text symbol and path boxes are gone. `N0CALL` is refused as a callsign.
- **"Works once": not reproduced, no radio was used.** The firmware was read by two
  agents and is clean for repeated `@x` sends. Three things can make a later send do
  nothing, and the tab hid all three:
  1. An identical packet inside 30 s is dropped by digipeaters and APRS-IS. "Send
     position" now sends `/HHMMSSh...` (position with a UTC timestamp), so each press
     is a new packet.
  2. `ax=ok` only means queued. The radio waits for a clear channel (RSSI at or below
     the squelch level, floor -97 dBm) and drops the frame after 30 s. The tab now
     watches the info's `atx` (frames keyed) and logs "on the air" or, after 35 s,
     "probably NOT transmitted" (dropped frames are not in the info packet, and the
     radio's own beacon keyed meanwhile is counted as ours).
  3. APRS mode ends when the radio leaves its APRS screens (a key, PTT, low battery).
     The tab logs it when it was not its own Turn off.
- `pclink.rs`: every command line goes out with an LF in front, which empties the
  radio's line buffer of anything it picked up since the last line. `Link::open` no
  longer sends its own lone LF.
- Found in the firmware, not fixed (the firmware project is read-only from here):
  `ui.c` passes `aprs_effectiveSsid(aprsSsid)` into functions that map the SSID again,
  so SSID "None" (`assid` 16) beacons as -7 on the radio; and `aprs_setMyCall` /
  `aprs_setPath` run only when APRS mode starts, so a callsign or path changed over
  the PC link reaches the radio's own acks only after APRS mode is turned off and on.
- If "works once" comes back: the log's `radio:` lines after the second press say
  which of the three it is.
- Checked by an independent review against the firmware source and by screenshots
  (980x740 and 760x520, a port-less link and made-up events); the Symbol and Path
  lists were not opened in that check.

### Release v0.4.0 (2026-12-24, session 12)

- The session 12 changes for Ultra 62 v2.6.0 and the session 10-11 audit fixes, built as for v0.1.0 (see below).

### Release v0.3.0 (2026-12-15, session 9)

- The session 9 changes (Channel Zones, scan resume / speed) for Ultra 62 v2.4.0, built as for
  v0.1.0 (see below). Pager (new in v2.4.0) has no PC-link keys, so the app has no Pager settings.

### Release v0.2.0 (2026-12-14, session 8)

- The session 8 changes (Ultra 62 v2.2.1, Channels tab), built as for v0.1.0 (see below).

### Release v0.1.2 (2026-12-13, session 7)

- The session 7 Channel row and squelch button, built as for v0.1.0 (see below).

### Release v0.1.1 (2026-12-13, session 6)

- The session 6 changes above, built as for v0.1.0 (see below).

### What session 4 added: the APRS map

- The card under the APRS cards has a **Log / Map** switch (remembered). The map is
  `src/map.rs`: OpenStreetMap tiles fetched by one thread (User-Agent
  `C62Programmer/<version>`), cached for good in `tiles/z/x/y.png`, drag to pan, wheel
  or + / − to zoom. No request is made until the map is first shown.
- **Home**: `Set home` (or the `Map` button beside Position), then a click on the map,
  writes the position (5 decimals). `Home` recentres.
- **Stations**: every RF and APRS-IS line is parsed for a position (plain, compressed,
  Mic-E, objects, items) and kept by name, newest 1000, not saved. Green = heard by the
  radio, blue = internet, yellow = home; hover shows the time and the line.
- An empty APRS-IS Filter now means `g/CALL r/LAT/LON/50` once home is set (2 decimals),
  so the stations within 50 km come in. That also puts their lines in the log.
- New dependency line `image` (PNG decoding): it was already built as part of eframe.
- Checked by screenshot only, at 980x740 and 760x520, with made-up stations. At the
  default window size the map (at least 320 high) is partly below the fold: the page scrolls.

### What session 3 found on the radio

- **PC link**: opening the port (DTR / RTS on) does not reset or key the radio. No CRC
  failures or resyncs in the whole session. About 190 commands, 1 lost (the first
  after the first open); one `@A 1` was also lost once (the pill stays "off": press again).
- **Fixed, `pclink.rs`**: the radio holds an `@k` key 150 ms (900 ms long press) and a
  second `@k` inside that only lengthens the press, so quick clicks lost keys. The
  writer thread now holds the next `@k` until the press is over + `KEY_GAP_MS` (60).
  `Link::open` sends a lone LF first, so a line glitch cannot spoil the first command
  (a guess at why that one command was lost; not reproduced).
- **Settings**: the radio sends 59 keys, exactly the table's 59, all valid. Changes are
  confirmed in about 100 ms. "Not taken by the radio" now shows after 0.6 s (was 1.6 s)
  and an old one is cleared by the next change.
- **Remote view**: Draw packets render right (fonts, colours, positions). This firmware
  sent no Screen (RLE) packets on the screens visited: that decoder has only its unit test.
- **APRS RX**: HackRF frames on 439.125 MHz, flat and pre-emphasised, 3/3 each, right
  TNC2 text, sequence numbers in order.
- **APRS TX** (1 W, 439.125 MHz, HackRF as receiver): status, position, message and a
  330-byte frame each went on air exactly once, byte-right, FCS good, about 3.03 kHz
  deviation. The radio confirms 1 s after a short send, 2 s after the longest.
  `CONFIRM` is now 5 s (was 3 s: one late info packet would have sent a long frame twice).
- **Interlocks** hold: APRS mode off, position 0,0, bad callsign, over-long frame are
  refused before anything reaches the radio.
- **Full backup** in burn mode: synced at once (DTR / RTS on is right), 4 MB read in
  11.5 min, MD5 equal to the radio's. The file's firmware and DSP images match the
  manifest MD5s and its calibration equals the owner's backup of 2026-12-07. Nothing was
  written to the radio. The job does not reset the radio: it stays in burn mode (dark)
  until it is switched off and on.
- To drive the window from a script, use Windows UI Automation (egui's accessibility:
  Invoke / Toggle by button name). Posted mouse messages do nothing.

### What session 2 changed

- **Look** (`main.rs`): dark theme, Segoe UI / Consolas from Windows, header with
  port picker (list refreshes when opened) and Connect, underlined tabs, status bar,
  window icon. Shared helpers for the tabs: `crate::card`, `primary`, `danger`,
  `pill`, `empty_state`, colours `ACCENT` / `OK` / `WARN` / `ERR` / `MUTED`.
- **Flash & Backup**: action cards left, burn-mode steps and job log right; disabled
  buttons say why on hover. Fixes: a job now listens 1.5 s before sending anything
  and refuses if it hears the PC link (radio booted normally: the 0x00 bytes of the
  burn protocol would key the transmitter); a panicking job no longer leaves the tab
  busy; a bad manifest download no longer replaces the saved good one; the
  calibration question on full restore has Cancel; a `c62-calibration*` file is
  refused as a settings restore.
- **Settings**: one card per group, short label + editor + hint, fixed toolbar with a
  search box. Fixed against the firmware source: `aint` is Off/10/20/30/60 min,
  `asym` list order (Walker, Car, House, Truck, Bike, Moto, Camp, Digi), names for
  `amsg`, `assid`, `tp`, `rog`. An edit in progress survives a fresh settings packet;
  a value the radio does not take is reported ("Not taken by the radio").
- **APRS**: cards for Station / Send / Radio / Internet, colour-tagged log. Fixes:
  callsign, SSID, path and symbol validation; position 0,0 is refused; message ids
  start from the clock; APRS-IS connect / write / silence timeouts; gating and
  sending to APRS-IS need a verified login (`# logresp`); RF send is blocked with a
  reason while APRS mode is off; state is cleared on Disconnect.
- **Remote view**: screen in a bezel, whole-number scaling to fit, radio-style
  keypad, status as a "Radio" card with names and units. Fixes: the texture is
  rebuilt only when the screen changed; a short glyph table cannot panic; a command
  line in progress is finished before the port closes (the radio would run it cut
  short); only printable ASCII is ever written; clearer "Connection lost" reasons.

### Release v0.1.0 (2026-12-13, session 5)

- GitHub release `v0.1.0` on commit `0f35445`, one asset: `c62-programmer-v0.1.0-windows-x64.exe`
  (not code-signed). The notes say which parts are tested on the radio and which are not.
- Build a release exe with `RUSTFLAGS=--remap-path-prefix=%USERPROFILE%=C:\Users\user` and its
  own `CARGO_TARGET_DIR`: otherwise the Windows user folder is readable inside the exe.
- For the next release: raise `version` in `Cargo.toml` first, then `gh release create vX.Y.Z <exe>`.

## Hardware steps still open

000. **Session 12** (radio on v2.6.0): Connect and Remote view in TETRA with a full cell; an airband channel written
   to a zone and heard; APRS: change the symbol while a frame waits, the frame still goes out whole and the
   symbol follows; "Set squelch" with a frame waiting; full restore of the radio's own backup.
00. **Session 9**: on firmware with zones, Zones Read from radio (after the radio migrated M1-M200),
   edit, Write, power-cycle, see the zones and names on the radio; a zone saved on the radio then
   Read again (bank 1 wins); `assets/zones_test.bin` written and shown right; Settings scan resume / speed.
0. **Session 8**: Channels tab Read from radio, edit, Write, power-cycle and see the list; copy rows
   to Excel and back; the APRS frequency box; a Settings routing key changing the VFO.

1. **Flash** (Download & flash, flash a file) and **restore**: every write path. A
   verified full backup exists (`backups/`, 2026-12-12 UTC); keep a copy elsewhere first.
2. The 64 KB settings / calibration backups.
3. **APRS-IS**: connect with the passcode, gate a heard frame, see it on aprs.fi.
4. Remote view on a screen that sends pixel packets (band scope sweep).
5. **Map** with a mouse: wheel zooms without scrolling the page, drag, + / −, Set home
   by click, marker tooltips; then with live RF and APRS-IS traffic.
6. **APRS tab, session 6**: change each Station field and see it in the radio's menu
   and the Settings tab, and the other way round; Connect with the radio on `N0CALL`;
   send a status and a message; leave APRS mode with a key and read the log line.
   ("Send position" several times and a radio on 0,0: done in session 7.)

RF rule from the owner: transmit only on 439.125 MHz, and on 145.175 MHz for APRS.

## Things to know

- Run from the project folder: `firmware/` (downloads), `backups/` and `tiles/` (map
  cache; delete it to fetch fresh tiles) are created in the current working directory.
- Backup file dates are UTC.
- "Download & flash" always includes the DSP image and skips whatever the radio
  already holds (MD5 match).
- Full restore: if the backup's calibration differs from the radio's, a
  Yes / No / Cancel box asks whether to keep the radio's own calibration
  (recommended). It is shown from the job thread and may open behind the window.
- The last manifest is kept in `firmware/manifest.json` so backups work offline.
- APRS tocall is `APZ062` (as the reference `c62_kiss.py`). An empty passcode logs
  in receive-only: nothing is gated or sent to APRS-IS then.
- A resent `@x` whose first copy did arrive goes out twice on RF.
- The radio sends an APRS frame only while its signal level is at or below its squelch
  level (-109 + 3 x squelch dBm, at least -97), and drops the frame after 30 s. The Radio
  card's Channel row shows it. A noisy 2 m channel needs a higher squelch (session 7).
- To drive the real window on the radio: UI Automation by button name (Connect, the tabs,
  Send position) works on the release exe; a temporary `#[ignore]` test that feeds a real
  `Link` into `AprsTab` prints more (levels, `atx`, `axn`). Remove the test afterwards.
- Some settings the firmware adjusts by itself (dim level 1-4 becomes 5, voice
  prompts fall back to Beep without the prompt file) show as "Not taken".
- Disconnect can take up to about 1 s while a long `@x` line is going out.
- The debug exe is about 450 MB (GNU toolchain keeps debug info inside the exe);
  the release exe is 24 MB (`strip = true` in `Cargo.toml`).
- UI review without a radio (session 2): a temporary block in `App::new` fed
  made-up `Event`s to the tabs and a port-less `Link`, and a PowerShell script
  captured the window with `PrintWindow`. Both were removed afterwards.
- `cargo clippy` shows a few style-only notes in `remote.rs` and `settings.rs`.

## Next

- The open hardware steps above; fix what they show.

## Not built (on purpose — ask if wanted)

- Zones: picking the radio's current zone, separate DMR RX / TX colour codes and M17 RX / TX CAN, a
  per-slot P25 site, undo; reading the old M1-M200 store (the firmware migrates it).
- Channels tab: editing DMR contacts / P25
  talkgroups / sites / TETRA lists, `.h` and CHIRP / RadioID CSV, new P25 sites, DMR key ID,
  undo, sorting, arrow-key moves between cells, a frozen row-number column. No M17 CAN or
  D-STAR columns: the channel record has no field for them.
- Speaker audio, PC microphone / PTT, mode buttons in Remote view.
- Remote view: PC keyboard shortcuts, side-key combos, one-off long press,
  saving a screenshot, a view of the radio's debug text.
- APRS: automatic beacons, message acks, internet-to-RF gating, digipeating,
  APRS-IS auto-reconnect, log search / save, the radio's beacon message and interval
  (`amsg`, `aint`) on the APRS tab (they are on the Settings tab), any symbol or path
  outside the radio's lists, a "sending" mark on the send buttons.
- Map: APRS symbol icons (stations are dots), tracks, station list, expiry of old
  stations, saved view, tile expiry, a filter-radius setting, positions inside
  third-party (`}`) packets.
- Flash: Cancel button for a running job, warning when the window is closed or
  Connect is pressed during a job, "open backups folder" button, download sizes
  and release notes per firmware.
- Settings: hex editor for P25 NAC, real colour code / RAN values instead of
  "value + 1", "revert all".
- Baud-rate picker, light theme.
