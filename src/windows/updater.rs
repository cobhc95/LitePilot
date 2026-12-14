//! Updates. Once a day a background check asks GitHub for a newer release and remembers it. When there is one,
//! LitePilot asks at most once a day: Update now, Later, or Never show again. Update now downloads and verifies
//! the portable ZIP, stages it, and the app swaps it in and restarts once no reply is streaming. Only the
//! installed copy and a portable copy update; a development build is never touched.
use super::http;
use super::install::install_dir;
use super::util::*;
use crate::core::config::Config;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;
use crate::core::update::{self, Download};
use crate::core::VERSION;
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};


const FIRST_CHECK: Duration = Duration::from_secs(30);
/// The background thread wakes hourly; it checks GitHub only when the last check is a day old.
const WAKE_EVERY: Duration = Duration::from_secs(60 * 60);
const DAY: u64 = 24 * 60 * 60;

thread_local! {
    /// True while the question is on screen, so a timer that fires during it does not ask again.
    static ASKING: Cell<bool> = const { Cell::new(false) };
}

fn staging() -> PathBuf { data_dir().join("update") }
fn ready_marker() -> PathBuf { staging().join("ready.txt") }
fn offer_file() -> PathBuf { staging().join("offer.txt") }
fn old_exe(exe: &Path) -> PathBuf { exe.with_extension("exe.old") }
fn exe_dir() -> PathBuf { exe_path().parent().map(Path::to_path_buf).unwrap_or_default() }

fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) }

/// A stamp kept in its own small file: "checked" (last GitHub check) or "asked" (last question shown).
fn stamp(name: &str) -> u64 {
    std::fs::read_to_string(staging().join(name)).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0)
}
fn set_stamp(name: &str, t: u64) {
    let _ = std::fs::create_dir_all(staging());
    let _ = std::fs::write(staging().join(name), t.to_string());
}

/// True for the installed copy (under the Programs folder) and for a portable copy (marker file beside it).
pub fn eligible() -> bool {
    let installed = exe_dir().to_string_lossy().to_lowercase() == install_dir().to_string_lossy().to_lowercase();
    installed || exe_dir().join("LitePilot.portable").exists()
}

fn engine_offer_file(kind: &str) -> PathBuf { staging().join(format!("engine-{kind}-offer.txt")) }

fn engine_supported(kind: &str) -> bool { matches!(kind, "codex" | "claude" | "gemini") }

fn engine_label(kind: &str) -> &'static str {
    match kind { "codex" => "ChatGPT (Codex)", "claude" => "Claude", "gemini" => "Gemini (Antigravity)", _ => "" }
}

/// Starts the background thread that checks once a day, when the setting is on.
pub fn start() {
    if eligible() {
        let _ = std::fs::remove_file(old_exe(&exe_path())); // left behind by the last swap, if any
        std::thread::spawn(|| {
            std::thread::sleep(FIRST_CHECK);
            loop {
                if enabled() && now().saturating_sub(stamp("checked")) >= DAY { let _ = check(); }
                std::thread::sleep(WAKE_EVERY);
            }
        });
    }
    std::thread::spawn(|| {
        std::thread::sleep(FIRST_CHECK);
        let cfg = Config::load(&data_dir().join("config.json"));
        if cfg.check_updates { check_engine(&cfg.active_profile().kind); }
    });
}

/// Checks for a newer version of `kind` in the background, at most once a day, when update checks are enabled.
pub fn check_engine(kind: &str) {
    if !engine_supported(kind) || !enabled() || super::cli::find(kind).is_none() { return; }
    let checked = format!("engine-{kind}-checked");
    if now().saturating_sub(stamp(&checked)) < DAY { return; }
    set_stamp(&checked, now());
    let kind = kind.to_string();
    std::thread::spawn(move || {
        let (Some(local), Some(remote)) = (super::cli::engine_version(&kind), super::cli::latest_engine_version(&kind)) else { return };
        if update::is_newer(&remote, &local) {
            let _ = std::fs::create_dir_all(staging());
            let _ = std::fs::write(engine_offer_file(&kind), format!("{remote}\n{local}"));
            super::app::update_tick_soon();
        } else {
            let _ = std::fs::remove_file(engine_offer_file(&kind));
        }
    });
}

fn enabled() -> bool { Config::load(&data_dir().join("config.json")).check_updates }

/// Asks GitHub for a newer portable ZIP. A newer one is written to offer.txt; none clears any old offer.
fn check() -> Option<()> {
    set_stamp("checked", now());
    let json = String::from_utf8(http::fetch(update::RELEASES_API, 1024 * 1024)?).ok()?;
    match update::portable_update(&json, VERSION) {
        Some(d) => {
            let _ = std::fs::create_dir_all(staging());
            std::fs::write(offer_file(), format!("{}\n{}\n{}", d.tag, d.url, d.sha256)).ok()
        }
        None => { let _ = std::fs::remove_file(offer_file()); None }
    }
}

