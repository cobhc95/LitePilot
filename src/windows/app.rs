//! Tray process, hotkeys, popup window. Idle means blocked in GetMessage: no timers, no polling.
use super::util::*;
use super::{actions_view, attach_win, bubbles, chip_menu, cli, code, history_view, http, images, key_badges, memory_store, rtf, secrets, settings, thumbs, tile_menu};
use crate::core::{config::*, history, keys, memory, need, protocol::*, Msg};
use std::cell::Cell;

mod context;
mod dictate;
mod hotkeys;
mod input;
mod paint;
mod richedit;
mod scroll;
mod wndproc;
pub use hotkeys::{apply_hotkeys, hotkey, key_name, run_action};
pub use input::hook_button;
pub use paint::draw_logo;
use {hotkeys::*, input::*, paint::*, richedit::*, scroll::*, wndproc::*};

thread_local! { static ATE_KEY: Cell<bool> = const { Cell::new(false) }; }
use std::path::PathBuf;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::Arc;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::Controls::{InitCommonControlsEx, SetWindowTheme, DRAWITEMSTRUCT, EM_REPLACESEL, INITCOMMONCONTROLSEX, NMHDR, ODS_SELECTED, TTTOOLINFOW};
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const WM_EVENT: u32 = WM_APP + 1;
pub const WM_TOGGLE: u32 = WM_APP + 2;
const WM_TRAY: u32 = WM_APP + 4;
const CLASS: &str = "LitePilotMain";
const ID_SETTINGS: usize = 10;
const ID_PROFILE: usize = 11;
const ID_SEND: usize = 12;
const ID_PIN: usize = 13;
const ID_HISTORY: usize = 14;
const ID_NEW: usize = 15;
const ID_MIC: usize = 16;
const WM_QUIT_APP: u32 = WM_APP + 5;
const ID_RENDER: usize = 1;
const ID_COPIED: usize = 2;
const ID_BLINK: usize = 3;
const ID_UPDATE: usize = 4;
const ID_RESIZED: usize = 5;
const ID_ZOOMED: usize = 6;
/// Shortly after LitePilot closes: puts back a window that closing it minimised (see `hide`).
const ID_CLOSE_CHECK: usize = 7;
/// Redraws the model chip while a local model loads (its bar fills).
pub(crate) const ID_LOADBAR: usize = 8;

thread_local! {
    /// The other windows on screen just before LitePilot closed.
    static ON_SCREEN: std::cell::RefCell<Vec<HWND>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// True for a window Windows reports as visible but doesn't show: a suspended app (Settings, Store), or one on
/// another virtual desktop. Handing focus to one of those disturbs the windows actually on screen.
unsafe fn cloaked(h: HWND) -> bool {
    use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    let mut v = 0u32;
    DwmGetWindowAttribute(h, DWMWA_CLOAKED as u32, &mut v as *mut u32 as _, 4) == 0 && v != 0
}

/// The other programs' windows on screen now (shown, not minimised, not cloaked).
unsafe fn windows_on_screen() -> Vec<HWND> {
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> i32 {
        let v = &mut *(l as *mut Vec<HWND>);
        if returnable(h) && !cloaked(h) && GetWindow(h, GW_OWNER).is_null() { v.push(h); }
        1
    }
    let mut v: Vec<HWND> = Vec::new();
    EnumWindows(Some(each), &mut v as *mut _ as LPARAM);
    v
}

/// After LitePilot closed: a window that was on screen and is minimised now was disturbed by the close (Windows,
/// or an app that minimises itself when focus moves), so it is put back without taking focus, and noted (which app)
/// in close-check.log, to find the cause. More than two at once is something else (Win+D, say) and is left alone.
fn restore_disturbed() {
    let was = ON_SCREEN.with_borrow_mut(std::mem::take);
    let hit: Vec<HWND> = was.into_iter().filter(|h| unsafe { IsWindow(*h) != 0 && IsIconic(*h) != 0 }).collect();
    if hit.is_empty() || hit.len() > 2 { return; }
    let mut log = String::new();
    for h in hit {
        unsafe { ShowWindow(h, SW_SHOWNOACTIVATE); }
        let mut cls = [0u16; 64];
        let n = unsafe { GetClassNameW(h, cls.as_mut_ptr(), cls.len() as i32) }.max(0) as usize;
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, &mut pid); }
        let exe = std::process::Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"]).output().ok()
            .and_then(|o| String::from_utf8_lossy(&o.stdout).split(',').next().map(|s| s.trim_matches('"').to_string())).unwrap_or_default();
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        log += &format!("{secs} restored {exe} ({})\n", String::from_utf16_lossy(&cls[..n]));
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(app().data.join("close-check.log")) { let _ = f.write_all(log.as_bytes()); }
}

/// Windows calls this whenever another program's window becomes the active one. LitePilot remembers it, so
/// closing LitePilot goes back to the window you used last. Remembering only the window it was opened from put
/// that older window back in front, covering the one you had moved to since (it looked as if it had been minimised).
unsafe extern "system" fn foreground_changed(_: windows_sys::Win32::UI::Accessibility::HWINEVENTHOOK, _: u32, h: HWND, object: i32, _: i32, _: u32, _: u32) {
    if object != 0 { return; } // OBJID_WINDOW: the window itself
    if returnable(h) && !cloaked(h) && GetWindow(h, GW_OWNER).is_null() && GetWindowLongPtrW(h, GWL_EXSTYLE) & WS_EX_TOOLWINDOW as isize == 0 { app().prev = h; }
}

/// Starts following which window is active (see `foreground_changed`). Runs on this thread's message loop.
fn follow_foreground() {
    use windows_sys::Win32::UI::Accessibility::SetWinEventHook;
    unsafe { SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, std::ptr::null_mut(), Some(foreground_changed), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS); }
}

/// Runs the update tick soon from the message loop, never from inside another window's handler.
pub fn update_tick_soon() { unsafe { PostMessageW(app().hwnd, WM_TIMER, ID_UPDATE, 0); } }
thread_local! { static CARET_HIDDEN: Cell<bool> = const { Cell::new(false) }; }
const WM_MOUSELEAVE_: u32 = 0x2A3;
const CMD_OPEN: usize = 100;
const CMD_SETTINGS: usize = 101;
const CMD_QUIT: usize = 102;

#[derive(Default)]
struct Cancel { http: http::HttpCancel, stopped: std::sync::atomic::AtomicBool }
impl Cancel {
    fn cancel(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.http.cancel();
        cli::stop();
    }
    fn stopped(&self) -> bool { self.stopped.load(Ordering::SeqCst) }
}

pub struct App {
    pub hwnd: HWND,
    header: HWND, view: HWND, input: HWND, btn: HWND, send_btn: HWND, pin_btn: HWND, history_btn: HWND, new_btn: HWND, mic_btn: HWND, tip: HWND, pub hot: HWND, spin: u32, small_font: HFONT, t0: Option<std::time::Instant>, first_tok: Option<std::time::Instant>, out_chars: usize, tally: crate::core::usage::Tally, in_chars: usize, card_tw: usize, tried: Vec<String>, input_lines: u32,
    /// The memory list before the last remember or forget, for the undo shortcut.
    mem_undo: Option<Vec<String>>,
    old_btn: isize,
    code_mark: usize,
    pill: RECT,
    pub field_brush: HBRUSH,
    icon_font: HFONT,
    pub settings: HWND,
    pub cfg: Config,
    pub data: PathBuf,
    msgs: Vec<Msg>,
    chat: PathBuf,
    loaded: bool,
    gen: u64,
    pub(super) streaming: bool,
    dirty: bool,
    stream_start: i32,
    /// Start of the latest question in the chat text, and whether the view is still holding it at the top
    /// (cleared as soon as the user scrolls).
    user_start: i32,
    /// End of the latest question's text: where the caret goes when Tab moves focus into the chat.
    user_end: i32,
    pin_user: bool,
    /// What the model has been doing while the reply is empty: each step and when it started.
    steps: Vec<(String, std::time::Instant)>,
    cancel: Option<Arc<Cancel>>,
    pub theme: rtf::Theme,
    visible: bool,
    prev: HWND,
    old_input: isize,
    old_view: isize,
    pub bg_brush: HBRUSH,
    font: HFONT,
    pub hotkey_warning: String,
}

impl App {
    pub fn view_hwnd(&self) -> HWND { self.view }
    pub fn font(&self) -> HFONT { self.font }
    pub fn small_font(&self) -> HFONT { self.small_font }
    pub fn icon_font(&self) -> HFONT { self.icon_font }
    pub fn header_hwnd(&self) -> HWND { self.header }
    pub fn input_hwnd(&self) -> HWND { self.input }
    pub fn btn_hwnd(&self) -> HWND { self.btn }
}

pub fn pill_top() -> i32 { app().pill.top }
pub fn pill_rect() -> RECT { app().pill }

/// The picture viewer covers the window, so the chat's controls step aside while it is open.
pub fn viewer_mode(on: bool) {
    let a = app();
    let sw = if on { SW_HIDE } else { SW_SHOW };
    unsafe {
        for c in [a.view, a.input, a.send_btn, a.btn, a.header] { ShowWindow(c, sw); }
        if a.cfg.dictation { ShowWindow(a.mic_btn, sw); }
        InvalidateRect(a.hwnd, std::ptr::null(), 1);
    }
}

fn pic_colors(a: &App) -> images::Colors {
    images::Colors { bg: a.theme.bg, tile: a.theme.code, text: a.theme.text }
}

/// Colors Windows' title bar to match the theme (Windows 11; older versions keep their own).
unsafe fn title_colors(h: HWND, t: &rtf::Theme) {
    let dark: i32 = (t.bg < 0x808080) as i32;
    DwmSetWindowAttribute(h, 20, &dark as *const _ as _, 4); // dark mode for the buttons
    DwmSetWindowAttribute(h, 35, &t.bg as *const _ as _, 4); // caption color
    DwmSetWindowAttribute(h, 36, &t.muted as *const _ as _, 4); // caption text
    let border: u32 = if dark == 1 { 0x60554A } else { 0xD6CFC8 };
    DwmSetWindowAttribute(h, 34, &border as *const _ as _, 4);
}

/// The feather icon built into the exe (resource 1), at the tray's small size or the normal size.
pub fn app_icon(small: bool) -> HICON {
    unsafe {
        let inst = GetModuleHandleW(std::ptr::null());
        let (cx, cy) = if small { (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON)) } else { (GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON)) };
        let h = LoadImageW(inst, 1 as _, IMAGE_ICON, cx, cy, LR_DEFAULTCOLOR) as HICON;
        if h.is_null() { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) } else { h }
    }
}

/// Tells the renderer how wide cards and tables may be: the chat's width less its scroll bar.
/// Returns true when that changed, so the caller can re-render.
fn set_card_width() -> bool {
    let a = app();
    unsafe {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(a.view, &mut rc);
        let dpi = GetDpiForWindow(a.view).max(96) as usize;
        // The chat zooms its layout, so cards are sized in unzoomed twips to still fill the window exactly.
        let tw = (rc.right.max(0) as usize).saturating_sub((24 + RIGHT_PAD as usize) * dpi / 96) * 1440 / dpi;
        rtf::set_table_scroll(!a.cfg.wrap_tables);
        // The sideways scroll bar exists only when tables keep their width.
        let style = GetWindowLongW(a.view, GWL_STYLE) as u32;
        let want = if a.cfg.wrap_tables { style & !WS_HSCROLL } else { style | WS_HSCROLL };
        if want != style {
            SetWindowLongW(a.view, GWL_STYLE, want as i32);
            SetWindowPos(a.view, std::ptr::null_mut(), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);
        }
        let changed = tw / 200 != a.card_tw / 200;
        if changed { a.card_tw = tw; rtf::set_width(tw); }
        changed
    }
}

pub fn rerender() { let a = app(); a.card_tw = 0; set_card_width(); if a.visible { render_keep(); } }

/// Chat zoom in percent, 50 to 300. RichEdit scales the text, headings, code and bubbles together and wraps
/// them to the window; cards and tables are re-sized so they still fit (see set_card_width).
pub fn set_chat_zoom(pct: u32) {
    let a = app();
    let pct = pct.clamp(50, 300);
    if pct == a.cfg.chat_zoom { return; }
    a.cfg.chat_zoom = pct;
    // The heavy part (laying the whole chat out again and saving the setting) waits until the wheel or key stops,
    // so a run of zoom steps costs one pass and the window never stalls long enough for Windows to show its busy pointer.
    unsafe { SetTimer(a.hwnd, ID_ZOOMED, 90, None); }
}

/// Lays the chat out again (after a zoom or a resize) and keeps the reader's place: the text in the middle of the
/// view stays where it was on screen, and a chat scrolled to its end stays at its end.
pub fn rerender_keeping_place() {
    let a = app();
    if !a.visible { rerender(); return; }
    unsafe {
        let (pos, _, page) = scroll_range(a.view);
        let at_end = pos >= max_scroll(a.view) - 2;
        let d = GetDpiForWindow(a.view).max(96) as i32 / 96;
        let mut pt = POINT { x: 12 * d, y: page / 2 };
        let cp = SendMessageW(a.view, 0xD7, 0, &mut pt as *mut POINT as isize) as i32; // EM_CHARFROMPOS
        let y_before = bubbles::char_pos(a.view, cp).y;
        rerender();
        if at_end { scroll_bottom(a.view); return; }
        let (pos, _, _) = scroll_range(a.view);
        let y_after = bubbles::char_pos(a.view, cp).y;
        set_pos(a.view, pos + y_after - y_before);
        InvalidateRect(a.view, std::ptr::null(), 0);
    }
}

/// Runs once the zoom has settled.
fn apply_zoom() {
    let a = app();
    rerender_keeping_place();
    unsafe { InvalidateRect(a.view, std::ptr::null(), 1); }
    save_config();
}

pub fn relayout() { if app().visible { place_children(); } }

/// The mic button and its shortcut: built-in dictation (see app::dictate).
fn dictate() { dictate::toggle(); }

/// The Send button's tooltip: Stop, with its keys, while a reply is loading.
fn send_tip(a: &App, stopping: bool) {
    if a.tip.is_null() || a.send_btn.is_null() { return; }
    let k = keys::resolve(&a.cfg.keys).into_iter().find(|x| x.0 == "stop").map_or("unbound".to_string(), |x| keys::format(&x.1));
    let text = w(&if stopping { format!("Stop the reply (Esc or {k})") } else { "Send (Enter)".to_string() });
    unsafe {
        let t = tip_info(a, a.send_btn, &text);
        SendMessageW(a.tip, 0x439, 0, &t as *const _ as isize); // TTM_UPDATETIPTEXTW
    }
}

fn view_open() -> bool { history_view::is_open() || actions_view::is_open() }

pub fn close_views() { history_view::close(); actions_view::close(); }

/// Swaps between the chat and the Previous chats view.
pub fn set_chat_visible(on: bool) { set_chat_visible_as(on, "\u{2190}  Previous chats"); }

/// Same, with the header text to show while the chat is hidden.
pub fn set_chat_visible_as(on: bool, title: &str) {
    let a = app();
    let sw = if on { SW_SHOW } else { SW_HIDE };
    unsafe {
        for c in [a.view, a.input, a.send_btn] { ShowWindow(c, sw); }
        if on { SetFocus(a.input); }
        if !on { set_text(a.header, title); fit_header(); } else { update_header(); }
        InvalidateRect(a.hwnd, std::ptr::null(), 1);
    }
}

pub fn open_chat_from_history(path: PathBuf) {
    open_chat(path);
}

/// Keeps the open chat valid if it was the one deleted.
pub fn chat_deleted(path: &std::path::Path) {
    let a = app();
    if a.chat == path {
        a.chat = history::new_chat_path(&a.data.join("chats"));
        a.msgs = Vec::new();
        render_all();
    }
}

static APP: AtomicPtr<App> = AtomicPtr::new(std::ptr::null_mut());
pub fn app() -> &'static mut App {
    unsafe { &mut *APP.load(Ordering::Relaxed) }
}

