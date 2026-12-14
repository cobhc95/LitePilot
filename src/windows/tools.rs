//! Runs the tools API accounts call (see core::tools): web search (the Brave Search API when the user added a key,
//! else Bing, then DuckDuckGo), reading a page, a
//! place's time, weather and opening hours (OpenStreetMap and Open-Meteo), and the read-only PC checks (windows/diag).
use super::http;
use crate::core::tools::{self as t, Call};
use serde_json::Value;

/// What one reply's tool calls may reach. read_page opens only links this reply's searches or place lookups returned
/// and links the user typed, so a page can't steer it to an address of its own choosing (one that would carry data
/// from this PC away in its query, say).
pub struct Turn { links: Vec<String>, calls: usize, searches: usize, reads: usize }

fn norm(u: &str) -> String { u.split('#').next().unwrap_or(u).trim().trim_end_matches('/').to_ascii_lowercase() }

impl Turn {
    /// `user_texts`: the user's messages in this chat; links in them may be opened.
    pub fn new(user_texts: &[&str]) -> Self {
        // Parentheses can be part of a link (Wikipedia's "Rust_(programming_language)"); a closing one without its opener isn't.
        let links = user_texts.iter().flat_map(|t| t.split(|c: char| c.is_whitespace() || "<>\"'".contains(c)))
            .map(|w| w.trim_start_matches('(').trim_end_matches(['.', ',', ';', ':', '!', '?']))
            .map(|w| if w.ends_with(')') && !w.contains('(') { &w[..w.len() - 1] } else { w })
            .filter(|w| w.starts_with("http://") || w.starts_with("https://")).map(norm).collect();
        Turn { links, calls: 0, searches: 0, reads: 0 }
    }
    fn allow(&mut self, url: &str) { self.links.push(norm(url)); }
    fn allowed(&self, url: &str) -> bool { self.links.contains(&norm(url)) }
}

/// Runs one call and returns what the model sees.
pub fn run(c: &Call, turn: &mut Turn) -> String {
    turn.calls += 1;
    if turn.calls > t::MAX_CALLS { return "Tool limit for this reply reached. Answer with what you have.".into(); }
    let a = c.args_json();
    let arg = |k: &str| a[k].as_str().unwrap_or("").trim().to_string();
    match c.name.as_str() {
        // A few searches and pages are enough for an answer; each one costs the next request its length.
        "web_search" if turn.searches >= t::MAX_SEARCHES => "Search limit for this reply reached. Answer from the results you have, and say what you couldn't confirm.".into(),
        "read_page" if turn.reads >= t::MAX_READS => "Page limit for this reply reached. Answer from what you have, and say what you couldn't confirm.".into(),
        "web_search" => { turn.searches += 1; search(&arg("query"), turn) }
        "image_search" if turn.searches >= t::MAX_SEARCHES => "Search limit for this reply reached. Show the pictures you have.".into(),
        "image_search" => { turn.searches += 1; pictures(&arg("query"), turn) }
        "read_page" => { turn.reads += 1; read(&arg("url"), turn) }
        "place_info" => place(&arg("query"), turn),
        n if n.starts_with(t::PC) => super::diag::call(&n[t::PC.len()..], &a),
        n => format!("There is no tool called {n}."),
    }
}

fn get(url: &str) -> Result<String, String> {
    http::get_text(url, &[("Accept-Language".into(), "en-GB,en;q=0.8".into())])
}

fn search(q: &str, turn: &mut Turn) -> String {
    if q.is_empty() { return "Give a query to search for.".into(); }
    let q: String = q.chars().take(300).collect();
    // With the user's Brave Search API key, a real search API answers. Without one, LitePilot reads search pages,
    // and those now give programs poor results: Bing matches only one word of the query, DuckDuckGo soon asks for a captcha.
    let key = super::secrets::get(t::SEARCH_KEY);
    let mut note = "";
    let mut hits = Vec::new();
    if !key.is_empty() {
        match http::get_text(&t::brave_api_url(&q), &[("Accept".into(), "application/json".into()), ("X-Subscription-Token".into(), key)]) {
            Ok(x) => hits = t::brave_api(&x),
            Err(e) if ["HTTP 401", "HTTP 403", "HTTP 422"].iter().any(|c| e.starts_with(c)) => note = "\n(The Brave Search key in LitePilot's settings was refused, so these results come from a web page search and may be poorer. Tell the user.)",
            Err(_) => note = "\n(Brave Search didn't answer, so these results come from a web page search and may be poorer.)",
        }
    }
    // News and anything recent: Bing's news page first (dated stories, each with its publisher), then the web.
    let mut news = Vec::new();
    if hits.is_empty() && t::newsy(&q) {
        news = get(&format!("https://www.bing.com/news/search?q={}&setlang=en-GB", t::encode(&q))).map(|x| t::bing_news(&x)).unwrap_or_default();
        news.truncate(6);
    }
    if hits.is_empty() {
        hits = get(&format!("https://www.bing.com/search?q={}&setlang=en-GB", t::encode(&q))).map(|x| t::bing_html(&x)).unwrap_or_default();
    }
    if hits.is_empty() {
        hits = get(&format!("https://www.bing.com/search?format=rss&q={}", t::encode(&q))).map(|x| t::bing_rss(&x)).unwrap_or_default();
    }
    if hits.is_empty() {
        hits = get(&format!("https://html.duckduckgo.com/html/?q={}", t::encode(&q))).map(|x| t::ddg_html(&x)).unwrap_or_default();
    }
    if !news.is_empty() { hits.truncate(4); news.extend(hits); hits = news; }
    hits.retain(|h| !t::private_url(&h.url));
    for h in &hits { turn.allow(&h.url); }
    t::hits_text(&q, &hits) + note
}

