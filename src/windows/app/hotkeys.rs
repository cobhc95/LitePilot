//! Global hotkeys, the Copilot-key fallback hook, and the keys handled inside the popup.
use super::*;

pub(super) fn parse_hotkey(s: &str) -> Option<(u32, u32)> {
    let (mut mods, mut key) = (MOD_NOREPEAT, None);
    for p in s.split('+').map(|x| x.trim().to_ascii_uppercase()) {
        match p.as_str() {
            "ALT" => mods |= MOD_ALT,
            "CTRL" | "CONTROL" => mods |= MOD_CONTROL,
            "SHIFT" => mods |= MOD_SHIFT,
            "WIN" => mods |= MOD_WIN,
            "SPACE" => key = Some(VK_SPACE as u32),
            x if x.len() == 1 && x.as_bytes()[0].is_ascii_alphanumeric() => key = Some(x.as_bytes()[0] as u32),
            x if x.starts_with('F') => {
                let n: u32 = x[1..].parse().ok()?;
                if !(1..=24).contains(&n) { return None; }
                key = Some(VK_F1 as u32 + n - 1);
            }
            _ => return None,
        }
    }
    (mods != MOD_NOREPEAT).then_some(())?;
    Some((mods, key?))
}

// The Copilot key hook. It runs on a thread of its own that does nothing else, so a busy window never makes
// Windows time it out (which drops keys, and on Windows 7 and later silently removes the hook).
// What it does with each key is decided in core::copilot_key.
use crate::core::copilot_key::{CopilotKeys, Verdict};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32};

/// Marks keys LitePilot sends itself, so the hook lets them through.
const OURS: usize = 0x4C50;
/// An unassigned key: pressing it while Win is down tells Windows Win was used in a shortcut, so no Start.
const MASK_VK: u16 = 0xE8;
/// How often the hook is put in place again, in case Windows removed it (after sleep, or a stall).
const REHOOK_MS: u32 = 30_000;

static KEYS: std::sync::Mutex<CopilotKeys> = std::sync::Mutex::new(CopilotKeys::new());
static HANDLE: AtomicBool = AtomicBool::new(false);
static TARGET: AtomicIsize = AtomicIsize::new(0);
static THREAD: AtomicU32 = AtomicU32::new(0);

unsafe fn send_keys(keys: &[(u16, u16, bool, bool)]) -> u32 {
    let seq: Vec<INPUT> = keys.iter().map(|&(vk, scan, up, ext)| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT {
        wVk: vk, wScan: scan, dwFlags: if up { KEYEVENTF_KEYUP } else { 0 } | if ext { KEYEVENTF_EXTENDEDKEY } else { 0 }, time: 0, dwExtraInfo: OURS } } }).collect();
    SendInput(seq.len() as u32, seq.as_ptr(), std::mem::size_of::<INPUT>() as i32)
}

pub(super) unsafe extern "system" fn copilot_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 {
        let k = &*(lp as *const KBDLLHOOKSTRUCT);
        let up = wp as u32 == WM_KEYUP || wp as u32 == WM_SYSKEYUP;
        let held = |v: VIRTUAL_KEY| GetAsyncKeyState(v as i32) < 0;
        let f23 = k.vkCode == VK_F23 as u32;
        let (aw, ash) = if f23 && !up { (held(VK_LWIN) || held(VK_RWIN), held(VK_SHIFT)) } else { (false, false) };
        let v = KEYS.lock().unwrap_or_else(|e| e.into_inner()).on_key(k.vkCode, up, k.dwExtraInfo == OURS, aw, ash, HANDLE.load(Ordering::SeqCst));
        match v {
            Verdict::Pass => {}
            Verdict::Swallow => return 1,
            Verdict::Toggle => {
                PostMessageW(TARGET.load(Ordering::SeqCst) as HWND, WM_TOGGLE, 0, 0);
                send_keys(&[(MASK_VK, 0, false, false), (MASK_VK, 0, true, false)]);
                return 1;
            }
            Verdict::ReleaseWin(vk) => {
                // Mask key, then the Win release itself, in that order. Only drop the real release once the
                // replacement is on its way: a Win key stuck down is worse than Start opening.
                if send_keys(&[(MASK_VK, 0, false, false), (MASK_VK, 0, true, false), (vk as u16, k.scanCode as u16, true, true)]) == 3 { return 1; }
            }
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, wp, lp)
}