fn theme(cfg: &Config) -> rtf::Theme {
    let mut v = 0u32;
    let mut sz = 4u32;
    let light = unsafe {
        use windows_sys::Win32::System::Registry::*;
        RegGetValueW(HKEY_CURRENT_USER, w(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize").as_ptr(),
            w("AppsUseLightTheme").as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), &mut v as *mut _ as _, &mut sz) == 0 && v == 1
    };
    let light = match cfg.theme.as_str() { "light" => true, "dark" => false, _ => light };
    let font = if FONTS.contains(&cfg.font.as_str()) { cfg.font.clone() } else { "Segoe UI".to_string() };
    let size = match cfg.text_size.as_str() { "small" => 18, "large" => 25, _ => 21 };
    let spacing = match cfg.spacing.as_str() { "compact" => 85, "roomy" => 150, _ => 115 };
    if let Some(c) = cfg.palette_colors() {
        let bgr = |v: u32| ((v & 255) << 16) | (v & 0xFF00) | (v >> 16);
        let dark = is_dark(c.bg);
        return rtf::Theme {
            bg: bgr(c.bg), text: bgr(c.text), muted: bgr(c.muted), accent: bgr(c.accent), code: bgr(c.code), bubble: bgr(c.bubble), comment: bgr(c.comment),
            string: if dark { 0x9ED18F } else { 0x327D2E }, keyword: if dark { 0xF0A6C3 } else { 0xA03F6B }, font, size, spacing,
        };
    }
    if light {
        rtf::Theme { bg: 0xF7F5F3, text: 0x33291F, muted: 0x766B5F, accent: 0xA55F18, code: 0xECE8E4, bubble: 0xEAE3DC, string: 0x327D2E, comment: 0x80766B, keyword: 0xA03F6B, font, size, spacing }
    } else {
        rtf::Theme { bg: 0x3A3026, text: 0xF5F3F1, muted: 0xC8BEB4, accent: 0xEBB785, code: 0x2D251D, bubble: 0x55493C, string: 0x9ED18F, comment: 0xA3978A, keyword: 0xF0A6C3, font, size, spacing }
    }
}

/// Title bar text: while the window is open but not focused it says how to get back to it.
unsafe fn set_title(focused: bool) {
    // The title names the shortcut you actually set; pressing it while the window is behind others brings it forward.
    let v = crate::core::VERSION;
    let t = if focused { format!("LitePilot {v}") } else { format!("LitePilot {v}  ({} to focus)", app().cfg.hotkey) };
    SetWindowTextW(app().hwnd, w(&t).as_ptr());
}

fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

// ---- The model chip: a small logo and the short model name, and the themed menu it opens. ----

/// The chip's text: the logins show the short model name ("6-SOL", "HAIKU"); API accounts keep theirs.
fn chip_label(p: &Profile) -> String {
    match (p.kind.as_str(), p.model.is_empty()) {
        ("claude", true) => "CLAUDE".into(),
        ("claude", false) => p.model.to_uppercase(),
        ("codex", true) => "CHATGPT".into(),
        ("codex", false) => p.model.trim_start_matches("gpt-").to_uppercase(),
        ("gemini", true) => "GEMINI".into(),
        ("gemini", false) => p.model.trim_start_matches("gemini-").to_uppercase(),
        ("meta", true) => "META".into(),
        ("meta", false) => p.model.trim_start_matches("muse-").split('-').next().unwrap_or(&p.model).to_uppercase(),
        (_, true) => p.name.clone(),
        // A local model by its short name ("Gemma 4 12B QAT"), not its file path.
        (_, false) if crate::core::local::is_builtin(&p.base_url) => crate::core::models::load(&app().data, &p.id).into_iter().find(|m| m.id == p.model).map_or_else(|| p.model.rsplit('/').next().unwrap_or(&p.model).trim_end_matches(".gguf").to_string(), |m| m.name),
        // A Muse model through Meta's API reads as it does in the menu ("Spark 1.3 Contributor").
        (_, false) if p.model.starts_with("muse-") => cli::muse_label(&p.model),
        (_, false) => p.model.clone(),
    }
}

/// The logo to draw beside the chip, only while the button is showing the chip (not "Thinking" or "Copied").
fn chip_logo(a: &App) -> Option<&'static str> {
    let p = a.cfg.active_profile();
    let kind = match p.kind.as_str() {
        "claude" => "claude", "codex" => "codex", "gemini" => "gemini", "meta" => "meta",
        // An API account gets DeepSeek's whale when it is DeepSeek's own API or a DeepSeek model.
        _ if p.base_url.to_lowercase().contains("deepseek.com") || p.model.to_lowercase().starts_with("deepseek") => "deepseek",
        // Meta's own API (Llama) shows the same Meta mark as the Meta sign-in account.
        _ if ["meta.ai", "llama.com"].iter().any(|h| p.base_url.to_lowercase().contains(h)) || ["llama", "muse-"].iter().any(|m| p.model.to_lowercase().starts_with(m)) => "meta",
        _ => return None,
    };
    (get_text(a.header) == chip_label(p)).then_some(kind)
}

fn profile_label(p: &Profile) -> String {
    let mut parts = vec![p.name.clone()];
    if !p.model.is_empty() { parts.push(if p.kind == "claude" { capitalized(&p.model) } else { p.model.clone() }); }
    if !p.effort.is_empty() { parts.push(capitalized(&p.effort)); }
    parts.join(" \u{00B7} ")
}

pub fn focus_input() { unsafe { SetFocus(app().input); } }

/// Shows or hides the mic button (and its shortcut).
pub fn toggle_dictation() {
    let a = app();
    a.cfg.dictation = !a.cfg.dictation;
    save_config();
    relayout();
}

pub fn toggle_taskbar() {
    let a = app();
    a.cfg.hide_from_taskbar = !a.cfg.hide_from_taskbar;
    save_config();
    apply_taskbar();
}

pub fn copy_to_clipboard(text: &str) -> bool {
    use windows_sys::Win32::System::DataExchange::*;
    use windows_sys::Win32::System::Memory::*;
    let u = w(text);
    unsafe {
        if OpenClipboard(app().hwnd) == 0 { return false; }
        EmptyClipboard();
        let mem = GlobalAlloc(GMEM_MOVEABLE, u.len() * 2);
        let mut ok = false;
        if !mem.is_null() {
            let p = GlobalLock(mem) as *mut u16;
            std::ptr::copy_nonoverlapping(u.as_ptr(), p, u.len());
            GlobalUnlock(mem);
            ok = !SetClipboardData(13, mem as _).is_null(); // CF_UNICODETEXT
        }
        CloseClipboard();
        ok
    }
}

/// Where the facts list for the active account lives: the shared one, or its own folder when sharing is off.
pub fn mem_dir() -> PathBuf {
    let a = app();
    if a.cfg.share_memory { a.data.clone() } else { a.data.join("mem").join(&a.cfg.active_profile().id) }
}

thread_local! { static LAST_STAT: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) }; }
thread_local! { static LOCAL_STATS: std::cell::RefCell<LocalStats> = Default::default(); }
thread_local! {
    /// The tip under the newest reply, if one is showing.
    static TIP: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// Where the tip's Ã— is, in the chat's client coordinates; empty when no tip is showing.
    static TIP_CLOSE: Cell<RECT> = const { Cell::new(RECT { left: 0, top: 0, right: 0, bottom: 0 }) };
    /// Set once this launch has shown a tip.
    static TIP_DONE: Cell<bool> = const { Cell::new(false) };
    /// The "Copy" links under the replies: where each is (the chat's client coordinates) and which reply it is, counting from the newest.
    static COPY_LINKS: std::cell::RefCell<Vec<(RECT, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
    /// True for a moment after a copy, so the link reads "Copied".
    static COPY_DONE: Cell<bool> = const { Cell::new(false) };
    /// Each reply's hover zone in the chat's client coordinates: (top, bottom, reply counted from the newest).
    static REPLY_ZONES: std::cell::RefCell<Vec<(i32, i32, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The reply the pointer is over (its buttons show), counted from the newest.
    static HOVER_K: Cell<Option<usize>> = const { Cell::new(None) };
}

/// Hover/copy keys from this value up are your own messages (counted from the newest); below it, the AI's replies.
const USER_KEY: usize = 1_000_000;

fn copy_link_hit(x: i32, y: i32) -> Option<usize> {
    COPY_LINKS.with_borrow(|l| l.iter().find(|(c, _)| x >= c.left && x < c.right && y >= c.top && y < c.bottom).map(|(_, k)| *k))
}

/// A "Copy" link under a reply was clicked: copies that reply (`k` counts assistant replies from the newest).
fn copy_link_click(k: usize) {
    let a = app();
    let (role, n) = if k >= USER_KEY { ("user", k - USER_KEY) } else { ("assistant", k) };
    let Some(m) = a.msgs.iter().rev().filter(|m| m.role == role).nth(n) else { return };
    if copy_to_clipboard(&m.text) {
        set_text(a.header, "Copied");
        unsafe { SetTimer(a.hwnd, ID_COPIED, 1200, None); }
        if k == 0 { COPY_DONE.set(true); }
        unsafe { InvalidateRect(a.view, std::ptr::null(), 0); }
    }
}

pub fn update_header() {
    let a = app();
    let chip = chip_label(a.cfg.active_profile());
    set_text(a.header, &chip);
    // The full account, model, and effort, plus the keys that change them, are in the tooltip.
    let k = |id: &str| keys::resolve(&a.cfg.keys).into_iter().find(|x| x.0 == id).map_or(String::new(), |x| keys::format(&x.1));
    let ctx = context::tip_line().map_or(String::new(), |l| format!("\n{l}"));
    let tip = w(&format!("{}{ctx}\nMenu: {}   Next model: {}   Next effort: {}", profile_label(a.cfg.active_profile()), k("model_menu"), k("next_model"), k("next_effort")));
    unsafe {
        if !a.tip.is_null() {
            let t = tip_info(a, a.header, &tip);
            SendMessageW(a.tip, 0x439, 0, &t as *const _ as isize); // TTM_UPDATETIPTEXTW
        }
    }
    fit_header();
}

/// The buttons that show their shortcut while Ctrl is held, each with the key that runs it.
pub fn badge_targets() -> Vec<(HWND, String)> {
    let a = app();
    let key = |id: &str| keys::resolve(&a.cfg.keys).into_iter().find(|x| x.0 == id).map(|x| keys::format(&x.1));
    [(a.header, "model_menu"), (a.btn, "tile_menu"), (a.history_btn, "history"), (a.new_btn, "new_chat"), (a.pin_btn, "on_top"), (a.mic_btn, "dictate"), (a.input, "focus_input"), (a.view, "focus_chat")]
        .into_iter()
        .filter(|(c, _)| !c.is_null())
        .filter_map(|(c, id)| key(id).map(|k| (c, k)))
        .collect()
}

/// The tip under the newest reply: its text for the nth tip, shown as "Tip: ..." with the keys as they are set.
fn tip_text(n: usize) -> String {
    let a = app();
    let key = |id: &str| keys::resolve(&a.cfg.keys).into_iter().find(|x| x.0 == id).map_or("unbound".to_string(), |x| keys::format(&x.1));
    match n {
        0 => format!("Tip: {} jumps to the chat", key("focus_chat")),
        1 => "Tip: hold Alt to see each button's shortcut".to_string(),
        _ => format!("Tip: {} lists every shortcut", key("help")),
    }
}

/// Called when a reply finishes. The first reply of each launch shows a tip, for three launches in all.
fn tip_for_reply() {
    // Tips under replies are turned off.
    const SHOW_TIPS: bool = false;
    let a = app();
    if !SHOW_TIPS || TIP_DONE.get() || a.cfg.tips_left == 0 || a.out_chars == 0 { return; }
    let n = (3 - a.cfg.tips_left.min(3)) as usize;
    TIP.with_borrow_mut(|t| *t = Some(tip_text(n)));
    TIP_DONE.set(true);
    a.cfg.tips_left -= 1;
    save_config();
}

/// Removes the tip. It belongs to the newest reply only, so a new message or chat clears it.
fn clear_tip() {
    TIP.with_borrow_mut(|t| *t = None);
    TIP_CLOSE.set(RECT { left: 0, top: 0, right: 0, bottom: 0 });
}

/// The tip's Ã— was clicked: no more tips, ever.
fn dismiss_tip() {
    clear_tip();
    let a = app();
    a.cfg.tips_left = 0;
    save_config();
    unsafe { InvalidateRect(a.view, std::ptr::null(), 0); }
}

fn tip_close_hit(x: i32, y: i32) -> bool {
    let c = TIP_CLOSE.get();
    c.right > c.left && x >= c.left && x < c.right && y >= c.top && y < c.bottom
}

/// Room for the context ring on the model chip, at 96 DPI.
pub(super) const RING_W: i32 = 18;

/// Fits the button to its text, so the hover highlight hugs the label.
fn fit_header() {
    let a = app();
    unsafe {
        // While a local model loads, room for its percentage after the name.
        let p = a.cfg.active_profile();
        let loading = crate::core::local::is_builtin(&p.base_url) && super::local::loading(&p.model).is_some();
        let text = w(&if loading { format!("{}  99%", get_text(a.header)) } else { get_text(a.header) });
        let hdc = GetDC(a.header);
        let old = SelectObject(hdc, if a.small_font.is_null() { a.font } else { a.small_font } as _);
        let mut sz = SIZE { cx: 0, cy: 0 };
        GetTextExtentPoint32W(hdc, text.as_ptr(), text.len() as i32 - 1, &mut sz);
        SelectObject(hdc, old);
        ReleaseDC(a.header, hdc);
        let mut r: RECT = std::mem::zeroed();
        GetWindowRect(a.header, &mut r);
        let pad = 20 * GetDpiForWindow(a.header).max(96) as i32 / 96;
        let logo = if chip_logo(a).is_some() { 20 * GetDpiForWindow(a.header).max(96) as i32 / 96 } else { 0 }
            // The context ring after the name (local models).
            + if !loading && context::context().is_some() { RING_W * GetDpiForWindow(a.header).max(96) as i32 / 96 } else { 0 };
        SetWindowPos(a.header, std::ptr::null_mut(), 0, 0, sz.cx + pad + logo, r.bottom - r.top, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        // The input takes the rest of the pill between the chip and the icons.
        let mut hb: RECT = std::mem::zeroed();
        GetWindowRect(if a.cfg.dictation { a.mic_btn } else { a.btn }, &mut hb);
        let logo_w = logo;
        let mut tl = POINT { x: r.left + sz.cx + pad + logo_w, y: 0 };
        let mut hl = POINT { x: hb.left, y: 0 };
        ScreenToClient(a.hwnd, &mut tl);
        ScreenToClient(a.hwnd, &mut hl);
        let s = |v: i32| v * GetDpiForWindow(a.hwnd).max(96) as i32 / 96;
        let p = RECT { top: a.pill.top + thumbs::height(), ..a.pill };
        // The typing box's width in the single-row layout, worked out in both layouts, so `single_row_fits`
        // measures against the box the text would really wrap in.
        let single_w = (hl.x - s(6) - tl.x - s(8)).max(s(40));
        SINGLE_ROW_W.store(single_w, Ordering::SeqCst);
        if a.input_lines >= 2 {
            // The text takes the whole width above the controls row.
            let h = p.bottom - p.top - input_row_h() - s(8);
            MoveWindow(a.input, p.left + s(14), p.top + s(6), p.right - p.left - s(28), h, 1);
        } else {
            let h = p.bottom - p.top - s(14);
            MoveWindow(a.input, tl.x + s(8), p.top + s(7), single_w, h, 1);
        }
    }
}

/// Shows or hides the taskbar button and the Alt+Tab entry. A window owned by an invisible one gets neither.
pub fn apply_taskbar() {
    use std::sync::atomic::AtomicIsize;
    static OWNER: AtomicIsize = AtomicIsize::new(0);
    let a = app();
    if a.hwnd.is_null() { return; }
    let hide = a.cfg.hide_from_taskbar;
    unsafe {
        let mut owner = OWNER.load(Ordering::SeqCst);
        if false && owner == 0 {
            owner = CreateWindowExW(WS_EX_TOOLWINDOW, w("STATIC").as_ptr(), std::ptr::null(), WS_POPUP, 0, 0, 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), GetModuleHandleW(std::ptr::null()), std::ptr::null()) as isize;
            OWNER.store(owner, Ordering::SeqCst);
        }
        let ex = GetWindowLongPtrW(a.hwnd, GWL_EXSTYLE);
        // Hidden from the taskbar still stays in Alt+Tab (APPWINDOW), so switching away never loses the window;
        // only the taskbar button is removed, below and each time the window is shown.
        SetWindowLongPtrW(a.hwnd, GWL_EXSTYLE, if hide { ex | WS_EX_APPWINDOW as isize } else { ex });
        // No hidden owner any more: an owned window loses "keep on top" whenever Alt+Tab restacks its owner.
        let _ = owner;
        SetWindowLongPtrW(a.hwnd, GWLP_HWNDPARENT, 0);
        if a.visible {
            // Tell the shell directly (ITaskbarList) instead of hiding and re-showing the window, which stole focus
            // and flashed another program's button.
            taskbar_tab(a.hwnd, !hide);
            SetForegroundWindow(a.hwnd);
        }
    }
}

/// Adds or removes the window's taskbar button without touching its visibility.
unsafe fn taskbar_tab(h: HWND, add: bool) {
    use windows_sys::core::GUID;
    use windows_sys::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER};
    // CLSID_TaskbarList and IID_ITaskbarList.
    let clsid = GUID { data1: 0x56FDF344, data2: 0xFD6D, data3: 0x11D0, data4: [0x95, 0x8A, 0x00, 0x60, 0x97, 0xC9, 0xA0, 0x90] };
    let iid = GUID { data1: 0x56FDF342, data2: 0xFD6D, data3: 0x11D0, data4: [0x95, 0x8A, 0x00, 0x60, 0x97, 0xC9, 0xA0, 0x90] };
    CoInitializeEx(std::ptr::null(), 2); // apartment threaded; fine if already set
    let mut obj: *mut *const usize = std::ptr::null_mut();
    if CoCreateInstance(&clsid, std::ptr::null_mut(), CLSCTX_INPROC_SERVER, &iid, &mut obj as *mut _ as *mut _) < 0 || obj.is_null() { return; }
    let vt = *obj;
    type Fn1 = unsafe extern "system" fn(*mut *const usize) -> i32;
    type Fn2 = unsafe extern "system" fn(*mut *const usize, HWND) -> i32;
    std::mem::transmute::<usize, Fn1>(*vt.add(3))(obj); // HrInit
    std::mem::transmute::<usize, Fn2>(*vt.add(if add { 4 } else { 5 }))(obj, h); // AddTab / DeleteTab
    std::mem::transmute::<usize, Fn1>(*vt.add(2))(obj); // Release
}

/// After a window of ours closes (Settings), puts the popup back in front with the typing box focused.
pub fn return_focus() {
    let a = app();
    if a.visible { unsafe { SetForegroundWindow(a.hwnd); SetFocus(a.input); } }
}

/// Hands the Memory settings to the chat engine manager.
pub fn apply_engine_settings() {
    let c = &app().cfg;
    cli::configure(c.trim_idle, c.trim_idle_seconds, c.close_idle, c.close_idle_minutes);
    memory::set_limit(c.memory_limit as usize);
}

pub fn save_config() {
    let a = app();
    apply_engine_settings();
    let _ = a.cfg.save(&a.data.join("config.json"));
}

fn layout() {
    let a = app();
    unsafe {
        // Use the remembered spot if its monitor is still connected; otherwise center by the cursor.
        let saved = a.cfg.window_pos.filter(|p| !MonitorFromPoint(POINT { x: p.0, y: p.1 }, MONITOR_DEFAULTTONULL).is_null());
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        if let Some(p) = saved { pt = POINT { x: p.0, y: p.1 }; }
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(mon, &mut mi);
        let mut dpi = 96u32;
        let mut dy = 96u32;
        GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut dy);
        let s = |v: i32| v * dpi as i32 / 96;
        let (sw, sh) = a.cfg.window_size.unwrap_or((720, 520));
        let r = mi.rcWork;
        let (ww, wh) = (s(sw).min(r.right - r.left), s(sh).min(r.bottom - r.top));
        let (x, y) = match saved {
            Some(p) => (p.0.min(r.right - ww).max(r.left), p.1.min(r.bottom - wh).max(r.top)),
            None => (r.left + (r.right - r.left - ww) / 2, r.top + (r.bottom - r.top - wh) / 3),
        };
        // A maximised window stays maximised; otherwise use the remembered spot and size.
        let flags = if IsZoomed(a.hwnd) != 0 { SWP_NOMOVE | SWP_NOSIZE } else { 0 };
        SetWindowPos(a.hwnd, if a.cfg.on_top { HWND_TOPMOST } else { HWND_NOTOPMOST }, x, y, ww, wh, SWP_NOACTIVATE | flags);
        if a.icon_font.is_null() {
            a.icon_font = CreateFontW(-s(15), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, w("Segoe MDL2 Assets").as_ptr());
        }
        place_children();
        update_header();
    }
}