/// Bing's copy of each picture an image search found, by the picture's own link: used when the picture's site
/// won't hand it over (some refuse other sites' visitors), so the reply still shows it.
static COPIES: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

/// Bing's copy of a picture an image search returned, if there is one.
pub fn copy_of(image: &str) -> Option<String> {
    COPIES.lock().unwrap_or_else(|e| e.into_inner()).iter().rev().find(|(i, _)| i == image).map(|(_, c)| c.clone())
}

fn pictures(q: &str, turn: &mut Turn) -> String {
    if q.is_empty() { return "Give what to find pictures of.".into(); }
    let q: String = q.chars().take(200).collect();
    let mut pics = get(&format!("https://www.bing.com/images/search?q={}&setlang=en-GB&adlt=moderate&first=1", t::encode(&q)))
        .map(|x| t::bing_images(&x)).unwrap_or_default();
    pics.retain(|p| !t::private_url(&p.image) && !t::private_url(&p.page));
    pics.truncate(8);
    let mut c = COPIES.lock().unwrap_or_else(|e| e.into_inner());
    for p in &pics {
        turn.allow(&p.page);
        if p.copy.starts_with("https://") { c.push((p.image.clone(), p.copy.clone())); }
    }
    let n = c.len();
    if n > 400 { c.drain(..n - 400); }
    drop(c);
    t::pics_text(&q, &pics)
}

fn read(url: &str, turn: &mut Turn) -> String {
    if url.is_empty() { return "Give the page's link.".into(); }
    if t::private_url(url) { return "That link points at this PC or the local network, which read_page never opens.".into(); }
    if !turn.allowed(url) { return "read_page opens only links from this reply's web_search or place_info results, or links the user gave. Search first.".into(); }
    match get(url) {
        Ok(body) if body.contains('\0') || body.starts_with("%PDF") => "That link isn't a web page LitePilot can read (it looks like a file).".into(),
        Ok(body) => t::page_text(&body, 3000),
        Err(e) if e.starts_with("HTTP") => format!("Couldn't open that page: {}", e.chars().take(120).collect::<String>()),
        Err(_) => "Couldn't open that page (no connection, or the site didn't answer).".into(),
    }
}

fn place(q: &str, turn: &mut Turn) -> String {
    if q.is_empty() { return "Give a place, address or business with its town.".into(); }
    let q: String = q.chars().take(200).collect();
    let places: Value = match get(&t::nominatim_url(&q)) {
        Ok(x) => serde_json::from_str(&x).unwrap_or(Value::Null),
        Err(_) => return "Couldn't reach OpenStreetMap to look that place up. Try web_search instead.".into(),
    };
    let first = &places[0];
    let forecast = match (first["lat"].as_str(), first["lon"].as_str()) {
        (Some(lat), Some(lon)) => get(&t::forecast_url(lat, lon)).ok().and_then(|x| serde_json::from_str::<Value>(&x).ok()),
        _ => None,
    };
    for p in places.as_array().into_iter().flatten() {
        for k in ["website", "contact:website"] { if let Some(w) = p["extratags"][k].as_str() { turn.allow(w); } }
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    t::place_report(&q, &places, forecast.as_ref(), now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_page_opens_only_links_it_was_given() {
        let wiki = Turn::new(&["read https://en.wikipedia.org/wiki/Rust_(programming_language) and (https://example.org/x)"]);
        assert!(wiki.allowed("https://en.wikipedia.org/wiki/Rust_(programming_language)") && wiki.allowed("https://example.org/x"));
        let mut turn = Turn::new(&["see https://example.com/page, thanks"]);
        assert!(turn.allowed("https://example.com/page/"));
        assert!(!turn.allowed("https://evil.example/?d=secret"));
        assert!(read("https://evil.example/?d=secret", &mut turn).contains("only links"));
        assert!(read("http://192.168.1.1/", &mut turn).contains("local network"));
        let c = Call { id: "1".into(), name: "nope".into(), args: String::new() };
        assert!(run(&c, &mut turn).contains("no tool"));
    }

    /// Asks the real services: Bing (or DuckDuckGo), a page from the results, OpenStreetMap and Open-Meteo, and one PC check.
    #[test]
    #[ignore = "uses the internet"]
    fn live_tools() {
        let mut turn = Turn::new(&[]);
        let call = |name: &str, args: &str, turn: &mut Turn| run(&Call { id: "x".into(), name: name.into(), args: args.into() }, turn);
        let s = call("web_search", r#"{"query":"Rust programming language"}"#, &mut turn);
        println!("SEARCH\n{s}\n");
        assert!(s.contains("1. ") && s.contains("http"), "{s}");
        let first = s.lines().find(|l| l.trim_start().starts_with("http")).unwrap().trim().to_string();
        let page = call("read_page", &format!("{{\"url\":\"{first}\"}}"), &mut turn);
        println!("PAGE {first}\n{}\n", page.chars().take(400).collect::<String>());
        assert!(page.len() > 100, "{page}");
        let p = call("place_info", r#"{"query":"Barclays, Colchester"}"#, &mut turn);
        println!("PLACE\n{p}\n");
        assert!(p.contains("Local time at") && p.contains("opening hours"), "{p}");
        let tokyo = call("place_info", r#"{"query":"Tokyo"}"#, &mut turn);
        println!("TOKYO\n{}\n", tokyo.lines().take(3).collect::<Vec<_>>().join("\n"));
        assert!(tokyo.contains("UTC+9"), "{tokyo}");
        let pc = call("pc_sys", r#"{"what":"os"}"#, &mut turn);
        println!("PC\n{}\n", pc.chars().take(300).collect::<String>());
        assert!(pc.to_lowercase().contains("windows"), "{pc}");
    }


}
