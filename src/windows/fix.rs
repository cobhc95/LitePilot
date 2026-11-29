//! Running the fixes an assistant proposes (see core::fix): the Run / Skip links in a reply, the confirmation, and the
//! command itself, run hidden as the user (never as administrator) with a time limit. What it printed is sent back to
//! the assistant as the next message.
use crate::core::fix::{self, Fix};
use std::cell::RefCell;
use std::io::Read;
use std::time::{Duration, Instant};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const PREFIX: &str = "https://litepilot.invalid/fix/";
/// Posted to the main window when a fix finishes; lParam is a boxed (id, exit code, output).
pub const WM_FIX_DONE: u32 = WM_APP + 41;
const LIMIT: Duration = Duration::from_secs(120);
const OUTPUT_CAP: usize = 3000;

#[derive(Clone, Copy, PartialEq)]
enum State { Waiting, Running, Ran, Skipped }

struct Entry { id: u64, n: usize, fix: Fix, state: State }

thread_local! { static FIXES: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) }; }

/// Ids that stay unique across restarts, so an old reply's link never runs a newer fix.
fn new_id() -> u64 {
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let last = FIXES.with_borrow(|f| f.last().map_or(0, |e| e.id));
    (ms * 10).max(last + 1)
}

/// The number the next fix in this chat gets: one past any "Run fix N" already in it, so every link label in a
/// chat is different (a click is matched to its address by its label).
pub fn next_number(chat: &[crate::core::Msg]) -> usize {
    chat.iter().flat_map(|m| m.text.match_indices("**Proposed fix ").map(move |(i, p)| &m.text[i + p.len()..]))
        .filter_map(|s| s.split(|c: char| !c.is_ascii_digit()).next()?.parse::<usize>().ok()).max().unwrap_or(0) + 1
}

/// Takes the fix lines out of a finished reply and puts a card with Run / Skip links in their place, numbered from `first`.
pub fn take_from_reply(text: &str, first: usize) -> String {
    let (mut kept, fixes) = fix::split(text);
    for (i, f) in fixes.into_iter().enumerate() {
        let id = new_id();
        let n = first + i;
        kept += &fix::card(n, &f, &format!("{PREFIX}run/{id}"), &format!("{PREFIX}skip/{id}"));
        FIXES.with_borrow_mut(|v| v.push(Entry { id, n, fix: f, state: State::Waiting }));
    }
    kept
}

pub fn is_fix_link(url: &str) -> bool { url.contains(PREFIX) }

fn elevated() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut t: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut t) == 0 { return true; } // can't tell: treat as elevated
        let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut n = 0u32;
        let ok = GetTokenInformation(t, TokenElevation, &mut e as *mut _ as *mut _, std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut n) != 0;
        CloseHandle(t);
        !ok || e.TokenIsElevated != 0
    }
}

/// A click on a Run or Skip link. Returns a note for the chat, if any.
pub fn on_link(owner: windows_sys::Win32::Foundation::HWND, url: &str) -> Option<String> {
    let rest = url.split(PREFIX).nth(1)?;
    let (action, id) = rest.split_once('/')?;
    let id: u64 = id.trim_end_matches(|c: char| !c.is_ascii_digit()).parse().ok()?;
    let Some((n, f, state)) = FIXES.with_borrow(|v| v.iter().find(|e| e.id == id).map(|e| (e.n, e.fix.clone(), e.state))) else {
        return Some("That fix is no longer available (LitePilot was restarted). Ask again for a fresh one.".into());
    };
    let set = |s: State| FIXES.with_borrow_mut(|v| if let Some(e) = v.iter_mut().find(|e| e.id == id) { e.state = s; });
    match (action, state) {
        (_, State::Running) => Some(format!("Fix {n} is still running.")),
        (_, State::Ran) => Some(format!("Fix {n} already ran.")),
        (_, State::Skipped) => Some(format!("Fix {n} was skipped. Ask again if you want it.")),
        ("skip", _) => { set(State::Skipped); Some(format!("Skipped fix {n}. Nothing was run.")) }
        ("run", _) => {
            // Checked again here: the card may come from an older version, and the link could be typed by hand.
            if let Err(e) = fix::check(&f.command) { return Some(format!("LitePilot won't run fix {n}: {e}.")); }
            if elevated() { return Some("LitePilot is running as administrator, so it won't run fixes. Start it normally and ask again.".into()); }
            let what = if f.what.is_empty() { String::new() } else { format!("{}\n\n", f.what) };
            let text = format!("Run this command on your PC, as you (not as administrator)?\n\n{what}{}", f.command);
            let r = unsafe { MessageBoxW(owner, super::util::w(&text).as_ptr(), super::util::w(&format!("LitePilot: run fix {n}?")).as_ptr(), MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2) };
            if r != IDOK { return Some(format!("Fix {n} was not run.")); }
            set(State::Running);
            let hv = owner as usize;
            std::thread::spawn(move || {
                let (code, out) = run(&f.command);
                unsafe { PostMessageW(hv as _, WM_FIX_DONE, 0, Box::into_raw(Box::new((id, code, out))) as isize); }
            });
            Some(format!("Running fix {n}\u{2026}"))
        }
        _ => None,
    }
}

