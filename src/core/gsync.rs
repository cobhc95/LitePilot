//! Syncing the facts lists through the user's own Google Drive (its hidden app folder), the parts that need no
//! Windows: the three-way merge, the file kept in Drive, and the pieces of Google's sign-in for desktop apps
//! (PKCE, the browser link, the reply that reaches the loopback address, the token answer).
use serde_json::{json, Value};

const FORMAT: &str = "litepilot-memories";

/// The list after a sync. `base` is the list as it was after the last sync on this PC, so a fact missing from one
/// side was either added on the other side (kept) or deleted on this one (dropped):
/// - on both sides: kept;
/// - only here: kept if it is new since the last sync, dropped if it was there then (deleted on another PC);
/// - only in Drive: kept if it is new since the last sync, dropped if it was there then (deleted on this PC).
///
/// The order here is kept, and facts from other PCs go at the end. With no base (the first sync) nothing is
/// dropped: both lists are joined.
pub fn merge(local: &[String], remote: &[String], base: &[String]) -> Vec<String> {
    let has = |l: &[String], f: &str| l.iter().any(|x| x == f);
    let mut out: Vec<String> = Vec::new();
    for f in local {
        if (has(remote, f) || !has(base, f)) && !has(&out, f) { out.push(f.clone()); }
    }
    for f in remote {
        if !has(local, f) && !has(base, f) && !has(&out, f) { out.push(f.clone()); }
    }
    out
}

/// True when two lists hold the same facts, in any order.
pub fn same_facts(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().all(|f| b.contains(f)) && b.iter().all(|f| a.contains(f))
}

/// The file kept in Drive for one list.
pub fn to_file(list: &[String], now_ms: u64) -> String {
    json!({"format": FORMAT, "version": 1, "updated": now_ms, "memories": list}).to_string()
}

/// The facts in a file from Drive. None when it isn't one of LitePilot's lists (it is then left alone).
pub fn from_file(text: &str) -> Option<Vec<String>> {
    let v: Value = serde_json::from_str(text).ok()?;
    if v["format"].as_str() != Some(FORMAT) { return None; }
    Some(v["memories"].as_array()?.iter().filter_map(|x| x.as_str().map(String::from)).collect())
}

/// The Drive file name for a list: "memories.json" for the shared list, "memories-<account>.json" for an account's own.
pub fn file_name(account: Option<&str>) -> String {
    match account {
        Some(a) => format!("memories-{}.json", a.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect::<String>()),
        None => "memories.json".into(),
    }
}

// ---- Sign-in ----

pub fn b64url(data: &[u8]) -> String {
    crate::core::attach::b64(data).trim_end_matches('=').replace('+', "-").replace('/', "_")
}

fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'), b'a'..=b'z' => Some(c - b'a' + 26), b'0'..=b'9' => Some(c - b'0' + 52),
        b'-' | b'+' => Some(62), b'_' | b'/' => Some(63), _ => None,
    };
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes().filter(|c| *c != b'=') {
        acc = acc << 6 | val(c)? as u32;
        bits += 6;
        if bits >= 8 { bits -= 8; out.push((acc >> bits) as u8); acc &= (1 << bits) - 1; }
    }
    Some(out)
}

/// The PKCE challenge Google checks the verifier against: base64url(SHA-256(verifier)).
pub fn challenge(verifier: &str) -> String {
    use sha2::{Digest, Sha256};
    b64url(&Sha256::digest(verifier.as_bytes()))
}

