# C62 Programmer

All-in-one Windows desktop app (Rust) for the **Retevis C62** handheld running
**Ultra 62** firmware (OpenRTX fork). One window, five tabs:

1. **Flash & Backup** — get firmware from GitHub and flash it; back up / restore the radio's flash.
2. **Settings** — read the radio's settings, change them, save / load them as a file.
3. **Channels** — the radio's channel list (0x2C0000) and its zones (memory channels, 0x380000) as a spreadsheet: dropdowns, copy / paste with Excel, CSV, read / write in burn mode.
4. **APRS** — RX: frames the radio hears are shown and gated to APRS-IS (so they show on aprs.fi). TX: packets written in the app are transmitted by the radio. A map shows the stations heard and picks the home position.
5. **Remote view** — live mirror of the radio's 160x128 screen, with a keypad.

## Rule number one: keep it simple

The owner asked for software that is **simple and NOT overly complicated**.
- No new abstraction, trait, config option or dependency unless a feature cannot work without it.
- One file per area (below). No sub-modules, no `mod.rs` trees.
- Do not add features nobody asked for. Write them under "Not built" in `resume.md` instead.
- Leave one small `#[test]` per non-trivial piece of logic (a parser, a codec). No test frameworks.

## Reference project (READ ONLY — never write there)

`G:\Retevis C62\20261207 Retevis C62` — the firmware project. Everything this app
speaks was first written there, in JavaScript / Python / C. Port from it:

| Need | Reference file (under `Super62\`) |
|---|---|
| Burn-mode flash protocol | `docs\cskburn.js`, flow in `docs\app.js`, `scripts\c62\FLASHING.md` |
| Firmware manifest | `docs\firmware\manifest.json` |
| Channel list format + browser editor | `docs\chlist.js`, `scripts\chlist.py`, `docs\app.js` |
| PC link packets + commands | `platform\targets\c62\pclink_c62.h` (the spec), `pclink_c62.c`, `pclink_cmd_c62.c`, `docs\pclink.js` |
| Settings keys and ranges | `platform\targets\c62\pclink_settings_c62.c` |
| Screen renderer + fonts | `docs\pclink.js` (`RadioScreenRenderer`), `docs\radio_fonts.js` |
| APRS over the PC link | `scripts\c62_kiss.py`, `..\aprs_design.md` |

## Layout

| File | What |
|---|---|
| `src/main.rs` | Window, port picker, Connect button, tabs, event dispatch, saved state, and the shared look every tab uses (`crate::card`, `primary`, `danger`, `pill`, `empty_state`, colours) |
| `src/pclink.rs` | `Link`: reader thread, packet demux, `send()` commands, `poll()` events |
| `src/burn.rs` | Burn-mode protocol (SLIP, RAM burner, flash write / read / MD5). No UI |
| `src/flash.rs` | Flash & Backup tab + GitHub download |
| `src/settings.rs` | Settings tab |
| `src/chlist.rs` | Channel list image codec (`channels.bin`, OCHL / DMRC / P25X). No UI |
| `src/zones.rs` | Zones codec: 20 named zones x 100 memory channels at 0x380000 (192 KB). No UI |
| `src/channels.rs` | Channels tab |
| `src/aprs.rs` | APRS tab: AX.25, APRS-IS client, gating, position parsing, stations |
| `src/map.rs` | The map widget: OpenStreetMap tiles, pan / zoom, markers. No APRS |
| `src/remote.rs` | Remote view tab: screen renderer, fonts, keypad |
| `assets/` | Data built into the exe (radio fonts) |
| `firmware/`, `backups/`, `tiles/` | Created at run time: downloaded firmware, radio backups, cached map tiles |

## How the radio talks (two modes, one cable, 115200 baud)

- **Burn mode** (radio off → hold lower side key → on; screen stays dark): boot ROM
  speaks the cskburn SLIP protocol. Used only by the Flash & Backup and Channels tabs, which open
  the port itself for each job. Flash map: firmware `0x000000`, DSP `0x100000`,
  settings `0x2B0000` (64 KB), channels `0x2C0000` (64 KB), zones `0x380000` (192 KB), calibration `0x3B0000`
  (64 KB, per unit, irreplaceable), total 4 MB.
- **Normal mode** (radio booted): the **PC link**. Radio → PC: packets with every byte
  ≥ 0x80 (magic `DA A5 BE C3`, 7 bits per byte, CRC-16/CCITT-FALSE), mixed with ASCII
  debug text. PC → radio: ASCII lines starting with `@`, ending in LF. Used by the
  Settings, APRS and Remote tabs through the one `Link` in `main.rs`.
- The two modes are exclusive: the top-bar **Connect** holds the port for the PC link;
  flashing needs it disconnected.
- **Never send a 0x00 byte in normal mode**: the UART RX line is also the PTT pad, so
  a zero byte keys the transmitter.

## Firmware source

`https://raw.githubusercontent.com/ralfstingervip/Retevis-C62-Ultra62/main/docs/firmware/`
— `manifest.json` lists the burner stub, the DSP image and the firmware variants,
each with size and MD5. Every download is checked against the manifest MD5.

## Build / run

```
cargo run            # debug
cargo build --release
cargo test                 # offline
cargo test -- --ignored    # also fetches the GitHub manifest
```
Run from the project folder: `firmware/`, `backups/` and `tiles/` are made in the current directory.

Dependencies are fixed in `Cargo.toml` (eframe/egui 0.38, serialport, ureq with
native-tls, serde, serde_json, md-5, base64, rfd, image for the map's PNG tiles). egui 0.38 note: `eframe::App`
implements `ui(&mut self, ui, frame)` and `logic(&mut self, ctx, frame)`; panels are
`egui::Panel::top("id").show(ui, ..)`. API source is in
`%USERPROFILE%\.cargo\registry\src\`.

## Safety rules (do not relax)

- Flashing is offered only after a full 4 MB backup exists (or the user ticks that they have one).
- Never write the calibration region except as part of restoring the user's own full backup.
- The app transmits on amateur bands only when the user presses a send button; the
  callsign is the user's. No automatic internet-to-RF gating.
- Agents and tests never open a serial port, never flash, never log in to APRS-IS.
  Hardware steps are done by the owner, unless the owner asks for a hardware test
  in that session (as on 2026-12-13). Then: transmit, by radio or HackRF, only on
  439.125 MHz, and on 145.175 MHz for APRS; radio at 1 W; HackRF rules in the
  reference project's `hackrf_bench\README.md`. Tests that open the port are
  temporary and are removed afterwards.

## Working rules

- Update `resume.md` at the end of every session (done / next / not built).
- Subagents: Opus 5.5, small focused briefs, each owns its own files.
