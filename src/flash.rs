//! Flash & Backup tab: firmware from GitHub, flash, backup, restore.
//! The radio must be in burn mode; the PC link must be disconnected.
//! Each job opens the port itself and runs on its own thread.

use crate::burn::{self, Burner};
use eframe::egui::{self, Color32, RichText};
use serde::Deserialize;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const BASE_URL: &str = "https://raw.githubusercontent.com/ralfstingervip/Retevis-C62-Ultra62/main/docs/firmware/";

#[derive(Deserialize, Clone)]
struct Image {
    file: String,
    md5: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    tagline: String,
    #[serde(default)]
    badge: String,
    #[serde(default)]
    description: String,
}

#[derive(Deserialize, Clone)]
struct Manifest {
    version: String,
    #[serde(default)]
    updated: Option<String>,
    burner: Image,
    dsp: Image,
    variants: Vec<Image>,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Title,
    Info,
    Done,
    Failed,
}

#[derive(Default)]
struct Shared {
    log: Vec<(Kind, String)>,
    done: usize,
    total: usize,
    busy: bool,
    /// The running or last job
    title: String,
    /// How the last job ended: its closing message
    result: Option<Result<String, String>>,
    manifest: Option<Manifest>,
    manifest_offline: bool,
    /// Pending calibration-mismatch prompt routed to the UI thread so it never
    /// opens behind the window. Sends Some(true)=keep radio cal, Some(false)=overwrite, None=cancel.
    cal_prompt: Option<(String, std::sync::mpsc::SyncSender<Option<bool>>)>,
}

/// A job thread that panicked must not take the tab down with it.
fn lock(sh: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    sh.lock().unwrap_or_else(|e| e.into_inner())
}

/// Handle a job thread uses to report back to the tab.
#[derive(Clone)]
pub(crate) struct Job {
    sh: Arc<Mutex<Shared>>,
    ctx: egui::Context,
}

fn atomic_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    let res = fs::File::create(&tmp).and_then(|mut f| {
        f.write_all(data)?;
        f.sync_all()
    });
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

impl Job {
    fn push(&self, kind: Kind, msg: &str) {
        lock(&self.sh).log.push((kind, msg.to_string()));
        self.ctx.request_repaint();
    }

    pub(crate) fn log(&self, msg: &str) {
        self.push(Kind::Info, msg);
    }

    pub(crate) fn progress(&self, done: usize, total: usize) {
        let mut s = lock(&self.sh);
        (s.done, s.total) = (done, total);
        self.ctx.request_repaint();
    }

    /// Fresh manifest from GitHub; the copy saved in firmware/ if offline.
    fn fetch_manifest(&self) -> Result<Manifest, String> {
        let cached = Path::new("firmware").join("manifest.json");
        let parse = |b: &[u8]| serde_json::from_slice::<Manifest>(b).map_err(|e| format!("Firmware manifest is not valid: {e}"));
        let (m, offline) = match http_get("manifest.json", "Firmware manifest") {
            Ok(b) => {
                let m = parse(&b)?;
                let _ = atomic_write(&cached, &b);
                (m, false)
            }
            Err(e) => {
                let b = fs::read(&cached).map_err(|_| e.clone())?;
                self.log(&format!("{e} Using the firmware list saved earlier."));
                (parse(&b)?, true)
            }
        };
        {
            let mut s = lock(&self.sh);
            s.manifest = Some(m.clone());
            s.manifest_offline = offline;
        }
        Ok(m)
    }

    fn manifest(&self) -> Result<Manifest, String> {
        let m = lock(&self.sh).manifest.clone();
        m.map_or_else(|| self.fetch_manifest(), Ok)
    }

