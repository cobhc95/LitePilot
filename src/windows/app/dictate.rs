//! The mic button and its shortcut: built-in dictation (see windows::voice). One press starts listening; each
//! phrase is typed into the box as soon as you pause, and listening ends by itself when you go quiet (or press
//! again; Esc cancels). Then the chat model's clean-up (punctuation, filler, misheard words) replaces the dictated
//! words in place, unless they were changed meanwhile. Ctrl+Z brings the raw words back.
use super::*;
use crate::windows::voice;

pub(super) const WM_DICTATED: u32 = WM_APP + 14;
pub(crate) const ID_MIC_LEVEL: usize = 9;

/// What the mic button shows.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum State { Idle, Preparing, Listening, Finishing, Polishing }

thread_local! {
    static STATE: Cell<State> = const { Cell::new(State::Idle) };
    /// The dictated words in the typing box (start, length in UTF-16 units), so the clean-up replaces exactly them.
    static SPAN: Cell<Option<(i32, i32)>> = const { Cell::new(None) };
    /// Counts sessions: results from a cancelled one are ignored.
    static GEN: Cell<u32> = const { Cell::new(0) };
    static SPIN: Cell<u32> = const { Cell::new(0) };
    /// The account that tidies this session's words, captured when it started.
    static POLISH: std::cell::RefCell<Option<crate::windows::tidy::Ctx>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn state() -> State { STATE.get() }

/// The working ring's fill, 0 to 100, going round while the words are written down.
pub(super) fn spin() -> u32 { SPIN.get() % 100 }

fn set_state(s: State) {
    STATE.set(s);
    let a = app();
    unsafe {
        InvalidateRect(a.mic_btn, std::ptr::null(), 0);
        // The typing box's prompt says what is happening while it is empty.
        InvalidateRect(a.input, std::ptr::null(), 1);
        if s != State::Idle { SetTimer(a.hwnd, ID_MIC_LEVEL, 60, None); }
    }
    mic_tip();
}

/// The mic's tooltip, for the state it is in.
pub(super) fn mic_tip() {
    let a = app();
    if a.tip.is_null() || a.mic_btn.is_null() { return; }
    let k = keys::resolve(&a.cfg.keys).into_iter().find(|x| x.0 == "dictate").map_or("unbound".to_string(), |x| keys::format(&x.1));
    let text = match state() {
        State::Idle => format!("Dictate ({k})"),
        State::Preparing => "Getting the speech engine\u{2026}".into(),
        State::Listening => format!("Listening. Stops by itself when you go quiet; click or {k} to stop now, Esc to cancel"),
        State::Finishing => "Writing down the rest\u{2026}".into(),
        State::Polishing => "Fixing punctuation\u{2026}".into(),
    };
    let t = w(&text);
    unsafe {
        let ti = tip_info(a, a.mic_btn, &t);
        SendMessageW(a.tip, 0x439, 0, &ti as *const _ as isize); // TTM_UPDATETIPTEXTW
    }
}

/// The typing box's prompt while dictating, in place of "Ask anything".
pub(super) fn prompt() -> Option<&'static str> {
    match state() {
        State::Idle | State::Polishing => None,
        State::Preparing => Some("Getting the speech engine\u{2026}"),
        State::Listening => Some("Listening\u{2026}"),
        State::Finishing => Some("Writing it down\u{2026}"),
    }
}

/// The mic button or shortcut: start listening, or stop now (what was said is still written down).
pub(super) fn toggle() {
    match state() {
        State::Listening => { voice::finish(); set_state(State::Finishing); }
        State::Preparing | State::Finishing => {}
        State::Idle | State::Polishing => begin(),
    }
}

enum Msg { Installed(Result<(), String>), Ev(u32, voice::Ev), Polished(String, Option<String>) }

fn post(hwnd: isize, m: Msg) { unsafe { PostMessageW(hwnd as HWND, WM_DICTATED, 0, Box::into_raw(Box::new(m)) as isize); } }

