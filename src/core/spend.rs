//! What the API accounts have spent this month, estimated by LitePilot from the token usage each reply reports
//! (`protocol::parse_usage`) and a small built-in price list. A normal API key can't read the real balance or
//! credit, so this counts only LitePilot's own requests. Kept per account and calendar month in
//! `spend-<account>.json` beside the settings: month, dollars and token counts only, never keys or chat text.
//! A model with no known price is counted in tokens. Platform-neutral.
use super::protocol::CallUse;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// Dollars per million tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Price { pub input: f64, pub output: f64, pub cache_read: f64, pub cache_write: f64 }

/// Cache writes (5-minute) cost 1.25x input on the Anthropic API.
const fn claude(input: f64, output: f64, cache_read: f64) -> Price { Price { input, output, cache_read, cache_write: input * 1.25 } }

/// The bare model id: no "anthropic/" prefix, no date snapshot ("-20251001", "@20251001"), dots as dashes.
fn bare(model: &str) -> String {
    let m = model.rsplit('/').next().unwrap_or(model).to_ascii_lowercase().replace('.', "-");
    let m = m.split('@').next().unwrap_or(&m).to_string();
    match m.rsplit_once('-') {
        Some((head, tail)) if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_digit()) => head.to_string(),
        _ => m,
    }
}

/// Whether DeepSeek charges its peak rate at this moment (Unix seconds): 01:00-04:00 and 06:00-10:00 UTC,
/// Monday to Friday. Chinese public holidays are off-peak too; they aren't known here, so those days count at
/// the peak rate (the estimate can only come out a little high, never low).
pub fn deepseek_peak(utc: i64) -> bool {
    let day = (utc.div_euclid(86_400) + 4).rem_euclid(7); // 0 = Sunday (1970-01-01 was a Thursday)
    let hour = utc.rem_euclid(86_400) / 3600;
    (1..=5).contains(&day) && ((1..4).contains(&hour) || (6..10).contains(&hour))
}

/// The price of a model at a moment, when known. Anthropic's list prices as of 2026-11; DeepSeek's from its
/// pricing page (2026-12). `prompt`: the call's whole input, for models priced by prompt size.
pub fn price(model: &str, prompt: u64, utc: i64) -> Option<Price> {
    Some(match bare(model).as_str() {
        "claude-fable-5-2" => claude(8.0, 40.0, 0.20),
        "claude-fable-5-1" => claude(10.0, 50.0, 0.25),
        "claude-fable-5" => claude(10.0, 50.0, 1.0),
        "claude-opus-5-5" => claude(4.0, 20.0, 0.20),
        "claude-opus-5" | "claude-opus-4-8" | "claude-opus-4-7" | "claude-opus-4-6" => claude(5.0, 25.0, 0.50),
        "claude-sonnet-5-5" => claude(2.0, 10.0, 0.10),
        "claude-sonnet-5" => claude(2.0, 10.0, 0.20),
        "claude-sonnet-4-6" => claude(3.0, 15.0, 0.30),
        // Prompts over 100K tokens cost five times as much on Haiku 5.5.
        "claude-haiku-5-5" if prompt > 100_000 => claude(0.50, 2.50, 0.05),
        "claude-haiku-5-5" => claude(0.10, 0.50, 0.01),
        "claude-haiku-4-5" => claude(1.0, 5.0, 0.10),
        // DeepSeek: off-peak is half the peak rate; it has no cache-write charge.
        m @ ("deepseek-flash" | "deepseek-v4-flash" | "deepseek-v4-flash-vision-exp" | "deepseek-v4-pro") => {
            let p = if m == "deepseek-v4-pro" { Price { input: 1.32, output: 3.96, cache_read: 0.044, cache_write: 1.32 } }
                else { Price { input: 0.30, output: 1.20, cache_read: 0.006, cache_write: 0.30 } };
            let k = if deepseek_peak(utc) { 1.0 } else { 0.5 };
            Price { input: p.input * k, output: p.output * k, cache_read: p.cache_read * k, cache_write: p.cache_write * k }
        }
        _ => return None,
    })
}

/// One call's cost in dollars, or None when the model's price isn't known.
pub fn cost(model: &str, u: &CallUse, utc: i64) -> Option<f64> {
    let p = price(model, u.input + u.cache_read + u.cache_write, utc)?;
    Some((u.input as f64 * p.input + u.output as f64 * p.output + u.cache_read as f64 * p.cache_read + u.cache_write as f64 * p.cache_write) / 1e6)
}

