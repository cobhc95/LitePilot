//! Keeping a long chat inside a local model's context: the older messages are replaced, for the model only, by a
//! summary. The chat keeps them on screen above a divider; the summary is a message of its own ("summary" role) whose
//! first line is that divider's label.
use super::Msg;
use super::protocol::request_turns;

/// How full the context may get before the older messages are summarized, in percent.
pub const AUTO_AT: u64 = 85;

/// What the model gets in place of everything before the summary.
pub fn lead(summary: &str) -> String {
    format!("Summary of the earlier conversation (older messages were removed to save space):\n{}", body(summary))
}

/// A summary message: the divider's label on the first line, then the summary.
pub fn make(label: &str, summary: &str) -> Msg { Msg::new("summary", format!("{label}\n{}", summary.trim())) }
pub fn label(text: &str) -> &str { text.split('\n').next().unwrap_or("") }
pub fn body(text: &str) -> &str { text.split_once('\n').map_or("", |x| x.1) }

/// "Earlier messages summarized to free up context · 13.9K → 2.1K tokens".
pub fn divider(before: u64, after: u64) -> String {
    format!("Earlier messages summarized to free up context \u{00B7} {} \u{2192} {} tokens", short(before), short(after))
}

/// 13900 → "13.9K", 950 → "950".
pub fn short(n: u64) -> String { if n >= 1000 { format!("{:.1}K", n as f64 / 1000.0) } else { n.to_string() } }

/// A rough token count of what would be sent: about 3.5 characters a token.
pub fn estimate(msgs: &[Msg]) -> u64 {
    let chars: usize = request_turns(msgs).iter().map(|m| m.text.chars().count() + 8).sum();
    (chars as u64 * 2).div_ceil(7)
}

/// Where the summary goes: before the last `keep` questions (and their replies), which stay word for word.
/// None when there is nothing older to summarize since the last summary.
pub fn cut(msgs: &[Msg], keep: usize) -> Option<usize> {
    let start = msgs.iter().rposition(|m| m.role == "summary").map_or(0, |i| i + 1);
    let users: Vec<usize> = (start..msgs.len()).filter(|&i| msgs[i].role == "user").collect();
    if keep == 0 || users.len() <= keep { return None; }
    let at = users[users.len() - keep];
    // Something said before the cut that the model would otherwise lose.
    msgs[start..at].iter().any(|m| m.role == "assistant" && !m.text.trim().is_empty()).then_some(at)
}

/// The request for the summary: the turns before the cut (an earlier summary among them), as one message.
/// `max_chars` bounds it to what the model can read; past that, the middle is left out.
pub fn prompt(msgs: &[Msg], max_chars: usize) -> String {
    let mut s = String::new();
    for m in request_turns(msgs) {
        s += if m.role == "user" { "User: " } else { "Assistant: " };
        s += &m.text;
        s += "\n\n";
    }
    let n = s.chars().count();
    if n > max_chars {
        let (head, tail) = (max_chars / 4, max_chars - max_chars / 4);
        let a: String = s.chars().take(head).collect();
        let b: String = s.chars().skip(n - tail).collect();
        s = format!("{a}\n[...]\n{b}");
    }
    format!("Summarize the conversation below so it can go on without it. Keep every fact, decision, name, number, \
file name and piece of code that may matter later, what the user wants and prefers, and anything still open. \
Write short plain notes, at most 300 words, and nothing else.\n\n--- Conversation ---\n{}", s.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn chat(n: usize) -> Vec<Msg> {
        (0..n).flat_map(|i| [Msg::new("user", format!("q{i}")), Msg::new("assistant", format!("a{i}"))]).collect()
    }

    #[test]
    fn cuts_before_the_kept_questions() {
        let m = chat(4);
        assert_eq!(cut(&m, 2), Some(4));
        assert_eq!(cut(&m, 1), Some(6));
        assert_eq!(cut(&chat(2), 2), None);
    }

    #[test]
    fn a_summary_starts_the_next_cut() {
        let mut m = chat(3);
        m.insert(4, make("x", "earlier"));
        // After the summary: q2 a2 only.
        assert_eq!(cut(&m, 1), None);
        m.extend(chat(2));
        assert_eq!(cut(&m, 1), Some(9));
    }

    #[test]
    fn the_model_gets_the_summary_in_place_of_older_turns() {
        let mut m = chat(3);
        m.insert(4, make("Earlier messages summarized", "they said hi"));
        let t = request_turns(&m);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].role, "user");
        assert!(t[0].text.starts_with("Summary of the earlier conversation"));
        assert!(t[0].text.contains("they said hi") && t[0].text.ends_with("q2"));
        assert!(!t[0].text.contains("Earlier messages summarized"));
        assert_eq!(t[1].text, "a2");
    }

    #[test]
    fn prompt_keeps_both_ends_when_long() {
        let mut m = vec![Msg::new("user", "START".to_string() + &"x".repeat(5000)), Msg::new("assistant", "y".repeat(5000) + "END")];
        let p = prompt(&m, 1000);
        assert!(p.contains("START") && p.contains("END") && p.contains("[...]") && p.len() < 1500);
        m.truncate(1);
        assert!(prompt(&m, 100_000).contains("User: START"));
    }

    #[test]
    fn labels() {
        assert_eq!(divider(13900, 2100), "Earlier messages summarized to free up context \u{00B7} 13.9K \u{2192} 2.1K tokens");
        let s = make("L", "body\nmore");
        assert_eq!((label(&s.text), body(&s.text)), ("L", "body\nmore"));
        assert!(estimate(&chat(1)) > 0);
    }
}