fn begin() {
    let a = app();
    unsafe {
        close_views();
        SetForegroundWindow(a.hwnd);
        SetFocus(a.input);
    }
    let hwnd = a.hwnd as isize;
    // The first time: the speech engine is downloaded (after asking), then listening starts.
    if !voice::installed() {
        set_state(State::Preparing);
        std::thread::spawn(move || post(hwnd, Msg::Installed(voice::ensure_installed())));
        return;
    }
    GEN.set(GEN.get().wrapping_add(1));
    let gen = GEN.get();
    SPAN.set(None);
    // Captured here: the app's state belongs to this thread.
    let p = a.cfg.active_profile().clone();
    let ctx = (a.cfg.dictation_polish && !matches!(p.kind.as_str(), "gemini" | "meta") && (p.is_login() || !p.model.is_empty())).then(|| {
        let key = if p.is_login() { String::new() } else { secrets::get(&p.id) };
        crate::windows::tidy::Ctx { model: p.model.clone(), key, data: a.data.clone(), mem: a.data.clone(), profile: p }
    });
    POLISH.with_borrow_mut(|c| *c = ctx);
    match voice::listen(move |e| post(hwnd, Msg::Ev(gen, e))) {
        Ok(()) => set_state(State::Listening),
        Err(e) => note(e),
    }
}

/// Esc or hiding the window while listening: listening stops, and nothing more is written.
pub(super) fn cancel() -> bool {
    if !matches!(state(), State::Listening | State::Finishing) { return false; }
    voice::cancel();
    GEN.set(GEN.get().wrapping_add(1));
    set_state(State::Idle);
    true
}

/// The ring timer: follows the voice while listening, turns while writing.
pub(super) fn tick() {
    if state() == State::Idle { unsafe { KillTimer(app().hwnd, ID_MIC_LEVEL); InvalidateRect(app().mic_btn, std::ptr::null(), 0); } return; }
    SPIN.set(SPIN.get().wrapping_add(3));
    unsafe { InvalidateRect(app().mic_btn, std::ptr::null(), 0); }
}

/// A result from a background thread.
pub(super) unsafe fn done(lp: isize) {
    let m = *Box::from_raw(lp as *mut Msg);
    let a = app();
    match m {
        Msg::Installed(Ok(())) => { if state() == State::Preparing { set_state(State::Idle); begin(); } }
        Msg::Installed(Err(e)) => { set_state(State::Idle); note(e); }
        Msg::Ev(gen, _) if gen != GEN.get() => {}
        Msg::Ev(_, voice::Ev::Phrase(t)) => add(a.input, &t),
        Msg::Ev(_, voice::Ev::Failed(e)) => note(e),
        Msg::Ev(_, voice::Ev::Ended { heard }) => {
            let raw = SPAN.get().map(|(s, l)| range_text(a.input, s, s + l)).filter(|t| !t.trim().is_empty());
            let ctx = POLISH.with_borrow_mut(|c| c.take());
            match (raw, ctx) {
                (Some(raw), Some(c)) => {
                    set_state(State::Polishing);
                    let hwnd = a.hwnd as isize;
                    std::thread::spawn(move || {
                        let polished = crate::windows::tidy::oneshot_with(&c, crate::core::voice::POLISH_SYSTEM, &crate::core::voice::polish_prompt(&raw))
                            .ok().and_then(|reply| crate::core::voice::accept_polish(&raw, &reply)).filter(|t| *t != raw);
                        post(hwnd, Msg::Polished(raw, polished));
                    });
                }
                (raw, _) => {
                    set_state(State::Idle);
                    if raw.is_none() && !heard {
                        note("Didn't hear anything. Check that the microphone is on, and that Windows lets apps use it (Settings > Privacy & security > Microphone).".into());
                    }
                }
            }
        }
        Msg::Polished(raw, t) => {
            if state() != State::Polishing { return; }
            if let Some(t) = t { replace(a.input, &raw, &t); }
            set_state(State::Idle);
        }
    }
}