/// The typing box's real line height in pixels, from its font.
fn input_line_h() -> i32 {
    let a = app();
    unsafe {
        let dc = GetDC(a.input);
        let old = SelectObject(dc, a.font as _);
        let mut tm: TEXTMETRICW = std::mem::zeroed();
        GetTextMetricsW(dc, &mut tm);
        SelectObject(dc, old);
        ReleaseDC(a.input, dc);
        tm.tmHeight.max(1)
    }
}

/// How many lines the typing box may grow to: the pill stays within half the window's height.
fn input_max_lines(window_h: i32) -> u32 {
    let dpi = unsafe { GetDpiForWindow(app().hwnd) }.max(96) as i32;
    let lh = input_line_h();
    ((window_h / 2 - 52 * dpi / 96) / lh).max(2) as u32
}

/// The height of the controls row under the text once the box holds more than one line.
fn input_row_h() -> i32 { 40 * unsafe { GetDpiForWindow(app().hwnd) }.max(96) as i32 / 96 }

/// The typing box's width in the single-row layout (see `fit_header`).
static SINGLE_ROW_W: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// Whether this one-line text would still fit in the single-row layout (used so the box doesn't flip back and
/// forth between the two layouts as the text wraps). Measured against that box exactly, less its text margins:
/// an estimate that said "fits" when the box would wrap made each keystroke switch layouts twice.
pub fn single_row_fits(text: &str) -> bool {
    let a = app();
    unsafe {
        let dpi = GetDpiForWindow(a.hwnd).max(96) as i32;
        let margins = SendMessageW(a.input, 0xD4, 0, 0) as u32; // EM_GETMARGINS: left in the low word, right in the high
        // A little to spare (the caret, and a space typed next) so the switch back happens a few letters early.
        let room = SINGLE_ROW_W.load(Ordering::SeqCst) - (margins & 0xFFFF) as i32 - (margins >> 16) as i32 - 12 * dpi / 96;
        let dc = GetDC(a.input);
        let old = SelectObject(dc, a.font as _);
        let u = w(text);
        let mut sz = SIZE { cx: 0, cy: 0 };
        GetTextExtentPoint32W(dc, u.as_ptr(), u.len() as i32 - 1, &mut sz);
        SelectObject(dc, old);
        ReleaseDC(a.input, dc);
        sz.cx < room
    }
}

