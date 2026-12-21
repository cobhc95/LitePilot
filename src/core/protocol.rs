//! Wire formats: OpenAI-compatible and Anthropic SSE, plus Claude Code / Codex JSONL.
use super::Msg;
use serde_json::{json, Value};

#[derive(Debug, PartialEq)]
pub enum Event {
    Text(String),
    /// What the model is doing before (or between) words: "Thinking", "Searching the web", ...
    Status(String),
    /// What LitePilot itself is waiting on before the model's first step ("Starting Claude", "Waiting for
    /// Claude"). Shown on the same single line, replaced by the next phase or the model's first real step.
    Phase(String),
    /// This message's own tokens in a model call (new input and output; history re-read from cache left out).
    Tokens(u64),
    /// How full the model's context was after a call: everything it read and wrote (local models).
    Context(u64),
    LocalStats(LocalStats),
    Done,
    Error(String),
    /// A piece of a tool call the model is making (API accounts): which call, and any of its id, name and
    /// argument text that arrived. The pieces of one call share its index.
    ToolDelta { index: usize, id: String, name: String, args: String },
    /// The model's reasoning text, kept only to send back with its tool calls (some models require it).
    Reasoning(String),
}

#[derive(Default, Debug, PartialEq)]
pub struct LocalStats {
    pub prompt: u64,
    pub generated: u64,
    pub reasoning: u64,
    pub visible: u64,
    pub prompt_ms: f64,
    pub generation_ms: f64,
    pub approximate: bool,
}

impl LocalStats {
    pub fn merge(&mut self, other: Self) {
        self.prompt += other.prompt;
        self.generated += other.generated;
        self.reasoning += other.reasoning;
        self.visible += other.visible;
        self.prompt_ms += other.prompt_ms;
        self.generation_ms += other.generation_ms;
        self.approximate |= other.approximate;
    }

    pub fn label(&self, total: f32) -> String {
        let approx = if self.approximate { "~" } else { "" };
        let mut label = format!("{total:.1}s");
        if self.generation_ms > 0.0 {
            label.push_str(&format!(" · {:.1} tok/s", self.generated as f64 * 1000.0 / self.generation_ms));
        }
        label.push_str(&format!(" · {} prompt", self.prompt));
        if self.prompt_ms > 0.0 { label.push_str(&format!(" ({:.1}s)", self.prompt_ms / 1000.0)); }
        label.push_str(&format!(" · {approx}{} reasoning · {approx}{} visible", self.reasoning, self.visible));
        label
    }
}