/// Starts, updates or stops the hook. `Some(true)`: the hook opens LitePilot (Windows owns the shortcut).
/// `Some(false)`: a registered hotkey opens it and the hook only keeps Start shut. `None`: no hook.
/// Returns whether the hook is in place.
pub(super) fn copilot_hook(mode: Option<bool>) -> bool {
    let Some(handle) = mode else {
        let t = THREAD.swap(0, Ordering::SeqCst);
        if t != 0 { unsafe { PostThreadMessageW(t, WM_QUIT, 0, 0); } }
        return false;
    };
    HANDLE.store(handle, Ordering::SeqCst);
    TARGET.store(app().hwnd as isize, Ordering::SeqCst);
    if THREAD.load(Ordering::SeqCst) != 0 { return true; }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || unsafe {
        let install = || SetWindowsHookExW(WH_KEYBOARD_LL, Some(copilot_proc), GetModuleHandleW(std::ptr::null()), 0);
        let mut h = install();
        let _ = tx.send((!h.is_null(), GetCurrentThreadId()));
        if h.is_null() { return; }
        SetTimer(std::ptr::null_mut(), 0, REHOOK_MS, None);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            if msg.message == WM_TIMER {
                // New hook first, then the old one off, so no key slips past in between.
                let n = install();
                if !n.is_null() { UnhookWindowsHookEx(h); h = n; }
            }
        }
        UnhookWindowsHookEx(h);
    });
    match rx.recv() {
        Ok((true, tid)) => { THREAD.store(tid, Ordering::SeqCst); true }
        _ => false,
    }
}

pub fn apply_hotkeys() {
    let a = app();
    let mut warn = vec![];
    unsafe {
        UnregisterHotKey(a.hwnd, 1);
        UnregisterHotKey(a.hwnd, 2);
        UnregisterHotKey(a.hwnd, 3);
        match parse_hotkey(&a.cfg.hotkey) {
            Some((m, k)) if RegisterHotKey(a.hwnd, 1, m, k) != 0 => {}
            Some(_) => warn.push(format!("{} is already in use by another app.", a.cfg.hotkey)),
            None => warn.push(format!("\"{}\" isn't a valid shortcut. Try Alt+Space or Ctrl+Shift+K.", a.cfg.hotkey)),
        }
        // The Copilot key normally arrives as Win+Shift+F23. When the shortcut registers, the hook only keeps
        // Start from opening on the Win release; when Windows owns it, the hook (if allowed) opens LitePilot too.
        let registered = a.cfg.copilot_key && RegisterHotKey(a.hwnd, 2, MOD_WIN | MOD_SHIFT | MOD_NOREPEAT, VK_F23 as u32) != 0;
        let mode = if !a.cfg.copilot_key { None } else if registered { Some(false) } else if a.cfg.copilot_hook_fallback { Some(true) } else { None };
        let hooked = copilot_hook(mode);
        if a.cfg.copilot_key && !registered && !hooked {
            warn.push("Windows or another app owns the Copilot key. In Windows Settings > Personalization > Text input > Customize Copilot key on keyboard, try Search or Custom; availability varies and Windows may still reserve the key.".into());
        }
    }
    a.hotkey_warning = warn.join(" ");
}

/// The name keys.rs uses for a virtual key, if it is one that can be bound.
pub fn key_name(vk: u16) -> Option<String> {
    Some(match vk {
        0x30..=0x39 | 0x41..=0x5A => (vk as u8 as char).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        VK_OEM_COMMA => ",".into(), VK_OEM_PERIOD => ".".into(), VK_OEM_4 => "[".into(), VK_OEM_6 => "]".into(),
        VK_OEM_2 => "/".into(), VK_OEM_1 => ";".into(), VK_OEM_MINUS => "-".into(), VK_OEM_PLUS => "=".into(),
        VK_UP => "Up".into(), VK_DOWN => "Down".into(), VK_LEFT => "Left".into(), VK_RIGHT => "Right".into(),
        VK_PRIOR => "PageUp".into(), VK_NEXT => "PageDown".into(), VK_HOME => "Home".into(), VK_END => "End".into(),
        VK_SPACE => "Space".into(), VK_RETURN => "Enter".into(), VK_TAB => "Tab".into(), VK_DELETE => "Delete".into(),
        _ => return None,
    })
}

