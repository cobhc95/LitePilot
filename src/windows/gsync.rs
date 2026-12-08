//! Opt-in sync of the facts lists to the user's own Google Drive, in its hidden app folder (LitePilot can see
//! nothing else there). The encrypted list on this PC stays the one LitePilot uses: a save never waits for the
//! network. A background thread syncs a few seconds after each save, every few minutes (the user picks) to pick up other PCs'
//! changes, and every minute while offline until it gets through.
//!
//! Sign-in is Google's flow for desktop apps: the browser opens Google's page, and Google sends the answer to a
//! port on 127.0.0.1 that only this PC can reach (PKCE, so the answer is useless to anyone else). The long-lived
//! token is kept in Windows Credential Manager like the API keys.
use super::{backup_crypt, http, memory_store, secrets, util::w};
use crate::core::gsync as g;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Credential Manager: "LitePilot/google-sync" holds the refresh token.
const SECRET: &str = if cfg!(test) { "google-sync-test" } else { "google-sync" };
/// How long the browser sign-in waits.
const SIGNIN_WAIT: Duration = Duration::from_secs(300);
/// A save is synced after this pause, so a burst of saves goes up once.
const SETTLE: Duration = Duration::from_secs(3);

const RETRY: Duration = Duration::from_secs(60);

static DATA: OnceLock<PathBuf> = OnceLock::new();
static SIGNED_IN: AtomicBool = AtomicBool::new(false);
/// Raised when anything shown on the Sync page changes, or the list was changed by a sync.
static GEN: AtomicU64 = AtomicU64::new(0);
static WAKE: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());
static STATUS: Mutex<Status> = Mutex::new(Status { busy: false, waiting: false, error: String::new() });
static ACCESS: Mutex<Option<(String, Instant)>> = Mutex::new(None);
static CANCEL: AtomicBool = AtomicBool::new(false);
/// Set by Sync now: sync without the pause that gathers a burst of saves.
static URGENT: AtomicBool = AtomicBool::new(false);
/// One sync at a time.
static RUNNING: Mutex<()> = Mutex::new(());
thread_local! { static OWN_SAVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

struct Status { busy: bool, waiting: bool, error: String }

/// What the Sync page shows.
pub struct Info { pub available: bool, pub signed_in: bool, pub email: String, pub last: i64, pub busy: bool, pub waiting: bool, pub error: String }

fn env(k: &str) -> Option<String> { std::env::var(k).ok().filter(|s| !s.is_empty()) }

/// The app's OAuth client, built in from google-oauth.json (see build.rs), or one given for a test (under its own
/// names: Cargo also sets the build's LITEPILOT_GOOGLE_* values while tests run). It only
/// names LitePilot to Google: each user signs in to their own account, and their memories go to their own Drive.
fn client() -> (String, String) {
    if let (Some(id), Some(s)) = (env("LITEPILOT_TEST_GOOGLE_CLIENT_ID"), env("LITEPILOT_TEST_GOOGLE_CLIENT_SECRET")) { return (id, s); }
    (option_env!("LITEPILOT_GOOGLE_CLIENT_ID").unwrap_or("").to_string(), option_env!("LITEPILOT_GOOGLE_CLIENT_SECRET").unwrap_or("").to_string())
}

/// Google's addresses; a test points them all at a fake server.
fn ep(real: &str, path: &str) -> String { env("LITEPILOT_GOOGLE_BASE").map_or(format!("{real}{path}"), |b| format!("{b}{path}")) }
fn auth_ep() -> String { ep("https://accounts.google.com", "/o/oauth2/v2/auth") }
fn token_ep() -> String { ep("https://oauth2.googleapis.com", "/token") }
fn revoke_ep() -> String { ep("https://oauth2.googleapis.com", "/revoke") }
fn api(path: &str) -> String { ep("https://www.googleapis.com", path) }

/// True when this build can sign in to Google.
pub fn available() -> bool { !client().0.is_empty() }

fn info_file(data: &Path) -> PathBuf { data.join("google-sync.json") }
fn options_file(data: &Path) -> PathBuf { data.join("google-sync-options.json") }

/// The choices for "Check for changes every", in minutes.
pub const EVERY_STEPS: [u32; 4] = [1, 5, 15, 60];

/// The sync options: (sync automatically, minutes between checks for other PCs' changes). Default on, 5 minutes.
pub fn options() -> (bool, u32) {
    let v: serde_json::Value = DATA.get().and_then(|d| std::fs::read_to_string(options_file(d)).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    (v["auto"].as_bool().unwrap_or(true), v["every"].as_u64().map_or(5, |m| m.clamp(1, 1440) as u32))
}

pub fn set_options(auto: bool, every: u32) -> bool {
    let Some(d) = DATA.get() else { return false };
    let ok = std::fs::write(options_file(d), serde_json::json!({"auto": auto, "every": every}).to_string()).is_ok();
    // Turning it on syncs at once; a new interval starts now.
    wake();
    ok
}
fn base_file(dir: &Path) -> PathBuf { dir.join("memory-synced.bin") }

fn read_info(data: &Path) -> (String, i64) {
    let v: serde_json::Value = std::fs::read_to_string(info_file(data)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    (v["email"].as_str().unwrap_or("").to_string(), v["last"].as_i64().unwrap_or(0))
}

fn write_info(data: &Path, email: &str, last: i64) {
    let _ = std::fs::write(info_file(data), serde_json::json!({"email": email, "last": last}).to_string());
}

fn bump() { GEN.fetch_add(1, Ordering::SeqCst); }
fn status<R>(f: impl FnOnce(&mut Status) -> R) -> R { let r = f(&mut STATUS.lock().unwrap_or_else(|e| e.into_inner())); bump(); r }

pub fn generation() -> u64 { GEN.load(Ordering::SeqCst) }

pub fn info() -> Info {
    let (email, last) = DATA.get().map(|d| read_info(d)).unwrap_or_default();
    let s = STATUS.lock().unwrap_or_else(|e| e.into_inner());
    Info { available: available(), signed_in: SIGNED_IN.load(Ordering::SeqCst), email, last, busy: s.busy, waiting: s.waiting, error: s.error.clone() }
}

/// Starts the background sync for this data folder. Does nothing until the user signs in.
pub fn start(data: PathBuf) {
    if DATA.set(data.clone()).is_err() { return; }
    SIGNED_IN.store(!secrets::get(SECRET).is_empty(), Ordering::SeqCst);
    std::thread::spawn(move || worker(&data));
}

/// A facts list was saved: sync soon. Saves the sync makes itself, and saves outside this data folder, don't count.
pub fn changed(dir: &Path) {
    if OWN_SAVE.get() || !SIGNED_IN.load(Ordering::SeqCst) || !options().0 { return; }
    if DATA.get().is_none_or(|d| !dir.starts_with(d)) { return; }
    wake();
}

/// Sync now: at once.
pub fn sync_soon() { URGENT.store(true, Ordering::SeqCst); wake(); }

/// Syncs a few seconds from now (after a save, signing in, or changing the options).
pub fn wake() {
    *WAKE.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
    WAKE.1.notify_all();
}

fn worker(data: &Path) {
    let mut next = Duration::from_secs(2);
    loop {
        let woken = {
            let g = WAKE.0.lock().unwrap_or_else(|e| e.into_inner());
            let (mut g, _) = WAKE.1.wait_timeout_while(g, next, |p| !*p).unwrap_or_else(|e| e.into_inner());
            let woken = *g;
            *g = false;
            drop(g);
            if woken && !URGENT.swap(false, Ordering::SeqCst) { std::thread::sleep(SETTLE); *WAKE.0.lock().unwrap_or_else(|e| e.into_inner()) = false; }
            woken
        };
        let (auto, minutes) = options();
        let every = Duration::from_secs(minutes as u64 * 60);
        // With automatic sync off, only Sync now (or signing in) syncs.
        if !SIGNED_IN.load(Ordering::SeqCst) || (!woken && !auto) { next = every; continue; }
        next = match sync_now(data) { Ok(_) => every, Err(_) if auto => RETRY, Err(_) => every };
    }
}

/// One sync of every list. Ok(how many lists on this PC changed).
pub fn sync_now(data: &Path) -> Result<usize, String> {
    let _one = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    status(|s| s.busy = true);
    let r = sync_lists(data);
    status(|s| { s.busy = false; s.error = r.as_ref().err().cloned().unwrap_or_default(); });
    if r.is_ok() { let (email, _) = read_info(data); write_info(data, &email, crate::core::usage::now()); bump(); }
    r
}

/// The lists on this PC: the shared one, and each account's own (when sharing is off).
fn lists(data: &Path) -> Vec<(PathBuf, Option<String>)> {
    let mut v = vec![(data.to_path_buf(), None)];
    if let Ok(rd) = std::fs::read_dir(data.join("mem")) {
        for e in rd.flatten().filter(|e| e.path().is_dir()) { v.push((e.path(), Some(e.file_name().to_string_lossy().into_owned()))); }
    }
    v
}

fn sync_lists(data: &Path) -> Result<usize, String> {
    let token = access_token()?;
    let auth = vec![("Authorization".to_string(), format!("Bearer {token}"))];
    let listing = call("GET", &api("/drive/v3/files?spaces=appDataFolder&pageSize=1000&fields=files(id,name,modifiedTime)"), &auth, b"")?;
    let mut changed = 0;
    for (dir, account) in lists(data) {
        let name = g::file_name(account.as_deref());
        let id = g::file_id(&listing, &name);
        let _held = super::tidy::LIST.lock().unwrap_or_else(|e| e.into_inner());
        let local = memory_store::load(&dir);
        // A missing Drive file is a first sync (or the copy was removed in Drive): nothing is dropped, both join.
        let (remote, base) = match &id {
            Some(id) => {
                let text = call("GET", &api(&format!("/drive/v3/files/{id}?alt=media")), &auth, b"")?;
                (g::from_file(&text).ok_or("The memories file in Google Drive isn't one LitePilot can read.")?, memory_store::load_file(&base_file(&dir)))
            }
            None => (vec![], vec![]),
        };
        if id.is_none() && local.is_empty() { continue; }
        let merged = g::merge(&local, &remote, &base);
        if merged != local {
            OWN_SAVE.set(true);
            let ok = memory_store::save(&dir, &merged);
            OWN_SAVE.set(false);
            if !ok { return Err("Couldn't save the memory file.".into()); }
            changed += 1;
        }
        if id.is_none() || !g::same_facts(&merged, &remote) {
            let body = g::to_file(&merged, crate::core::usage::now() as u64 * 1000);
            let mut h = auth.clone();
            match &id {
                Some(id) => {
                    h.push(("Content-Type".into(), "application/json; charset=UTF-8".into()));
                    call("PATCH", &api(&format!("/upload/drive/v3/files/{id}?uploadType=media")), &h, body.as_bytes())?;
                }
                None => {
                    let (multi, ctype) = g::multipart(&name, &body, &format!("lp{}", g::b64url(&random(12)?)));
                    h.push(("Content-Type".into(), ctype));
                    call("POST", &api("/upload/drive/v3/files?uploadType=multipart&fields=id"), &h, multi.as_bytes())?;
                }
            }
        }
        if !memory_store::save_file(&base_file(&dir), &merged) { return Err("Couldn't save the sync state.".into()); }
    }
    if changed > 0 { bump(); }
    Ok(changed)
}

/// A request that must succeed (2xx). A 401 drops the cached token, so the next try gets a fresh one.
fn call(method: &str, url: &str, headers: &[(String, String)], body: &[u8]) -> Result<String, String> {
    let (st, text) = http::request(method, url, headers, body).map_err(|_| "Offline. Will sync when the connection is back.".to_string())?;
    if st == 401 { *ACCESS.lock().unwrap_or_else(|e| e.into_inner()) = None; }
    if !(200..300).contains(&st) {
        let msg = serde_json::from_str::<serde_json::Value>(&text).ok().and_then(|v| v["error"]["message"].as_str().map(String::from)).unwrap_or_default();
        return Err(format!("Google Drive answered {st}{}", if msg.is_empty() { String::new() } else { format!(": {msg}") }));
    }
    Ok(text)
}

fn random(n: usize) -> Result<Vec<u8>, String> { backup_crypt::random(n).ok_or_else(|| "Windows couldn't make random numbers.".to_string()) }

/// A current access token, refreshed with the saved token when it has expired.
fn access_token() -> Result<String, String> {
    if let Some((t, until)) = ACCESS.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if Instant::now() < *until { return Ok(t.clone()); }
    }
    let refresh = secrets::get(SECRET);
    if refresh.is_empty() { return Err("Not signed in to Google.".into()); }
    let (id, secret) = client();
    let form = g::refresh_form(&refresh, &id, &secret);
    let h = vec![("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string())];
    let (_, text) = http::request("POST", &token_ep(), &h, form.as_bytes()).map_err(|_| "Offline. Will sync when the connection is back.".to_string())?;
    let t = g::parse_tokens(&text).inspect_err(|e| {
        // The sign-in was revoked or has expired: stop trying until the user signs in again.
        if e.contains("expired") { forget_sign_in(); }
    })?;
    remember_access(&t);
    Ok(t.access)
}

fn remember_access(t: &g::Tokens) {
    let until = Instant::now() + Duration::from_secs(t.expires_in.saturating_sub(60));
    *ACCESS.lock().unwrap_or_else(|e| e.into_inner()) = Some((t.access.clone(), until));
}

/// Starts the browser sign-in in the background. The Sync page shows the progress.
pub fn sign_in() {
    if status(|s| std::mem::replace(&mut s.waiting, true)) { return; }
    CANCEL.store(false, Ordering::SeqCst);
    status(|s| s.error.clear());
    std::thread::spawn(|| {
        let r = sign_in_flow(&open_browser);
        status(|s| { s.waiting = false; if let Err(e) = &r { s.error = e.clone(); } });
        if r.is_ok() { wake(); }
    });
}

/// Stops waiting for the browser.
pub fn cancel_sign_in() { CANCEL.store(true, Ordering::SeqCst); }

fn open_browser(url: &str) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    unsafe { ShellExecuteW(std::ptr::null_mut(), w("open").as_ptr(), w(url).as_ptr(), std::ptr::null(), std::ptr::null(), 1); }
}

const PAGE_OK: &str = "<!doctype html><meta charset=utf-8><title>LitePilot</title><body style=\"font:16px Segoe UI,sans-serif;margin:3em\"><h2>You're signed in</h2><p>LitePilot will now sync your memories. You can close this tab.</p>";
const PAGE_FAIL: &str = "<!doctype html><meta charset=utf-8><title>LitePilot</title><body style=\"font:16px Segoe UI,sans-serif;margin:3em\"><h2>Not signed in</h2><p>Go back to LitePilot to try again. You can close this tab.</p>";

/// The whole sign-in: open Google's page with `open`, wait for its answer on 127.0.0.1, trade it for tokens.
/// Ok(email).
pub fn sign_in_flow(open: &dyn Fn(&str)) -> Result<String, String> {
    let data = DATA.get().ok_or("LitePilot isn't ready yet.")?.clone();
    let (id, secret) = client();
    if id.is_empty() { return Err("This copy of LitePilot isn't set up for Google sign-in.".into()); }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| format!("Couldn't open a local port for the sign-in ({e})."))?;
    let redirect = format!("http://127.0.0.1:{}", listener.local_addr().map_err(|e| e.to_string())?.port());
    let verifier = g::b64url(&random(32)?);
    let state = g::b64url(&random(16)?);
    open(&g::auth_url(&auth_ep(), &id, &redirect, &g::challenge(&verifier), &state));
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let start = Instant::now();
    let code = loop {
        if CANCEL.load(Ordering::SeqCst) { return Err("Sign-in cancelled.".into()); }
        if start.elapsed() > SIGNIN_WAIT { return Err("The sign-in timed out. Try again.".into()); }
        let Ok((mut sock, _)) = listener.accept() else { std::thread::sleep(Duration::from_millis(150)); continue };
        let _ = sock.set_nonblocking(false);
        let _ = sock.set_read_timeout(Some(Duration::from_secs(5)));
        let mut buf = vec![0u8; 8192];
        let n = sock.read(&mut buf).unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]).into_owned();
        let got = g::reply_code(req.lines().next().unwrap_or(""), &state);
        let page = match &got { Some(Ok(_)) => PAGE_OK, Some(Err(_)) => PAGE_FAIL, None => "" };
        let head = if got.is_some() { "200 OK" } else { "404 Not Found" };
        let _ = sock.write_all(format!("HTTP/1.1 {head}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len()).as_bytes());
        match got { Some(r) => break r?, None => continue }
    };
    let form = g::code_form(&code, &id, &secret, &redirect, &verifier);
    let h = vec![("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string())];
    let (_, text) = http::request("POST", &token_ep(), &h, form.as_bytes()).map_err(|_| "Couldn't reach Google to finish signing in.".to_string())?;
    let t = g::parse_tokens(&text)?;
    if t.refresh.is_empty() { return Err("Google didn't allow staying signed in. Try again.".into()); }
    // A new sign-in starts fresh: the last sync's lists may belong to another Google account.
    clear_bases(&data);
    if !secrets::set(SECRET, &t.refresh) { return Err("Couldn't save the sign-in in Windows Credential Manager.".into()); }
    remember_access(&t);
    write_info(&data, &t.email, 0);
    SIGNED_IN.store(true, Ordering::SeqCst);
    bump();
    Ok(t.email)
}

fn clear_bases(data: &Path) { for (dir, _) in lists(data) { let _ = std::fs::remove_file(base_file(&dir)); } }

/// Forgets the sign-in on this PC; the lists here and in Drive stay.
fn forget_sign_in() {
    secrets::delete(SECRET);
    SIGNED_IN.store(false, Ordering::SeqCst);
    *ACCESS.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if let Some(d) = DATA.get() { clear_bases(d); let _ = std::fs::remove_file(info_file(d)); }
    bump();
}

/// Signs out: tells Google to drop the token (when online), then forgets it here. Memories stay on this PC and in Drive.
pub fn sign_out() {
    let _one = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    let refresh = secrets::get(SECRET);
    if !refresh.is_empty() {
        let h = vec![("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string())];
        let _ = http::request("POST", &revoke_ep(), &h, format!("token={}", g::enc(&refresh)).as_bytes());
    }
    forget_sign_in();
    status(|s| s.error.clear());
}

/// Deletes LitePilot's files from the user's Google Drive, then signs out. The lists on this PC stay.
pub fn remove_drive_copy() -> Result<usize, String> {
    let n = {
        let _one = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        let auth = vec![("Authorization".to_string(), format!("Bearer {}", access_token()?))];
        let listing = call("GET", &api("/drive/v3/files?spaces=appDataFolder&pageSize=1000&fields=files(id,name)"), &auth, b"")?;
        let ids = g::all_ids(&listing);
        for id in &ids { call("DELETE", &api(&format!("/drive/v3/files/{id}")), &auth, b"")?; }
        ids.len()
    };
    sign_out();
    Ok(n)
}

#[cfg(test)]
mod tests {
    //! Runs the sign-in and sync against a fake Google (scratch/fake_google.py) on LITEPILOT_GOOGLE_BASE.
    //! Uses a temporary data folder and a test entry in Credential Manager.
    use super::*;

    #[test]
    #[ignore = "needs the fake Google server running (LITEPILOT_GOOGLE_BASE)"]
    fn signs_in_and_syncs_with_fake_google() {
        let data = std::env::temp_dir().join(format!("lp-gsync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        start(data.clone());
        // The "browser": follows Google's page, which the fake answers by sending us to the loopback address.
        let browse = |url: &str| {
            let url = url.to_string();
            std::thread::spawn(move || {
                let (_, loc) = http::request("GET", &url, &[], b"").unwrap();
                http::request("GET", loc.trim(), &[], b"").unwrap();
            });
        };
        let email = sign_in_flow(&browse).unwrap();
        assert_eq!(email, "tester@example.com");
        assert!(SIGNED_IN.load(Ordering::SeqCst));

        // PC 1 has a and b; Drive is empty: both go up.
        assert!(memory_store::save(&data, &["likes tea".into(), "lives in Leeds".into()]));
        assert_eq!(sync_now(&data).unwrap(), 0);
        // Another PC adds c and deletes b in Drive (simulated by the fake's /test/set).
        let (st, _) = http::request("POST", &api("/test/set?name=memories.json"), &[], g::to_file(&["likes tea".into(), "has a cat".into()], 0).as_bytes()).unwrap();
        assert_eq!(st, 200);
        // Meanwhile, offline here, d was added.
        let mut l = memory_store::load(&data);
        l.push("drives a Golf".into());
        assert!(memory_store::save(&data, &l));
        assert_eq!(sync_now(&data).unwrap(), 1);
        assert_eq!(memory_store::load(&data), vec!["likes tea".to_string(), "drives a Golf".into(), "has a cat".into()]);
        let (_, drive) = http::request("GET", &api("/test/get?name=memories.json"), &[], b"").unwrap();
        let drive = g::from_file(&drive).unwrap();
        assert!(g::same_facts(&drive, &memory_store::load(&data)), "{drive:?}");

        // A save syncs by itself a few seconds later (the background thread), with no Sync now.
        let mut l = memory_store::load(&data);
        l.retain(|f| f != "has a cat");
        l.push("plays chess".into());
        assert!(memory_store::save(&data, &l));
        std::thread::sleep(Duration::from_secs(6));
        let (_, drive) = http::request("GET", &api("/test/get?name=memories.json"), &[], b"").unwrap();
        let drive = g::from_file(&drive).unwrap();
        assert!(g::same_facts(&drive, &l), "{drive:?}");

        // With automatic sync off, a save stays on this PC until it is turned back on (or Sync now).
        assert_eq!(options(), (true, 5));
        assert!(set_options(false, 5));
        std::thread::sleep(Duration::from_secs(5));
        let mut l2 = l.clone();
        l2.push("off-switch fact".into());
        assert!(memory_store::save(&data, &l2));
        std::thread::sleep(Duration::from_secs(6));
        let (_, drive) = http::request("GET", &api("/test/get?name=memories.json"), &[], b"").unwrap();
        assert!(g::same_facts(&g::from_file(&drive).unwrap(), &l), "synced while off");
        assert!(set_options(true, 15));
        std::thread::sleep(Duration::from_secs(5));
        let (_, drive) = http::request("GET", &api("/test/get?name=memories.json"), &[], b"").unwrap();
        assert!(g::same_facts(&g::from_file(&drive).unwrap(), &l2), "not synced when turned back on");
        assert_eq!(options(), (true, 15));

        // Removing the Drive copy deletes the file there and signs out; this PC keeps its list.
        assert_eq!(remove_drive_copy().unwrap(), 1);
        assert!(!SIGNED_IN.load(Ordering::SeqCst));
        assert!(secrets::get(SECRET).is_empty());
        assert_eq!(memory_store::load(&data), l2);
        let (st, _) = http::request("GET", &api("/test/get?name=memories.json"), &[], b"").unwrap();
        assert_eq!(st, 404);
        let _ = std::fs::remove_dir_all(&data);
    }
}