    /// A file from the manifest: cached in firmware/ if its MD5 matches,
    /// else downloaded, MD5-checked and cached.
    fn get(&self, img: &Image, label: &str) -> Result<Vec<u8>, String> {
        let file = &img.file;
        if file.is_empty() || file.contains(['/', '\\', ':']) || file.contains("..") {
            return Err(format!("The firmware list names a bad file for {label}: {file:?}."));
        }
        let path = Path::new("firmware").join(file);
        let want = img.md5.to_lowercase();
        if let Ok(b) = fs::read(&path) {
            if burn::hex(&burn::md5(&b)) == want {
                self.log(&format!("Using {label} downloaded earlier ({file})."));
                return Ok(b);
            }
        }
        self.log(&format!("Downloading {label} ({file})..."));
        let b = http_get(file, label)?;
        if b.is_empty() {
            return Err(format!("{label} ({file}) is empty."));
        }
        let got = burn::hex(&burn::md5(&b));
        if got != want {
            return Err(format!(
                "Downloaded {label} failed integrity check (expected {want}, got {got}). Please try again."
            ));
        }
        atomic_write(&path, &b)
            .map_err(|e| format!("Could not save {}: {e}", path.display()))?;
        Ok(b)
    }

    pub(crate) fn stub(&self) -> Result<Vec<u8>, String> {
        let m = self.manifest()?;
        self.get(&m.burner, "RAM burner")
    }

    /// Connect in burn mode and load the RAM burner.
    pub(crate) fn connect(&self, port: &str, stub: &[u8]) -> Result<Burner, String> {
        let j = self.clone();
        let mut b = Burner::connect(port, Box::new(move |m| j.log(m)))?;
        b.load_burner(stub, &mut |d, t| self.progress(d, t))?;
        Ok(b)
    }
}

fn http_get(file: &str, label: &str) -> Result<Vec<u8>, String> {
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(Duration::from_secs(120)))
        .build()
        .into();
    let fail = |e: ureq::Error| match e {
        ureq::Error::StatusCode(c) => format!("{label} ({file}) is not available on the server (HTTP {c})."),
        e => format!("Could not download {label} ({file}): {e}. Check your internet connection and try again."),
    };
    let mut resp = agent.get(format!("{BASE_URL}{file}")).call().map_err(fail)?;
    resp.body_mut().read_to_vec().map_err(fail)
}

static BACKUP_CACHE: std::sync::OnceLock<Mutex<(Option<Instant>, Option<String>)>> = std::sync::OnceLock::new();

/// File name of the newest 4 MB `.bin` file in backups/, cached for 2 s to
/// avoid hitting the filesystem at 60 Hz during UI animations.
pub(crate) fn latest_full_backup() -> Option<String> {
    let cache = BACKUP_CACHE.get_or_init(|| Mutex::new((None, None)));
    let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(at) = g.0
        && at.elapsed() < Duration::from_secs(2)
    {
        return g.1.clone();
    }
    let found = fs::read_dir("backups")
        .ok()
        .and_then(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let is_bin = e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("bin"));
                    let m = e.metadata().ok()?;
                    (is_bin && m.is_file() && m.len() == burn::FULL_SIZE as u64)
                        .then(|| (m.modified().ok(), e.file_name().to_string_lossy().into_owned()))
                })
                .max()
                .map(|(_, name)| name)
        });
    *g = (Some(Instant::now()), found.clone());
    found
}

fn invalidate_backup_cache() {
    if let Some(cache) = BACKUP_CACHE.get() {
        cache.lock().unwrap_or_else(|e| e.into_inner()).0 = None;
    }
}

/// backups/<prefix>-YYYY-MM-DD.bin; adds the time if that exists. Never overwrites.
fn save_backup(prefix: &str, data: &[u8]) -> Result<PathBuf, String> {
    let (y, mo, d, h, mi, s) = crate::utc_now();
    let dir = std::env::current_dir().unwrap_or_default().join("backups");
    let mut path = dir.join(format!("{prefix}-{y:04}-{mo:02}-{d:02}.bin"));
    if path.exists() {
        path = dir.join(format!("{prefix}-{y:04}-{mo:02}-{d:02}-{h:02}{mi:02}{s:02}.bin"));
    }
    let res = fs::create_dir_all(&dir)
        .and_then(|_| fs::OpenOptions::new().write(true).create_new(true).open(&path))
        .and_then(|mut f| {
            f.write_all(data)?;
            f.sync_all()
        });
    if let Err(e) = res {
        let _ = fs::remove_file(&path);
        return Err(format!("Could not save {}: {e}", path.display()));
    }
    Ok(path)
}

