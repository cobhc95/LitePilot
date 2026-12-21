//! Streaming POST over WinHTTP (OS TLS and proxy support, nothing bundled).
use super::util::w;
use crate::core::protocol::*;
use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, Ordering};
use windows_sys::Win32::Networking::WinHttp::*;

/// Lets another thread abort a blocking read by closing the request handle.
#[derive(Default)]
pub struct HttpCancel(AtomicPtr<c_void>);
impl HttpCancel {
    pub fn cancel(&self) {
        let h = self.0.swap(std::ptr::null_mut(), Ordering::SeqCst);
        if !h.is_null() {
            unsafe { WinHttpCloseHandle(h); }
        }
    }
}

struct Url { secure: bool, host: String, port: u16, path: String }

/// One WinHTTP session for every API request, model list and web lookup, kept for the app's life. WinHTTP keeps
/// finished connections open inside its session, so the next request to the same server skips the connection and
/// TLS handshake (0.1 to 0.4 s per message). A session per request, as before, threw every connection away.
fn session() -> Option<*mut c_void> {
    static S: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let h = *S.get_or_init(|| unsafe {
        let agent = w(&format!("LitePilot/{}", crate::core::VERSION));
        WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, std::ptr::null(), std::ptr::null(), 0) as usize
    });
    (h != 0).then_some(h as *mut c_void)
}

/// Opens a connection to the server of `url` ahead of the first message (a HEAD request, no key sent), so it is
/// ready and pooled when the message goes. At most once a minute per server; runs in the background.
pub fn warm(url: &str) {
    static LAST: std::sync::Mutex<Vec<(String, std::time::Instant)>> = std::sync::Mutex::new(Vec::new());
    let Some(u) = parse_url(url) else { return };
    {
        let mut l = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if l.iter().any(|(h, t)| *h == u.host && t.elapsed().as_secs() < 60) { return; }
        l.retain(|(h, _)| *h != u.host);
        l.push((u.host.clone(), std::time::Instant::now()));
    }
    std::thread::spawn(move || unsafe {
        let Some(s) = session() else { return };
        let c = WinHttpConnect(s, w(&u.host).as_ptr(), u.port, 0);
        if c.is_null() { return; }
        let r = WinHttpOpenRequest(c, w("HEAD").as_ptr(), w(&u.path).as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null(), if u.secure { WINHTTP_FLAG_SECURE } else { 0 });
        if !r.is_null() {
            WinHttpSetTimeouts(r, 0, 5_000, 5_000, 5_000);
            if WinHttpSendRequest(r, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0) != 0 && WinHttpReceiveResponse(r, std::ptr::null_mut()) != 0 {
                // Read what little there is, so the connection goes back to the pool ready for the next request.
                let mut buf = [0u8; 512];
                let mut n = 0u32;
                while WinHttpReadData(r, buf.as_mut_ptr() as _, buf.len() as u32, &mut n) != 0 && n > 0 {}
            }
            WinHttpCloseHandle(r);
        }
        WinHttpCloseHandle(c);
    });
}

fn parse_url(u: &str) -> Option<Url> {
    let (secure, rest) = match u.split_once("://")? {
        ("https", r) => (true, r),
        ("http", r) => (false, r),
        _ => return None,
    };
    let (auth, path) = rest.find('/').map_or((rest, "/"), |i| rest.split_at(i));
    let (host, port) = match auth.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().ok()?),
        None => (auth, if secure { 443 } else { 80 }),
    };
    (!host.is_empty()).then(|| Url { secure, host: host.into(), port, path: path.into() })
}

/// Downloads a picture or release asset: HTTPS only, at most `max` bytes, short timeouts. None on any failure.
pub fn fetch(url: &str, max: usize) -> Option<Vec<u8>> {
    fetch_progress(url, max, |_, _| {})
}