/// One account's running total for one month.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Month {
    /// Estimated dollars for the calls whose model had a price.
    pub usd: f64,
    /// Every token counted (input of all kinds plus output).
    pub tokens: u64,
    /// Tokens of calls whose model had no known price.
    pub unpriced: u64,
}

impl Month {
    /// "$3.42 (est.)", "12,345 tokens", or both when some models had no price.
    pub fn label(&self) -> String {
        let money = if self.usd > 0.0 && self.usd < 0.005 { "<$0.01".to_string() } else { format!("${:.2}", self.usd) };
        match (self.tokens > self.unpriced, self.unpriced > 0) {
            (true, false) => format!("{money} (est.)"),
            (true, true) => format!("{money} + {} (est.)", tokens_text(self.unpriced)),
            (false, true) => tokens_text(self.unpriced),
            (false, false) => "$0.00".into(),
        }
    }
}

fn tokens_text(n: u64) -> String {
    let d = n.to_string();
    let mut s = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i) % 3 == 0 { s.push(','); }
        s.push(c);
    }
    format!("{s} tokens")
}

fn clean(account: &str) -> String { account.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect() }
fn path(dir: &Path, account: &str) -> PathBuf { dir.join(format!("spend-{}.json", clean(account))) }

fn lock() -> std::sync::MutexGuard<'static, ()> {
    static L: Mutex<()> = Mutex::new(());
    L.lock().unwrap_or_else(|e| e.into_inner())
}

/// Goes up by one each time a call is recorded, so an open menu can tell to redraw.
static CHANGES: AtomicU64 = AtomicU64::new(0);
pub fn changes() -> u64 { CHANGES.load(Ordering::Relaxed) }

fn read(dir: &Path, account: &str) -> Value {
    std::fs::read_to_string(path(dir, account)).ok().and_then(|s| serde_json::from_str(&s).ok()).filter(Value::is_object).unwrap_or_else(|| json!({}))
}

/// The total for `month` ("2026-12").
pub fn get(dir: &Path, account: &str, month: &str) -> Month {
    let _g = lock();
    let v = &read(dir, account)[month];
    Month { usd: v["usd"].as_f64().unwrap_or(0.0), tokens: v["tokens"].as_u64().unwrap_or(0), unpriced: v["unpriced"].as_u64().unwrap_or(0) }
}

/// Adds one call to the account's total for `month`.
pub fn record(dir: &Path, account: &str, month: &str, model: &str, u: &CallUse, utc: i64) {
    let n = u.total();
    if n == 0 || account.is_empty() { return; }
    let _g = lock();
    let mut all = read(dir, account);
    let m = &mut all[month];
    if !m.is_object() { *m = json!({"usd": 0.0, "tokens": 0, "unpriced": 0}); }
    m["tokens"] = (m["tokens"].as_u64().unwrap_or(0) + n).into();
    match cost(model, u, utc) {
        Some(c) => m["usd"] = (m["usd"].as_f64().unwrap_or(0.0) + c).into(),
        None => m["unpriced"] = (m["unpriced"].as_u64().unwrap_or(0) + n).into(),
    }
    let _ = std::fs::write(path(dir, account), all.to_string());
    CHANGES.fetch_add(1, Ordering::Relaxed);
}

thread_local! {
    /// The account the requests made on this thread are counted against (the settings folder and its id).
    static BILL: RefCell<Option<(PathBuf, String)>> = const { RefCell::new(None) };
}

/// Until the returned guard is dropped, API requests made on this thread count against `account`.
pub fn bill_to(dir: &Path, account: &str) -> BillGuard {
    let prev = BILL.with_borrow_mut(|b| b.replace((dir.to_path_buf(), account.to_string())));
    BillGuard(prev)
}
pub struct BillGuard(Option<(PathBuf, String)>);
impl Drop for BillGuard { fn drop(&mut self) { let p = self.0.take(); BILL.with_borrow_mut(|b| *b = p); } }

/// The account this thread's requests count against, if any.
pub fn billed() -> Option<(PathBuf, String)> { BILL.with_borrow(|b| b.clone()) }

#[cfg(test)]
mod tests {
    use super::*;
    fn u(input: u64, output: u64, cache_read: u64, cache_write: u64) -> CallUse { CallUse { input, output, cache_read, cache_write } }

