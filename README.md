# C62 Programmer

A Windows desktop app for the **Retevis C62** handheld running
[Ultra 62](https://github.com/ralfstingervip/Retevis-C62-Ultra62) firmware.
One window, five tabs, one programming cable:

1. **Flash & Backup** — download Ultra 62 from GitHub and flash it; back up and restore the radio's flash.
2. **Settings** — read the radio's settings, change them, save / load them as a file. Includes Scan Resume and Scan Speed.
3. **Channels** — the radio's channel list and its **Channel Zones** (20 zones x 100 channels) as a spreadsheet: dropdowns, copy / paste with Excel, CSV, read / write the radio.
4. **APRS** — frames the radio hears are shown and can be gated to APRS-IS (aprs.fi); packets written in the app are transmitted by the radio. A map shows the stations heard and sets your home position.
5. **Remote view** — live mirror of the radio's screen, with a keypad.

## Firmware

Version 0.4.0 is made for **Ultra 62 v2.6.0**
([release](https://github.com/ralfstingervip/Retevis-C62-Ultra62/releases/tag/ultra62-v2.6.0)).
**On v2.4.0 or v2.5.0, update the radio:** in memory mode it can overwrite saved channels.
Channels already overwritten do not come back; check your zones.

**Never write zones to firmware older than v2.4.0.** Zones live at flash 0x380000; older
firmware keeps saved calls there, and writing zones overwrites them.

Channel lists made for the Super62 firmware do not work on Ultra 62: they can load without
an error but show the wrong mode or talkgroup. The app warns when it recognises one.

## Build and run

Needs [Rust](https://rustup.rs).

```
cargo run --release
```

Run it from the project folder: downloaded firmware goes to `firmware/`, radio backups to `backups/`, map tiles to `tiles/`.

## Using it

- **Flash & Backup** works with the radio in **burn mode**: radio off, hold the lower
  side key (below PTT), switch on, let go after a second. The screen stays dark.
  Make a full 4 MB backup first and keep it safe: it holds the calibration of your
  radio, which cannot be replaced.
- **Channels** reads and writes the radio in burn mode too. Switch between the channel
  list (0x2C0000) and **Zones** (0x380000, 20 named zones x 100 memory channels): open a
  zone, rename it, clear it, import / export CSV. Writing needs a full backup first.
  Switch the radio off and on after writing.
- **Settings, APRS and Remote view** work with the radio switched on normally:
  pick the port, press **Connect**.
- The app transmits only when you press a send button, with your callsign.
  You need an amateur radio licence to transmit. In APRS mode the radio also acknowledges
  messages by itself, and sends beacons if Auto beacon is on.
- The **APRS** map (switch **Log** / **Map** above the log) shows stations the radio
  hears and, once connected to APRS-IS, those within 50 km of home. **Set home**, then
  a click on the map, sets your position. Map data © OpenStreetMap contributors; the
  tiles are downloaded from openstreetmap.org when the map is shown and kept in `tiles/`.

`resume.md` says what has been tested on a radio and what has not.