/// Like `fetch`, calling `on_progress(downloaded, total)` as bytes arrive (`total` is 0 if unknown).
pub fn fetch_progress(url: &str, max: usize, mut on_progress: impl FnMut(u64, u64)) -> Option<Vec<u8>> {
    let u = parse_url(url).filter(|u| u.secure)?;
    unsafe {
        let agent = w(&format!("LitePilot/{} (Windows desktop chat app; shows pictures in replies)", crate::core::VERSION));
        let s = WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, std::ptr::null(), std::ptr::null(), 0);
        if s.is_null() { return None; }
        WinHttpSetTimeouts(s, 0, 10_000, 10_000, 20_000);
        let c = WinHttpConnect(s, w(&u.host).as_ptr(), u.port, 0);
        let r = if c.is_null() { std::ptr::null_mut() } else {
            WinHttpOpenRequest(c, w("GET").as_ptr(), w(&u.path).as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null(), WINHTTP_FLAG_SECURE)
        };
        let mut out = Vec::new();
        let mut ok = !r.is_null()
            && WinHttpSendRequest(r, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0) != 0
            && WinHttpReceiveResponse(r, std::ptr::null_mut()) != 0;
        if ok {
            let (mut status, mut sz) = (0u32, 4u32);
            WinHttpQueryHeaders(r, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, std::ptr::null(), &mut status as *mut _ as _, &mut sz, std::ptr::null_mut());
            ok = status == 200;
            let (mut total, mut tsz) = (0u32, 4u32);
            if WinHttpQueryHeaders(r, WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER, std::ptr::null(), &mut total as *mut _ as _, &mut tsz, std::ptr::null_mut()) == 0 {
                total = 0;
            }
            let mut buf = vec![0u8; 16384];
            while ok {
                let mut n = 0u32;
                if WinHttpReadData(r, buf.as_mut_ptr() as _, buf.len() as u32, &mut n) == 0 { ok = false; break; }
                if n == 0 { break; }
                out.extend_from_slice(&buf[..n as usize]);
                if out.len() > max { ok = false; }
                on_progress(out.len() as u64, total as u64);
            }
        }
        for h in [r, c, s] { if !h.is_null() { WinHttpCloseHandle(h); } }
        ok.then_some(out)
    }
}

/// GET with headers (for a provider's model list). The reply text, or a short reason it failed.
pub fn get_text(url: &str, headers: &[(String, String)]) -> Result<String, String> {
    let u = parse_url(url).ok_or_else(|| format!("Invalid base URL: {url}"))?;
    unsafe {
        let Some(s) = session() else { return Err("Network setup failed.".into()) };
        let c = WinHttpConnect(s, w(&u.host).as_ptr(), u.port, 0);
        let r = if c.is_null() { std::ptr::null_mut() } else {
            WinHttpOpenRequest(c, w("GET").as_ptr(), w(&u.path).as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null(), if u.secure { WINHTTP_FLAG_SECURE } else { 0 })
        };
        if !r.is_null() { WinHttpSetTimeouts(r, 0, 10_000, 15_000, 30_000); }
        let hs: String = headers.iter().map(|(k, v)| format!("{k}: {v}
")).collect();
        let hw = w(&hs);
        let mut out = Vec::new();
        let mut status = 0u32;
        let ok = !r.is_null()
            && WinHttpSendRequest(r, hw.as_ptr(), (hw.len() - 1) as u32, std::ptr::null(), 0, 0, 0) != 0
            && WinHttpReceiveResponse(r, std::ptr::null_mut()) != 0;
        if ok {
            let mut sz = 4u32;
            WinHttpQueryHeaders(r, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, std::ptr::null(), &mut status as *mut _ as _, &mut sz, std::ptr::null_mut());
            let mut buf = vec![0u8; 16384];
            while out.len() < 4_000_000 {
                let mut n = 0u32;
                if WinHttpReadData(r, buf.as_mut_ptr() as _, buf.len() as u32, &mut n) == 0 || n == 0 { break; }
                out.extend_from_slice(&buf[..n as usize]);
            }
        }
        // The session stays open: it holds the connection for the next request.
        for h in [r, c] { if !h.is_null() { WinHttpCloseHandle(h); } }
        if !ok { return Err("Couldn't reach the provider. Check the base URL and your connection.".into()); }
        let text = String::from_utf8_lossy(&out).into_owned();
        if status >= 300 { return Err(http_error(status, &text)); }
        Ok(text)
    }
}

/// Any method with headers and a body, for small JSON APIs (Google Drive and sign-in). The status and the
/// reply text, or Err when the server couldn't be reached.
pub fn request(method: &str, url: &str, headers: &[(String, String)], body: &[u8]) -> Result<(u32, String), String> {
    let u = parse_url(url).ok_or_else(|| format!("Invalid URL: {url}"))?;
    unsafe {
        let Some(s) = session() else { return Err("Network setup failed.".into()) };
        let c = WinHttpConnect(s, w(&u.host).as_ptr(), u.port, 0);
        let r = if c.is_null() { std::ptr::null_mut() } else {
            WinHttpOpenRequest(c, w(method).as_ptr(), w(&u.path).as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null(), if u.secure { WINHTTP_FLAG_SECURE } else { 0 })
        };
        if !r.is_null() { WinHttpSetTimeouts(r, 0, 10_000, 20_000, 30_000); }
        let hs: String = headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
        let hw = w(&hs);
        let mut out = Vec::new();
        let mut status = 0u32;
        let ok = !r.is_null()
            && WinHttpSendRequest(r, hw.as_ptr(), (hw.len() - 1) as u32, body.as_ptr() as _, body.len() as u32, body.len() as u32, 0) != 0
            && WinHttpReceiveResponse(r, std::ptr::null_mut()) != 0;
        if ok {
            let mut sz = 4u32;
            WinHttpQueryHeaders(r, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, std::ptr::null(), &mut status as *mut _ as _, &mut sz, std::ptr::null_mut());
            let mut buf = vec![0u8; 16384];
            while out.len() < 8_000_000 {
                let mut n = 0u32;
                if WinHttpReadData(r, buf.as_mut_ptr() as _, buf.len() as u32, &mut n) == 0 || n == 0 { break; }
                out.extend_from_slice(&buf[..n as usize]);
            }
        }
        for h in [r, c] { if !h.is_null() { WinHttpCloseHandle(h); } }
        if !ok { return Err("No connection.".into()); }
        Ok((status, String::from_utf8_lossy(&out).into_owned()))
    }
}

/// Adds one call's usage to its account's total for this calendar month (local time).
fn record_spend(dir: &std::path::Path, account: &str, body: &str, used: &CallUse) {
    let model = serde_json::from_str::<serde_json::Value>(body).ok().and_then(|v| v["model"].as_str().map(String::from)).unwrap_or_default();
    crate::core::spend::record(dir, account, &month(), &model, used, crate::core::usage::now());
}

/// This calendar month in local time: "2026-12".
pub fn month() -> String {
    let mut t = unsafe { std::mem::zeroed() };
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t); }
    format!("{:04}-{:02}", t.wYear, t.wMonth)
}