fn read_file(path: &Path, size_ok: impl Fn(usize) -> bool, want: &str) -> Result<Vec<u8>, String> {
    let b = fs::read(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    if !size_ok(b.len()) {
        return Err(format!("{} is {} bytes; {want}.", path.display(), b.len()));
    }
    Ok(b)
}

fn backup(j: &Job, port: &str, addr: u32, size: usize, prefix: &str) -> Result<String, String> {
    let stub = j.stub()?;
    let mut b = j.connect(port, &stub)?;
    let (data, _md5) = b.read_and_verify(addr, size, &mut |d, t| j.progress(d, t))?;
    let path = save_backup(prefix, &data)?;
    Ok(format!(
        "Saved and verified: {}. Keep a copy somewhere safe. Re-enter burn mode before the next job.",
        path.display()
    ))
}

/// Write each image unless the radio already holds it (same MD5).
fn flash_images(j: &Job, port: &str, stub: &[u8], items: &[(String, u32, Vec<u8>)]) -> Result<String, String> {
    let mut b = j.connect(port, stub)?;
    let mut wrote = false;
    for (label, addr, bytes) in items {
        let local = burn::hex(&burn::md5(bytes));
        j.log(&format!("Checking {label} (0x{addr:06x})..."));
        if b.flash_md5(*addr, bytes.len()).is_ok_and(|m| burn::hex(&m) == local) {
            j.log(&format!("{label} is already up to date, skipped."));
            continue;
        }
        b.write_and_verify(*addr, bytes, &mut |d, t| j.progress(d, t))?;
        wrote = true;
    }
    Ok(if wrote {
        "Firmware written and verified. Turn the radio off, unplug the cable and turn it on again."
    } else {
        "The radio already has this firmware; nothing was written. Turn the radio off and on again."
    }
    .into())
}

fn flash_github(j: &Job, port: &str, variant: &str) -> Result<String, String> {
    let m = j.manifest()?;
    let v = m
        .variants
        .iter()
        .find(|v| v.id == variant)
        .ok_or("The chosen firmware is no longer in the firmware list. Click Check again and pick one.")?;
    let stub = j.get(&m.burner, "RAM burner")?;
    let dsp = j.get(&m.dsp, "DSP firmware")?;
    let fw = j.get(v, &v.name)?;
    for (name, b) in [("DSP firmware", &dsp), (v.name.as_str(), &fw)] {
        if b.len() > burn::IMAGE_MAX {
            return Err(format!("{name} is {} bytes, exceeding its 1 MB slot.", b.len()));
        }
    }
    let items = [
        ("DSP firmware".to_string(), burn::DSP_ADDR, dsp),
        (v.name.clone(), burn::FIRMWARE_ADDR, fw),
    ];
    flash_images(j, port, &stub, &items)
}

fn flash_local(j: &Job, port: &str, path: &Path) -> Result<String, String> {
    let fw = read_file(path, |n| n > 0 && n <= burn::IMAGE_MAX, "a firmware image must be 1 to 1,048,576 bytes")?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let lower = name.to_lowercase();
    if lower.starts_with("burner") || lower.starts_with("dsp") || lower.starts_with("c62-settings") || lower.starts_with("c62-calibration") {
        return Err(format!("{name} is not a radio firmware image (do not flash burner, DSP, settings or calibration files to 0x000000)."));
    }
    if fw.starts_with(b"OCHL") || fw.starts_with(b"CHLS") || fw.starts_with(b"OZCH") || fw.starts_with(b"OZNM") {
        return Err(format!("{name} is a channel/zone file, not a firmware image."));
    }
    if fw.len() < 8 {
        return Err(format!("{name} is too small to be a firmware image."));
    }
    let reset_vec = u32::from_le_bytes(fw[4..8].try_into().unwrap());
    if !(0x1800_0000..0x1810_0000).contains(&reset_vec) || reset_vec & 1 == 0 {
        return Err(format!(
            "{name} does not look like a C62 ARM firmware image (reset vector 0x{reset_vec:08x}; expected Thumb address in 0x18000000..0x18100000)."
        ));
    }
    let stub = j.stub()?;
    if let Some(m) = lock(&j.sh).manifest.clone() {
        let md5 = burn::hex(&burn::md5(&fw));
        if md5 == m.burner.md5.to_lowercase() || md5 == m.dsp.md5.to_lowercase() {
            return Err(format!("{name} matches the RAM burner or DSP image, not the main firmware."));
        }
    }
    flash_images(j, port, &stub, &[(format!("Custom firmware ({name})"), burn::FIRMWARE_ADDR, fw)])
}

/// Full 4 MB restore. The calibration (0x3B0000..0x3BFFFF) is written around when
/// the radio already holds the same; if it differs, the UI thread asks which to keep.
fn restore_full(j: &Job, port: &str, path: &Path) -> Result<String, String> {
    let data = read_file(path, |n| n == burn::FULL_SIZE, "a full backup must be exactly 4,194,304 bytes")?;
    let stub = j.stub()?;
    let mut b = j.connect(port, &stub)?;
    j.log("Comparing the radio's factory calibration with the backup's...");
    let (cal, cal_end) = (burn::CALIBRATION_ADDR as usize, burn::CALIBRATION_ADDR as usize + burn::REGION_SIZE);
    let radio_cal = burn::hex(&b.flash_md5(burn::CALIBRATION_ADDR, burn::REGION_SIZE)?);
    let file_cal = burn::hex(&burn::md5(&data[cal..cal_end]));
    let preserve = if radio_cal == file_cal {
        j.log("The radio's calibration is the same as the backup's: 0x3B0000..0x3BFFFF is left as it is, not written.");
        true
    } else {
        j.log(&format!("Calibration differs (radio MD5 {radio_cal}, backup MD5 {file_cal})."));
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let desc = format!(
            "The calibration in this backup differs from the radio's own (radio {radio_cal} vs backup {file_cal}): the backup is probably from another C62."
        );
        lock(&j.sh).cal_prompt = Some((desc, tx));
        j.ctx.request_repaint();
        let keep = rx.recv().ok().flatten().ok_or("Restore cancelled. Nothing was written.")?;
        if keep {
            j.log("Keeping this radio's calibration (0x3B0000..0x3BFFFF).");
        }
        keep
    };
    if preserve {
        let total = cal + (data.len() - cal_end);
        b.write_and_verify(0, &data[..cal], &mut |d, _| j.progress(d, total))?;
        b.write_and_verify(cal_end as u32, &data[cal_end..], &mut |d, _| j.progress(cal + d, total))?;
    } else {
        b.write_and_verify(0, &data, &mut |d, t| j.progress(d, t))?;
    }
    Ok("Restore written and verified. Turn the radio off, unplug the cable and turn it on again.".into())
}

fn restore_settings(j: &Job, port: &str, path: &Path) -> Result<String, String> {
    let data = read_file(path, |n| n == burn::REGION_SIZE, "a settings backup must be exactly 65,536 bytes")?;
    // Calibration backups are 64 KB too: never let one land on the settings.
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    if name.contains("calibrat") {
        return Err("That is a calibration backup, not a settings backup. Pick a c62-settings file.".into());
    }
    let other = [b"OCHL", b"CHLS", b"OZCH", b"OZNM"].iter().any(|m| data.starts_with(*m));
    if other || data.iter().all(|&b| b == 0xFF) || data.iter().all(|&b| b == 0x00) {
        return Err("That file is empty, a channel list or a zones file, not a settings backup.".into());
    }
    let stub = j.stub()?;
    let mut b = j.connect(port, &stub)?;
    if b.flash_md5(burn::CALIBRATION_ADDR, burn::REGION_SIZE)? == burn::md5(&data) {
        return Err("This file matches the radio's factory calibration (0x3B0000), not settings. Refused.".into());
    }
    b.write_and_verify(burn::SETTINGS_ADDR, &data, &mut |d, t| j.progress(d, t))?;
    Ok("Settings written and verified. Turn the radio off, unplug the cable and turn it on again.".into())
}

/// Opens in `dir` (relative to the app's folder) when it exists.
fn pick_bin(dir: &str) -> Option<PathBuf> {
    let mut d = rfd::FileDialog::new().add_filter("Binary", &["bin"]);
    if let Ok(p) = fs::canonicalize(dir) {
        d = d.set_directory(p);
    }
    d.pick_file()
}

fn muted(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).color(crate::MUTED));
}