/// Settings button: looks now, and lets the next minute tick ask straight away instead of waiting a day.
/// Runs on the UI thread (a short request) so the answer can be shown at once.
pub fn check_now() -> String {
    set_stamp("checked", now());
    let Some(body) = http::fetch(update::RELEASES_API, 1024 * 1024).and_then(|b| String::from_utf8(b).ok()) else {
        return "Can't reach the server.".into();
    };
    match update::portable_update(&body, VERSION) {
        Some(d) => {
            let _ = std::fs::create_dir_all(staging());
            let _ = std::fs::write(offer_file(), format!("{}\n{}\n{}", d.tag, d.url, d.sha256));
            set_stamp("asked", 0);
            super::app::update_tick_soon();
            "Newer version found. Asking now.".into()
        }
        None => { let _ = std::fs::remove_file(offer_file()); "Up to date.".to_string() }
    }
}

fn open_page() {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    let url = w("https://github.com/cobhc95/LitePilot/releases/latest");
    unsafe { ShellExecuteW(std::ptr::null_mut(), w("open").as_ptr(), url.as_ptr(), std::ptr::null(), std::ptr::null(), 1); }
}

/// The newer version found by the last check ("0.1.4"), while it is still newer than this copy.
pub fn pending() -> Option<String> {
    let tag = offer()?.tag;
    let t = tag.trim_start_matches('v').to_string();
    let n = |v: &str| v.split('.').map(|x| x.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>();
    if n(&t) > n(VERSION) { Some(t) } else { None }
}

fn offer() -> Option<Download> {
    let s = std::fs::read_to_string(offer_file()).ok()?;
    let mut lines = s.lines();
    Some(Download { tag: lines.next()?.into(), url: lines.next()?.into(), sha256: lines.next()?.into() })
}

enum Choice { Now, Later, Never }

/// The once-a-day question, with three buttons. Closing it with the X or Esc counts as Later, so an accidental
/// close never turns checks off. Later is the default button, so an accidental Enter never starts an install.
fn ask(tag: &str) -> Choice {
    let title = w("LitePilot");
    let main = w(&format!("Update to LitePilot {}?", tag.trim_start_matches('v'))); 
    let content = w(&format!(
        "You have LitePilot {VERSION}.\n\nYes: opens the GitHub page, where you choose the download yourself.\nLater: ask again tomorrow.\nNever show again: stop checking (turn it back on in Settings)."
    ));
    let labels = [w("Yes, open GitHub"), w("Later"), w("Never show again")];
    let buttons: Vec<TASKDIALOG_BUTTON> = labels.iter().enumerate()
        .map(|(i, t)| TASKDIALOG_BUTTON { nButtonID: 101 + i as i32, pszButtonText: t.as_ptr() })
        .collect();
    let mut cfg: TASKDIALOGCONFIG = unsafe { std::mem::zeroed() };
    cfg.cbSize = std::mem::size_of::<TASKDIALOGCONFIG>() as u32;
    cfg.dwFlags = TDF_ALLOW_DIALOG_CANCELLATION;
    cfg.pszWindowTitle = title.as_ptr();
    cfg.pszMainInstruction = main.as_ptr();
    cfg.pszContent = content.as_ptr();
    cfg.cButtons = buttons.len() as u32;
    cfg.pButtons = buttons.as_ptr();
    cfg.nDefaultButton = 102;
    let mut pressed: i32 = 0;
    unsafe { TaskDialogIndirect(&cfg, &mut pressed, std::ptr::null_mut(), std::ptr::null_mut()); }
    match pressed {
        101 => Choice::Now,
        103 => Choice::Never,
        _ => Choice::Later, // Later, the close box, Esc, or anything unexpected
    }
}

fn ask_engine(kind: &str, remote: &str, local: &str) -> Choice {
    let title = w("LitePilot");
    let label = engine_label(kind);
    let main = w(&format!("Update {label} to {remote}?"));
    let content = w(&format!(
        "You have {local}.\n\nUpdate now: downloads and installs the latest {label} in the background.\nLater: ask again tomorrow.\nNever show again: stop checking for updates (turn it back on in Settings)."
    ));
    let labels = [w("Update now"), w("Later"), w("Never show again")];
    let buttons: Vec<TASKDIALOG_BUTTON> = labels.iter().enumerate()
        .map(|(i, t)| TASKDIALOG_BUTTON { nButtonID: 101 + i as i32, pszButtonText: t.as_ptr() })
        .collect();
    let mut cfg: TASKDIALOGCONFIG = unsafe { std::mem::zeroed() };
    cfg.cbSize = std::mem::size_of::<TASKDIALOGCONFIG>() as u32;
    cfg.dwFlags = TDF_ALLOW_DIALOG_CANCELLATION;
    cfg.pszWindowTitle = title.as_ptr();
    cfg.pszMainInstruction = main.as_ptr();
    cfg.pszContent = content.as_ptr();
    cfg.cButtons = buttons.len() as u32;
    cfg.pButtons = buttons.as_ptr();
    cfg.nDefaultButton = 102;
    let mut pressed: i32 = 0;
    unsafe { TaskDialogIndirect(&cfg, &mut pressed, std::ptr::null_mut(), std::ptr::null_mut()); }
    match pressed { 101 => Choice::Now, 103 => Choice::Never, _ => Choice::Later }
}

struct EngineProgress {
    pct: Option<u32>,
    status: String,
    done: bool,
    err: Option<String>,
    marquee: bool,
    closed_error: bool,
}

unsafe extern "system" fn progress_cb(
    hwnd: windows_sys::Win32::Foundation::HWND,
    msg: u32,
    _wp: usize,
    _lp: isize,
    data: isize,
) -> windows_sys::core::HRESULT {
    if msg == TDN_CREATED as u32 {
        SendMessageW(hwnd, TDM_SET_MARQUEE_PROGRESS_BAR as u32, 1, 0);
        SendMessageW(hwnd, TDM_SET_PROGRESS_BAR_MARQUEE as u32, 1, 30);
    } else if msg == TDN_TIMER as u32 && data != 0 {
        let st = &*(data as *const std::sync::Mutex<EngineProgress>);
        let mut g = st.lock().unwrap_or_else(|e| e.into_inner());
        if g.done {
            if let Some(err) = g.err.clone() {
                if !g.closed_error {
                    g.closed_error = true;
                    if g.marquee {
                        g.marquee = false;
                        SendMessageW(hwnd, TDM_SET_MARQUEE_PROGRESS_BAR as u32, 0, 0);
                    }
                    SendMessageW(hwnd, TDM_SET_PROGRESS_BAR_POS as u32, 0, 0);
                    let msg_w = w(&format!("Update failed: {err}"));
                    SendMessageW(hwnd, TDM_SET_ELEMENT_TEXT as u32, TDE_CONTENT as usize, msg_w.as_ptr() as isize);
                }
                return 0;
            }
            SendMessageW(hwnd, TDM_CLICK_BUTTON as u32, 2, 0); // IDCANCEL closes the dialog cleanly
            return 0;
        }
        let text = w(&g.status);
        SendMessageW(hwnd, TDM_SET_ELEMENT_TEXT as u32, TDE_CONTENT as usize, text.as_ptr() as isize);
        match g.pct {
            Some(p) => {
                if g.marquee {
                    g.marquee = false;
                    SendMessageW(hwnd, TDM_SET_MARQUEE_PROGRESS_BAR as u32, 0, 0);
                }
                SendMessageW(hwnd, TDM_SET_PROGRESS_BAR_POS as u32, p as usize, 0);
            }
            None => {
                if !g.marquee {
                    g.marquee = true;
                    SendMessageW(hwnd, TDM_SET_MARQUEE_PROGRESS_BAR as u32, 1, 0);
                    SendMessageW(hwnd, TDM_SET_PROGRESS_BAR_MARQUEE as u32, 1, 30);
                }
            }
        }
    }
    0
}

fn run_engine_update_with_progress(kind: &str, remote: &str) {
    let label = engine_label(kind);
    let state = std::sync::Arc::new(std::sync::Mutex::new(EngineProgress {
        pct: None,
        status: format!("Starting {label} update..."),
        done: false,
        err: None,
        marquee: true,
        closed_error: false,
    }));
    let worker_state = state.clone();
    let kind_owned = kind.to_string();
    std::thread::spawn(move || {
        let res = super::cli::update_engine(&kind_owned, &|pct, status| {
            let mut g = worker_state.lock().unwrap_or_else(|e| e.into_inner());
            g.pct = pct;
            g.status = status.to_string();
        });
        let mut g = worker_state.lock().unwrap_or_else(|e| e.into_inner());
        g.done = true;
        if let Err(e) = res { g.err = Some(e); }
    });

    let title = w("LitePilot");
    let main = w(&format!("Updating {label} to {remote}"));
    let content = w(&format!("Starting {label} update..."));
    let mut cfg: TASKDIALOGCONFIG = unsafe { std::mem::zeroed() };
    cfg.cbSize = std::mem::size_of::<TASKDIALOGCONFIG>() as u32;
    cfg.dwFlags = TDF_SHOW_PROGRESS_BAR | TDF_SHOW_MARQUEE_PROGRESS_BAR | TDF_CALLBACK_TIMER | TDF_ALLOW_DIALOG_CANCELLATION;
    cfg.dwCommonButtons = TDCBF_CLOSE_BUTTON;
    cfg.pszWindowTitle = title.as_ptr();
    cfg.pszMainInstruction = main.as_ptr();
    cfg.pszContent = content.as_ptr();
    cfg.pfCallback = Some(progress_cb);
    cfg.lpCallbackData = std::sync::Arc::as_ptr(&state) as isize;
    unsafe { TaskDialogIndirect(&cfg, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()); }

    let (done, ok) = {
        let g = state.lock().unwrap_or_else(|e| e.into_inner());
        (g.done, g.err.is_none())
    };
    if done && ok {
        super::app::on_engine_updated(kind, label);
    }
}

fn on_engine_tick(cfg: &mut Config) -> bool {
    let kind = cfg.active_profile().kind.clone();
    if !engine_supported(&kind) || ASKING.get() || !cfg.check_updates { return false; }
    let Ok(s) = std::fs::read_to_string(engine_offer_file(&kind)) else { return false };
    let mut lines = s.lines();
    let (Some(remote), Some(local)) = (lines.next().map(String::from), lines.next().map(String::from)) else { return false };
    if super::cli::engine_version(&kind).is_some_and(|cur| !update::is_newer(&remote, &cur)) {
        let _ = std::fs::remove_file(engine_offer_file(&kind));
        return false;
    }
    let asked = format!("engine-{kind}-asked");
    if now().saturating_sub(stamp(&asked)) < DAY { return false; }
    set_stamp(&asked, now());
    ASKING.set(true);
    let choice = ask_engine(&kind, &remote, &local);
    ASKING.set(false);
    match choice {
        Choice::Now => {
            let _ = std::fs::remove_file(engine_offer_file(&kind));
            super::resident::reset();
            super::resident::stop();
            ASKING.set(true);
            run_engine_update_with_progress(&kind, &remote);
            ASKING.set(false);
            false
        }
        Choice::Later => false,
        Choice::Never => { cfg.check_updates = false; true }
    }
}

/// UI thread, every minute while no reply is streaming. Applies a staged update, or asks about an offered one.
/// Returns true when the settings changed and must be saved.
pub fn on_tick(was_visible: bool, cfg: &mut Config) -> bool {
    if ready_marker().exists() { apply(was_visible); return false; }
    if eligible() && !ASKING.get() && cfg.check_updates {
        if let Some(d) = offer() {
            // An offer saved before this copy was updated can be older than this copy: drop it instead of asking.
            if pending().is_none() { let _ = std::fs::remove_file(offer_file()); return false; }
            if now().saturating_sub(stamp("asked")) >= DAY {
                set_stamp("asked", now());
                ASKING.set(true);
                let choice = ask(&d.tag);
                ASKING.set(false);
                return match choice {
                    Choice::Now => { open_page(); false }
                    Choice::Later => false,
                    Choice::Never => { cfg.check_updates = false; true }
                };
            }
        }
    }
    on_engine_tick(cfg)
}

/// UI thread. Moves this copy aside (Windows allows renaming a running exe), puts the staged one in its place,
/// starts it once this copy has exited, and closes this copy.
fn apply(was_visible: bool) {
    let staged = staging().join("LitePilot.exe");
    let exe = exe_path();
    let old = old_exe(&exe);
    let _ = std::fs::remove_file(&old);
    if std::fs::rename(&exe, &old).is_err() { return; }
    if std::fs::copy(&staged, &exe).is_err() {
        let _ = std::fs::rename(&old, &exe);
        return;
    }
    let _ = std::fs::remove_file(ready_marker());
    let _ = std::fs::remove_file(&staged);
    let mut next = std::process::Command::new(&exe);
    next.arg("--after-update").arg(std::process::id().to_string());
    if !was_visible { next.arg("--background"); }
    let _ = next.spawn();
    super::app::close_running();
}

/// The new copy, started by `apply`: waits for the old copy to exit so the single-instance check passes,
/// then removes the old copy's file. Windows refuses to delete a running exe, so this retries briefly.
pub fn wait_for_old(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if !h.is_null() { WaitForSingleObject(h, 20_000); CloseHandle(h); }
    }
    let old = old_exe(&exe_path());
    for _ in 0..20 {
        if std::fs::remove_file(&old).is_ok() || !old.exists() { break; }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Settings row: opens the download page when an update is already known, otherwise looks for one.
pub fn check_now_or_open() -> String {
    if pending().is_some() { open_page(); return "Opened the download page.".into(); }
    check_now()
}