/// Positions the controls for the window's current size. Runs on every resize.
fn place_children() {
    let a = app();
    unsafe {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(a.hwnd, &mut rc);
        let (ww, wh) = (rc.right, rc.bottom);
        // The buttons are moved with drawing paused and then painted once, so none flashes its plain background.
        let movers = [a.header, a.send_btn, a.btn, a.mic_btn, a.input];
        for c in movers { SendMessageW(c, WM_SETREDRAW, 0, 0); }
        let dpi = GetDpiForWindow(a.hwnd).max(96) as i32;
        let s = |v: i32| v * dpi / 96;
        // Layout B: the chat fills the window; every control shares one row in the input pill.
        // The pill grows upward with the typed text, up to six lines; the controls stay on its bottom row.
        // Layout B3: a 36px pill. The model name, the menu, and Send stay centred however tall it grows.
        let lh = input_line_h();
        // One line: a single row. More: the text on top and the controls on a row of their own beneath it.
        let multi = a.input_lines >= 2;
        let row = input_row_h();
        let extra = if multi { a.input_lines.clamp(2, input_max_lines(wh)) as i32 * lh + s(12) + row - s(36) } else { 0 };
        // Attached pictures show inside the pill, above the typing row; the controls stay on that row.
        let bar = thumbs::height();
        let (m, ph, b) = (s(10), s(36) + extra + bar, s(28));
        a.pill = RECT { left: m, top: wh - ph - m, right: ww - m, bottom: wh - m };
        let p = RECT { top: a.pill.top + bar, ..a.pill };
        let ph = ph - bar;
        let cy = if multi { p.bottom - row + (row - b) / 2 } else { p.top + (ph - b) / 2 };
        let mut was: RECT = std::mem::zeroed();
        GetClientRect(a.view, &mut was);
        MoveWindow(a.view, s(14), s(10), ww - s(14), a.pill.top - s(18), 1);
        // Windows keeps the chat's old pixels when it changes size and repaints only the strip uncovered, so the
        // scroll bar and text at the old right edge stayed behind as marks while the window was dragged wider or
        // narrower. Repaint all of it (drawn off-screen in one go, so this doesn't flicker).
        let mut now: RECT = std::mem::zeroed();
        GetClientRect(a.view, &mut now);
        if now.right != was.right || now.bottom != was.bottom { InvalidateRect(a.view, std::ptr::null(), 0); }
        SendMessageW(a.view, 0xD3, 2, (s(RIGHT_PAD) as isize) << 16); // EM_SETMARGINS: right margin, so text keeps its distance from the edge
        set_card_width();
        if a.small_font.is_null() {
            a.small_font = CreateFontW(-s(12), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, w("Segoe UI").as_ptr());
        }
        let hy = if multi { p.bottom - row + (row - s(24)) / 2 } else { p.top + (ph - s(24)) / 2 };
        MoveWindow(a.header, p.left + s(8), hy, s(120), s(24), 1);
        MoveWindow(a.send_btn, p.right - s(5) - b, cy, b, b, 1);
        MoveWindow(a.btn, p.right - s(6) - 2 * b, cy, b, b, 1);
        let mic = a.cfg.dictation;
        ShowWindow(a.mic_btn, if mic { SW_SHOW } else { SW_HIDE });
        MoveWindow(a.mic_btn, p.right - s(7) - 3 * b, cy, b, b, 1);
        for c in [a.history_btn, a.new_btn, a.pin_btn] { ShowWindow(c, SW_HIDE); }
        history_view::relayout();
        actions_view::relayout();
        update_header(); // sizes the model chip, then places the input after it
        thumbs::place();
        for c in movers { SendMessageW(c, WM_SETREDRAW, 1, 0); }
        // WM_SETREDRAW(TRUE) makes a window visible again, so a mic that is switched off must be hidden after it.
        if !mic { ShowWindow(a.mic_btn, SW_HIDE); }
        InvalidateRect(a.hwnd, std::ptr::null(), 1);
        for c in movers { RedrawWindow(c, std::ptr::null(), std::ptr::null_mut(), RDW_INVALIDATE | RDW_NOERASE | RDW_UPDATENOW); }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Scroll { Bottom, QuestionTop, Keep, At(i32) }

fn render_all() { render_view(Scroll::Bottom); }
/// Redraws the chat where the reader is, e.g. after a theme or size change.
fn render_keep() { render_view(Scroll::Keep); }

fn render_view(mode: Scroll) {
    let a = app();
    unsafe {
        let (old_pos, _, _) = scroll_range(a.view);
        SendMessageW(a.view, WM_SETREDRAW, 0, 0);
        set_text(a.view, "");
        code::clear();
        a.user_end = 0;
        let mut note_start: Option<i32> = None;
        for (i, m) in a.msgs.iter().enumerate() {
            if a.streaming && i + 1 == a.msgs.len() {
                a.stream_start = text_len(a.view);
                a.code_mark = code::len();
            }
            // The view starts at the question, or at the small notes just above it ("Now using ..."), so they stay visible.
            if m.role == "note" { if note_start.is_none() { note_start = Some(text_len(a.view)); } }
            else if m.role == "user" { a.user_start = note_start.take().unwrap_or_else(|| text_len(a.view)); }
            else { note_start = None; }
            stream_in(a.view, text_len(a.view), &message_rtf(a, m, i + 1 == a.msgs.len()));
            if m.role == "user" { a.user_end = text_len(a.view); }
        }
        // Scrolled while drawing is off, then painted once: no frame at the old position, no jump.
        match mode {
            Scroll::Bottom => scroll_bottom(a.view),
            Scroll::QuestionTop => { a.pin_user = true; show_question_at_top(a.view); }
            Scroll::Keep => set_pos(a.view, old_pos),
            Scroll::At(y) => set_pos(a.view, y),
        }
        SendMessageW(a.view, WM_SETREDRAW, 1, 0);
        InvalidateRect(a.view, std::ptr::null(), 0);
    }
}

/// The empty reply that's still loading holds a line per status step; any other message is itself.
fn message_rtf(a: &App, m: &Msg, last: bool) -> String {
    // The chat zoom scales every font in the chat (not the typing box or the window's chrome).
    let mut th = a.theme.clone();
    th.size = (th.size * a.cfg.chat_zoom.max(1) + 50) / 100;
    if last && a.streaming && m.role == "assistant" && m.text.is_empty() && !a.steps.is_empty() { rtf::status_space(a.steps.len(), &th) }
    else { rtf::set_attach_dir(a.data.join("attachments")); rtf::message(m, &th) }
}

fn status_showing(a: &App) -> bool {
    a.streaming && a.visible && !a.steps.is_empty() && a.msgs.last().is_some_and(|m| m.role == "assistant" && m.text.is_empty())
}


thread_local! {
    /// True while the one status line shows LitePilot's own wait (a phase), not a step the model took.
    static IN_PHASE: Cell<bool> = const { Cell::new(false) };
}

/// LitePilot's own wait before the model's first step: replaces the single line in place, never adds one.
fn set_phase(a: &mut App, label: String) {
    if !IN_PHASE.get() || a.steps.len() != 1 || a.steps[0].0 == label { return; }
    a.steps[0] = (label, std::time::Instant::now());
    a.dirty = true;
}

/// A new step from the model. Its first real step replaces the phase line; later steps are added below.
fn add_step(a: &mut App, label: String) {
    if !a.msgs.last().is_some_and(|m| m.text.is_empty()) { return; }
    if IN_PHASE.replace(false) && a.steps.len() == 1 {
        a.steps[0] = (label, std::time::Instant::now());
        a.dirty = true;
        return;
    }
    if a.steps.last().is_some_and(|(l, _)| *l == label) { return; }
    a.steps.push((label, std::time::Instant::now()));
    a.dirty = true;
}

fn render_tail() {
    let a = app();
    if !a.visible { return; }
    let Some(m) = a.msgs.last() else { return };
    unsafe {
        let (old_pos, _, _) = scroll_range(a.view);
        SendMessageW(a.view, WM_SETREDRAW, 0, 0);
        code::truncate(a.code_mark);
        stream_in(a.view, a.stream_start, &message_rtf(a, m, true));
        // The reader starts at the top of the answer: keep their question at the top, or wherever they scrolled to.
        if a.pin_user { show_question_at_top(a.view); } else { set_pos(a.view, old_pos); }
        SendMessageW(a.view, WM_SETREDRAW, 1, 0);
        InvalidateRect(a.view, std::ptr::null(), 0);
    }
    a.dirty = false;
}

/// Keeps the chat engine ready in the background (if the setting is on): started at launch, checked when the
/// window opens and after every reply, and made fresh when another chat is opened. See resident::warm.
pub fn warm_engine(fresh: bool) {
    let a = app();
    let p = a.cfg.active_profile();
    if p.kind == "gemini" { cli::refresh_gemini_models(); }
    if !a.cfg.prewarm || !p.is_login() { return; }
    let cwd = a.data.join("empty");
    let _ = std::fs::create_dir_all(&cwd);
    let mode = memory::effective(&p.memory, true);
    memory_store::adopt_claude_memory(&a.data, &mem_dir());
    // Warmed exactly as a fresh chat's first ordinary message will need it: no tools, no facts.
    let standing = super::turn_plan::warm(&p.kind, mode, a.cfg.web_search, &mem_dir());
    cli::warm(&p.kind, &p.model, &p.effort, false, &standing, mode == "engine", &cwd, fresh, super::turn_plan::warm_search(&p.kind, mode, a.cfg.web_search));
}

/// A window focus can be handed back to: another program's visible, normal (not minimized) top-level window,
/// not the desktop or taskbar. Handing focus to the desktop is what pushed browsers behind it.
unsafe fn returnable(h: HWND) -> bool {
    if h.is_null() || IsWindow(h) == 0 || IsWindowVisible(h) == 0 || IsIconic(h) != 0 { return false; }
    let mut pid = 0u32;
    GetWindowThreadProcessId(h, &mut pid);
    if pid == GetCurrentProcessId() { return false; }
    let mut cls = [0u16; 64];
    let n = GetClassNameW(h, cls.as_mut_ptr(), cls.len() as i32).max(0) as usize;
    let cls = String::from_utf16_lossy(&cls[..n]);
    !matches!(cls.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

pub fn show() {
    let a = app();
    // Keep an API account's model list fresh in the background (does nothing for Claude and ChatGPT, or when it is recent).
    refresh_models_if_stale(&a.cfg.active_profile().clone());
    // And have its connection open before the first message (no key sent), so the reply doesn't wait for the handshake.
    { let p = a.cfg.active_profile(); if !p.is_login() && !p.base_url.is_empty() { http::warm(&crate::core::models::list_url(&p.base_url)); } }
    // Which accounts are signed in, for the account lists (only when the last check is old).
    super::signin::refresh(&[a.hwnd as isize, a.settings as isize], false);
    if a.visible { return unsafe {
        // Open but not focused: remember the window you came from, so hiding goes back there and not to
        // whatever was in front when LitePilot first opened.
        let fg = GetForegroundWindow();
        if returnable(fg) { a.prev = fg; }
        if IsIconic(a.hwnd) != 0 { ShowWindow(a.hwnd, SW_RESTORE); }
        SetWindowPos(a.hwnd, if a.cfg.on_top { HWND_TOPMOST } else { HWND_NOTOPMOST }, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        if !a.settings.is_null() && IsWindowVisible(a.settings) != 0 {
            SetWindowPos(a.settings, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            SetForegroundWindow(a.settings);
            SetFocus(a.settings);
        } else { SetForegroundWindow(a.hwnd); SetFocus(a.input); }
    }; }
    if !a.loaded {
        a.msgs = history::load(&a.chat);
        a.loaded = true;
    }
    unsafe {
        let fg = GetForegroundWindow();
        a.prev = if returnable(fg) { fg } else { std::ptr::null_mut() };
        layout();
        a.visible = true;
        // Back to where you were scrolled when it hid, if it's the same chat; a different chat starts at the bottom.
        match SAVED_SCROLL.with_borrow_mut(|s| s.take()) {
            Some((chat, y)) if chat == a.chat => render_view(Scroll::At(y)),
            _ => render_all(),
        }
        // Cloaked while it shows and paints once, so the typing box never flashes its unpainted (white) state.
        let cloak = |on: i32| { DwmSetWindowAttribute(a.hwnd, 13, &on as *const i32 as *const _, 4); };
        cloak(1);
        ShowWindow(a.hwnd, SW_SHOW);
        RedrawWindow(a.hwnd, std::ptr::null(), std::ptr::null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_UPDATENOW);
        cloak(0);
        if a.cfg.hide_from_taskbar { taskbar_tab(a.hwnd, false); } // no taskbar button, but still in Alt+Tab
        // Topmost set while hidden doesn't stick; apply it again now the window is visible.
        SetWindowPos(a.hwnd, if a.cfg.on_top { HWND_TOPMOST } else { HWND_NOTOPMOST }, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        if !a.settings.is_null() && IsWindowVisible(a.settings) != 0 {
            SetWindowPos(a.settings, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            SetForegroundWindow(a.settings);
            SetFocus(a.settings);
        } else { SetForegroundWindow(a.hwnd); SetFocus(a.input); }
    }
    warm_engine(false);
}

pub fn hide() {
    let a = app();
    if !a.visible { return; }
    // Listening stops with the window: nothing is recorded while LitePilot is hidden.
    dictate::cancel();
    chip_menu::close();
    tile_menu::close();
    close_views();
    key_badges::stop();
    a.visible = false;
    unsafe {
        // Hand focus back only if LitePilot still has it. If you already moved to another window (or minimized
        // LitePilot), that window keeps focus; pulling an older one forward is what disturbed other windows.
        let had_focus = GetForegroundWindow() == a.hwnd && IsIconic(a.hwnd) == 0;
        // What's on screen now, so a window this close disturbs can be put back (see `restore_disturbed`).
        ON_SCREEN.with_borrow_mut(|v| *v = windows_on_screen());
        if had_focus {
            // Back to the window you came from; failing that, the next real window down the stack (never the desktop).
            let mut to = if returnable(a.prev) && IsWindowVisible(a.prev) != 0 && IsIconic(a.prev) == 0 && !cloaked(a.prev) { a.prev } else { std::ptr::null_mut() };
            let mut h = GetWindow(a.hwnd, GW_HWNDNEXT);
            while to.is_null() && !h.is_null() {
                if returnable(h) && IsWindowVisible(h) != 0 && IsIconic(h) == 0 && !cloaked(h) && GetWindow(h, GW_OWNER).is_null() && GetWindowLongPtrW(h, GWL_EXSTYLE) & WS_EX_TOOLWINDOW as isize == 0 { to = h; }
                h = GetWindow(h, GW_HWNDNEXT);
            }
            // Hand focus over while LitePilot is still in front: once it is hidden, Windows picks a window itself
            // and this process may no longer be allowed to override that choice (which landed on the wrong window).
            if !to.is_null() { SetForegroundWindow(to); }
        }
        ShowWindow(a.hwnd, SW_HIDE);
        SetTimer(a.hwnd, ID_CLOSE_CHECK, 500, None);
        // Remember where the chat was scrolled before it is emptied, so showing it again goes back there.
        let (pos, _, _) = scroll_range(a.view);
        SAVED_SCROLL.with_borrow_mut(|s| *s = Some((a.chat.clone(), pos)));
        set_text(a.view, "");
        images::settle();
        code::clear();
        if !a.streaming {
            a.msgs = Vec::new();
            a.loaded = false;
        }
        SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

fn send() {
    let a = app();
    let typed = get_text(a.input).trim().replace("\r\n", "\n").replace('\r', "\n");
    if (typed.is_empty() && !thumbs::has()) || a.streaming { return; }
    set_text(a.input, "");
    // "remember that ..." and "forget ..." are handled here and never reach the model.
    if let Some(cmd) = memory::parse_command(&typed) { return memory_command(cmd); }
    // "/compact": a local model's older messages are summarized now.
    if typed.eq_ignore_ascii_case("/compact") { context::compact(false); return; }
    // Attached files are marked in the message after what was typed.
    let text = [typed, thumbs::take()].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" ");
    send_text(text);
}

/// Sends a message as the user's next one: what was typed, or LitePilot reporting a fix's output to the assistant.
pub(super) fn send_text(text: String) {
    let a = app();
    if a.streaming { return; }
    // A summary of the older messages is being written: this message goes right after it.
    if context::busy() { return context::wait_with(text); }
    let (last_user, att) = (text.clone(), a.data.join("attachments"));
    let user = Msg::new("user", text);
    let _ = history::append(&a.chat, &user);
    a.msgs.push(user);
    let req_msgs = request_turns(&a.msgs);
    a.msgs.push(Msg::new("assistant", ""));
    a.streaming = true;
    // Until the engine or the model says otherwise, the honest label is that the reply is on its way.
    a.steps = vec![("Sending".into(), std::time::Instant::now())];
    IN_PHASE.set(true);
    a.gen += 1;
    render_view(Scroll::QuestionTop);
    unsafe { SetTimer(a.hwnd, ID_RENDER, 33, None); }
    a.t0 = Some(std::time::Instant::now());
    a.first_tok = None;
    LOCAL_STATS.with_borrow_mut(|stats| *stats = LocalStats::default());
    a.out_chars = 0;
    a.tally = Default::default();
    a.in_chars = req_msgs.iter().map(|m| m.text.chars().count()).sum();
    LAST_STAT.with_borrow_mut(|s| s.clear());
    clear_tip();
    send_tip(a, true);
    let cancel = Arc::new(Cancel::default());
    a.cancel = Some(cancel.clone());
    let (hwnd, gen, p, cwd, search, data, chat) = (a.hwnd as usize, a.gen, a.cfg.active_profile().clone(), a.data.join("empty"), a.cfg.web_search, a.data.clone(), a.chat.to_string_lossy().into_owned());
    if p.is_login() { super::updater::check_engine(&p.kind); }
    let mem_dir = mem_dir();
    std::thread::spawn(move || {
        // Read and decrypted per message, never kept: a few hundred bytes at most.
        let mode = memory::effective(&p.memory, p.is_login());
        let sink = |e: Event| unsafe {
            PostMessageW(hwnd as HWND, WM_EVENT, gen as usize, Box::into_raw(Box::new(e)) as isize);
        };
        if p.is_login() {
            // Tools, facts and hints only when this message (or this chat) needs them; see core::need.
            let (attached, media) = crate::core::attach::for_cli(&last_user, &att);
            let mut asked: Option<need::Ask> = None;
            loop {
                let plan = super::turn_plan::plan(&p.kind, mode, search, &chat, &req_msgs, &last_user, &mem_dir, asked.as_ref());
                if super::resident::diag_on() { let _ = std::fs::write(data.join(super::diag::TURN_FILE), gen.to_string()); }
                // A message about a PC problem may get fixes proposed (core::fix), each run only once the user approves it.
                let fix_rule = if crate::core::fix::wanted(&last_user) { crate::core::fix::RULE } else { "" };
                let save_now = if mode == "local" && memory::wants_save(&last_user) { need::SAVE_NOW } else { "" };
                let extra = format!("{attached}{}{fix_rule}{save_now}", plan.extra);
                // A reply that is only an escalation tag is held back and the message sent again with what was asked
                // for, once per kind; a tag is never shown, a repeated one gets a plain answer instead.
                let gate = super::turn_plan::Gate::new(true, &sink);
                cli::run(&p.kind, &p.model, &p.effort, plan.search, &plan.standing, mode == "engine", &req_msgs, &extra, &media, &cwd, &|e| gate.pass(e));
                let Some(a) = gate.asked() else { break };
                if !super::turn_plan::next_step(&a, asked.as_ref(), search, plan.search, mode != "off") { gate.answer(&a); break; }
                match a {
                    need::Ask::Search => { super::turn_plan::mark_search(&chat); sink(Event::Status("Searching the web".into())); }
                    need::Ask::Memory(_) => sink(Event::Status("Checking memory".into())),
                }
                asked = Some(a);
            }
        } else {
            let f = if p.kind == "anthropic" { ApiFormat::Anthropic } else { ApiFormat::OpenAi };
            // The standing instructions are the same every message, so the provider's cache serves them and the chat so
            // far (cached input isn't counted, and costs a fraction). Everything that varies rides at the end of the
            // message instead: related facts, the date and time, the fix rule, and how to use this message's tools.
            let mut system = String::from(cli::SYSTEM);
            let mem = memory_store::block_for(&mem_dir, mode);
            if !mem.trim().is_empty() { system += "\n\n"; system += mem.trim(); }
            // The same save and delete lines as the sign-in accounts ([[remember: ...]], [[forget: ...]]); finish() acts on them.
            if mode != "off" { system += "\n\n"; system += need::SAVE_RULE.trim_start(); }
            system += crate::core::tools::ASK;
            // "delete that fact", "that's wrong": the fact is the one the last exchange was about, so its facts go along too.
            let mem_query = if memory::asks_change(&last_user) {
                let prev: Vec<&str> = req_msgs.iter().rev().skip(1).take(2).map(|m| m.text.as_str()).collect();
                format!("{} {last_user}", prev.join(" "))
            } else { last_user.clone() };
            // Tools only as this message's own words need them; a follow-up asks for them with [[tools]].
            let pick = crate::core::tools::pick(&[last_user.as_str()], search);
            let mut extra = memory_store::relevant_for(&mem_dir, mode, &mem_query);
            extra += &api_extras(&last_user, mode);
            extra += &crate::core::tools::usage(&pick);
            let mut msgs = req_msgs.clone();
            // A local model with no vision add-on refuses any message carrying a picture, the chat's earlier ones too.
            if crate::core::local::is_builtin(&p.base_url) && msgs.iter().any(|m| crate::core::attach::has_image(&m.text)) && !super::local::sees_images(&p.model) {
                if crate::core::attach::has_image(&last_user) { return sink(Event::Error(no_vision_text(&p.model))); }
                for m in msgs.iter_mut() { m.text = crate::core::attach::without_images(&m.text); }
            }
            if let Some(m) = msgs.last_mut().filter(|m| m.role == "user" && !extra.trim().is_empty()) { m.text += &format!("\n\n{}", extra.trim_start()); }
            let (f, base) = crate::core::models::route(&data, &p.id, &p.model, f, &p.base_url);
            let effort = crate::core::models::effective_effort(&data, &p.id, &p.model, &p.effort);
            // A built-in local model: start the engine with it first (downloading the engine once, after asking).
            if crate::core::local::is_builtin(&p.base_url) {
                // The bar only when the model isn't already loaded (a load is starting).
                if super::local::running().as_deref() != Some(p.model.as_str()) { unsafe { SetTimer(hwnd as HWND, ID_LOADBAR, 150, None); } }
                if let Err(e) = super::local::ensure(&p.model, &|s| sink(Event::Phase(s.into()))) { return sink(Event::Error(e)); }
            }
            let key = secrets::get(&p.id);
            // The saved facts the chat is about, whatever the list's size, so a correction can name the old one.
            let ctx: Vec<&str> = req_msgs.iter().rev().skip(1).take(4).map(|m| m.text.as_str()).collect();
            let about = if mode == "off" { String::new() } else { memory::for_message(&memory_store::load(&mem_dir), &last_user, &ctx) };
            let save = if mode == "off" { None } else { Some((last_user.as_str(), about.as_str(), req_msgs.as_slice())) };
            // An online account's calls (tool rounds and the memory follow-up too) count toward its spend this month.
            let _bill = (!crate::core::local::is_builtin(&p.base_url)).then(|| crate::core::spend::bill_to(&data, &p.id));
            api_reply(f, &base, &p.model, &key, &msgs, &att, &system, &effort, pick, search, &cancel, save, &sink);
        }
    });
}

/// Why a picture can't go to this local model, and which ones can take it.
fn no_vision_text(model: &str) -> String {
    if !crate::core::local::Settings::load(&app().data).opts(model).vision {
        return "This model is in text-only mode. Select it again, enable vision in Load local model, and try the image again.".into();
    }
    let name = super::local::models().into_iter().find(|m| m.id == model).map_or_else(|| "This model".to_string(), |m| m.name);
    let can = super::local::vision_models();
    if can.is_empty() {
        format!("{name} can't see pictures. Send the message without the picture, or switch to a model with vision enabled.")
    } else {
        format!("{name} can't see pictures. Switch to {} to ask about it, or send the message without the picture.", can.join(", "))
    }
}

/// `api_turn`, and then, when the user asked to save something (or stated a fact the reply claims it saved) but the
/// reply has no [[remember:]] line, one short request that writes the line, added to the end of the reply so
/// `finish` saves it like any other. Small local models often just say "Got it." `save`: the user's message, the
/// related saved facts, and the chat as the user wrote it (without this message's extras).
#[allow(clippy::too_many_arguments)]
fn api_reply(f: ApiFormat, base: &str, model: &str, key: &str, msgs: &[Msg], att: &std::path::Path, system: &str, effort: &str,
    pick: crate::core::tools::Pick, web: bool, cancel: &Cancel, save: Option<(&str, &str, &[Msg])>, sink: &dyn Fn(Event)) {
    use std::cell::{Cell, RefCell};
    let (reply, done) = (RefCell::new(String::new()), Cell::new(false));
    api_turn(f, base, model, key, msgs, att, system, effort, pick, web, cancel, &|e: Event| match e {
        Event::Text(t) => { reply.borrow_mut().push_str(&t); sink(Event::Text(t)); }
        Event::Done => done.set(true),
        other => sink(other),
    });
    if !done.get() { return; }
    let reply = reply.into_inner();
    if let Some((user, related, chat)) = save {
        let missing = !reply.contains("[[remember:") && (memory::wants_save(user) || (need::states_fact(user) && memory::claims_saved(&reply)));
        if missing && !cancel.stopped() {
            sink(Event::Status("Saving to memory".into()));
            let lines = memory_lines(f, base, model, key, att, chat, &reply, related);
            if !lines.is_empty() && !cancel.stopped() { sink(Event::Text(format!("\n\n{lines}"))); }
        }
    }
    if !cancel.stopped() { sink(Event::Done); }
}

/// Asks the model, in one plain request, for the save lines the reply left out: `[[forget: old]]` for a fact it
/// corrects, then `[[remember: fact]]`. Empty when there is nothing to save or the request failed.
#[allow(clippy::too_many_arguments)]
fn memory_lines(f: ApiFormat, base: &str, model: &str, key: &str, att: &std::path::Path, chat: &[Msg], reply: &str, related: &str) -> String {
    use std::cell::RefCell;
    let clip = |t: &str| -> String { let t = t.trim(); if t.chars().count() > 600 { format!("{}\u{2026}", t.chars().take(600).collect::<String>()) } else { t.to_string() } };
    let mut convo: Vec<String> = chat.iter().filter(|m| m.role == "user" || m.role == "assistant").rev().take(6)
        .map(|m| format!("{}: {}", if m.role == "user" { "User" } else { "Assistant" }, clip(&m.text))).collect();
    convo.reverse();
    convo.push(format!("Assistant: {}", clip(reply)));
    let saved = if related.trim().is_empty() { String::new() } else { format!("\n\nSaved facts that may relate:{}", related.split_once(':').map_or(related, |x| x.1)) };
    let prompt = format!("The chat so far:\n\n{}{saved}\n\nThe user's last message asks to save something to their memory. Write the lasting fact or \
facts about the user it means, each on its own line as [[remember: the fact in full, under 200 characters, e.g. Your laptop has 16 GB of RAM]]. \
If one corrects a saved fact listed above, write [[forget: that saved fact, copied exactly]] on the line before it, and make the new \
fact the old one with the correction, keeping everything else it said. Write only these lines, \
or NONE if there is nothing to save. Never save passwords, keys or other secrets.", convo.join("\n\n"));
    let mut r = build_request_tools(f, base, model, key, &[Msg::new("user", &prompt)], att, "You keep a short list of facts about the user for their assistant.",
        "", &serde_json::Value::Null, &[], false);
    // A local engine: no thinking first, this is a one-line job.
    if crate::core::local::is_builtin(base) && !crate::core::local::glimmer(model) {
        if let Ok(mut b) = serde_json::from_str::<serde_json::Value>(&r.body) { b["chat_template_kwargs"] = serde_json::json!({"enable_thinking": false}); r.body = b.to_string(); }
    }
    let (text, err) = (RefCell::new(String::new()), RefCell::new(false));
    http::stream(&r, f, &http::HttpCancel::default(), &|e| match e {
        Event::Text(t) => text.borrow_mut().push_str(&t),
        Event::Error(_) => *err.borrow_mut() = true,
        _ => {}
    });
    if err.into_inner() { return String::new(); }
    let text = text.into_inner();
    let (rest, facts) = memory::split_remember(&text);
    let (_, drops) = memory::split_forget(&rest);
    drops.iter().map(|d| format!("[[forget: {d}]]")).chain(facts.iter().map(|x| format!("[[remember: {x}]]"))).collect::<Vec<_>>().join("\n")
}

fn finish(a: &mut App) {
    a.streaming = false;
    a.cancel = None;
    a.steps.clear();
    unsafe { KillTimer(a.hwnd, ID_RENDER); InvalidateRect(a.send_btn, std::ptr::null(), 0); }
    send_tip(a, false);
    // Summary of this reply, kept beside the model name until the next message: total time, and speed.
    let stat = match (a.t0, a.first_tok) {
        (Some(t0), Some(f)) if a.out_chars > 0 => {
            let total = t0.elapsed().as_secs_f32();
            let span = f.elapsed().as_secs_f32();
            let toks = a.out_chars as f32 / 4.0;
            // A reply that lands in one piece has no streaming time to measure, so use the whole wait.
            let rate = toks / if span < 0.5 { total } else { span }.max(0.25);
            // Third stat: every model call's tokens (tool rounds too), as reported; "~" marks an estimate.
            let est = ((a.in_chars + a.out_chars) / 4) as u64;
            LOCAL_STATS.with_borrow(|stats| {
                if stats.generated > 0 { stats.label(total) }
                else { format!("{total:.0}s \u{00B7} {rate:.0} tok/s \u{00B7} {}", a.tally.label(est)) }
            })
        }
        _ => String::new(),
    };
    LAST_STAT.with_borrow_mut(|s| *s = stat);
    tip_for_reply();
    a.t0 = None;
    update_header();
    unsafe { InvalidateRect(a.view, std::ptr::null(), 0); }
    if a.dirty { render_tail(); }
    let (saved, forgot, broad) = save_memory_lines(a);
    // Proposed fixes ([[fix: ...]]) become cards with Run / Skip links; nothing runs until the user clicks and confirms.
    let first_fix = super::fix::next_number(&a.msgs[..a.msgs.len().saturating_sub(1)]);
    if let Some(m) = a.msgs.last_mut().filter(|m| m.role == "assistant" && m.text.contains("[[fix:")) {
        m.text = super::fix::take_from_reply(&m.text, first_fix);
        render_keep();
    }
    if let Some(m) = a.msgs.last() {
        if m.role == "assistant" && !m.text.is_empty() { let _ = history::append(&a.chat, m); }
    }
    // Last: a note is a message too, and it must not land after the reply before the reply is saved.
    let mut done: Vec<String> = vec![];
    if !saved.is_empty() { done.push(format!("Remembered: {}", saved.join("; "))); }
    if !forgot.is_empty() { done.push(format!("Forgot: {}", forgot.join("; "))); }
    if !broad.is_empty() {
        done.push(format!("Nothing removed for: {}. To remove a memory, type: remove <its words> from memories", broad.join("; ")));
    }
    // The user asked to delete a memory but nothing was removed: whatever the reply claims, say what is true.
    let last_user = a.msgs.iter().rev().find(|m| m.role == "user").map(|m| m.text.clone()).unwrap_or_default();
    let wanted = memory::wants_delete(&last_user);
    let replied = a.msgs.last().is_some_and(|m| m.role == "assistant");
    let p = a.cfg.active_profile();
    let mem_on = memory::effective(&p.memory, p.is_login()) == "local";
    if !forgot.is_empty() { memory_changed(done.join(". ")); }
    else if !done.is_empty() { note(done.join(". ")); }
    else if wanted && broad.is_empty() {
        note("Nothing was removed from memory, whatever the reply above says. To delete, type: remove <words> from memories (for example: remove Glide Studio from memories).".into());
    } else if mem_on && replied && memory::wants_save(&last_user) {
        // Same for a save: a reply that says "Got it" saved nothing unless a fact was written.
        note("Nothing was saved to memory, whatever the reply above says. To save a fact, type: remember that <fact> (for example: remember that my HP laptop has 16 GB of RAM).".into());
    }
    // A stopped or failed reply ends the engine; have the next one ready before the next message.
    warm_engine(false);
    if !a.visible {
        a.msgs = Vec::new();
        a.loaded = false;
    } else if a.msgs.last().is_some_and(|m| m.role != "error") {
        // A local model's context nearly full: the older messages are summarized now, before the next message.
        context::after_reply();
    }
}

/// Every account's save lines: the facts go into LitePilot's memory and the lines come out of the reply.
/// Also the delete lines (`[[forget: words]]`), which count only when the user's own message asked to forget or
/// delete something, so text from the web can't wipe memories. Returns the facts saved and the facts forgotten, for a note.
fn save_memory_lines(a: &mut App) -> (Vec<String>, Vec<String>, Vec<String>) {
    let p = a.cfg.active_profile().clone();
    if memory::effective(&p.memory, p.is_login()) == "off" { return (vec![], vec![], vec![]); }
    // Deleting, and changing a saved fact (old one out, corrected one in), only when the user asked for it.
    let user = a.msgs.iter().rev().find(|m| m.role == "user").map(|m| m.text.clone()).unwrap_or_default();
    let Some(m) = a.msgs.last_mut() else { return (vec![], vec![], vec![]) };
    if m.role != "assistant" { return (vec![], vec![], vec![]); }
    let (kept, facts) = memory::split_remember(&m.text);
    let (kept, drops) = memory::split_forget(&kept);
    // A correction the user gave ("it has 16 GB", "add that to memory") swaps the old fact for the new one: a delete
    // line counts there too, but only beside a save line, so it replaces rather than wipes.
    let asked = memory::asks_change(&user) || (!facts.is_empty() && drops.len() <= facts.len() && (memory::wants_save(&user) || need::states_fact(&user)));
    if facts.is_empty() && drops.is_empty() { return (vec![], vec![], vec![]); }
    m.text = kept;
    let mut list = memory_store::load(&mem_dir());
    let before = list.clone();
    // Old facts out first, then the new ones in: a correction's new fact often shares the words that remove the old.
    // Each line removes only the few memories it names; one that names many (or only says "that") removes nothing.
    let mut forgot: Vec<String> = vec![];
    let mut broad: Vec<String> = vec![];
    if asked {
        for q in &drops {
            match memory::forget_named(&mut list, q, Some(memory::MAX_FORGET)) {
                Ok(gone) => forgot.extend(gone),
                Err(memory::ForgetErr::TooMany(n)) => broad.push(format!("\u{201C}{q}\u{201D} matches {n} memories, too many to remove at once")),
                // Said honestly, so a reply that claims it deleted something can't hide that nothing was.
                Err(_) => broad.push(format!("no saved memory matches \u{201C}{q}\u{201D}")),
            }
        }
    }
    let mut saved: Vec<String> = facts.iter().filter_map(|f| memory::add(&mut list, f).ok()).collect();
    let changed = !saved.is_empty();
    // A fact already in the list is still the user's answer to "save that"; it shows as kept, not as a failure.
    if !changed {
        if let Some(f) = facts.first().filter(|f| memory::add(&mut list.clone(), f) == Err("Already remembered.".into())) { saved.push(format!("{f} (already saved)")); }
    }
    if (changed || !forgot.is_empty()) && !memory_store::save(&mem_dir(), &list) { note("Couldn't save the memory file.".into()); return (vec![], vec![], vec![]); }
    if !forgot.is_empty() { a.mem_undo = Some(before); }
    render_keep();
    (saved, forgot, broad)
}

/// One reply from an API account, with tools (core::tools): the ones `pick` holds (web search only while Settings
/// allows it), called the provider's own way. A model that got none (or not the ones it needs) replies with only
/// [[tools]] and gets all of them. Each round streams the model's words; when it calls tools they run, their results
/// go back, and it carries on, at most MAX_ROUNDS rounds (the last must answer). A provider that refuses tools gets
/// the message again without them.
#[allow(clippy::too_many_arguments)]
fn api_turn(f: ApiFormat, base: &str, model: &str, key: &str, msgs: &[Msg], att: &std::path::Path, system: &str, effort: &str, mut pick: crate::core::tools::Pick, web: bool, cancel: &Cancel, sink: &dyn Fn(Event)) {
    use crate::core::tools::{self as t, Acc, Pick};
    use std::cell::{Cell, RefCell};
    let users: Vec<&str> = msgs.iter().filter(|m| m.role == "user").map(|m| m.text.as_str()).collect();
    let mut turn = super::tools::Turn::new(&users);
    let mut after: Vec<serde_json::Value> = vec![];
    let local_opts = (crate::core::local::is_builtin(base) && crate::core::local::glimmer(model))
        .then(|| crate::core::local::Settings::load(&data_dir()).opts(model));
    let effort = local_opts.as_ref().map_or(effort, |o| o.reasoning.as_str());
    let (mut with_tools, mut asked, mut round, mut nudged) = (true, false, 0, false);
    let mut sys = system.to_string();
    sink(Event::Phase("Waiting for reply".into()));
    loop {
        let last = round + 1 >= t::MAX_ROUNDS;
        let list = if with_tools && pick.any() { t::format(f, &t::specs(&pick)) } else { serde_json::Value::Null };
        let has_tools = !list.is_null();
        // Until it has asked once, a reply may be just [[tools]]: held back from the screen while it could be.
        let may_ask = with_tools && !asked && !pick.is_all();
        let this_sys = if last && has_tools { format!("{sys}\n\nTools are finished for this reply: answer now from what they returned, and say what you couldn't find.") } else { sys.clone() };
        let r = build_request_tools(f, base, model, key, msgs, att, &this_sys, effort, &list, &after, last && has_tools);
        let acc = RefCell::new(Acc::default());
        let failed: RefCell<Option<String>> = RefCell::new(None);
        // Some models (DeepSeek) write a tool call as text when tools are refused: nothing from its marker on is shown.
        // A trailing "<" waits for the next piece, which may show it starts that marker.
        let (cut, shown) = (Cell::new(false), Cell::new(0usize));
        // Words go on screen as they come; tool-call pieces, reasoning, the end and errors are kept until the round ends.
        http::stream(&r, f, &cancel.http, &|e: Event| match e {
            Event::ToolDelta { index, id, name, args } => acc.borrow_mut().add(index, &id, &name, &args),
            Event::Reasoning(x) => acc.borrow_mut().reasoning.push_str(&x),
            Event::Text(x) => {
                let mut a = acc.borrow_mut();
                if cut.get() { return; }
                a.text.push_str(&x);
                if let Some(i) = a.text.find("<\u{FF5C}") { cut.set(true); a.text.truncate(i); }
                if may_ask && shown.get() == 0 && need::maybe_tag(&a.text) { return; }
                let end = if !cut.get() && a.text.ends_with('<') { a.text.len() - 1 } else { a.text.len() };
                if end > shown.get() { sink(Event::Text(a.text[shown.get()..end].to_string())); shown.set(end); }
            }
            Event::Done => {}
            Event::Error(m) => *failed.borrow_mut() = Some(m),
            other => sink(other),
        });
        if cancel.stopped() { return; }
        // The model asked for its tools: the message goes again with all of them, the tag never shown.
        if may_ask && shown.get() == 0 && need::ask(&acc.borrow().text) == Some(need::Ask::Search) && failed.borrow().is_none() {
            asked = true;
            let recent: Vec<&str> = users.iter().rev().take(3).copied().collect();
            pick = Pick::asked(&recent, web);
            sys += &t::usage(&pick);
            sink(Event::Status("Getting tools".into()));
            continue;
        }
        { let a = acc.borrow(); if a.text.len() > shown.get() { sink(Event::Text(a.text[shown.get()..].to_string())); } }
        if let Some(m) = failed.into_inner() {
            let l = m.to_lowercase();
            let refused_tools = has_tools && after.is_empty() && acc.borrow().text.is_empty() && (l.contains("tool") || l.contains("function"));
            if refused_tools { with_tools = false; continue; }
            return sink(Event::Error(m));
        }
        let a = acc.into_inner();
        let calls = a.calls();
        // A thinking model (Gemma, Qwen) sometimes writes its whole answer in its private reasoning and sends an empty
        // reply after reading tool results: it's asked once more for the answer itself.
        if calls.is_empty() && !last && !nudged && !after.is_empty() && a.text.trim().is_empty() {
            nudged = true;
            sys += "

Now write your answer for the user as normal text, using the tool results above.";
            continue;
        }
        if calls.is_empty() || last {
            if a.text.trim().is_empty() { sink(Event::Text("I couldn't finish looking that up. Try asking in other words.".into())); }
            return sink(Event::Done);
        }
        let results: Vec<String> = calls.iter().map(|c| {
            sink(Event::Status(t::status(&c.name).into()));
            super::tools::run(c, &mut turn)
        }).collect();
        if cancel.stopped() { return; }
        // Words before the calls stay; the answer that follows starts on a new paragraph.
        if !a.text.trim().is_empty() { sink(Event::Text("\n\n".into())); }
        after.extend(t::assistant_turn(f, &a.text, &a.reasoning, &calls));
        after.extend(t::result_turns(f, &calls, &results));
        round += 1;
    }
}

/// What an API account's instructions get for this message, on top of memory: the fix rule for a PC problem, and
/// the local date and time (as the sign-in accounts get it) for a question about time or a stated fact or event,
/// so it is saved with its date.
fn api_extras(last_user: &str, mode: &str) -> String {
    let mut s = String::new();
    if crate::core::fix::wanted(last_user) { s += crate::core::fix::RULE; }
    if mode != "off" && memory::wants_save(last_user) { s += need::SAVE_NOW; }
    if need::about_time(last_user) || (mode != "off" && need::states_fact(last_user)) { s += &super::turn_plan::now_line(); }
    s
}

#[cfg(test)]
mod api_extras_tests {
    #[test]
    fn api_accounts_get_the_time_when_asked() {
        for m in ["What time is it", "what's the date today?", "how many days until Friday"] {
            assert!(super::api_extras(m, "local").contains("Local date and time now"), "{m}");
        }
        assert!(!super::api_extras("write me a poem about the sea?", "local").contains("Local date"));
        assert!(super::api_extras("my wifi keeps dropping, can you fix it?", "off").contains("[[fix:"));
    }
}

/// ChatGPT accounts can't all use every model, and Codex's own default may be one this account can't.
fn model_refused(t: &str) -> bool {
    let l = t.to_ascii_lowercase();
    l.contains("model") && (l.contains("not supported") || l.contains("does not exist") || l.contains("not available") || l.contains("not found") || l.contains("access"))
}

/// Picks the next model Codex lists that hasn't failed for this message, remembers it, and sends again.
fn retry_with_other_model(err: &str) -> bool {
    let a = app();
    let p = a.cfg.active_profile().clone();
    if p.kind != "codex" { return false; }
    if !p.model.is_empty() { a.tried.push(p.model.clone()); }
    // The refused name is usually quoted in the error; skip it too.
    let models = cli::codex_models();
    if let Some(m) = models.iter().find(|m| err.contains(m.as_str())) { a.tried.push(m.clone()); }
    let Some(next) = models.into_iter().find(|m| !a.tried.contains(m)) else { return false };
    if a.tried.len() > 4 { return false; }
    // Undo the attempt: the empty reply and the user's message, which send() adds again.
    a.msgs.pop();
    let Some(user) = a.msgs.pop() else { return false };
    let _ = history::drop_last(&a.chat);
    finish(a);
    if let Some(x) = a.cfg.profiles.iter_mut().find(|x| x.id == p.id) { x.model = next.clone(); }
    save_config();
    update_header();
    let gone = if p.model.is_empty() { "The default model".to_string() } else { p.model.clone() };
    a.msgs.push(Msg::new("note", format!("{gone} isn't available on this account, so LitePilot switched to {next}.")));
    let _ = history::append(&a.chat, a.msgs.last().unwrap());
    let typed = thumbs::restore(&user.text);
    set_text(a.input, &typed);
    send();
    true
}

fn on_event(gen: u64, e: Event) {
    let a = app();
    if gen != a.gen || !a.streaming { return; }
    match e {
        Event::Text(t) => {
            if let Some(m) = a.msgs.last_mut() { m.text.push_str(&t); }
            a.out_chars += t.chars().count();
            if a.first_tok.is_none() { a.first_tok = Some(std::time::Instant::now()); }
            a.dirty = true;
        }
        Event::Status(t) => add_step(a, t),
        Event::Phase(t) => set_phase(a, t),
        Event::Tokens(n) => a.tally.add(n),
        Event::LocalStats(stats) => LOCAL_STATS.with_borrow_mut(|total| total.merge(stats)),
        Event::Context(n) => context::reported(n),
        // Tool-call pieces and reasoning are used by the API account's tool loop and never reach the window.
        Event::ToolDelta { .. } | Event::Reasoning(_) => {}
        Event::Done => { a.tried.clear(); finish(a) }
        Event::Error(t) => {
            if !model_refused(&t) { a.tried.clear(); }
            if model_refused(&t) && a.msgs.last().is_some_and(|m| m.text.is_empty()) && retry_with_other_model(&t) { return; }
            if a.msgs.last().is_some_and(|m| m.text.is_empty()) {
                a.msgs.pop();
                a.dirty = false;
                if a.visible { unsafe { SendMessageW(a.view, EM_SETSEL_, a.stream_start as usize, -1); } set_selection_empty(a.view); }
            }
            finish(a);
            if a.visible {
                let m = Msg::new("error", t.clone());
                stream_in(a.view, text_len(a.view), &message_rtf(a, &m, false));
                scroll_bottom(a.view);
                a.msgs.push(m);
                // Too long for a local model's context: older messages are summarized and the message sent again.
                context::too_long(&t);
            }
        }
    }
}

fn set_selection_empty(view: HWND) {
    let e = [0u16];
    unsafe { SendMessageW(view, EM_REPLACESEL, 0, e.as_ptr() as isize); }
}

/// Stops any reply, keeping what arrived so far.
fn stop() {
    let a = app();
    if !a.streaming { return; }
    if let Some(c) = a.cancel.take() { c.cancel(); }
    a.gen += 1;
    finish(a);
}

fn open_chat(path: PathBuf) {
    stop();
    LAST_STAT.with_borrow_mut(|s| s.clear());
    clear_tip();
    images::close_viewer();
    let a = app();
    a.chat = path;
    a.msgs = history::load(&a.chat);
    a.loaded = true;
    render_all();
    // Another chat: a clean engine (Claude) or conversation (Codex) is made ready now, not at its first message.
    warm_engine(true);
}

fn step_history(delta: i32) {
    let a = app();
    let list = history::list(&a.data.join("chats"));
    let pos = list.iter().position(|p| *p == a.chat).map_or(list.len() as i32, |p| p as i32) + delta;
    if pos >= 0 && (pos as usize) < list.len() {
        open_chat(list[pos as usize].clone());
    }
}

/// The keys bound to an action, or empty when it has none.
pub fn key_of(id: &str) -> String {
    keys::resolve(&app().cfg.keys).into_iter().find(|x| x.0 == id).map_or(String::new(), |x| keys::format(&x.1))
}

/// Runs a typed "remember that ..." or "forget ..." against the Local memory and says what happened.
fn memory_command(cmd: memory::Cmd) {
    let a = app();
    // Opening the lists in Settings changes nothing here.
    match cmd {
        memory::Cmd::Manage => return super::settings::open_memory_page(false),
        memory::Cmd::Tidy => return super::settings::open_memory_page(true),
        _ => {}
    }
    let mut list = memory_store::load(&mem_dir());
    let before = list.clone();
    let every = matches!(cmd, memory::Cmd::ForgetEvery(_));
    let done = match cmd {
        memory::Cmd::Manage | memory::Cmd::Tidy => return,
        memory::Cmd::Remember(f) => match memory::add(&mut list, &f) { Ok(f) => format!("Remembered: {f}"), Err(e) => return note(e) },
        // Everything, on an explicit "delete all memories".
        memory::Cmd::Forget(q) | memory::Cmd::ForgetEvery(q) if q.is_empty() => {
            let gone = memory::forget(&mut list, "");
            if gone.is_empty() { return note("Memory is already empty.".into()); }
            format!("Forgot all {} memories", gone.len())
        }
        memory::Cmd::Forget(q) | memory::Cmd::ForgetEvery(q) => {
            // "everything about X" removes every match; a plain delete only the few it names.
            match memory::forget_named(&mut list, &q, (!every).then_some(memory::MAX_FORGET)) {
                Ok(gone) => format!("Forgot: {}", gone.join("; ")),
                Err(memory::ForgetErr::NoMatch) => return note(format!("Nothing in memory matches \u{201C}{q}\u{201D}.")),
                Err(memory::ForgetErr::Vague) => return note("Say which memory to remove in a few of its words, for example: remove Glide Studio from memories. Nothing was removed.".into()),
                Err(memory::ForgetErr::TooMany(n)) => return note(format!("\u{201C}{q}\u{201D} matches {n} memories, so nothing was removed. Use more of its words, or to remove all {n}, type: remove everything about {q} from memories")),
            }
        }
    };
    if !memory_store::save(&mem_dir(), &list) { return note("Couldn't save the memory file.".into()); }
    a.mem_undo = Some(before);
    memory_changed(done);
}

/// After any change to the memory list: says so in the chat and gets the engine ready with the new list.
pub fn memory_changed(done: String) {
    let a = app();
    let undo = key_of("memory_undo");
    let undo = if undo.is_empty() || a.mem_undo.is_none() { String::new() } else { format!(" {undo} undoes it.") };
    let p = a.cfg.active_profile();
    let off = match memory::effective(&p.memory, p.is_login()) {
        "off" => " Memory is off for this account, so it isn't used here.",
        _ => "",
    };
    note(format!("{done}.{undo}{off}"));
    warm_engine(false);
}

/// Settings changed the list itself, so an older undo would bring back something the user just edited.
pub fn forget_memory_undo() { app().mem_undo = None; }

fn memory_undo() {
    let a = app();
    let Some(prev) = a.mem_undo.take() else { return note("Nothing to undo in memory.".into()) };
    if memory_store::save(&mem_dir(), &prev) { memory_changed("Memory change undone".into()); } else { note("Couldn't save the memory file.".into()); }
}

/// A small line in the chat saying what changed. Shown and saved, never sent to the model.
fn note(text: String) {
    let a = app();
    if a.streaming { return; }
    // Replace a note that nothing has followed yet, so quick changes don't stack up.
    if a.msgs.last().is_some_and(|m| m.role == "note") { a.msgs.pop(); let _ = history::drop_last(&a.chat); }
    let m = Msg::new("note", text);
    if !a.msgs.is_empty() { let _ = history::append(&a.chat, &m); }
    a.msgs.push(m);
    if a.visible { render_keep(); }
}

pub fn show_note(text: &str) { note(text.to_string()); }

pub fn changed_profile() {
    save_config();
    update_header();
    preload_local();
    note(format!("Now using {}", profile_label(app().cfg.active_profile())));
    let p = app().cfg.active_profile();
    if p.is_login() { super::updater::check_engine(&p.kind); }
}

/// Called on the UI thread after an engine update finishes and its model list has been refreshed.
pub fn on_engine_updated(kind: &str, label: &str) {
    update_header();
    let ver = cli::engine_version(kind).unwrap_or_default();
    let suffix = if ver.is_empty() { String::new() } else { format!(" to {ver}") };
    note(format!("{label} updated{suffix}."));
}

/// A local model was picked: load it now, with the bar in the chip showing how far along it is.
pub fn preload_local() {
    let a = app();
    let p = a.cfg.active_profile();
    if !crate::core::local::is_builtin(&p.base_url) || p.model.is_empty() { return; }
    super::local::preload(&p.model);
    watch_loading();
}

/// Keeps the chip redrawing while a local model loads (also when a message started the load).
pub fn watch_loading() { unsafe { SetTimer(app().hwnd, ID_LOADBAR, 150, None); } }

/// All models a login account offers (without "Default" and before hiding any in Settings).
pub fn all_login_models(p: &Profile) -> Vec<(String, String)> {
    if p.kind == "claude" {
        [("Opus", "opus"), ("Sonnet", "sonnet"), ("Haiku", "haiku")].iter().map(|m| (m.0.to_string(), m.1.to_string())).collect()
    } else if p.kind == "gemini" {
        cli::refresh_gemini_models();
        let mut v: Vec<(String, String)> = cli::gemini_groups().into_iter().map(|g| (g.name, g.key)).collect();
        if !p.model.is_empty() && !v.iter().any(|m| m.1 == p.model) { v.insert(0, (p.model.clone(), p.model.clone())); }
        v
    } else if p.kind == "meta" {
        cli::refresh_muse_models();
        let mut v: Vec<(String, String)> = cli::muse_models().into_iter().map(|id| (cli::muse_label(&id), id)).collect();
        if !p.model.is_empty() && !v.iter().any(|m| m.1 == p.model) { v.insert(0, (cli::muse_label(&p.model), p.model.clone())); }
        v
    } else {
        cli::refresh_codex_models();
        let mut v: Vec<(String, String)> = cli::codex_models().into_iter().map(|m| (m.clone(), m)).collect();
        if !p.model.is_empty() && !v.iter().any(|m| m.1 == p.model) { v.insert(0, (p.model.clone(), p.model.clone())); }
        v
    }
}

pub fn model_list(p: &Profile) -> Vec<(String, String)> {
    if !p.is_login() {
        // API accounts: the models the provider listed for this key (see core::models), with the current one kept even if unlisted.
        return api_models(p).into_iter().map(|m| (m.name, m.id)).collect();
    }
    let hide = crate::core::models::hidden(&app().data, &p.id);
    std::iter::once(("Default".to_string(), String::new()))
        .chain(all_login_models(p).into_iter().filter(|(_, id)| *id == p.model || !hide.contains(id)))
        .collect()
}

/// An API account's models that show in the menus: the ones the provider listed minus the ones the user hid,
/// and always the one in use (even if hidden or not listed).
pub fn api_models(p: &Profile) -> Vec<crate::core::models::Found> {
    use crate::core::models::{self, Found};
    let hide = models::hidden(&app().data, &p.id);
    let mut v: Vec<Found> = models::load(&app().data, &p.id).into_iter().filter(|m| m.id == p.model || !hide.contains(&m.id)).collect();
    if !p.model.is_empty() && !v.iter().any(|m| m.id == p.model) {
        let f = if p.kind == "anthropic" { ApiFormat::Anthropic } else { ApiFormat::OpenAi };
        v.insert(0, Found { id: p.model.clone(), name: p.model.clone(), format: f, base: p.base_url.clone(), vendor: models::vendor(&p.model, None), efforts: None });
    }
    v
}

/// The efforts the account can step through in the menu, "Default" (empty) first: Low to High for Claude and ChatGPT,
/// and for an API account whatever the model in use accepts (none at all for a model that doesn't reason).
pub fn effort_choices(p: &Profile) -> Vec<String> {
    if crate::core::local::is_builtin(&p.base_url) && crate::core::local::glimmer(&p.model) {
        return crate::core::local::EFFORTS.map(String::from).to_vec();
    }
    let mut v = vec![String::new()];
    if p.kind == "gemini" {
        // The effort levels the chosen model has (none for a model without variants, or on Default).
        if let Some(g) = cli::gemini_groups().into_iter().find(|g| g.key == p.model) { v.extend(g.efforts.into_iter().map(|e| e.0)); }
    } else if p.kind == "meta" { v.extend(["minimal", "low", "medium", "high", "xhigh", "max"].map(String::from)); }
    else if p.is_login() { v.extend(["low", "medium", "high"].map(String::from)); }
    else { v.extend(crate::core::models::efforts_for(&app().data, &p.id, &p.model)); }
    v
}

/// Asks an API account's provider which models its key can use and saves the answer. Blocks: call it off the window thread.
pub fn find_models(p: &Profile, key: &str, data: &std::path::Path) -> Result<Vec<crate::core::models::Found>, String> {
    use crate::core::models;
    let f = if p.kind == "anthropic" { ApiFormat::Anthropic } else { ApiFormat::OpenAi };
    let mut headers = vec![];
    if f == ApiFormat::Anthropic { headers.push(("x-api-key".to_string(), key.to_string())); headers.push(("anthropic-version".to_string(), "2023-06-01".to_string())); }
    else if !key.is_empty() { headers.push(("Authorization".to_string(), format!("Bearer {key}"))); }
    // Why a list failed is kept next to the list (never the key: anything key-like is blanked), for Settings and for fixing it.
    let why = data.join(format!("models-error-{}.txt", p.id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect::<String>()));
    let fail = |e: String| { let _ = std::fs::write(&why, crate::core::diag::redact(&e)); Err(e) };
    // Built-in local models: the GGUF files on this PC, no server needed to list them.
    if crate::core::local::is_builtin(&p.base_url) {
        let list: Vec<models::Found> = super::local::models().into_iter().map(|g| models::Found {
            vendor: models::vendor(&g.name, None), id: g.id, name: g.name, format: ApiFormat::OpenAi, base: crate::core::local::BASE_URL.into(), efforts: Some(vec![]),
        }).collect();
        if list.is_empty() { return fail("No GGUF model files were found. Download models with LM Studio, or put .gguf files in LitePilot's models folder.".into()); }
        let _ = std::fs::remove_file(&why);
        models::save(data, &p.id, &list);
        return Ok(list);
    }
    let body = match http::get_text(&models::list_url(&p.base_url), &headers) { Ok(b) => b, Err(e) => return fail(e) };
    let list = models::parse(&body, f, &p.base_url);
    if list.is_empty() {
        return fail(format!("The provider answered, but listed no models this app can use. It sent: {}", body.chars().take(400).collect::<String>()));
    }
    let _ = std::fs::remove_file(&why);
    models::save(data, &p.id, &list);
    Ok(list)
}

/// Quietly refreshes an API account's saved model list if it is old or missing (the model menu calls this when it opens).
pub fn refresh_models_if_stale(p: &Profile) {
    if p.is_login() || p.base_url.is_empty() { return; }
    // Local models: the files on disk, looked at again each time (new downloads show up, deleted ones go).
    if crate::core::local::is_builtin(&p.base_url) { let a = app(); if super::local::sync_profile(&mut a.cfg, &a.data) { save_config(); } return; }
    let (p, data, key) = (p.clone(), app().data.clone(), secrets::get(&p.id));
    if !crate::core::models::stale(&data, &p.id) { return; }
    std::thread::spawn(move || { let _ = find_models(&p, &key, &data); });
}

fn cycle_model() {
    let a = app();
    let p = a.cfg.active_profile().clone();
    let ms = model_list(&p);
    if ms.is_empty() || (!p.is_login() && ms.len() < 2) { return next_profile(); }
    let i = ms.iter().position(|m| m.1 == p.model).map_or(0, |i| (i + 1) % ms.len());
    if let Some(x) = a.cfg.profiles.iter_mut().find(|x| x.id == p.id) { x.model = ms[i].1.clone(); }
    changed_profile();
}

fn cycle_effort() {
    let a = app();
    let p = a.cfg.active_profile().clone();
    let all = effort_choices(&p);
    let i = all.iter().position(|e| *e == p.effort).map_or(0, |i| (i + 1) % all.len());
    if let Some(x) = a.cfg.profiles.iter_mut().find(|x| x.id == p.id) { x.effort = all[i].clone(); }
    changed_profile();
}

/// Copies the whole chat with each turn labelled: "User:" and "AI:".
fn copy_chat() {
    let a = app();
    let text = a.msgs.iter().filter(|m| (m.role == "user" || m.role == "assistant") && !m.text.trim().is_empty())
        .map(|m| format!("{}:\n{}", if m.role == "user" { "User" } else { "AI" }, m.text.trim()))
        .collect::<Vec<_>>().join("\n\n");
    if !text.is_empty() && copy_to_clipboard(&text) {
        set_text(a.header, "Copied");
        unsafe { SetTimer(a.hwnd, ID_COPIED, 1200, None); }
    }
}

fn copy_last_reply() {
    let a = app();
    let Some(m) = a.msgs.iter().rev().find(|m| m.role == "assistant") else { return };
    if copy_to_clipboard(&m.text) {
        set_text(a.header, "Copied");
        unsafe { SetTimer(a.hwnd, ID_COPIED, 1200, None); }
    }
}

pub fn next_profile() {
    let a = app();
    // Signed-out accounts are skipped; with no other signed-in account there is nothing to switch to.
    let Some(next) = crate::core::config::next_account(&a.cfg.profiles, &a.cfg.active, super::signin::usable, false) else { return };
    a.cfg.active = next;
    changed_profile();
}

fn copy_last_block() {
    let a = app();
    let n = code::len();
    if n == 0 { return; }
    if code::lookup(&format!("https://litepilot.invalid/copy/{}", n - 1)).is_some_and(|b| copy_to_clipboard(&b)) {
        set_text(a.header, "Copied");
        unsafe { SetTimer(a.hwnd, ID_COPIED, 1200, None); }
    }
}

unsafe fn tip_info(a: &App, ctl: HWND, text: &[u16]) -> TTTOOLINFOW {
    let mut t: TTTOOLINFOW = std::mem::zeroed();
    t.cbSize = std::mem::size_of::<TTTOOLINFOW>() as u32;
    t.uFlags = 0x1 | 0x10; // TTF_IDISHWND | TTF_SUBCLASS
    t.hwnd = a.hwnd;
    t.uId = ctl as usize;
    t.lpszText = text.as_ptr() as *mut u16;
    t
}

fn pin_tip_text() -> Vec<u16> {
    w(if app().cfg.on_top { "Keep on top: on (Ctrl+T)" } else { "Keep on top: off (Ctrl+T)" })
}

fn toggle_on_top() {
    let a = app();
    a.cfg.on_top = !a.cfg.on_top;
    save_config();
    unsafe {
        SetWindowPos(a.hwnd, if a.cfg.on_top { HWND_TOPMOST } else { HWND_NOTOPMOST }, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        InvalidateRect(a.pin_btn, std::ptr::null(), 0);
        let text = pin_tip_text();
        let t = tip_info(a, a.pin_btn, &text);
        SendMessageW(a.tip, 0x439, 0, &t as *const _ as isize); // TTM_UPDATETIPTEXTW
    }
}

fn open_link(nm: *const ENLINK) {
    let a = app();
    unsafe {
        let l = std::ptr::read_unaligned(nm);
        if l.msg != WM_LBUTTONUP { return; }
        let n = (l.chrg.cpMax - l.chrg.cpMin).clamp(0, 4096) as usize;
        let mut b = vec![0u16; n + 1];
        let tr = TEXTRANGEW { chrg: l.chrg, lpstrText: b.as_mut_ptr() };
        SendMessageW(a.view, EM_GETTEXTRANGE_, 0, &tr as *const _ as isize);
        let text = String::from_utf16_lossy(&b[..n]);
        // Run / Skip on a proposed fix: never opened, handled here (the label maps to its address in the Markdown).
        let fix_url = if super::fix::is_fix_link(&text) { Some(text.clone()) } else {
            let needle = format!("[{text}](");
            a.msgs.iter().rev().find_map(|m| { let i = m.text.find(&needle)? + needle.len(); Some(m.text[i..].split(')').next()?.to_string()) })
                .filter(|u| super::fix::is_fix_link(u))
        };
        if let Some(u) = fix_url {
            if let Some(msg) = super::fix::on_link(a.hwnd, &u) { note(msg); }
            return;
        }
        if code::is_copy_link(&text) {
            if code::lookup(&text).is_some_and(|b| copy_to_clipboard(&b)) {
                set_text(a.header, "Copied");
                SetTimer(a.hwnd, ID_COPIED, 1200, None);
            }
            return;
        }
        // RichEdit may return the visible label, so look it up in the source Markdown.
        let needle = format!("[{text}](");
        let url = a.msgs.iter().rev().find_map(|m| {
            let i = m.text.find(&needle)? + needle.len();
            Some(m.text[i..].split(')').next()?.to_string())
        }).unwrap_or(text);
        if url.starts_with("https://") || url.starts_with("http://") {
            ShellExecuteW(std::ptr::null_mut(), w("open").as_ptr(), w(&url).as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL);
        }
    }
}

unsafe fn child(class: &str, style: u32, parent: HWND, id: usize, font: HFONT) -> HWND {
    let h = CreateWindowExW(0, w(class).as_ptr(), std::ptr::null(), WS_CHILD | WS_VISIBLE | style,
        0, 0, 10, 10, parent, id as HMENU, GetModuleHandleW(std::ptr::null()), std::ptr::null());
    SendMessageW(h, WM_SETFONT, font as usize, 1);
    h
}

/// Applies the theme, font, and text size to the popup. Old GDI objects are released first.
/// Dark or light pop-up menus to match the theme. Uses uxtheme's SetPreferredAppMode (ordinal 135),
/// which Windows' own apps use; if it is missing, menus simply stay light.
fn menu_theme(dark: bool) {
    unsafe {
        let ux = LoadLibraryW(w("uxtheme.dll").as_ptr());
        if ux.is_null() { return; }
        if let Some(f) = GetProcAddress(ux, 135 as *const u8) {
            let set: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            set(if dark { 2 } else { 3 }); // ForceDark / ForceLight
        }
        if let Some(f) = GetProcAddress(ux, 136 as *const u8) {
            let flush: unsafe extern "system" fn() = std::mem::transmute(f);
            flush();
        }
    }
}

pub fn apply_appearance() {
    let a = app();
    unsafe {
        a.theme = theme(&a.cfg);
        menu_theme(a.theme.bg < 0x808080);
        DeleteObject(a.bg_brush as _);
        DeleteObject(a.field_brush as _);
        a.bg_brush = CreateSolidBrush(a.theme.bg);
        a.field_brush = CreateSolidBrush(a.theme.code);
        let dpi = GetDpiForWindow(a.hwnd).max(96) as i32;
        let px = a.theme.size as i32 * 5 / 7; // half-points to the popup's chrome size at 96 DPI
        let old_font = a.font;
        a.font = CreateFontW(-(px * dpi / 96), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, w(&a.theme.font).as_ptr());
        for c in [a.view, a.input, a.header] { SendMessageW(c, WM_SETFONT, a.font as usize, 1); }
        if !old_font.is_null() { DeleteObject(old_font as _); }
        title_colors(a.hwnd, &a.theme);
        let scroll = w(if a.theme.bg < 0x808080 { "DarkMode_Explorer" } else { "Explorer" });
        for c in [a.view, a.input] { SetWindowTheme(c, scroll.as_ptr(), std::ptr::null()); }
        SendMessageW(a.view, EM_SETBKGNDCOLOR_, 0, a.theme.bg as isize);
        style_edit(a.input, &a.theme);
        update_header();
        if a.visible { render_keep(); }
        RedrawWindow(a.hwnd, std::ptr::null(), std::ptr::null_mut(), RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN);
    }
}

thread_local! { static LAST_DIR: Cell<Option<bool>> = const { Cell::new(None) }; }

/// Sets the reading order of the paragraph the caret is in from its first letter: right-to-left for Arabic, Hebrew and
/// similar scripts, left-to-right for everything else (including an empty box). PARAFORMAT2 with PFM_RTLPARA.
unsafe fn auto_direction(h: HWND) {
    let text: Vec<u16> = get_text(h).encode_utf16().collect();
    let mut sel = [0i32; 2];
    SendMessageW(h, 0x434, 0, sel.as_mut_ptr() as isize); // EM_EXGETSEL
    let caret = sel[0].max(0) as usize;
    let (mut start, mut para) = (0usize, &text[..]);
    for p in text.split(|c| *c == 13 || *c == 10) {
        para = p;
        if caret <= start + p.len() { break; }
        start += p.len() + 1;
    }
    let right_to_left = rtf::rtl(&String::from_utf16_lossy(para));
    // Setting the paragraph format makes the box lay out and repaint its text, so it is done only when the
    // direction actually changes (doing it on every key press made the words flicker as you typed).
    if text.is_empty() { LAST_DIR.set(None); }
    if LAST_DIR.get() == Some(right_to_left) && h == app().input { return; }
    if h == app().input { LAST_DIR.set(Some(right_to_left)); }
    let mut pf = [0u8; 188]; // sizeof(PARAFORMAT2)
    pf[..4].copy_from_slice(&188u32.to_le_bytes());
    pf[4..8].copy_from_slice(&0x0001_0000u32.to_le_bytes()); // dwMask = PFM_RTLPARA
    pf[10..12].copy_from_slice(&(right_to_left as u16).to_le_bytes()); // wEffects = PFE_RTLPARA or 0
    SendMessageW(h, 0x447, 0, pf.as_ptr() as isize); // EM_SETPARAFORMAT
}

unsafe fn style_edit(h: HWND, t: &rtf::Theme) {
    auto_direction(h);
    SendMessageW(h, EM_SETBKGNDCOLOR_, 0, t.code as isize);
    let mut cf: CHARFORMATW = std::mem::zeroed();
    cf.cbSize = std::mem::size_of::<CHARFORMATW>() as u32;
    cf.dwMask = CFM_COLOR;
    cf.crTextColor = t.text;
    SendMessageW(h, EM_SETCHARFORMAT_, 4, &cf as *const _ as isize);
}

pub fn close_running() {
    unsafe {
        let h = FindWindowW(w(CLASS).as_ptr(), std::ptr::null());
        if !h.is_null() {
            PostMessageW(h, WM_QUIT_APP, 0, 0);
            std::thread::sleep(std::time::Duration::from_millis(400));
        }
    }
}

pub fn run(show_now: bool) {
    unsafe {
        CreateMutexW(std::ptr::null(), 0, w("LitePilot.SingleInstance").as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let h = FindWindowW(w(CLASS).as_ptr(), std::ptr::null());
            if show_now && !h.is_null() { PostMessageW(h, WM_HOTKEY, 3, 0); }
            return;
        }
        LoadLibraryW(w("msftedit.dll").as_ptr());
        let inst = GetModuleHandleW(std::ptr::null());
        let cn = w(CLASS);
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(wndproc);
        wc.hInstance = inst;
        wc.lpszClassName = cn.as_ptr();
        wc.hCursor = LoadCursorW(std::ptr::null_mut(), IDC_ARROW);
        wc.hIcon = app_icon(false);
        RegisterClassW(&wc);

        let data = data_dir();
        let mut cfg = Config::load(&data.join("config.json"));
        // Local models on this PC (LM Studio's and others) appear by themselves in the model menu.
        if super::local::sync_profile(&mut cfg, &data) { let _ = cfg.save(&data.join("config.json")); }
        // On by default: make sure the Run entry exists (and points at this exe) unless the user turned it off.
        if cfg.start_with_windows { set_autostart(true); }
        let th = theme(&cfg);
        menu_theme(th.bg < 0x808080);
        let bg_brush = CreateSolidBrush(th.bg);
        let chats = data.join("chats");
        let chat = history::list(&chats).pop().unwrap_or_else(|| history::new_chat_path(&chats));
        APP.store(Box::into_raw(Box::new(App {
            hwnd: std::ptr::null_mut(), header: std::ptr::null_mut(), view: std::ptr::null_mut(), input: std::ptr::null_mut(), btn: std::ptr::null_mut(),
            settings: std::ptr::null_mut(), cfg, data, msgs: Vec::new(), chat, loaded: false, gen: 0, streaming: false, dirty: false,
            stream_start: 0, user_start: 0, user_end: 0, pin_user: false, steps: Vec::new(), cancel: None, send_btn: std::ptr::null_mut(), pin_btn: std::ptr::null_mut(), history_btn: std::ptr::null_mut(), new_btn: std::ptr::null_mut(), mic_btn: std::ptr::null_mut(), tip: std::ptr::null_mut(), hot: std::ptr::null_mut(), spin: 0, small_font: std::ptr::null_mut(), t0: None, first_tok: None, out_chars: 0, tally: Default::default(), in_chars: 0, card_tw: 0, tried: Vec::new(), input_lines: 1, mem_undo: None, old_btn: 0, code_mark: 0, pill: RECT { left: 0, top: 0, right: 0, bottom: 0 },
            field_brush: CreateSolidBrush(th.code), icon_font: std::ptr::null_mut(), theme: th, visible: false, prev: std::ptr::null_mut(), old_input: 0, old_view: 0,
            bg_brush, font: std::ptr::null_mut(), hotkey_warning: String::new(),
        })), Ordering::Relaxed);
        let a = app();
        let hwnd = CreateWindowExW(0, cn.as_ptr(), w(&format!("LitePilot {}", crate::core::VERSION)).as_ptr(), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            0, 0, 720, 520, std::ptr::null_mut(), std::ptr::null_mut(), inst, std::ptr::null());
        a.hwnd = hwnd;
        let corner: i32 = 2;
        DwmSetWindowAttribute(hwnd, 33, &corner as *const _ as _, 4);
        title_colors(hwnd, &a.theme);

        let mut dpi = GetDpiForWindow(hwnd) as i32;
        if dpi == 0 { dpi = 96; }
        a.font = CreateFontW(-((a.theme.size as i32 * 5 / 7) * dpi / 96), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, w(&a.theme.font).as_ptr());
        a.header = child("BUTTON", BS_OWNERDRAW as u32, hwnd, ID_PROFILE, a.font);
        a.history_btn = child("BUTTON", BS_OWNERDRAW as u32, hwnd, ID_HISTORY, a.font);
        a.new_btn = child("BUTTON", BS_OWNERDRAW as u32, hwnd, ID_NEW, a.font);
        a.mic_btn = child("BUTTON", BS_OWNERDRAW as u32, hwnd, ID_MIC, a.font);
        set_text(a.mic_btn, "Dictate");
        a.pin_btn = child("BUTTON", BS_OWNERDRAW as u32, hwnd, ID_PIN, a.font);
        set_text(a.pin_btn, "Keep on top");
        a.btn = child("BUTTON", BS_OWNERDRAW as u32, hwnd, ID_SETTINGS, a.font);
        set_text(a.btn, "Settings");
        a.send_btn = child("BUTTON", BS_OWNERDRAW as u32, hwnd, ID_SEND, a.font);
        set_text(a.send_btn, "Send");
        // Clip siblings: the status spinner and stat line are drawn between paints, and must never land on the
        // typing box that sits over the bottom of the chat.
        a.view = child("RICHEDIT50W", ES_MULTI | ES_READ | ES_NOHIDE | ES_AUTOV | WS_CLIPSIBLINGS, hwnd, 0, a.font);
        a.input = child("RICHEDIT50W", WS_VSCROLL | ES_MULTI | ES_AUTOV, hwnd, 0, a.font);
        SendMessageW(a.input, EM_SETTEXTMODE_, 1, 0); // plain text
        SendMessageW(a.view, EM_EXLIMITTEXT_, 0, 64 * 1024 * 1024);
        SendMessageW(a.view, EM_SETBKGNDCOLOR_, 0, a.theme.bg as isize);
        SendMessageW(a.view, EM_SETEVENTMASK_, 0, 0x0400_0000 | 0x0010_0000 | 0x4); // ENM_LINK | ENM_DROPFILES | ENM_SCROLL
        SendMessageW(a.input, EM_SETEVENTMASK_, 0, 0x0010_0000);
        for c in [a.input, a.view, hwnd] { DragAcceptFiles(c, 1); }
        style_edit(a.input, &a.theme);
        a.old_input = SetWindowLongPtrW(a.input, GWLP_WNDPROC, child_proc as *const () as isize);
        a.old_view = SetWindowLongPtrW(a.view, GWLP_WNDPROC, child_proc as *const () as isize);
        SetTimer(hwnd, ID_BLINK, GetCaretBlinkTime().clamp(250, 1000), None);
        SetTimer(hwnd, ID_UPDATE, 60_000, None); // applies a downloaded update once no reply is streaming
        let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: 0x4 }; // ICC_BAR_CLASSES
        InitCommonControlsEx(&icc);
        a.tip = CreateWindowExW(WS_EX_TOPMOST, w("tooltips_class32").as_ptr(), std::ptr::null(), WS_POPUP | 0x1 | 0x2, // TTS_ALWAYSTIP | TTS_NOPREFIX
            0, 0, 0, 0, hwnd, std::ptr::null_mut(), inst, std::ptr::null());
        SendMessageW(a.tip, 0x418, 0, 400); // TTM_SETMAXTIPWIDTH: allows two-line tips
        let pin_text = pin_tip_text();
        let k = |id: &str| keys::resolve(&a.cfg.keys).into_iter().find(|x| x.0 == id).map_or("unbound".to_string(), |x| keys::format(&x.1));
        let tips: [(HWND, Vec<u16>); 7] = [
            (a.mic_btn, w(&format!("Dictate ({})", k("dictate")))),
            (a.header, w("Choose account, model, and effort (Ctrl+M)")),
            (a.history_btn, w("Previous chats (Ctrl+H)")),
            (a.new_btn, w("New chat (Ctrl+N or Ctrl+Shift+O)")),
            (a.pin_btn, pin_text),
            (a.btn, w(&format!("Quick menu ({})", keys::resolve(&a.cfg.keys).into_iter().find(|x| x.0 == "tile_menu").map_or("unbound".to_string(), |x| keys::format(&x.1))))),
            (a.send_btn, w("Send (Enter)")),
        ];
        for (c, text) in &tips {
            hook_button(*c);
            let t = tip_info(a, *c, text);
            SendMessageW(a.tip, 0x432, 0, &t as *const _ as isize); // TTM_ADDTOOLW
        }
        if a.theme.bg < 0x808080 {
            let dark = w("DarkMode_Explorer");
            for c in [a.view, a.input, a.btn] { SetWindowTheme(c, dark.as_ptr(), std::ptr::null()); }
        }
        update_header();

        TASKBAR_CREATED.store(RegisterWindowMessageW(w("TaskbarCreated").as_ptr()) as usize, Ordering::Relaxed);
        // Alt hints: watch this thread's keys, so holding Alt works whichever part of the window has focus.
        SetWindowsHookExW(WH_KEYBOARD, Some(alt_hook), std::ptr::null_mut(), GetCurrentThreadId());
        tray(hwnd, NIM_ADD);
        apply_engine_settings();
        apply_taskbar();
        apply_hotkeys();
        // Which accounts are signed in, so the account lists are right from the first menu.
        super::signin::refresh(&[hwnd as isize], true);
        follow_foreground();
        // Google Drive sync of the memories, if the user turned it on.
        super::gsync::start(a.data.clone());
        // First run greets with the sign-in choices; a taken shortcut needs attention too.
        let first_run = !a.data.join("config.json").exists();
        if first_run { save_config(); }
        // The engine starts with LitePilot (hidden or not) and stays running, so even the first message after
        // a restart of Windows doesn't wait for it.
        if show_now { show(); } else { warm_engine(false); }
        if first_run || !a.hotkey_warning.is_empty() { settings::open(); }
        // Startup work is finished; give back pages until the first use.
        SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);

        let mut m: MSG = std::mem::zeroed();
        while GetMessageW(&mut m, std::ptr::null_mut(), 0, 0) > 0 {
            let s = app().settings;
            if !s.is_null() && settings::handle_key(&m) { continue; }
            if !s.is_null() && IsDialogMessageW(s, &m) != 0 { continue; }
            TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}

/// Settings stays over the chat while it is open. The chat is restacked often (clicks, keep-on-top), so
/// Settings is lifted back above it each time.
fn lift_settings(a: &App) {
    unsafe {
        if !a.settings.is_null() && IsWindowVisible(a.settings) != 0 {
            SetWindowPos(a.settings, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}

#[cfg(test)]
mod api_tools_live {
    use super::*;
    use std::cell::RefCell;

    /// One tiny real reply through the Anthropic API account the way the app sends it, billed like a chat message:
    /// the usage the stream reports must land in the month's spend file, priced.
    #[test]
    #[ignore = "uses the real Anthropic API account (a fraction of a cent)"]
    fn anthropic_spend_is_counted() {
        let data = PathBuf::from(std::env::var("APPDATA").unwrap()).join("LitePilot");
        let cfg = Config::load(&data.join("config.json"));
        let p = cfg.profiles.iter().find(|p| p.kind == "anthropic").expect("an Anthropic API account").clone();
        let key = secrets::get(&p.id);
        assert!(!key.is_empty(), "no key saved for the account");
        let model = std::env::var("LP_MODEL").unwrap_or_else(|_| "claude-haiku-5-5".into());
        let (f, base) = crate::core::models::route(&data, &p.id, &model, ApiFormat::Anthropic, &p.base_url);
        let dir = std::env::temp_dir().join(format!("lp-spend-live-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let text = RefCell::new(String::new());
        {
            let _bill = crate::core::spend::bill_to(&dir, &p.id);
            let pick = crate::core::tools::pick(&["Reply with one word: hi"], false);
            api_turn(f, &base, &model, &key, &[Msg::new("user", "Reply with one word: hi")], &data.join("attachments"), "", "low", pick, false, &Cancel::default(), &|e| match e {
                Event::Text(t) => text.borrow_mut().push_str(&t),
                Event::Error(m) => panic!("API error: {m}"),
                _ => {}
            });
        }
        let month = http::month();
        let m = crate::core::spend::get(&dir, &p.id, &month);
        let file = std::fs::read_to_string(dir.join(format!("spend-{}.json", p.id))).unwrap();
        println!("reply: {:?}\nspend file: {file}\nmenu line: This month: {}", text.borrow(), m.label());
        assert!(m.tokens > 0 && m.unpriced == 0 && m.usd > 0.0 && m.usd < 0.01, "{m:?}");
        assert!(!file.contains(&key) && !file.contains("hi\""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A short chat through the user's DeepSeek account the way the app sends it (fixed instructions, extras at the end,
    /// tools only as needed): the tools used, the answer, and the tokens each message is counted as.
    #[test]
    #[ignore = "uses the real DeepSeek API account (LP_URL picks another, e.g. meta.ai)"]
    fn deepseek_uses_tools() {
        let data = PathBuf::from(std::env::var("APPDATA").unwrap()).join("LitePilot");
        let cfg = Config::load(&data.join("config.json"));
        let url = std::env::var("LP_URL").unwrap_or_else(|_| "deepseek".into());
        let p = cfg.profiles.iter().find(|p| p.base_url.contains(&url)).expect("an API account at LP_URL").clone();
        let key = secrets::get(&p.id);
        let (f, base) = crate::core::models::route(&data, &p.id, &p.model, ApiFormat::OpenAi, &p.base_url);
        let system = format!("{}{}", need::SAVE_RULE.trim_start(), crate::core::tools::ASK);
        // Counted like the app counts it (into a scratch folder), so the spend path runs too.
        let spend_dir = std::env::temp_dir().join(format!("lp-spend-ds-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&spend_dir);
        let _bill = crate::core::spend::bill_to(&spend_dir, &p.id);
        let mut chat: Vec<Msg> = vec![];
        let qs = std::env::var("LP_QS").unwrap_or_else(|_| "hi!|Is the Barclays on High Street in Colchester open right now?|What's the newest stable Rust version?|How much free space is on my C: drive?|thanks, that's all".into());
        for q in qs.split('|') {
            chat.push(Msg::new("user", q));
            let pick = crate::core::tools::pick(&[q], true);
            let mut msgs = chat.clone();
            let extra = format!("{}{}", api_extras(q, "local"), crate::core::tools::usage(&pick));
            if !extra.trim().is_empty() { msgs.last_mut().unwrap().text += &format!("\n\n{}", extra.trim_start()); }
            let (text, steps, toks) = (RefCell::new(String::new()), RefCell::new(Vec::<String>::new()), RefCell::new(0u64));
            let cancel = Cancel::default();
            api_turn(f, &base, &p.model, &key, &msgs, &data.join("attachments"), &system, "", pick.clone(), true, &cancel, &|e| match e {
                Event::Text(t) => text.borrow_mut().push_str(&t),
                Event::Status(s) => steps.borrow_mut().push(s),
                Event::Tokens(n) => *toks.borrow_mut() += n,
                Event::Error(m) => steps.borrow_mut().push(format!("ERROR {m}")),
                _ => {}
            });
            println!("Q: {q}\nPICK: {pick:?}\nSTEPS: {:?}\nTOKENS: {}\nA: {}\n", steps.borrow(), toks.borrow(), text.borrow().chars().take(4000).collect::<String>());
            chat.push(Msg::new("assistant", text.into_inner()));
        }
    }

    /// The built-in local engine end to end: lists the GGUF files, downloads llama-server if missing, loads a model
    /// (LP_LOCAL picks one by name, default the first Gemma) and gets a reply with tools on.
    #[test]
    #[ignore = "downloads llama.cpp and loads a real local model"]
    fn local_model_replies() {
        let data = crate::windows::util::data_dir();
        let mut p = Config::default().active_profile().clone();
        p.id = "local-test".into(); p.kind = "openai".into(); p.base_url = crate::core::local::BASE_URL.into();
        let list = find_models(&p, "", &data).expect("models");
        println!("MODELS: {:?}", list.iter().map(|m| &m.name).collect::<Vec<_>>());
        let want = std::env::var("LP_LOCAL").unwrap_or_else(|_| "gemma".into()).to_lowercase();
        p.model = list.iter().find(|m| m.name.to_lowercase().contains(&want)).expect("that model").id.clone();
        let steps = RefCell::new(Vec::<String>::new());
        let t0 = std::time::Instant::now();
        crate::windows::local::ensure(&p.model, &|s| steps.borrow_mut().push(s.into())).expect("engine");
        println!("LOADED in {:?}: {:?}", t0.elapsed(), steps.borrow());
        let qs = std::env::var("LP_Q").unwrap_or_else(|_| "What is 17 * 23? Then tell me how much free space is on my C: drive.".into());
        let q = qs.as_str();
        let web = std::env::var("LP_Q").is_ok();
        let pick = crate::core::tools::pick(&[q], web);
        let text = RefCell::new(String::new());
        let mut m = Msg::new("user", q);
        let extra = format!("{}{}", api_extras(q, "local"), crate::core::tools::usage(&pick));
        if !extra.trim().is_empty() { m.text += &format!("

{}", extra.trim_start()); }
        api_turn(ApiFormat::OpenAi, crate::core::local::BASE_URL, &p.model, "", &[m], &data.join("attachments"), crate::core::tools::ASK, "", pick, web, &Cancel::default(), &|e| match e {
            Event::Text(t) => text.borrow_mut().push_str(&t),
            Event::Status(s) => steps.borrow_mut().push(s),
            Event::Error(m) => steps.borrow_mut().push(format!("ERROR {m}")),
            _ => {}
        });
        println!("STEPS: {:?}
A: {}", steps.borrow(), text.borrow());
        assert!(!text.borrow().trim().is_empty());
    }

    /// A local vision model (LP_LOCAL, default Gemma) is loaded with its add-on and reads a picture (LP_IMG, a PNG
    /// whose text it should repeat, given as LP_IMG_WORD); gpt-oss is text-only and says so plainly.
    #[test]
    #[ignore = "loads a real local model"]
    fn local_model_sees_a_picture() {
        let img = PathBuf::from(std::env::var("LP_IMG").expect("LP_IMG"));
        let word = std::env::var("LP_IMG_WORD").expect("LP_IMG_WORD").to_lowercase();
        let want = std::env::var("LP_LOCAL").unwrap_or_else(|_| "gemma".into()).to_lowercase();
        let all = crate::windows::local::models();
        let m = all.iter().find(|m| m.name.to_lowercase().contains(&want)).expect("that model");
        assert!(crate::windows::local::sees_images(&m.id), "{} has no vision add-on", m.name);
        let oss = all.iter().find(|m| m.name.to_lowercase().contains("oss")).expect("gpt-oss");
        assert!(!crate::windows::local::sees_images(&oss.id));
        println!("NO VISION: {}", no_vision_text(&oss.id));
        crate::windows::local::ensure(&m.id, &|_| {}).expect("engine");
        let q = format!("What word is written in this picture? Answer with just the word. {}", crate::core::attach::token(img.file_name().unwrap().to_str().unwrap()));
        let text = RefCell::new(String::new());
        let errs = RefCell::new(Vec::<String>::new());
        api_turn(ApiFormat::OpenAi, crate::core::local::BASE_URL, &m.id, "", &[Msg::new("user", q)], img.parent().unwrap(), "", "",
            crate::core::tools::pick(&["x"], false), false, &Cancel::default(), &|e| match e {
                Event::Text(t) => text.borrow_mut().push_str(&t),
                Event::Error(e) => errs.borrow_mut().push(e),
                _ => {}
            });
        let t = text.into_inner();
        println!("{}: {t} {:?}", m.name, errs.borrow());
        assert!(t.to_lowercase().contains(&word), "{t}");
    }

    /// The 0.1.94 report: "it has 16GB of ram" then "pls add that to memory" got "Got it." and nothing saved. Replays
    /// that chat on a local model (LP_LOCAL, default gpt-oss) and checks the reply ends with a save line for 16 GB,
    /// replacing the 8 GB fact.
    #[test]
    #[ignore = "loads a real local model"]
    fn local_model_saves_when_asked() {
        let data = crate::windows::util::data_dir();
        let mut p = Config::default().active_profile().clone();
        p.id = "local-test".into(); p.kind = "openai".into(); p.base_url = crate::core::local::BASE_URL.into();
        let list = find_models(&p, "", &data).expect("models");
        let want = std::env::var("LP_LOCAL").unwrap_or_else(|_| "oss".into()).to_lowercase();
        p.model = list.iter().find(|m| m.name.to_lowercase().contains(&want)).expect("that model").id.clone();
        crate::windows::local::ensure(&p.model, &|_| {}).expect("engine");
        let facts: Vec<String> = vec!["You tried an HP OmniBook Aero 13.3-inch laptop with a Ryzen AI 7 350 and 8 GB of RAM, then went back to your Lenovo Yoga 6.".into(),
            "You play an ESP E-II Horizon guitar.".into()];
        let chat = vec![Msg::new("user", "do you have my HP laptop info"),
            Msg::new("assistant", "Yes. The HP OmniBook Aero you tried was a 13.3-inch laptop with a Ryzen AI 7 350 and 8 GB of RAM."),
            Msg::new("user", "it has 16GB of ram"),
            Msg::new("assistant", "Got it. I\u{2019}ll remember that the HP OmniBook Aero you tried has 16 GB of RAM."),
            Msg::new("user", "pls add that to memory")];
        let q = "pls add that to memory";
        let system = format!("{}\n\n{}{}", memory::block(&facts).trim_start(), need::SAVE_RULE.trim_start(), crate::core::tools::ASK);
        let mut msgs = chat.clone();
        msgs.last_mut().unwrap().text += &format!("\n\n{}", api_extras(q, "local").trim_start());
        let ctx: Vec<&str> = chat.iter().rev().skip(1).take(4).map(|m| m.text.as_str()).collect();
        let about = memory::for_message(&facts, q, &ctx);
        let (text, steps) = (RefCell::new(String::new()), RefCell::new(Vec::<String>::new()));
        let pick = crate::core::tools::pick(&[q], false);
        api_reply(ApiFormat::OpenAi, crate::core::local::BASE_URL, &p.model, "", &msgs, &data.join("attachments"), &system, "", pick, false,
            &Cancel::default(), Some((q, about.as_str(), chat.as_slice())), &|e| match e {
                Event::Text(t) => text.borrow_mut().push_str(&t),
                Event::Status(s) => steps.borrow_mut().push(s),
                Event::Error(m) => steps.borrow_mut().push(format!("ERROR {m}")),
                _ => {}
            });
        let t = text.into_inner();
        println!("STEPS: {:?}\nA: {t}", steps.borrow());
        let (_, saved) = memory::split_remember(&t);
        assert!(saved.iter().any(|f| f.contains("16")), "no 16 GB save line: {t}");
        // And the fallback alone, for a reply that only says "Got it.".
        let lines = memory_lines(ApiFormat::OpenAi, crate::core::local::BASE_URL, &p.model, "", &data.join("attachments"), &chat, "Got it.", &about);
        println!("FALLBACK: {lines}");
        assert!(lines.contains("[[remember:") && lines.contains("16"), "{lines}");
    }
}
