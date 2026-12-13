# C62 Programmer

A Windows desktop app for the **Retevis C62** handheld running
[Ultra 62](https://github.com/ralfstingervip/Retevis-C62-Ultra62) firmware.
One window, four tabs, one programming cable:

1. **Flash & Backup** — download Ultra 62 from GitHub and flash it; back up and restore the radio's flash.
2. **Settings** — read the radio's settings, change them, save / load them as a file.
3. **APRS** — frames the radio hears are shown and can be gated to APRS-IS (aprs.fi); packets written in the app are transmitted by the radio. A map shows the stations heard and sets your home position.
4. **Remote view** — live mirror of the radio's screen, with a keypad.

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
- **Settings, APRS and Remote view** work with the radio switched on normally:
  pick the port, press **Connect**.
- The app transmits only when you press a send button, with your callsign.
  You need an amateur radio licence to transmit.
- The **APRS** map (switch **Log** / **Map** above the log) shows stations the radio
  hears and, once connected to APRS-IS, those within 50 km of home. **Set home**, then
  a click on the map, sets your position. Map data © OpenStreetMap contributors; the
  tiles are downloaded from openstreetmap.org when the map is shown and kept in `tiles/`.

`resume.md` says what has been tested on a radio and what has not.