/// A full-width notice in `colour`.
fn banner(ui: &mut egui::Ui, colour: Color32, text: &str) {
    egui::Frame::new()
        .fill(colour.gamma_multiply(0.12))
        .stroke(egui::Stroke::new(1.0, colour))
        .corner_radius(8)
        .inner_margin(10)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).color(colour));
        });
    ui.add_space(4.0);
}

pub struct FlashTab {
    sh: Arc<Mutex<Shared>>,
    variant: String,
    have_backup: bool,
    ok_restore: bool,
}

impl FlashTab {
    pub fn new() -> Self {
        Self {
            sh: Arc::default(),
            variant: String::new(),
            have_backup: false,
            ok_restore: false,
        }
    }

    /// A burn-mode job is running (this tab's or the Channels tab's: they share the box)
    pub(crate) fn busy(&self) -> bool {
        lock(&self.sh).busy
    }

    pub(crate) fn has_log(&self) -> bool {
        !lock(&self.sh).log.is_empty()
    }

    pub(crate) fn start(&self, ctx: &egui::Context, title: &str, f: impl FnOnce(&Job) -> Result<String, String> + Send + 'static) {
        {
            let mut s = lock(&self.sh);
            if s.busy {
                return;
            }
            (s.busy, s.done, s.total, s.result) = (true, 0, 0, None);
            s.title = title.to_string();
            s.log.push((Kind::Title, title.to_string()));
        }
        let j = Job { sh: self.sh.clone(), ctx: ctx.clone() };
        std::thread::spawn(move || {
            // A panic must still end the job, or the tab stays busy for good.
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&j)))
                .unwrap_or_else(|_| Err("The job stopped on an internal error. Turn the radio off and try again.".into()));
            invalidate_backup_cache();
            let mut s = lock(&j.sh);
            s.cal_prompt = None;
            s.log.push(match &r {
                Ok(m) => (Kind::Done, m.clone()),
                Err(e) => (Kind::Failed, e.clone()),
            });
            (s.result, s.busy) = (Some(r), false);
            drop(s);
            j.ctx.request_repaint();
        });
    }

    /// `port`: the serial port picked in the top bar. `link_open`: the PC
    /// link holds the port, so nothing can be flashed until it disconnects.
    pub fn ui(&mut self, ui: &mut egui::Ui, port: &str, link_open: bool) {
        let ctx = ui.ctx().clone();
        let (busy, manifest, offline, prompt_desc) = {
            let s = lock(&self.sh);
            (s.busy, s.manifest.clone(), s.manifest_offline, s.cal_prompt.as_ref().map(|(d, _)| d.clone()))
        };
        if let Some(desc) = prompt_desc {
            let mut choice: Option<Option<bool>> = None;
            egui::Window::new("Factory calibration differs")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .show(&ctx, |ui| {
                    ui.set_max_width(420.0);
                    ui.label(desc);
                    ui.add_space(8.0);
                    ui.label("Keep this radio's calibration (recommended) writes 0x000000..0x3AFFFF and 0x3C0000..0x3FFFFF.");
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.add(crate::primary("Keep radio's calibration")).clicked() {
                            choice = Some(Some(true));
                        }
                        if ui.add(crate::danger("Overwrite calibration")).clicked() {
                            choice = Some(Some(false));
                        }
                        if ui.button("Cancel").clicked() {
                            choice = Some(None);
                        }
                    });
                });
            if let Some(ans) = choice
                && let Some((_, tx)) = lock(&self.sh).cal_prompt.take()
            {
                let _ = tx.send(ans);
            }
        }
        let last_backup = latest_full_backup();
        let backup_ok = self.have_backup || last_backup.is_some();
        // Why the radio jobs are off, if they are
        let no_radio = if busy {
            Some("Wait for the running job to finish.")
        } else if link_open {
            Some("The PC link holds the port: click Disconnect in the top bar.")
        } else if port.is_empty() {
            Some("Pick the cable's serial port in the top bar.")
        } else {
            None
        };
        let no_write = no_radio.or((!backup_ok).then_some("Locked until a full 4 MB backup exists (see Back up)."));
        let p = port.to_string();

        ui.spacing_mut().item_spacing.y = 5.0;

        // Right column: how to enter burn mode, then the job's progress and log
        let side_w = (ui.available_width() * 0.45 - 110.0).clamp(210.0, 360.0); // ~34 %, narrower when small
        egui::Panel::right("flash_side")
            .frame(egui::Frame::new().inner_margin(egui::Margin { left: 10, ..Default::default() }))
            .show_separator_line(false)
            .resizable(false)
            .exact_size(side_w)
            .show(ui, |ui| {
                crate::card(ui, "Burn mode", |ui| {
                    ui.spacing_mut().interact_size.y = 18.0;
                    ui.spacing_mut().item_spacing.y = 3.0;
                    let steps = [
                        "Radio off, cable fully in.",
                        "Hold the lower side key, switch on.",
                        "Let go after 1 s: screen stays dark.",
                        "Run one job; repeat for the next.",
                    ];
                    for (n, step) in steps.into_iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(format!("{}.", n + 1)).strong().color(crate::ACCENT));
                            ui.add(egui::Label::new(step).wrap());
                        });
                    }
                    ui.add_space(2.0);
                    muted(ui, "Never press PTT in burn mode.");
                });
                self.job_ui(ui);
            });

        egui::ScrollArea::vertical().id_salt("flash_tab").auto_shrink(false).show(ui, |ui| {
            if link_open {
                banner(ui, crate::WARN, "The PC link is using the cable. Click Disconnect in the top bar to back up or flash.");
            } else if port.is_empty() {
                banner(ui, crate::WARN, "No serial port. Plug in the programming cable and pick its port in the top bar.");
            }

            crate::card(ui, "Back up", |ui| {
                muted(ui, "Saves the radio's flash in the backups folder.");
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let jobs = [
                        ("Full backup (4 MB)", "Full backup", 0, burn::FULL_SIZE, "c62-backup",
                         "The whole flash (0x000000 to 0x3FFFFF): firmware, DSP, settings, channel list, zones and this radio's \
                          factory calibration, which cannot be replaced. Takes a few minutes."),
                        ("Settings", "Settings backup", burn::SETTINGS_ADDR, burn::REGION_SIZE, "c62-settings",
                         "64 KB (0x2B0000): settings and the old store of memory channels M1 to M200, which firmware with zones moves once into Zones 1 and 2. The zones themselves (0x380000) are only in a full backup. Takes about 10 seconds."),
                        ("Calibration", "Calibration backup", burn::CALIBRATION_ADDR, burn::REGION_SIZE, "c62-calibration",
                         "64 KB: this radio's factory RF calibration (0x3B0000). Takes about 10 seconds."),
                    ];
                    for (i, (label, title, addr, size, prefix, tip)) in jobs.into_iter().enumerate() {
                        let button = if i == 0 { crate::primary(label) } else { egui::Button::new(label) };
                        let r = ui
                            .add_enabled(no_radio.is_none(), button)
                            .on_hover_text(tip)
                            .on_disabled_hover_text(no_radio.unwrap_or_default());
                        if r.clicked() {
                            let p = p.clone();
                            self.start(&ctx, title, move |j| backup(j, &p, addr, size, prefix));
                        }
                    }
                });
                match &last_backup {
                    Some(name) => crate::pill(ui, crate::OK, &format!("Full backup found: {name}")),
                    None => crate::pill(ui, crate::WARN, "No full backup yet: make one before flashing."),
                }
            });

            crate::card(ui, "Firmware", |ui| {
                let about = match &manifest {
                    Some(m) => {
                        let date = m.updated.as_ref().map(|d| format!(", updated {d}")).unwrap_or_default();
                        let src = if offline { "cached offline" } else { "on GitHub" };
                        format!("{} {src}{date}. Settings, channels and calibration are kept.", m.version)
                    }
                    None => "Ultra 62 from GitHub. Settings, channels and calibration are kept.".into(),
                };
                muted(ui, &about);
                if !backup_ok {
                    ui.horizontal_wrapped(|ui| {
                        crate::pill(ui, crate::WARN, "Locked until a full backup exists.");
                        ui.checkbox(&mut self.have_backup, "I have one elsewhere");
                    });
                }
                if let Some(m) = &manifest {
                    if !m.variants.iter().any(|v| v.id == self.variant) {
                        self.variant = m.variants.first().map(|v| v.id.clone()).unwrap_or_default();
                    }
                    for v in &m.variants {
                        ui.horizontal_wrapped(|ui| {
                            let r = ui.radio_value(&mut self.variant, v.id.clone(), RichText::new(&v.name).strong());
                            if !v.description.is_empty() {
                                r.on_hover_text(&v.description);
                            }
                            if !v.badge.is_empty() {
                                ui.label(RichText::new(&v.badge).small().color(crate::ACCENT));
                            }
                            muted(ui, &v.tagline);
                        });
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    let check = if manifest.is_some() { "Check again" } else { "Check GitHub" };
                    if ui
                        .add_enabled(!busy, egui::Button::new(check))
                        .on_hover_text("Fetch the list of firmware versions from GitHub.")
                        .on_disabled_hover_text("Wait for the running job to finish.")
                        .clicked()
                    {
                        self.start(&ctx, "Check GitHub", |j| {
                            let m = j.fetch_manifest()?;
                            let date = m.updated.map(|d| format!(", updated {d}")).unwrap_or_default();
                            Ok(format!("Firmware list loaded: {}{date}.", m.version))
                        });
                    }
                    let chosen = manifest.as_ref().and_then(|m| m.variants.iter().find(|v| v.id == self.variant));
                    let why = no_write.or(match (&manifest, chosen) {
                        (None, _) => Some("Click Check GitHub first."),
                        (Some(_), None) => Some("Pick a firmware version."),
                        _ => None,
                    });
                    if ui
                        .add_enabled(why.is_none(), crate::primary("Download & flash"))
                        .on_hover_text("Download the chosen version and the DSP image, then write and verify them.")
                        .on_disabled_hover_text(why.unwrap_or_default())
                        .clicked()
                    {
                        if let Some(v) = chosen {
                            let (p, id) = (p.clone(), v.id.clone());
                            self.start(&ctx, &format!("Flash {}", v.name), move |j| flash_github(j, &p, &id));
                        }
                    }
                    if ui
                        .add_enabled(no_write.is_none(), egui::Button::new("Flash a local .bin…"))
                        .on_hover_text("Write your own firmware image (at most 1 MB) at 0x000000. The DSP image is not touched.")
                        .on_disabled_hover_text(no_write.unwrap_or_default())
                        .clicked()
                    {
                        if let Some(path) = pick_bin("firmware") {
                            let p = p.clone();
                            self.start(&ctx, "Flash local firmware", move |j| flash_local(j, &p, &path));
                        }
                    }
                });
            });

            crate::card(ui, "Restore", |ui| {
                muted(ui, "Writes a backup file back into the radio. Calibration is checked first.");
                ui.checkbox(&mut self.ok_restore, "I understand this overwrites what is in the radio");
                let why = no_write.or((!self.ok_restore).then_some("Tick the box above first."));
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(why.is_none(), crate::danger("Restore full backup…"))
                        .on_hover_text(
                            "A 4 MB c62-backup file. Replaces firmware, DSP, settings and channels. If the file's \
                             calibration differs from the radio's, you choose which to keep.",
                        )
                        .on_disabled_hover_text(why.unwrap_or_default())
                        .clicked()
                    {
                        if let Some(path) = pick_bin("backups") {
                            self.ok_restore = false;
                            let p = p.clone();
                            self.start(&ctx, "Restore full backup", move |j| restore_full(j, &p, &path));
                        }
                    }
                    if ui
                        .add_enabled(why.is_none(), crate::danger("Restore settings…"))
                        .on_hover_text("A 64 KB c62-settings file: settings and the old memory channels M1 to M200 (0x2B0000). Zones (0x380000) are not in it: they are in a full backup and on the Channels tab.")
                        .on_disabled_hover_text(why.unwrap_or_default())
                        .clicked()
                    {
                        if let Some(path) = pick_bin("backups") {
                            self.ok_restore = false;
                            let p = p.clone();
                            self.start(&ctx, "Restore settings", move |j| restore_settings(j, &p, &path));
                        }
                    }
                });
            });
        });
    }

    /// The job box: what runs or ran, its progress, its messages.
    pub(crate) fn job_ui(&self, ui: &mut egui::Ui) {
        let mut s = lock(&self.sh);
        crate::card(ui, "", |ui| {
            ui.horizontal(|ui| {
                let (colour, text) = match (&s.result, s.busy) {
                    (_, true) => (crate::ACCENT, format!("{}: running", s.title)),
                    (Some(Ok(_)), _) => (crate::OK, format!("{}: done", s.title)),
                    (Some(Err(_)), _) => (crate::ERR, format!("{}: failed", s.title)),
                    (None, _) => (crate::MUTED, "No job running".to_string()),
                };
                crate::pill(ui, colour, &text);
                if !s.busy && !s.log.is_empty() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Clear").clicked() {
                            *s = Shared {
                                manifest: s.manifest.take(),
                                manifest_offline: s.manifest_offline,
                                ..Default::default()
                            };
                        }
                    });
                }
            });
            // No bar until a job runs; a finished job keeps its last state
            if s.busy || s.result.is_some() {
                let frac = if s.total > 0 { s.done as f32 / s.total as f32 } else { 0.0 };
                let mut bar = egui::ProgressBar::new(frac).fill(crate::ACCENT);
                if s.busy && s.total > 0 {
                    bar = bar.show_percentage();
                } else if s.busy {
                    bar = bar.animate(true); // downloading or waiting for the radio
                }
                ui.add(bar);
            }
            egui::ScrollArea::vertical()
                .id_salt("flash_log")
                .max_height(ui.available_height() - 6.0) // fill the column
                .stick_to_bottom(true)
                .auto_shrink(false)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    if s.log.is_empty() {
                        muted(ui, "What a job does is shown here, step by step.");
                    }
                    for (kind, text) in &s.log {
                        match kind {
                            Kind::Title => {
                                ui.add_space(4.0);
                                ui.label(RichText::new(text).strong().color(crate::ACCENT));
                            }
                            Kind::Info => {
                                ui.label(text);
                            }
                            Kind::Done => {
                                ui.label(RichText::new(format!("✔ {text}")).color(crate::OK));
                            }
                            Kind::Failed => {
                                ui.label(RichText::new(format!("✖ {text}")).color(crate::ERR));
                            }
                        }
                    }
                });
        });
    }
}

#[test]
#[ignore = "network: fetches the public manifest from GitHub"]
fn fetch_manifest_from_github() {
    let b = http_get("manifest.json", "Firmware manifest").unwrap();
    let m: Manifest = serde_json::from_slice(&b).unwrap();
    assert!(!m.variants.is_empty() && !m.burner.md5.is_empty() && !m.dsp.file.is_empty());
}
