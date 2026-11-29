//! Which accounts are signed in, remembered so the account lists can leave signed-out ones out without
//! waiting on the sign-in apps. Logins (Claude, ChatGPT, Gemini, Meta) are checked with their official app
//! in the background; an API account counts as signed in while its key is saved (a local server needs none).
use crate::core::config::{fallback_account, Config, Profile};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Posted to the main and Settings windows when a check finishes, so they redraw.
pub const WM_SIGNINS: u32 = WM_APP + 40;
const LOGINS: [&str; 4] = ["codex", "claude", "gemini", "meta"];
/// A check older than this is run again when LitePilot opens.
const STALE: Duration = Duration::from_secs(300);

static KNOWN: Mutex<Option<(HashMap<&'static str, bool>, Option<Instant>)>> = Mutex::new(None);
static CHECKING: AtomicBool = AtomicBool::new(false);

fn with<R>(f: impl FnOnce(&mut HashMap<&'static str, bool>, &mut Option<Instant>) -> R) -> R {
    let mut g = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let (m, t) = g.get_or_insert_with(|| (HashMap::new(), None));
    f(m, t)
}

/// Last known sign-in of a login kind; None before the first check.
pub fn status(kind: &str) -> Option<bool> { with(|m, _| m.get(kind).copied()) }

/// Records a sign-in the Settings page just saw (signing in, out, or checking one account).
pub fn set(kind: &str, on: bool) {
    if let Some(k) = LOGINS.iter().find(|k| **k == kind) { with(|m, _| { m.insert(k, on); }); }
}

fn keyless(url: &str) -> bool {
    let auth = url.split("://").nth(1).unwrap_or(url).split('/').next().unwrap_or("");
    let host = if auth.starts_with('[') { auth.split(']').next().map_or("", |h| &h[1..]) } else { auth.split(':').next().unwrap_or("") };
    matches!(host.to_ascii_lowercase().as_str(), "localhost" | "127.0.0.1" | "::1")
}

/// True when the account can be used for chats, so it belongs in the account lists.
pub fn usable(p: &Profile) -> bool {
    if !p.is_login() { return keyless(&p.base_url) || !super::secrets::get(&p.id).is_empty(); }
    match status(&p.kind) {
        Some(on) => on,
        // Not checked yet (the first seconds after start): only an installed app can be signed in.
        None => super::cli::find(&p.kind).is_some(),
    }
}

/// After `kind` signs out: if chats were using it, move them to a signed-in account. True when it moved.
pub fn leave_if_active(cfg: &mut Config, id: &str) -> bool {
    if cfg.active != id { return false; }
    cfg.active = fallback_account(&cfg.profiles, id, usable);
    true
}

/// Checks every login in the background (each in parallel), then posts WM_SIGNINS to the windows given.
/// `force` checks even when the last check is recent.
pub fn refresh(notify: &[isize], force: bool) {
    if !force && with(|_, t| t.is_some_and(|t| t.elapsed() < STALE)) { return; }
    if CHECKING.swap(true, Ordering::SeqCst) { return; }
    let notify = notify.to_vec();
    std::thread::spawn(move || {
        let got: Vec<(&'static str, bool)> = std::thread::scope(|s| {
            let hs: Vec<_> = LOGINS.iter().map(|k| s.spawn(move || (*k, super::cli::is_signed_in(k)))).collect();
            hs.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        with(|m, t| { for (k, on) in got { m.insert(k, on); } *t = Some(Instant::now()); });
        CHECKING.store(false, Ordering::SeqCst);
        for h in notify { if h != 0 { unsafe { PostMessageW(h as _, WM_SIGNINS, 0, 0); } } }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn local_servers_need_no_key() {
        assert!(super::keyless("http://localhost:11434/v1"));
        assert!(super::keyless("http://127.0.0.1:8080/v1"));
        assert!(super::keyless("http://[::1]:11434/v1"));
        assert!(!super::keyless("https://api.deepseek.com/v1"));
        assert!(!super::keyless("https://localhost.evil.com/v1"));
        assert!(!super::keyless(""));
    }
}