/// Gemini CLI's ACP `session/update` notifications: the reply's text, and what it is busy with.
pub fn parse_acp_update(line: &str) -> Option<Event> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v["method"] != "session/update" { return None; }
    let u = &v["params"]["update"];
    match u["sessionUpdate"].as_str()? {
        "agent_message_chunk" => u["content"]["text"].as_str().filter(|t| !t.is_empty()).map(|t| Event::Text(t.into())),
        "agent_thought_chunk" => Some(Event::Status("Thinking".into())),
        "tool_call" => Some(Event::Status("Working".into())),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ApiFormat {
    OpenAi,
    Anthropic,
    /// The newer OpenAI "Responses" format (`/responses`): OpenCode serves GPT, Grok and Muse models this way.
    Responses,
}

pub struct HttpRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

/// Newest messages get their attachments first, so a long chat can't pull in more than MAX_TOTAL bytes.
fn chat_msgs(f: ApiFormat, msgs: &[Msg], att: &std::path::Path) -> Vec<Value> {
    let mut budget = super::attach::MAX_TOTAL;
    let mut v: Vec<Value> = msgs.iter().rev()
        .filter(|m| m.role == "user" || m.role == "assistant")
        .map(|m| json!({"role": m.role, "content": if m.role == "user" { super::attach::content(f, &m.text, att, &mut budget) } else { Value::String(m.text.clone()) }}))
        .collect();
    v.reverse();
    v
}

/// Like `build_request_with`, plus tools (`Value::Null` for none) and the tool turns of this reply so far
/// (the model's calls and their results, already in this format), which go after the chat.
#[allow(clippy::too_many_arguments)]
/// `no_more`: the tools stay listed (the earlier calls need them) but the model must answer now.
pub fn build_request_tools(f: ApiFormat, base: &str, model: &str, key: &str, msgs: &[Msg], att: &std::path::Path, system: &str, effort: &str, tools: &Value, after: &[Value], no_more: bool) -> HttpRequest {
    let mut r = build_request_with(f, base, model, key, msgs, att, system, effort);
    if tools.is_null() && after.is_empty() { return r; }
    let Ok(mut body) = serde_json::from_str::<Value>(&r.body) else { return r };
    let list = if f == ApiFormat::Responses { "input" } else { "messages" };
    if let Some(a) = body[list].as_array_mut() { a.extend(after.iter().cloned()); }
    if !tools.is_null() {
        body["tools"] = tools.clone();
        if no_more { body["tool_choice"] = if f == ApiFormat::Anthropic { json!({"type": "none"}) } else { "none".into() }; }
    }
    r.body = body.to_string();
    r
}

/// Every event in one `data:` SSE line: like `parse_sse`, but a line can carry several tool-call pieces.
pub fn parse_sse_all(f: ApiFormat, data: &str) -> Vec<Event> {
    let Ok(v) = serde_json::from_str::<Value>(data.trim()) else { return parse_sse(f, data).into_iter().collect() };
    let piece = |index: usize, id: &Value, name: &Value, args: &Value| Event::ToolDelta {
        index, id: id.as_str().unwrap_or("").into(), name: name.as_str().unwrap_or("").into(), args: args.as_str().unwrap_or("").into(),
    };
    match f {
        ApiFormat::OpenAi => {
            let d = &v["choices"][0]["delta"];
            let mut out: Vec<Event> = vec![];
            if let Some(r) = d["reasoning_content"].as_str().filter(|r| !r.is_empty()) { out.push(Event::Reasoning(r.into())); }
            if let Some(calls) = d["tool_calls"].as_array() {
                for (i, c) in calls.iter().enumerate() {
                    out.push(piece(c["index"].as_u64().map_or(i, |x| x as usize), &c["id"], &c["function"]["name"], &c["function"]["arguments"]));
                }
            }
            if out.is_empty() { out.extend(parse_sse(f, data)); } else { out.extend(parse_sse(f, data).filter(|e| matches!(e, Event::Text(_)))); }
            // The context in use: the whole prompt (cached part too) plus what was written.
            if let Some(n) = v["usage"]["total_tokens"].as_u64() { out.push(Event::Context(n)); }
            out
        }
        ApiFormat::Anthropic => match v["type"].as_str() {
            Some("content_block_start") if v["content_block"]["type"] == "tool_use" => {
                let b = &v["content_block"];
                vec![Event::Status(tool_status(b["name"].as_str().unwrap_or(""))), piece(v["index"].as_u64().unwrap_or(0) as usize, &b["id"], &b["name"], &Value::Null)]
            }
            Some("content_block_delta") if v["delta"]["type"] == "input_json_delta" =>
                vec![piece(v["index"].as_u64().unwrap_or(0) as usize, &Value::Null, &Value::Null, &v["delta"]["partial_json"])],
            _ => parse_sse(f, data).into_iter().collect(),
        },
        ApiFormat::Responses => match v["type"].as_str() {
            Some("response.output_item.added") if v["item"]["type"] == "function_call" => {
                let it = &v["item"];
                vec![piece(v["output_index"].as_u64().unwrap_or(0) as usize, &it["call_id"], &it["name"], &it["arguments"])]
            }
            Some("response.function_call_arguments.delta") => vec![piece(v["output_index"].as_u64().unwrap_or(0) as usize, &Value::Null, &Value::Null, &v["delta"])],
            _ => parse_sse(f, data).into_iter().collect(),
        },
    }
}

/// `system` is standing instructions (the user's Local memory); empty sends none, as before.
pub fn build_request(f: ApiFormat, base: &str, model: &str, key: &str, msgs: &[Msg], att: &std::path::Path, system: &str) -> HttpRequest {
    build_request_with(f, base, model, key, msgs, att, system, "")
}

/// Like `build_request`, plus a reasoning effort ("low", "high", "max"...; empty sends none) in the way each format asks for it.
#[allow(clippy::too_many_arguments)]
pub fn build_request_with(f: ApiFormat, base: &str, model: &str, key: &str, msgs: &[Msg], att: &std::path::Path, system: &str, effort: &str) -> HttpRequest {
    let system = system.trim();
    let base = base.trim().trim_end_matches('/');
    let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
    match f {
        ApiFormat::OpenAi => {
            if !key.is_empty() {
                headers.push(("Authorization".into(), format!("Bearer {key}")));
            }
            let mut messages = chat_msgs(f, msgs, att);
            if !system.is_empty() { messages.insert(0, json!({"role": "system", "content": system})); }
            let mut body = json!({"model": model, "stream": true, "stream_options": {"include_usage": true}, "messages": messages});
            if super::local::is_builtin(base) && super::local::glimmer(model) {
                let level = if super::local::EFFORTS.contains(&effort) { effort } else { "low" };
                body["chat_template_kwargs"] = json!({"reasoning_effort": level});
            } else if !effort.is_empty() { body["reasoning_effort"] = effort.into(); }
            HttpRequest { url: format!("{base}/chat/completions"), headers, body: body.to_string() }
        }
        ApiFormat::Responses => {
            if !key.is_empty() {
                headers.push(("Authorization".into(), format!("Bearer {key}")));
            }
            let mut body = json!({"model": model, "stream": true, "store": false, "input": chat_msgs(f, msgs, att)});
            if !system.is_empty() { body["instructions"] = system.into(); }
            if !effort.is_empty() { body["reasoning"] = json!({"effort": effort}); }
            HttpRequest { url: format!("{base}/responses"), headers, body: body.to_string() }
        }
        ApiFormat::Anthropic => {
            headers.push(("x-api-key".into(), key.into()));
            headers.push(("anthropic-version".into(), "2023-06-01".into()));
            let mut body = json!({"model": model, "stream": true, "max_tokens": 8192, "messages": chat_msgs(f, msgs, att)});
            if !system.is_empty() { body["system"] = system.into(); }
            if !effort.is_empty() { body["output_config"] = json!({"effort": effort}); }
            HttpRequest { url: format!("{base}/messages"), headers, body: body.to_string() }
        }
    }
}

/// Parses the payload of one `data:` SSE line.
pub fn parse_sse(f: ApiFormat, data: &str) -> Option<Event> {
    let data = data.trim();
    if data == "[DONE]" {
        return Some(Event::Done);
    }
    let v: Value = serde_json::from_str(data).ok()?;
    if let Some(e) = api_error(&v) {
        return Some(Event::Error(e));
    }
    match f {
        ApiFormat::OpenAi => {
            // This message's own tokens: the conversation re-read from the cache is left out.
            if let Some(n) = v["usage"]["total_tokens"].as_u64() {
                // DeepSeek names the cached part prompt_cache_hit_tokens.
                let cached = v["usage"]["prompt_tokens_details"]["cached_tokens"].as_u64().or(v["usage"]["prompt_cache_hit_tokens"].as_u64()).unwrap_or(0);
                return Some(Event::Tokens(n.saturating_sub(cached)));
            }
            let t = v["choices"][0]["delta"]["content"].as_str()?;
            (!t.is_empty()).then(|| Event::Text(t.to_string()))
        }
        ApiFormat::Responses => match v["type"].as_str()? {
            "response.output_text.delta" => v["delta"].as_str().filter(|t| !t.is_empty()).map(|t| Event::Text(t.into())),
            "response.output_item.added" => match v["item"]["type"].as_str() {
                Some("reasoning") => Some(Event::Status("Thinking".into())),
                Some("web_search_call") => Some(Event::Status("Searching the web".into())),
                _ => None,
            },
            // The reply's own tokens: input the cache didn't serve, plus output. The stream closing ends the reply.
            "response.completed" => {
                let u = &v["response"]["usage"];
                let n = u["input_tokens"].as_u64()?.saturating_sub(u["input_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0)) + u["output_tokens"].as_u64().unwrap_or(0);
                Some(Event::Tokens(n))
            }
            "response.failed" | "response.incomplete" => Some(Event::Error(v["response"]["error"]["message"].as_str().or(v["response"]["incomplete_details"]["reason"].as_str()).unwrap_or("The model stopped without a reply.").to_string())),
            "error" => Some(Event::Error(v["message"].as_str().unwrap_or("Unknown API error").to_string())),
            _ => None,
        },
        ApiFormat::Anthropic => match v["type"].as_str()? {
            "content_block_delta" => v["delta"]["text"].as_str().map(|t| Event::Text(t.into())),
            "content_block_start" => block_status(&v["content_block"]),
            // New input at the start of a call (the conversation re-read from the cache left out), output at its end.
            "message_start" => {
                let u = &v["message"]["usage"];
                Some(Event::Tokens(["input_tokens", "cache_creation_input_tokens"].iter().filter_map(|k| u[k].as_u64()).sum()))
            }
            "message_delta" => v["usage"]["output_tokens"].as_u64().map(Event::Tokens),
            "message_stop" => Some(Event::Done),
            _ => None,
        },
    }
}

/// The tokens one model call was billed for, split the way providers price them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CallUse {
    /// Input read fresh (not from the cache).
    pub input: u64,
    pub output: u64,
    /// Input served from the provider's cache.
    pub cache_read: u64,
    /// Input written to the cache (Anthropic charges extra for it).
    pub cache_write: u64,
}
impl CallUse {
    pub fn total(&self) -> u64 { self.input + self.output + self.cache_read + self.cache_write }
    /// Folds in a later report from the same call. Each report gives running totals (Anthropic's `message_start`,
    /// then `message_delta`), so the larger figure of each kind is the call's.
    pub fn merge(&mut self, o: CallUse) {
        self.input = self.input.max(o.input);
        self.output = self.output.max(o.output);
        self.cache_read = self.cache_read.max(o.cache_read);
        self.cache_write = self.cache_write.max(o.cache_write);
    }
}

/// The usage in one `data:` SSE line, when it carries any: Anthropic's `message_start` / `message_delta`,
/// the final chat-completions chunk (sent because the request asks `stream_options.include_usage`), and
/// the Responses API's `response.completed`.
pub fn parse_usage(f: ApiFormat, data: &str) -> Option<CallUse> {
    if !data.contains("usage") { return None; }
    let v: Value = serde_json::from_str(data.trim()).ok()?;
    let n = |x: &Value| x.as_u64().unwrap_or(0);
    match f {
        ApiFormat::Anthropic => {
            let u = match v["type"].as_str()? { "message_start" => &v["message"]["usage"], "message_delta" => &v["usage"], _ => return None };
            u.is_object().then(|| CallUse { input: n(&u["input_tokens"]), output: n(&u["output_tokens"]), cache_read: n(&u["cache_read_input_tokens"]), cache_write: n(&u["cache_creation_input_tokens"]) })
        }
        ApiFormat::OpenAi => {
            let u = &v["usage"];
            let prompt = u["prompt_tokens"].as_u64()?;
            // DeepSeek names the cached part prompt_cache_hit_tokens; OpenAI, prompt_tokens_details.cached_tokens.
            let cached = u["prompt_tokens_details"]["cached_tokens"].as_u64().or(u["prompt_cache_hit_tokens"].as_u64()).unwrap_or(0).min(prompt);
            Some(CallUse { input: prompt - cached, output: n(&u["completion_tokens"]), cache_read: cached, cache_write: 0 })
        }
        ApiFormat::Responses => {
            if v["type"] != "response.completed" { return None; }
            let u = &v["response"]["usage"];
            let input = u["input_tokens"].as_u64()?;
            let cached = n(&u["input_tokens_details"]["cached_tokens"]).min(input);
            Some(CallUse { input: input - cached, output: n(&u["output_tokens"]), cache_read: cached, cache_write: 0 })
        }
    }
}

fn api_error(v: &Value) -> Option<String> {
    let e = v.get("error").filter(|e| !e.is_null())?;
    Some(e["message"].as_str().or(e.as_str()).unwrap_or("Unknown API error").to_string())
}

/// Readable message for a non-2xx HTTP response.
pub fn http_error(status: u32, body: &str) -> String {
    let detail = serde_json::from_str::<Value>(body).ok().and_then(|v| api_error(&v));
    match detail {
        Some(d) => format!("HTTP {status}: {d}"),
        None => format!("HTTP {status}: {}", body.chars().take(300).collect::<String>()),
    }
}

/// Splits a byte stream into complete lines, tolerating chunks split mid-line or mid-UTF-8.
#[derive(Default)]
pub struct LineBuf(Vec<u8>);
impl LineBuf {
    pub fn feed(&mut self, bytes: &[u8], mut f: impl FnMut(&str)) {
        self.0.extend_from_slice(bytes);
        let mut start = 0;
        while let Some(p) = self.0[start..].iter().position(|b| *b == b'\n') {
            let line = String::from_utf8_lossy(&self.0[start..start + p]);
            f(line.trim_end_matches('\r'));
            start += p + 1;
        }
        self.0.drain(..start);
    }
}

/// A content block that isn't text says what the model is busy with.
fn block_status(b: &Value) -> Option<Event> {
    match b["type"].as_str()? {
        "thinking" | "redacted_thinking" => Some(Event::Status("Thinking".into())),
        "tool_use" | "server_tool_use" => Some(Event::Status(tool_status(b["name"].as_str().unwrap_or("")))),
        _ => None,
    }
}

pub fn tool_status(name: &str) -> String {
    let l = name.to_ascii_lowercase();
    // LitePilot's own tool servers first: their names would otherwise read as raw "mcp__lp_system__sys".
    if l.contains("lp_system") { "Checking your PC".into() }
    else if l.contains("lp_memory") { "Checking memory".into() }
    else if l.contains("search") { "Searching the web".into() }
    else if l.contains("fetch") || l.contains("read") || l.contains("open") { "Reading a page".into() }
    else if l.contains("bash") || l.contains("command") || l.contains("exec") { "Running a command".into() }
    else if name.is_empty() { "Working".into() }
    // Another MCP tool: its own short name, not the server prefix.
    else { format!("Using {}", name.rsplit("__").next().unwrap_or(name).replace('_', " ")) }
}

/// The past-tense label for a step once the next one starts.
pub fn status_done(active: &str, secs: u64) -> String {
    match active {
        "Thinking" => format!("Thought for {}s", secs.max(1)),
        "Searching the web" => "Searched the web".into(),
        "Checking your PC" => "Checked your PC".into(),
        "Checking memory" => "Checked memory".into(),
        "Reading a page" => "Read a page".into(),
        "Running a command" => "Ran a command".into(),
        "Recalling memory" => "Recalled memory".into(),
        "Working" => "Worked".into(),
        a => a.strip_prefix("Using ").map_or_else(|| a.to_string(), |n| format!("Used {n}")),
    }
}

pub fn parse_claude_line(line: &str) -> Option<Event> {
    let v: Value = serde_json::from_str(line).ok()?;
    match v["type"].as_str()? {
        "stream_event" if v["event"]["type"] == "content_block_start" => block_status(&v["event"]["content_block"]),
        "stream_event" => {
            let d = &v["event"]["delta"];
            (d["type"] == "text_delta").then(|| Event::Text(d["text"].as_str().unwrap_or("").into()))
        }
        "result" if v["is_error"] == true => {
            Some(Event::Error(v["result"].as_str().unwrap_or("Claude Code reported an error").into()))
        }
        "result" => Some(Event::Done),
        _ => None,
    }
}

/// Turns to send: drops a user message whose reply failed, so roles keep alternating
/// (some providers reject two user messages in a row).
pub fn request_turns(msgs: &[Msg]) -> Vec<Msg> {
    // A message that failed (an error follows it) is dropped. One that was only stopped before any answer came
    // stays: it is joined to the next message, so the model still sees the question it never answered.
    let mut out: Vec<Msg> = Vec::new();
    let mut failed = false;
    for (i, m) in msgs.iter().enumerate() {
        match m.role.as_str() {
            // Older turns were summarized: the model gets the summary in their place.
            "summary" => {
                out.clear();
                out.push(Msg::new("user", super::compact::lead(&m.text)));
                failed = false;
            }
            "user" => {
                failed = msgs.get(i + 1).is_some_and(|n| n.role == "error");
                if !failed {
                    match out.last_mut() {
                        Some(p) if p.role == "user" => p.text = format!("{}\n\n{}", p.text, m.text),
                        _ => out.push(m.clone()),
                    }
                }
            }
            "assistant" if !failed && !m.text.trim().is_empty() => out.push(m.clone()),
            _ => {}
        }
    }
    out
}

/// The CLIs take one prompt, so earlier turns are flattened into it.
pub fn flatten_prompt(msgs: &[Msg]) -> String {
    let turns: Vec<&Msg> = msgs.iter().filter(|m| m.role == "user" || m.role == "assistant").collect();
    if turns.len() == 1 {
        return turns[0].text.clone();
    }
    let mut s = String::from("Conversation so far. Reply only to the last User message.\n\n");
    for m in turns {
        s += if m.role == "user" { "User: " } else { "Assistant: " };
        s += &m.text;
        s += "\n\n";
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn glimmer_uses_template_effort_only_on_the_builtin_engine() {
        let body = |base, effort| {
            let req = build_request_with(ApiFormat::OpenAi, base, "unsloth/Muse-Glimmer-1.5-30B.gguf", "", &[], std::path::Path::new("."), "", effort);
            serde_json::from_str::<Value>(&req.body).unwrap()
        };
        assert_eq!(body(crate::core::local::BASE_URL, "")["chat_template_kwargs"]["reasoning_effort"], "low");
        assert_eq!(body(crate::core::local::BASE_URL, "medium")["chat_template_kwargs"]["reasoning_effort"], "medium");
        assert_eq!(body("https://example.org", "high")["reasoning_effort"], "high");
    }
    #[test]
    fn effort_is_sent_in_each_formats_own_field() {
        let m = [Msg::new("user", "hi")];
        let body = |f| serde_json::from_str::<Value>(&build_request_with(f, "u", "m", "", &m, std::path::Path::new("."), "", "high").body).unwrap();
        assert_eq!(body(ApiFormat::OpenAi)["reasoning_effort"], "high");
        assert_eq!(body(ApiFormat::Responses)["reasoning"]["effort"], "high");
        assert_eq!(body(ApiFormat::Anthropic)["output_config"]["effort"], "high");
        let none: Value = serde_json::from_str(&build_request(ApiFormat::OpenAi, "u", "m", "", &m, std::path::Path::new("."), "").body).unwrap();
        assert!(none.get("reasoning_effort").is_none());
    }
    #[test]
    fn responses_format_builds_and_streams() {
        let m = [Msg::new("user", "hi")];
        let r = build_request(ApiFormat::Responses, "https://x/v1/", "muse", "k", &m, std::path::Path::new("."), "likes tea");
        assert_eq!(r.url, "https://x/v1/responses");
        let b: Value = serde_json::from_str(&r.body).unwrap();
        assert_eq!((b["instructions"].as_str(), b["input"][0]["content"].as_str(), b["stream"].as_bool()), (Some("likes tea"), Some("hi"), Some(true)));
        assert_eq!(parse_sse(ApiFormat::Responses, r#"{"type":"response.output_text.delta","delta":"Hel"}"#), Some(Event::Text("Hel".into())));
        assert_eq!(parse_sse(ApiFormat::Responses, r#"{"type":"response.completed","response":{"usage":{"input_tokens":10,"input_tokens_details":{"cached_tokens":4},"output_tokens":5}}}"#), Some(Event::Tokens(11)));
        assert!(matches!(parse_sse(ApiFormat::Responses, r#"{"type":"error","message":"bad"}"#), Some(Event::Error(e)) if e == "bad"));
        assert_eq!(parse_sse(ApiFormat::Responses, r#"{"type":"response.created"}"#), None);
    }
    #[test]
    fn tool_calls_stream_in_every_format() {
        let o = parse_sse_all(ApiFormat::OpenAi, r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","type":"function","function":{"name":"web_search","arguments":""}}]}}]}"#);
        assert_eq!(o, vec![Event::ToolDelta { index: 0, id: "c1".into(), name: "web_search".into(), args: String::new() }]);
        let o = parse_sse_all(ApiFormat::OpenAi, r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"q"}}]}}]}"#);
        assert_eq!(o, vec![Event::ToolDelta { index: 0, id: String::new(), name: String::new(), args: "{\"q".into() }]);
        assert_eq!(parse_sse_all(ApiFormat::OpenAi, r#"{"choices":[{"delta":{"reasoning_content":"hmm"}}]}"#), vec![Event::Reasoning("hmm".into())]);
        assert_eq!(parse_sse_all(ApiFormat::OpenAi, r#"{"choices":[{"delta":{"content":"Hi"}}]}"#), vec![Event::Text("Hi".into())]);
        let a = parse_sse_all(ApiFormat::Anthropic, r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"tu1","name":"place_info","input":{}}}"#);
        assert_eq!(a[1], Event::ToolDelta { index: 1, id: "tu1".into(), name: "place_info".into(), args: String::new() });
        let a = parse_sse_all(ApiFormat::Anthropic, r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"query\":"}}"#);
        assert_eq!(a, vec![Event::ToolDelta { index: 1, id: String::new(), name: String::new(), args: "{\"query\":".into() }]);
        let r = parse_sse_all(ApiFormat::Responses, r#"{"type":"response.output_item.added","output_index":2,"item":{"type":"function_call","call_id":"fc1","name":"pc_sys","arguments":""}}"#);
        assert_eq!(r, vec![Event::ToolDelta { index: 2, id: "fc1".into(), name: "pc_sys".into(), args: String::new() }]);
        let r = parse_sse_all(ApiFormat::Responses, r#"{"type":"response.function_call_arguments.delta","output_index":2,"delta":"{}"}"#);
        assert_eq!(r, vec![Event::ToolDelta { index: 2, id: String::new(), name: String::new(), args: "{}".into() }]);
    }

    #[test]
    fn tools_and_tool_turns_go_in_the_request() {
        let msgs = vec![Msg::new("user", "hi")];
        let att = std::path::Path::new(".");
        let tools = serde_json::json!([{"type": "function", "function": {"name": "web_search"}}]);
        let after = vec![serde_json::json!({"role": "tool", "tool_call_id": "c1", "content": "r"})];
        let r = build_request_tools(ApiFormat::OpenAi, "https://x/v1", "m", "k", &msgs, att, "sys", "", &tools, &after, false);
        let b: Value = serde_json::from_str(&r.body).unwrap();
        assert!(b.get("tool_choice").is_none());
        let last = build_request_tools(ApiFormat::Anthropic, "https://x/v1", "m", "k", &msgs, att, "", "", &tools, &[], true);
        assert_eq!(serde_json::from_str::<Value>(&last.body).unwrap()["tool_choice"]["type"], "none");
        assert_eq!(b["tools"][0]["function"]["name"], "web_search");
        assert_eq!(b["messages"][2]["tool_call_id"], "c1");
        assert_eq!(b["messages"][0]["role"], "system");
        let plain = build_request_tools(ApiFormat::OpenAi, "https://x/v1", "m", "k", &msgs, att, "", "", &Value::Null, &[], false);
        assert!(!plain.body.contains("tools"));
        let r = build_request_tools(ApiFormat::Responses, "https://x/v1", "m", "k", &msgs, att, "", "", &tools, &after, false);
        assert!(serde_json::from_str::<Value>(&r.body).unwrap()["input"][1]["tool_call_id"] == "c1");
    }

    #[test]
    fn openai_stream() {
        let f = ApiFormat::OpenAi;
        assert_eq!(parse_sse(f, r#"{"choices":[{"delta":{"content":"hi"}}]}"#), Some(Event::Text("hi".into())));
        assert_eq!(parse_sse(f, r#"{"choices":[{"delta":{"role":"assistant"}}]}"#), None);
        assert_eq!(parse_sse(f, r#"{"error":null,"choices":[{"delta":{"content":"y"}}]}"#), Some(Event::Text("y".into())));
        assert_eq!(parse_sse(f, "[DONE]"), Some(Event::Done));
        assert_eq!(parse_sse(f, r#"{"error":{"message":"bad"}}"#), Some(Event::Error("bad".into())));
    }
    #[test]
    fn anthropic_stream() {
        let f = ApiFormat::Anthropic;
        assert_eq!(parse_sse(f, r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"x"}}"#), Some(Event::Text("x".into())));
        assert_eq!(parse_sse(f, r#"{"type":"message_stop"}"#), Some(Event::Done));
    }
    #[test]
    fn claude_real_lines() {
        let l = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ong"}}}"#;
        assert_eq!(parse_claude_line(l), Some(Event::Text("ong".into())));
        assert_eq!(parse_claude_line(r#"{"type":"assistant","message":{}}"#), None);
        assert_eq!(parse_claude_line(r#"{"type":"stream_event","event":{"type":"content_block_start","content_block":{"type":"thinking"}}}"#), Some(Event::Status("Thinking".into())));
        assert_eq!(parse_claude_line(r#"{"type":"stream_event","event":{"type":"content_block_start","content_block":{"type":"tool_use","name":"WebSearch"}}}"#), Some(Event::Status("Searching the web".into())));
        assert_eq!(status_done("Thinking", 3), "Thought for 3s");
        assert_eq!(parse_claude_line(r#"{"type":"result","is_error":false,"result":"pong"}"#), Some(Event::Done));
    }
    #[test]
    fn usage_is_reported() {
        assert_eq!(parse_sse(ApiFormat::OpenAi, r#"{"choices":[],"usage":{"total_tokens":1500,"prompt_cache_hit_tokens":1200,"prompt_cache_miss_tokens":200}}"#), Some(Event::Tokens(300)));
        assert_eq!(parse_sse(ApiFormat::OpenAi, r#"{"choices":[],"usage":{"prompt_tokens":9,"completion_tokens":3,"total_tokens":12}}"#), Some(Event::Tokens(12)));
        assert_eq!(parse_sse_all(ApiFormat::OpenAi, r#"{"choices":[],"usage":{"prompt_tokens":9,"completion_tokens":3,"total_tokens":12}}"#), vec![Event::Tokens(12), Event::Context(12)]);
        assert_eq!(parse_sse(ApiFormat::Anthropic, r#"{"type":"message_delta","usage":{"output_tokens":7}}"#), Some(Event::Tokens(7)));
    }
    #[test]
    fn usage_for_pricing_in_every_format() {
        let a = ApiFormat::Anthropic;
        let start = r#"{"type":"message_start","message":{"id":"m","usage":{"input_tokens":12,"cache_creation_input_tokens":300,"cache_read_input_tokens":4000,"output_tokens":1}}}"#;
        let delta = r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":57}}"#;
        let mut u = parse_usage(a, start).unwrap();
        assert_eq!(u, CallUse { input: 12, output: 1, cache_read: 4000, cache_write: 300 });
        u.merge(parse_usage(a, delta).unwrap());
        assert_eq!(u, CallUse { input: 12, output: 57, cache_read: 4000, cache_write: 300 });
        assert_eq!(parse_usage(a, r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"usage"}}"#), None);
        // Chat completions: OpenAI's cached_tokens and DeepSeek's prompt_cache_hit_tokens.
        let o = ApiFormat::OpenAi;
        assert_eq!(parse_usage(o, r#"{"choices":[],"usage":{"prompt_tokens":100,"completion_tokens":20,"total_tokens":120,"prompt_tokens_details":{"cached_tokens":64}}}"#),
            Some(CallUse { input: 36, output: 20, cache_read: 64, cache_write: 0 }));
        assert_eq!(parse_usage(o, r#"{"choices":[],"usage":{"prompt_tokens":1400,"completion_tokens":100,"total_tokens":1500,"prompt_cache_hit_tokens":1200,"prompt_cache_miss_tokens":200}}"#),
            Some(CallUse { input: 200, output: 100, cache_read: 1200, cache_write: 0 }));
        assert_eq!(parse_usage(o, r#"{"choices":[{"delta":{"content":"hi"}}],"usage":null}"#), None);
        let r = ApiFormat::Responses;
        assert_eq!(parse_usage(r, r#"{"type":"response.completed","response":{"usage":{"input_tokens":10,"input_tokens_details":{"cached_tokens":4},"output_tokens":5}}}"#),
            Some(CallUse { input: 6, output: 5, cache_read: 4, cache_write: 0 }));
        assert_eq!(parse_usage(r, r#"{"type":"response.output_text.delta","delta":"usage"}"#), None);
    }
    #[test]
    fn linebuf_handles_split_chunks_and_utf8() {
        let mut b = LineBuf::default();
        let mut out = vec![];
        let s = "é\r\nb\n".as_bytes();
        b.feed(&s[..1], |l| out.push(l.to_string()));
        b.feed(&s[1..], |l| out.push(l.to_string()));
        assert_eq!(out, ["é", "b"]);
    }
    #[test]
    fn failed_turn_is_dropped() {
        let m = [Msg::new("user", "bad"), Msg::new("error", "e"), Msg::new("user", "good")];
        assert_eq!(request_turns(&m), vec![Msg::new("user", "good")]);
    }
    #[test]
    fn stopped_question_is_kept_with_the_next() {
        let m = [Msg::new("user", "toothbrushes?"), Msg::new("assistant", ""), Msg::new("user", "?")];
        assert_eq!(request_turns(&m), vec![Msg::new("user", "toothbrushes?\n\n?")]);
    }
    #[test]
    fn request_urls_and_auth() {
        let m = [Msg::new("user", "q"), Msg::new("error", "hidden")];
        let r = build_request(ApiFormat::OpenAi, "https://x/v1/", "m", "k", &m, std::path::Path::new("."), "");
        assert_eq!(r.url, "https://x/v1/chat/completions");
        assert!(r.headers.iter().any(|h| h.1 == "Bearer k"));
        assert!(!r.body.contains("hidden") && !r.body.contains("system"));
    }
    #[test]
    fn memory_goes_in_as_system() {
        let m = [Msg::new("user", "q")];
        let o: Value = serde_json::from_str(&build_request(ApiFormat::OpenAi, "u", "m", "", &m, std::path::Path::new("."), "likes tea").body).unwrap();
        assert_eq!(o["messages"][0], json!({"role": "system", "content": "likes tea"}));
        let a: Value = serde_json::from_str(&build_request(ApiFormat::Anthropic, "u", "m", "", &m, std::path::Path::new("."), "likes tea").body).unwrap();
        assert_eq!(a["system"], "likes tea");
        assert_eq!(a["messages"][0]["role"], "user");
    }
}