fn sel(h: HWND) -> (i32, i32) {
    let (mut s, mut e) = (0i32, 0i32);
    unsafe { SendMessageW(h, 0xB0, &mut s as *mut _ as usize, &mut e as *mut _ as isize); } // EM_GETSEL
    (s, e)
}

/// The text between two positions of the typing box.
fn range_text(h: HWND, s: i32, e: i32) -> String {
    #[repr(C)]
    struct TextRange { min: i32, max: i32, text: *mut u16 }
    let mut buf = vec![0u16; (e - s).max(0) as usize + 1];
    let mut r = TextRange { min: s, max: e, text: buf.as_mut_ptr() };
    let n = unsafe { SendMessageW(h, 0x44B, 0, &mut r as *mut _ as isize) } as usize; // EM_GETTEXTRANGE
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

/// Types a phrase at the caret (replacing any selection), with a space before it when it follows a word. A phrase
/// right after the last one joins its span; one put elsewhere (the caret was moved) starts a new span.
fn add(h: HWND, text: &str) {
    let (s, e) = sel(h);
    let before = if s > 0 { range_text(h, s - 1, s) } else { String::new() };
    let after = range_text(h, e, e + 1);
    let lead = if before.chars().next().is_some_and(|c| !c.is_whitespace()) { " " } else { "" };
    let trail = if after.chars().next().is_some_and(|c| !c.is_whitespace()) { " " } else { "" };
    unsafe {
        let t = w(&format!("{lead}{text}{trail}"));
        SendMessageW(h, EM_REPLACESEL, 1, t.as_ptr() as isize); // can be undone
        // The caret goes after the phrase, ready for the next one (not after the added space).
        let end = s + (lead.len() + text.encode_utf16().count()) as i32;
        SendMessageW(h, 0xB1, end as usize, end as isize); // EM_SETSEL
        SendMessageW(h, 0xB7, 0, 0); // EM_SCROLLCARET
    }
    let start = s + lead.len() as i32;
    let len = text.encode_utf16().count() as i32;
    SPAN.set(Some(match SPAN.get() {
        Some((a, l)) if s == a + l && e == s => (a, start + len - a),
        _ => (start, len),
    }));
    after_change(h);
}

/// Swaps the raw words for the cleaned-up ones, if they are still there as they were typed. The caret keeps its place.
fn replace(h: HWND, raw: &str, text: &str) {
    let Some((at, len)) = SPAN.take() else { return };
    if range_text(h, at, at + len) != raw { return; }
    let (s, e) = sel(h);
    let delta = text.encode_utf16().count() as i32 - len;
    let shift = |p: i32| if p >= at + len { p + delta } else if p > at { at + len + delta } else { p };
    unsafe {
        SendMessageW(h, 0xB1, at as usize, (at + len) as isize); // EM_SETSEL
        let t = w(text);
        SendMessageW(h, EM_REPLACESEL, 1, t.as_ptr() as isize);
        SendMessageW(h, 0xB1, shift(s) as usize, shift(e) as isize);
    }
    after_change(h);
}

/// What typing would do after a change: the box grows to fit, the text direction follows the words.
fn after_change(h: HWND) {
    unsafe {
        // A key-up runs the typing box's own after-edit work (size, direction, prompt) without typing anything.
        SendMessageW(h, WM_KEYUP, 0, 0);
        // The prompt is drawn straight onto the box: wipe it, as typing the first letter does.
        let dc = GetDC(h);
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(h, &mut rc);
        FillRect(dc, &rc, app().field_brush);
        ReleaseDC(h, dc);
        InvalidateRect(h, std::ptr::null(), 0);
        UpdateWindow(h);
    }
}