    #[test]
    fn claude_prices() {
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        // 1M of each kind on Opus 5.5: 4 + 20 + 0.20 + 5 (1.25x input).
        assert!(near(cost("claude-opus-5-5", &u(1_000_000, 1_000_000, 1_000_000, 1_000_000), 0).unwrap(), 29.2));
        assert!(near(cost("claude-haiku-5-5", &u(1000, 100, 0, 0), 0).unwrap(), (1000.0 * 0.10 + 100.0 * 0.50) / 1e6));
        // Over 100K of prompt, Haiku 5.5 costs its higher rate.
        assert!(near(cost("claude-haiku-5-5", &u(200_000, 0, 0, 0), 0).unwrap(), 0.10));
        assert!(near(cost("claude-fable-5-2", &u(0, 1_000_000, 0, 0), 0).unwrap(), 40.0));
        assert!(near(cost("claude-sonnet-4-6", &u(1_000_000, 0, 0, 0), 0).unwrap(), 3.0));
        // Snapshot ids, prefixes and dotted ids price as their model.
        assert_eq!(price("claude-haiku-4-5-20251001", 0, 0), price("claude-haiku-4-5", 0, 0));
        assert_eq!(price("anthropic/claude-opus-4.6", 0, 0), price("claude-opus-4-6", 0, 0));
        assert!(price("claude-haiku-4-5", 0, 0).is_some());
        // Unknown prices aren't guessed.
        assert_eq!(price("claude-opus-4-5-20251101", 0, 0), None);
        assert_eq!(price("gpt-oss-20b", 0, 0), None);
    }

    #[test]
    fn deepseek_peak_hours() {
        // 2026-12-08 is a Tuesday. 02:30 UTC is peak; 12:00 UTC is off-peak; Saturday 02:30 is off-peak.
        let tue = 1_796_688_000; // 2026-12-08 00:00 UTC
        assert!(deepseek_peak(tue + 2 * 3600 + 1800));
        assert!(!deepseek_peak(tue + 12 * 3600));
        assert!(!deepseek_peak(tue + 4 * 3600));
        assert!(deepseek_peak(tue + 9 * 3600 + 3599));
        assert!(!deepseek_peak(tue + 4 * 86_400 + 2 * 3600));
        let peak = cost("deepseek-flash", &u(1_000_000, 0, 0, 0), tue + 2 * 3600).unwrap();
        let off = cost("deepseek-flash", &u(1_000_000, 0, 0, 0), tue + 12 * 3600).unwrap();
        assert!((peak - 0.30).abs() < 1e-9 && (off - 0.15).abs() < 1e-9);
    }

    #[test]
    fn monthly_totals_and_labels() {
        let dir = std::env::temp_dir().join(format!("lp-spend-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        record(&dir, "api-1", "2026-12", "claude-opus-5-5", &u(100_000, 10_000, 0, 0), 0);
        record(&dir, "api-1", "2026-12", "claude-opus-5-5", &u(100_000, 10_000, 0, 0), 0);
        record(&dir, "api-1", "2026-11", "claude-opus-5-5", &u(1, 1, 0, 0), 0);
        let m = get(&dir, "api-1", "2026-12");
        assert!((m.usd - 1.2).abs() < 1e-9 && m.tokens == 220_000 && m.unpriced == 0);
        assert_eq!(m.label(), "$1.20 (est.)");
        record(&dir, "api-1", "2026-12", "mystery-model", &u(1000, 234, 0, 0), 0);
        assert_eq!(get(&dir, "api-1", "2026-12").label(), "$1.20 + 1,234 tokens (est.)");
        assert_eq!(Month { usd: 0.0, tokens: 50, unpriced: 50 }.label(), "50 tokens");
        assert_eq!(Month { usd: 0.0001, tokens: 50, unpriced: 0 }.label(), "<$0.01 (est.)");
        assert_eq!(get(&dir, "api-2", "2026-12"), Month::default());
        // The file holds the month's figures and nothing else.
        let text = std::fs::read_to_string(dir.join("spend-api-1.json")).unwrap();
        assert!(!text.contains("claude") && !text.contains("mystery"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn billing_follows_the_thread() {
        assert!(billed().is_none());
        {
            let _g = bill_to(Path::new("x"), "api-9");
            assert_eq!(billed().map(|b| b.1), Some("api-9".into()));
        }
        assert!(billed().is_none());
    }
}