/// After WM_FIX_DONE: marks it done and returns the message for the assistant.
pub fn finished(id: u64, code: Option<i32>, out: &str) -> Option<String> {
    FIXES.with_borrow_mut(|v| {
        let e = v.iter_mut().find(|e| e.id == id)?;
        e.state = State::Ran;
        Some(fix::result_message(e.n, &e.fix, code, out))
    })
}

/// Runs one command in a hidden PowerShell as the current user. (exit code, output); no code when it timed out.
fn run(cmd: &str) -> (Option<i32>, String) {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    let child = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &format!("$ProgressPreference='SilentlyContinue'; {cmd} 2>&1 | Out-String -Width 160")])
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn();
    let mut child = match child { Ok(c) => c, Err(e) => return (Some(-1), format!("Couldn't start PowerShell: {e}")) };
    let (mut so, mut se) = (child.stdout.take(), child.stderr.take());
    let ro = std::thread::spawn(move || { let mut b = Vec::new(); if let Some(s) = so.as_mut() { let _ = s.read_to_end(&mut b); } b });
    let re = std::thread::spawn(move || { let mut b = Vec::new(); if let Some(s) = se.as_mut() { let _ = s.read_to_end(&mut b); } b });
    let t0 = Instant::now();
    let code = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s.code(),
            Ok(None) if t0.elapsed() < LIMIT => std::thread::sleep(Duration::from_millis(100)),
            _ => { let _ = child.kill(); let _ = child.wait(); break None; }
        }
    };
    let mut out = String::from_utf8_lossy(&ro.join().unwrap_or_default()).into_owned();
    out += &String::from_utf8_lossy(&re.join().unwrap_or_default());
    let out = crate::core::diag::redact(out.trim());
    let out = if out.chars().count() > OUTPUT_CAP { format!("{}\n(cut: {} more characters)", out.chars().take(OUTPUT_CAP).collect::<String>(), out.chars().count() - OUTPUT_CAP) } else { out };
    (code, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn runs_a_harmless_command_and_captures_output() {
        let (code, out) = run("Write-Output 'lp-fix-ok'; [Environment]::UserName");
        assert_eq!(code, Some(0));
        assert!(out.contains("lp-fix-ok"), "{out}");
    }
    #[test]
    fn reply_gets_cards_and_links_map_back() {
        let t = take_from_reply("Try this.\n[[fix: Clear-DnsClientCache || clears the DNS cache]]", 4);
        assert!(t.contains("**Proposed fix 4**"));
        assert_eq!(next_number(&[crate::core::Msg::new("assistant", t.clone())]), 5);
        assert_eq!(next_number(&[]), 1);
        assert!(t.starts_with("Try this.") && t.contains("Proposed fix") && t.contains("Clear-DnsClientCache") && !t.contains("[[fix"));
        let skip = t.split("](").find(|s| s.contains("/skip/")).unwrap().split(')').next().unwrap().to_string();
        assert!(is_fix_link(&skip));
        assert!(on_link(std::ptr::null_mut(), &skip).unwrap().starts_with("Skipped"));
        assert!(on_link(std::ptr::null_mut(), &skip).unwrap().contains("was skipped"));
        assert!(on_link(std::ptr::null_mut(), "https://litepilot.invalid/fix/run/1").unwrap().contains("no longer available"));
    }
}