/// llama.cpp may send timings and usage in separate chunks. Count streamed pieces
/// only as an approximation when the engine omits the reasoning token breakdown.
#[derive(Default)]
struct LocalStream {
    stats: LocalStats,
    reasoning_reported: bool,
    tools: bool,
}

impl LocalStream {
    fn observe(&mut self, data: &str) {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(data) else { return };
        let delta = &v["choices"][0]["delta"];
        self.tools |= delta["tool_calls"].is_array();
        if delta["content"].as_str().is_some_and(|s| !s.is_empty()) { self.stats.visible += 1; }
        if delta["reasoning_content"].as_str().is_some_and(|s| !s.is_empty()) { self.stats.reasoning += 1; }
        let timings = &v["timings"];
        if let Some(ms) = timings["prompt_ms"].as_f64() { self.stats.prompt_ms = ms; }
        if let Some(ms) = timings["predicted_ms"].as_f64() { self.stats.generation_ms = ms; }
        let usage = &v["usage"];
        if let Some(n) = usage["prompt_tokens"].as_u64().or_else(|| timings["prompt_n"].as_u64()) { self.stats.prompt = n; }
        if let Some(n) = usage["completion_tokens"].as_u64().or_else(|| timings["predicted_n"].as_u64()) { self.stats.generated = n; }
        if let Some(n) = usage["completion_tokens_details"]["reasoning_tokens"].as_u64() {
            self.stats.reasoning = n;
            self.reasoning_reported = true;
        }
    }

    fn finish(mut self) -> LocalStats {
        if self.reasoning_reported && !self.tools {
            self.stats.visible = self.stats.generated.saturating_sub(self.stats.reasoning);
        } else {
            self.stats.approximate = true;
        }
        self.stats
    }
}