pub fn run_action(id: &str) {
    let a = app();
    unsafe {
        match id {
            "new_chat" | "new_chat_2" => { close_views(); let p = history::new_chat_path(&a.data.join("chats")); open_chat(p); SetFocus(a.input); }
            "focus_input" => { close_views(); SetFocus(a.input); }
            "focus_chat" => { close_views(); SetFocus(a.view); }
            "history" => { if history_view::is_open() { close_views(); SetFocus(a.input); } else { history_view::open(); } }
            "attach_file" => { close_views(); SetFocus(a.input); attach_win::pick(); }
            "stop" => stop(),
            "scroll_up" => { SendMessageW(a.view, WM_VSCROLL, SB_PAGEUP as usize, 0); }
            "scroll_down" => { SendMessageW(a.view, WM_VSCROLL, SB_PAGEDOWN as usize, 0); }
            "line_up" => { SendMessageW(a.view, WM_VSCROLL, SB_LINEUP as usize, 0); }
            "line_down" => { SendMessageW(a.view, WM_VSCROLL, SB_LINEDOWN as usize, 0); }
            "open_picture" => { images::key_open(a.view, pic_colors(a)); }
            "pictures_prev" => { images::key_page(a.view, false); }
            "pictures_next" => { images::key_page(a.view, true); }
            "older_chat" => step_history(-1),
            "newer_chat" => step_history(1),
            "model_menu" => chip_menu::toggle(),
            "tile_menu" => tile_menu::toggle(),
            "next_model" => cycle_model(),
            "next_effort" => cycle_effort(),
            "next_account" => next_profile(),
            "dictate" => if a.cfg.dictation { dictate() },
            "copy_code" => copy_last_block(),
            "copy_reply" => copy_last_reply(),
            "copy_chat" => copy_chat(),
            "on_top" => toggle_on_top(),
            "taskbar" => { toggle_taskbar(); if tile_menu::is_open() { tile_menu::redraw(); } }
            "settings" => settings::open(),
            "chat_memory" => settings::open_chat_memory(),
            "memory_undo" => memory_undo(),
            "help" => { if actions_view::is_open() { close_views(); SetFocus(a.input); } else { actions_view::open(); } }
            _ => {}
        }
    }
}

/// The user's bound shortcuts only (no fixed keys), for views that have their own key handling.
pub fn hotkey(vk: u16) -> bool {
    let st = |k: VIRTUAL_KEY| unsafe { GetKeyState(k as i32) } < 0;
    let a = app();
    let Some(name) = key_name(vk) else { return false };
    let pressed = keys::Combo { ctrl: st(VK_CONTROL) && !st(VK_RMENU), shift: st(VK_SHIFT), alt: st(VK_MENU), key: name };
    match keys::resolve(&a.cfg.keys).into_iter().find(|(_, c)| *c == pressed) {
        Some((id, _)) => { run_action(id); true }
        None => false,
    }
}

/// Shared keys for the input and transcript. Returns true when handled.
pub(super) fn on_key(vk: u16) -> bool {
    let st = |k: VIRTUAL_KEY| unsafe { GetKeyState(k as i32) } < 0;
    // Right Alt is AltGr on many layouts, and Windows then also reports a Ctrl: count it as Alt alone.
    let (ctrl, shift, alt) = (st(VK_CONTROL) && !st(VK_RMENU), st(VK_SHIFT), st(VK_MENU));
    let a = app();
    if let Some(name) = key_name(vk) {
        let pressed = keys::Combo { ctrl, shift, alt, key: name };
        if let Some((id, _)) = keys::resolve(&a.cfg.keys).into_iter().find(|(_, c)| *c == pressed) {
            run_action(id);
            return true;
        }
    }
    // Chat zoom: Ctrl+= (or Ctrl++, Ctrl+numpad +) zooms in, Ctrl+- out, Ctrl+0 back to 100%.
    if ctrl && !alt {
        let z = a.cfg.chat_zoom;
        match vk {
            0xBB | 0x6B => { set_chat_zoom(z + 10); return true; }
            0xBD | 0x6D => { set_chat_zoom(z.saturating_sub(10)); return true; }
            0x30 | 0x60 => { set_chat_zoom(100); return true; }
            _ => {}
        }
    }
    match vk {
        VK_ESCAPE => { if !super::dictate::cancel() { hide() } } // a reply keeps being written while hidden; the send button (or the Stop key) stops it
        VK_TAB if !ctrl && !alt => unsafe {
            if GetFocus() == a.input { focus_chat_at_question(a.view); } else { SetFocus(a.input); }
        },
        _ => return false,
    }
    true
}
