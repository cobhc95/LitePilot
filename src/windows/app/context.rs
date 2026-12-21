//! A local model's context: how full it is (the ring on the model chip and its tooltip) and, when it fills up,
//! summarizing the older messages so the chat can go on (`/compact`, or on its own past 85%).
use super::*;
use crate::core::compact as cc;
use std::cell::RefCell;

pub(super) const WM_COMPACTED: u32 = WM_APP + 12;

thread_local! {
    /// The context the engine last reported, and the chat it was for.
    static USED: RefCell<(PathBuf, u64)> = const { RefCell::new((PathBuf::new(), 0)) };
    /// A summary is being written.
    static BUSY: Cell<bool> = const { Cell::new(false) };
    /// A message sent while it was: it goes once the summary is in.
    static WAITING: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The engine said how much context the last call used.
pub(super) fn reported(n: u64) { USED.with_borrow_mut(|u| *u = (app().chat.clone(), n)); }

pub(super) fn busy() -> bool { BUSY.get() }

/// Holds a message until the summary being written is in.
pub(super) fn wait_with(text: String) { WAITING.with_borrow_mut(|w| *w = Some(text)); }

/// For a local model: the context in use, its size, and whether the use is the engine's count (or an estimate).
pub fn context() -> Option<(u64, u64, bool)> {
    let a = app();
    let p = a.cfg.active_profile();
    if !crate::core::local::is_builtin(&p.base_url) || p.model.is_empty() { return None; }
    let max = crate::core::local::Settings::load(&a.data).opts(&p.model).ctx as u64;
    let known = USED.with_borrow(|u| (u.0 == a.chat && u.1 > 0).then_some(u.1));
    let used = known.unwrap_or_else(|| if a.msgs.iter().any(|m| m.role == "user") { cc::estimate(&a.msgs) } else { 0 });
    Some((used, max, known.is_some()))
}

/// The tooltip's line: "Context: 6.2K of 16K tokens (39%)".
pub(super) fn tip_line() -> Option<String> {
    let (used, max, exact) = context()?;
    let pct = (used * 100).checked_div(max).unwrap_or(0);
    let k = |n: u64| if n >= 1024 && n % 1024 == 0 { format!("{}K", n / 1024) } else { cc::short(n) };
    let state = if busy() { "  Summarizing earlier messages\u{2026}".to_string() } else { format!("  Older messages are summarized at {}%, or type /compact", cc::AUTO_AT) };
    Some(format!("Context: {}{} of {} tokens ({pct}%)\n{state}", if exact { "" } else { "~" }, cc::short(used), k(max)))
}

/// After each reply: past 85% of the context, the older messages are summarized.
pub(super) fn after_reply() {
    if let Some((used, max, _)) = context() {
        if max > 0 && used * 100 >= max * cc::AUTO_AT { compact(true); }
    }
}

/// The engine refused the message as too long for its context: summarize, then send the same message again.
pub(super) fn too_long(err: &str) -> bool {
    let l = err.to_lowercase();
    if context().is_none() || !(l.contains("context") && (l.contains("exceed") || l.contains("too long") || l.contains("too large"))) { return false; }
    let a = app();
    let Some(last) = a.msgs.iter().rev().find(|m| m.role == "user").map(|m| m.text.clone()) else { return false };
    if busy() || compact(true) { wait_with(last); true } else { false }
}

/// Summarizes the older messages for the model (the chat keeps showing them). `auto` stays quiet when there's
/// nothing to do. Returns whether a summary started.
pub(super) fn compact(auto: bool) -> bool {
    let a = app();
    if busy() || a.streaming { return false; }
    let Some((used, max, exact)) = context() else {
        if !auto { note("/compact summarizes older messages for local models; this model manages its own context.".into()); }
        return false;
    };
    let Some(at) = cc::cut(&a.msgs, 2).or_else(|| cc::cut(&a.msgs, 1)) else {
        if !auto { note("Nothing to summarize yet: the chat is still short.".into()); }
        return false;
    };
    // What the engine counts beyond the chat itself (instructions, tools), kept in the estimate after the summary.
    let overhead = if exact { used.saturating_sub(cc::estimate(&a.msgs)) } else { 0 };
    let prompt = cc::prompt(&a.msgs[..at], ((max as usize) * 3).saturating_sub(6000).max(4000));
    let (hwnd, chat, model) = (a.hwnd as isize, a.chat.clone(), a.cfg.active_profile().model.clone());
    BUSY.set(true);
    LAST_STAT.with_borrow_mut(|s| *s = "Summarizing earlier messages\u{2026}".into());
    update_header();
    unsafe { InvalidateRect(a.hwnd, std::ptr::null(), 0); }
    std::thread::spawn(move || {
        let r = summarize(&model, &prompt);
        let d = Box::new(Compacted { chat, at, used, overhead, r });
        unsafe { PostMessageW(hwnd as HWND, WM_COMPACTED, 0, Box::into_raw(d) as isize); }
    });
    true
}

pub(super) struct Compacted { chat: PathBuf, at: usize, used: u64, overhead: u64, r: Result<String, String> }

/// The local model writes the summary: one plain request, no tools.
fn summarize(model: &str, prompt: &str) -> Result<String, String> {
    super::super::local::ensure(model, &|_| {})?;
    let msgs = [Msg::new("user", prompt)];
    let r = build_request_tools(ApiFormat::OpenAi, crate::core::local::BASE_URL, model, "", &msgs, std::path::Path::new(""),
        "You write short, faithful summaries of conversations.", "", &serde_json::Value::Null, &[], false);
    // No thinking first: a summary doesn't need it, and a thinking model would take many times longer.
    let mut r = r;
    if !crate::core::local::glimmer(model) {
        if let Ok(mut b) = serde_json::from_str::<serde_json::Value>(&r.body) {
        b["chat_template_kwargs"] = serde_json::json!({"enable_thinking": false});
        r.body = b.to_string();
        }
    }
    let (text, err) = (RefCell::new(String::new()), RefCell::new(None));
    http::stream(&r, ApiFormat::OpenAi, &http::HttpCancel::default(), &|e| match e {
        Event::Text(t) => text.borrow_mut().push_str(&t),
        Event::Error(m) => *err.borrow_mut() = Some(m),
        _ => {}
    });
    if let Some(e) = err.into_inner() { return Err(e); }
    let t = text.into_inner();
    if t.trim().is_empty() { Err("the model wrote nothing".into()) } else { Ok(t) }
}

/// The summary is in: it goes in before the kept messages, the chat file is written again, and any waiting message goes.
pub(super) fn done(d: Box<Compacted>) {
    BUSY.set(false);
    LAST_STAT.with_borrow_mut(|s| s.clear());
    let a = app();
    let fits = a.chat == d.chat && a.msgs.get(d.at).is_some_and(|m| m.role == "user");
    match d.r {
        Ok(s) if fits => {
            a.msgs.insert(d.at, cc::make("", &s));
            let after = cc::estimate(&a.msgs) + d.overhead;
            a.msgs[d.at] = cc::make(&cc::divider(d.used, after), &s);
            let _ = history::save_all(&a.chat, &a.msgs);
            USED.with_borrow_mut(|u| *u = (a.chat.clone(), after));
            if a.visible { render_keep(); }
        }
        Ok(_) => {}
        Err(e) => if a.chat == d.chat { note(format!("Couldn't summarize the earlier messages: {e}")); }
    }
    update_header();
    unsafe { InvalidateRect(a.hwnd, std::ptr::null(), 0); }
    if let Some(t) = WAITING.with_borrow_mut(|w| w.take()) { send_text(t); }
}

#[cfg(test)]
mod live {
    use super::*;

    /// A real local model: the engine reports how full the context is, and its summary of a chat keeps the facts.
    #[test]
    #[ignore = "loads a real local model"]
    fn local_model_counts_context_and_summarizes() {
        let data = crate::windows::util::data_dir();
        let mut p = Config::default().active_profile().clone();
        p.id = "local-test".into(); p.kind = "openai".into(); p.base_url = crate::core::local::BASE_URL.into();
        let list = find_models(&p, "", &data).expect("models");
        let want = std::env::var("LP_LOCAL").unwrap_or_else(|_| "gemma".into()).to_lowercase();
        let model = list.iter().find(|m| m.name.to_lowercase().contains(&want)).expect("that model").id.clone();
        super::super::super::local::ensure(&model, &|_| {}).expect("engine");
        let chat = vec![
            Msg::new("user", "My cat is called Pixel and she is 7 years old."),
            Msg::new("assistant", "Nice! Pixel sounds lovely."),
            Msg::new("user", "I'm planning a trip to Lisbon on 14 March with my sister Rana."),
            Msg::new("assistant", "Lisbon in March is great. Want ideas for things to do with Rana?"),
            Msg::new("user", "Yes, and keep the budget under 900 euros."),
            Msg::new("assistant", "Sure: trams, Belem, and a fado night all fit under 900 euros."),
            Msg::new("user", "What was my cat's name again?"),
        ];
        // The context count, from a normal request.
        let r = build_request_tools(ApiFormat::OpenAi, crate::core::local::BASE_URL, &model, "", &chat, std::path::Path::new(""), "Be brief.", "", &serde_json::Value::Null, &[], false);
        let (ctx, reply) = (Cell::new(0u64), RefCell::new(String::new()));
        http::stream(&r, ApiFormat::OpenAi, &http::HttpCancel::default(), &|e| match e {
            Event::Context(n) => ctx.set(n),
            Event::Text(t) => reply.borrow_mut().push_str(&t),
            _ => {}
        });
        println!("CONTEXT {} tokens (estimate {}), reply: {}", ctx.get(), cc::estimate(&chat), reply.borrow().trim());
        assert!(ctx.get() > 50, "the engine reports its context use");
        // The summary of everything before the last two questions.
        let at = cc::cut(&chat, 2).expect("a cut");
        let t0 = std::time::Instant::now();
        let s = summarize(&model, &cc::prompt(&chat[..at], 40_000)).expect("summary");
        println!("SUMMARY in {:?}:\n{s}", t0.elapsed());
        for fact in ["Pixel", "Lisbon", "Rana"] { assert!(s.contains(fact), "summary keeps {fact}"); }
        // And what the model is sent afterwards still answers from it.
        let mut after = chat.clone();
        after.insert(at, cc::make(&cc::divider(ctx.get(), 0), &s));
        let turns = request_turns(&after);
        println!("SENT AFTER: {} turns, first: {}", turns.len(), &turns[0].text[..turns[0].text.len().min(120)]);
        assert!(turns[0].text.starts_with("Summary of the earlier conversation") && turns.len() < request_turns(&chat).len());
    }
}