pub fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn dec(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() => {
                let h = |c: u8| (c as char).to_digit(16).unwrap_or(0) as u8;
                out.push(h(b[i + 1]) * 16 + h(b[i + 2]));
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// What Google is asked for: the hidden app folder in Drive (no other files), and the account's email to show.
pub const SCOPES: &str = "openid email https://www.googleapis.com/auth/drive.appdata";

/// The browser link that starts the sign-in.
pub fn auth_url(auth_endpoint: &str, client_id: &str, redirect: &str, challenge: &str, state: &str) -> String {
    format!(
        "{auth_endpoint}?client_id={}&redirect_uri={}&response_type=code&scope={}&code_challenge={challenge}&code_challenge_method=S256&state={state}&access_type=offline&prompt=consent",
        enc(client_id), enc(redirect), enc(SCOPES)
    )
}

/// What the browser brought back to the loopback address, from the request's first line
/// ("GET /?code=...&state=... HTTP/1.1"). Ok(code) when the state matches; Err(reason) otherwise.
/// None for a request that isn't the sign-in reply (a favicon, say).
pub fn reply_code(first_line: &str, state: &str) -> Option<Result<String, String>> {
    let target = first_line.split_whitespace().nth(1)?;
    let query = target.split_once('?').map(|x| x.1)?;
    let get = |k: &str| query.split('&').find_map(|p| p.split_once('=').filter(|(a, _)| *a == k).map(|(_, v)| dec(v)));
    if let Some(e) = get("error") {
        return Some(Err(if e == "access_denied" { "You cancelled the Google sign-in.".into() } else { format!("Google refused the sign-in ({e}).") }));
    }
    let code = get("code")?;
    if get("state").as_deref() != Some(state) { return Some(Err("The sign-in reply didn't match. Try again.".into())); }
    Some(Ok(code))
}

/// The form body that trades the code for tokens.
pub fn code_form(code: &str, client_id: &str, secret: &str, redirect: &str, verifier: &str) -> String {
    format!("code={}&client_id={}&client_secret={}&redirect_uri={}&code_verifier={}&grant_type=authorization_code", enc(code), enc(client_id), enc(secret), enc(redirect), enc(verifier))
}

/// The form body that gets a fresh access token.
pub fn refresh_form(refresh: &str, client_id: &str, secret: &str) -> String {
    format!("refresh_token={}&client_id={}&client_secret={}&grant_type=refresh_token", enc(refresh), enc(client_id), enc(secret))
}

#[derive(Debug, Default, PartialEq)]
pub struct Tokens { pub access: String, pub expires_in: u64, pub refresh: String, pub email: String }

/// Google's token answer. Err with a readable reason when it has no access token.
pub fn parse_tokens(text: &str) -> Result<Tokens, String> {
    let v: Value = serde_json::from_str(text).map_err(|_| "Google sent an answer LitePilot couldn't read.".to_string())?;
    let Some(access) = v["access_token"].as_str().filter(|s| !s.is_empty()) else {
        return Err(match v["error"].as_str() {
            Some("invalid_grant") => "Your Google sign-in has expired or was removed. Sign in again.".into(),
            Some(e) => format!("Google refused: {}", v["error_description"].as_str().unwrap_or(e)),
            None => "Google sent no access token.".into(),
        });
    };
    let email = v["id_token"].as_str().and_then(id_token_email).unwrap_or_default();
    Ok(Tokens { access: access.into(), expires_in: v["expires_in"].as_u64().unwrap_or(3600), refresh: v["refresh_token"].as_str().unwrap_or("").into(), email })
}

/// The email inside Google's ID token (its middle part). It came straight from Google over HTTPS, so it is only read, not checked.
fn id_token_email(t: &str) -> Option<String> {
    let body = b64url_decode(t.split('.').nth(1)?)?;
    let v: Value = serde_json::from_slice(&body).ok()?;
    v["email"].as_str().map(String::from)
}

/// The body that creates a file in the hidden app folder (Drive's multipart upload) and its Content-Type.
pub fn multipart(name: &str, content: &str, boundary: &str) -> (String, String) {
    let meta = json!({"name": name, "parents": ["appDataFolder"], "mimeType": "application/json"});
    (
        format!("--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{meta}\r\n--{boundary}\r\nContent-Type: application/json\r\n\r\n{content}\r\n--{boundary}--\r\n"),
        format!("multipart/related; boundary={boundary}"),
    )
}

/// The id of the newest file of this name in a Drive file list. Several can exist if two PCs created it at once.
pub fn file_id(list: &str, name: &str) -> Option<String> {
    let v: Value = serde_json::from_str(list).ok()?;
    let mut files: Vec<&Value> = v["files"].as_array()?.iter().filter(|f| f["name"].as_str() == Some(name)).collect();
    files.sort_by(|a, b| b["modifiedTime"].as_str().unwrap_or("").cmp(a["modifiedTime"].as_str().unwrap_or("")));
    files.first().and_then(|f| f["id"].as_str().map(String::from))
}

/// Every file id in a Drive file list (to delete them all when the user removes the Google copy).
pub fn all_ids(list: &str) -> Vec<String> {
    serde_json::from_str::<Value>(list).ok().and_then(|v| v["files"].as_array().map(|a| a.iter().filter_map(|f| f["id"].as_str().map(String::from)).collect())).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn l(v: &[&str]) -> Vec<String> { v.iter().map(|s| s.to_string()).collect() }

    #[test]
    fn first_sync_joins_both_lists() {
        assert_eq!(merge(&l(&["a", "b"]), &l(&["b", "c"]), &[]), l(&["a", "b", "c"]));
    }

    #[test]
    fn additions_and_deletions_from_each_side_carry_over() {
        let base = l(&["a", "b", "c"]);
        // Here: deleted b, added d. Other PC: deleted c, added e.
        let local = l(&["a", "c", "d"]);
        let remote = l(&["a", "b", "e"]);
        assert_eq!(merge(&local, &remote, &base), l(&["a", "d", "e"]));
    }

    #[test]
    fn an_offline_pc_keeps_what_it_added() {
        let base = l(&["a"]);
        assert_eq!(merge(&l(&["a", "new here"]), &l(&["a"]), &base), l(&["a", "new here"]));
        assert_eq!(merge(&l(&["a"]), &l(&["a", "new there"]), &base), l(&["a", "new there"]));
        // Clearing everything here clears Drive too.
        assert_eq!(merge(&[], &l(&["a"]), &base), Vec::<String>::new());
    }

    #[test]
    fn no_repeats() {
        assert_eq!(merge(&l(&["a", "a"]), &l(&["a"]), &[]), l(&["a"]));
        assert!(same_facts(&l(&["a", "b"]), &l(&["b", "a"])));
        assert!(!same_facts(&l(&["a"]), &l(&["a", "b"])));
    }

    #[test]
    fn drive_file_round_trip() {
        let f = to_file(&l(&["likes tea", "PC: Zorblax"]), 5);
        assert_eq!(from_file(&f), Some(l(&["likes tea", "PC: Zorblax"])));
        assert_eq!(from_file("{\"memories\":[\"x\"]}"), None);
        assert_eq!(file_name(None), "memories.json");
        assert_eq!(file_name(Some("api-17/../x")), "memories-api-17x.json");
    }

    #[test]
    fn pkce_matches_the_rfc_example() {
        // RFC 7636, appendix B.
        assert_eq!(challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn reads_the_browser_reply() {
        assert_eq!(reply_code("GET /?state=xyz&code=4%2F0Ab_c&scope=email HTTP/1.1", "xyz"), Some(Ok("4/0Ab_c".into())));
        assert!(matches!(reply_code("GET /?state=bad&code=1 HTTP/1.1", "xyz"), Some(Err(_))));
        assert!(matches!(reply_code("GET /?error=access_denied&state=xyz HTTP/1.1", "xyz"), Some(Err(e)) if e.contains("cancelled")));
        assert_eq!(reply_code("GET /favicon.ico HTTP/1.1", "xyz"), None);
    }

    #[test]
    fn reads_tokens_and_the_email() {
        let payload = b64url(br#"{"email":"someone@example.com","sub":"1"}"#);
        let t = parse_tokens(&format!(r#"{{"access_token":"ya29","expires_in":3599,"refresh_token":"1//r","id_token":"h.{payload}.s"}}"#)).unwrap();
        assert_eq!(t, Tokens { access: "ya29".into(), expires_in: 3599, refresh: "1//r".into(), email: "someone@example.com".into() });
        assert!(parse_tokens(r#"{"error":"invalid_grant"}"#).unwrap_err().contains("expired"));
    }

    #[test]
    fn picks_the_newest_file() {
        let list = r#"{"files":[{"id":"old","name":"memories.json","modifiedTime":"2026-01-01T00:00:00Z"},{"id":"new","name":"memories.json","modifiedTime":"2026-02-01T00:00:00Z"},{"id":"o","name":"memories-x.json"}]}"#;
        assert_eq!(file_id(list, "memories.json").as_deref(), Some("new"));
        assert_eq!(file_id(list, "nope.json"), None);
        assert_eq!(all_ids(list).len(), 3);
    }

    #[test]
    fn link_asks_only_for_the_app_folder() {
        let u = auth_url("https://accounts.google.com/o/oauth2/v2/auth", "id.apps", "http://127.0.0.1:5000", "ch", "st");
        assert!(u.contains("scope=openid%20email%20https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fdrive.appdata&"));
        assert!(u.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A5000&") && u.contains("code_challenge_method=S256"));
    }
}