#[test]
fn local_stream_keeps_generation_and_prompt_times_separate() {
    let mut stream = LocalStream::default();
    stream.observe(r#"{"timings":{"prompt_ms":2664,"predicted_ms":37501,"predicted_n":187}}"#);
    stream.observe(r#"{"usage":{"prompt_tokens":445,"completion_tokens":187,"completion_tokens_details":{"reasoning_tokens":180}}}"#);
    let stats = stream.finish();
    assert_eq!((stats.prompt, stats.visible, stats.reasoning), (445, 7, 180));
    assert!(stats.label(40.1).contains("5.0 tok/s"));
}

pub fn stream(req: &HttpRequest, f: ApiFormat, cancel: &HttpCancel, sink: &dyn Fn(Event)) {
    let mut local = req.url.strip_prefix(crate::core::local::BASE_URL)
        .filter(|path| *path == "/chat/completions").map(|_| LocalStream::default());
    let Some(u) = parse_url(&req.url) else {
        return sink(Event::Error(format!("Invalid base URL: {}", req.url)));
    };
    let fail = |what: &str| {
        let code = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        sink(Event::Error(format!("{what} failed (Windows error {code}). Check the base URL and your connection.")))
    };
    unsafe {
        let Some(s) = session() else { return fail("Network setup") };
        let c = WinHttpConnect(s, w(&u.host).as_ptr(), u.port, 0);
        if c.is_null() { return fail("Connection"); }
        let flags = if u.secure { WINHTTP_FLAG_SECURE } else { 0 };
        let r = WinHttpOpenRequest(c, w("POST").as_ptr(), w(&u.path).as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null(), flags);
        if r.is_null() { WinHttpCloseHandle(c); return fail("Request"); }
        WinHttpSetTimeouts(r, 0, 15_000, 30_000, 180_000);
        cancel.0.store(r, Ordering::SeqCst);

        let headers: String = req.headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
        let hw = w(&headers);
        let body = req.body.as_bytes();
        let sent = WinHttpSendRequest(r, hw.as_ptr(), (hw.len() - 1) as u32, body.as_ptr() as _, body.len() as u32, body.len() as u32, 0) != 0
            && WinHttpReceiveResponse(r, std::ptr::null_mut()) != 0;
        if !sent {
            // A cancelled request has already had its handle closed and reports nothing.
            if !cancel.0.load(Ordering::SeqCst).is_null() { fail("Request"); }
        } else {
            let mut status = 0u32;
            let mut sz = 4u32;
            WinHttpQueryHeaders(r, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, std::ptr::null(), &mut status as *mut _ as _, &mut sz, std::ptr::null_mut());
            let mut buf = vec![0u8; 8192];
            let mut lines = LineBuf::default();
            let mut errbody = Vec::new();
            let mut finished = false;
            // What this call was billed for, counted against the thread's account (core::spend) when it has one.
            let billed = crate::core::spend::billed();
            let mut used = CallUse::default();
            loop {
                // Read only what has arrived, so each piece of a slow stream shows at once
                // instead of waiting for a full buffer.
                let mut avail = 0u32;
                if WinHttpQueryDataAvailable(r, &mut avail) == 0 || avail == 0 { break; }
                let mut n = 0u32;
                if WinHttpReadData(r, buf.as_mut_ptr() as _, avail.min(buf.len() as u32), &mut n) == 0 || n == 0 { break; }
                if status >= 300 {
                    if errbody.len() < 16_384 { errbody.extend_from_slice(&buf[..n as usize]); }
                    continue;
                }
                lines.feed(&buf[..n as usize], |l| {
                    if finished { return; }
                    if let Some(d) = l.strip_prefix("data:") {
                        if let Some(stream) = &mut local { stream.observe(d); }
                        if billed.is_some() { if let Some(u) = parse_usage(f, d) { used.merge(u); } }
                        for e in parse_sse_all(f, d) {
                            if finished { break; }
                            finished = matches!(e, Event::Done | Event::Error(_));
                            sink(e);
                        }
                    }
                });
                if finished { break; }
            }
            if let Some(stream) = local.filter(|s| s.stats.generated > 0) { sink(Event::LocalStats(stream.finish())); }
            if let Some((dir, account)) = billed.filter(|_| used.total() > 0) { record_spend(&dir, &account, &req.body, &used); }
            if status >= 300 {
                sink(Event::Error(http_error(status, &String::from_utf8_lossy(&errbody))));
            } else if !finished && !cancel.0.load(Ordering::SeqCst).is_null() {
                sink(Event::Done); // Some servers just close the stream at the end.
            }
        }
        cancel.cancel();
        WinHttpCloseHandle(c);
    }
}
