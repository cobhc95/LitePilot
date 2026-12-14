//! Subscription login through the official CLIs. The chat itself runs in resident.rs, which keeps one CLI
//! alive between messages, with tools, MCP, and session persistence off, in an empty working directory.
use super::util::hidden;
use std::path::PathBuf;

/// Added while web search is switched on for this chat (only after a message needed it).
pub const SEARCH: &str = " You have web search and page reading. For products, reviews, specs, prices, science, health, law, or anything \
that may have changed or that you don't know exactly, research before answering: run several searches, open the best pages (professional \
reviews, independent measurements, manufacturer specs, studies) and compare sources. Answer objectively and precisely: separate measured \
facts from opinion, say where sources disagree or are thin, never invent specs, numbers or quotes, and name sources with links. Skip it \
for chat, writing, code help and things the user told you.";
/// Sent with a message about memory itself (see core::need::about_memory) to a ChatGPT account using its own memory.
pub const CODEX_MEMORY: &str = "\n\n(About your memory: facts the user saved in LitePilot are shown when relevant, and you also learn \
from past chats in the background, about an hour after they end. To save something now, the user can type \"remember that ...\". \
Memories from the ChatGPT website are not available here.)";
/// The standing instructions: the same short text for every message, so ordinary chat never restarts the CLI.
pub const SYSTEM: &str = "You are LitePilot, a concise desktop assistant for quick questions and answers. Keep replies short and direct by default; only give long or detailed explanations when the user asks. Answer directly using Markdown, and use plain Unicode symbols (like ≥, ≤, ×, ÷, ±, ≈, °, ²) instead of LaTeX math ($...$ or \\ge). LitePilot adds the local date and time to messages that need them. Use only tools actually given to you here; never claim others.";
/// Sent with a message that asks to see something (see core::need::wants_images), never standing.
pub const IMAGES: &str = "\n\n(LitePilot can show pictures. Put a Markdown image on its own line whose link is wiki: plus the exact \
title of an English Wikipedia article whose main photo fits, e.g. ![Colchester Castle](wiki:Colchester Castle), or a direct HTTPS \
link to an image file. One line per picture.)";
/// Sent with a message asking what the assistant can do (see core::need::about_abilities): the true list.
pub const ABILITIES: &str = "\n\n(What you can do in LitePilot: answer questions, help with writing and code, search the web when a \
question needs current facts, show pictures, use the local date and time LitePilot adds, use the facts the user saved, and run \
read-only checks of this PC (specs, disk, network, apps, errors) when asked. Nothing else: no weather, sports, finance or other tools.)";
/// Sent with a message that has saved facts attached while web search is on.
pub const ORDER: &str = "\n\n(Use the saved facts above first; search the web only for what they don't cover. For anything about \
the user, the saved facts win.)";

fn env_path(var: &str, rest: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(var).unwrap_or_default()).join(rest)
}

/// Where the official installer puts each CLI.
pub fn default_path(kind: &str) -> PathBuf {
    if kind == "claude" {
        env_path("USERPROFILE", r".local\bin\claude.exe")
    } else if kind == "meta" {
        env_path("LOCALAPPDATA", r"Programs\muse\muse.cmd")
    } else {
        env_path("LOCALAPPDATA", r"Programs\OpenAI\Codex\bin\codex.exe")
    }
}

// ---- Google Antigravity CLI (`agy`): the successor of Gemini CLI for personal Google accounts. ----
// Its own installer puts it in %LOCALAPPDATA%\agy\bin. LitePilot runs it as `agy acp` (JSON-RPC over stdio).

fn agy_dir() -> PathBuf { env_path("LOCALAPPDATA", r"LitePilot\Agy") }

/// The installed `agy.exe`: where Google's installer puts it, else anywhere on the PATH.
fn find_agy() -> Option<PathBuf> {
    let d = env_path("LOCALAPPDATA", r"agy\bin\agy.exe");
    if d.is_file() { return Some(d); }
    std::env::split_paths(&std::env::var_os("PATH")?).map(|p| p.join("agy.exe")).find(|p| p.is_file())
}

// ---- Meta Muse Code CLI (`muse`): the `muse.cmd` launcher Meta's installer puts on the PATH. ----
// The launcher downloads the real binary (`muse-bin-<version>.exe`) beside itself on first run.

/// The installed `muse`: the downloaded binary beside the launcher, else the launcher itself.
fn find_muse() -> Option<PathBuf> {
    let mut dirs = vec![env_path("LOCALAPPDATA", r"Programs\muse")];
    if let Some(paths) = std::env::var_os("PATH") { dirs.extend(std::env::split_paths(&paths)); }
    for d in dirs {
        for name in ["muse.exe", "muse.cmd", "muse"] {
            let p = d.join(name);
            if p.is_file() {
                // Beside the launcher sits the real `muse-bin-<version>.exe` it downloaded; use the newest.
                let mut bins: Vec<PathBuf> = p.parent().and_then(|dir| dir.read_dir().ok())
                    .map(|rd| rd.flatten()
                        .filter(|e| e.file_name().to_string_lossy().starts_with("muse-bin-") && e.file_name().to_string_lossy().ends_with(".exe"))
                        .map(|e| e.path()).collect()).unwrap_or_default();
                bins.sort_by_key(|b| b.metadata().and_then(|m| m.modified()).unwrap_or(std::time::SystemTime::UNIX_EPOCH));
                return Some(bins.into_iter().last().unwrap_or(p));
            }
        }
    }
    None
}

/// Where Muse keeps its sign-in (`~/.config/muse/auth.json`), honoring XDG_CONFIG_HOME.
fn muse_auth_file() -> PathBuf {
    if let Ok(x) = std::env::var("XDG_CONFIG_HOME") {
        if !x.trim().is_empty() { return PathBuf::from(x).join("muse").join("auth.json"); }
    }
    env_path("USERPROFILE", r".config\muse\auth.json")
}

// ---- Muse models, from `muse serve model/list` (kept in memory and in a small file). ----

static MUSE_MODELS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
static MUSE_MODELS_AT: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

fn muse_dir() -> PathBuf { env_path("LOCALAPPDATA", r"LitePilot\Muse") }

/// The model's short name for menus, with its version: `muse-spark-1.3` becomes `Spark 1.3`.
/// A `-contributor` id keeps its lane in the name, so it never reads as the plain twin.
pub fn muse_label(id: &str) -> String {
    let t = id.strip_prefix("muse-").unwrap_or(id);
    let parts: Vec<&str> = t.split('-').collect();
    let w: String = parts.first().map(|p| p.chars().take_while(|c| c.is_ascii_alphabetic()).collect()).unwrap_or_default();
    let mut out = match w.chars().next() { Some(f) => f.to_uppercase().collect::<String>() + &w.chars().skip(1).collect::<String>().to_lowercase(), None => w.clone() };
    // The version is the digit piece after the family (`1.3`, `1.0`, ...), if there is one.
    if let Some(v) = parts.iter().skip(1).find(|p| p.chars().next().is_some_and(|c| c.is_ascii_digit())) { out.push(' '); out.push_str(v); }
    if parts.iter().any(|p| *p == "contributor") { out.push_str(" Contributor"); }
    out
}

/// What `muse serve model/list` last reported (kept in memory and in a small file). Empty until the first check.
pub fn muse_models() -> Vec<String> {
    let mut g = MUSE_MODELS.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_empty() {
        if let Some(v) = std::fs::read_to_string(muse_dir().join("models.json")).ok().and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok()) { *g = v; }
    }
    g.clone()
}

/// Asks `muse serve model/list` in the background, at most once every 4 hours (and once per launch), once signed in.
pub fn refresh_muse_models() {
    {
        let mut at = MUSE_MODELS_AT.lock().unwrap_or_else(|e| e.into_inner());
        if at.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(4 * 3600)) || !is_signed_in("meta") { return; }
        *at = Some(std::time::Instant::now());
    }
    std::thread::spawn(|| {
        use std::io::{BufRead, BufReader, Write};
        use std::process::Stdio;
        let Some(exe) = find_muse() else { return };
        let Ok(mut child) = hidden(exe.to_str().unwrap_or_default()).arg("serve")
            .current_dir(std::env::temp_dir()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else { return };
        let (mut stdin, out) = match (child.stdin.take(), child.stdout.take()) { (Some(a), Some(b)) => (a, b), _ => { let _ = child.kill(); return } };
        let mut buf = BufReader::new(out);
        let mut line = String::new();
        let mut send = |s: &str| { let _ = stdin.write_all(s.as_bytes()); let _ = stdin.flush(); };
        send("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"clientInfo\":{\"name\":\"litepilot\",\"version\":\"1\"}}}\n");
        // Wait for the initialize answer (skipping any notifications), then ask for the models.
        loop {
            line.clear();
            if buf.read_line(&mut line).unwrap_or(0) == 0 { let _ = child.kill(); let _ = child.wait(); return }
            if line.contains("\"id\":1") { break }
        }
        send("{\"jsonrpc\":\"2.0\",\"method\":\"initialized\"}\n");
        send("{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"model/list\",\"params\":{}}\n");
        let mut list: Vec<String> = Vec::new();
        loop {
            line.clear();
            if buf.read_line(&mut line).unwrap_or(0) == 0 { break }
            if line.contains("\"id\":2") {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                    list = v["result"]["models"].as_array().map(|a| a.iter().filter_map(|m| m["modelId"].as_str().map(String::from)).collect()).unwrap_or_default();
                }
                break;
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        store_muse_models(list);
    });
}

/// Records a catalog read from the live server (no second process).
pub fn store_muse_models(list: Vec<String>) {
    if list.is_empty() { return; }
    let _ = std::fs::create_dir_all(muse_dir());
    let _ = std::fs::write(muse_dir().join("models.json"), serde_json::to_string(&list).unwrap_or_default());
    *MUSE_MODELS.lock().unwrap_or_else(|e| e.into_inner()) = list;
    *MUSE_MODELS_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
    crate::core::models::bump_generation();
}

/// A command that runs the CLI `kind`. None when it isn't installed.
pub fn command(kind: &str) -> Option<std::process::Command> {
    Some(hidden(find(kind)?.to_str()?))
}

static GEMINI_MODELS: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());
static GEMINI_MODELS_AT: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

/// What `agy models` last reported, as (id, display name) (kept in memory and in a small file).
/// Empty until the first check after signing in; nothing is assumed about which models exist.
pub fn gemini_models() -> Vec<(String, String)> {
    let mut g = GEMINI_MODELS.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_empty() {
        if let Some(v) = std::fs::read_to_string(agy_dir().join("models.json")).ok().and_then(|s| serde_json::from_str::<Vec<(String, String)>>(&s).ok()) { *g = v; }
    }
    g.clone()
}

/// Asks `agy models` for the list in the background, at most once every 4 hours (and once per launch), once signed in.
pub fn refresh_gemini_models() {
    {
        let mut at = GEMINI_MODELS_AT.lock().unwrap_or_else(|e| e.into_inner());
        if at.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(4 * 3600)) || !is_signed_in("gemini") { return; }
        *at = Some(std::time::Instant::now());
    }
    std::thread::spawn(|| {
        let Some(mut c) = command("gemini") else { return };
        let Ok(o) = c.arg("models").output() else { return };
        // One model per line: its id, a tab, then its name with the effort in brackets, e.g. "Gemini 4 Argon (High)".
        let list: Vec<(String, String)> = String::from_utf8_lossy(&o.stdout).lines()
            .filter_map(|l| l.split_once('\t')).map(|(i, n)| (i.trim().to_string(), n.trim().to_string()))
            .filter(|(i, _)| !i.is_empty() && !i.contains(' ')).collect();
        if list.is_empty() { return; }
        let _ = std::fs::create_dir_all(agy_dir());
        let _ = std::fs::write(agy_dir().join("models.json"), serde_json::to_string(&list).unwrap_or_default());
        *GEMINI_MODELS.lock().unwrap_or_else(|e| e.into_inner()) = list;
        crate::core::models::bump_generation();
    });
}

/// One model with its effort levels. Variants such as "Gemini 4 Argon (Low)" and "(High)" whose ids end in the
/// same word are one model (`key` is the id without that word); anything else stands alone with no efforts.
pub struct GemGroup { pub key: String, pub name: String, pub efforts: Vec<(String, String)> }

pub fn gemini_groups() -> Vec<GemGroup> {
    // The effort words `agy --effort` documents, to order them; any other word sorts after them.
    const ORDER: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
    let mut out: Vec<GemGroup> = vec![];
    for (id, name) in gemini_models() {
        let split = name.strip_suffix(')').and_then(|n| n.rsplit_once(" (")).map(|(b, e)| (b.to_string(), e.to_lowercase()))
            .filter(|(_, e)| id.to_lowercase().ends_with(&format!("-{e}")));
        match split {
            Some((base, eff)) => {
                let key = id[..id.len() - eff.len() - 1].to_string();
                match out.iter_mut().find(|g| g.key == key) {
                    Some(g) => g.efforts.push((eff, id)),
                    None => out.push(GemGroup { key, name: base, efforts: vec![(eff, id)] }),
                }
            }
            None => out.push(GemGroup { key: id, name, efforts: vec![] }),
        }
    }
    for g in out.iter_mut() { g.efforts.sort_by_key(|(e, _)| ORDER.iter().position(|o| o == e).unwrap_or(ORDER.len())); }
    out
}

/// The exact model id for a chosen model and effort. An effort the model doesn't have gets its middle-most
/// level.
pub fn gemini_resolve(model: &str, effort: &str) -> String {
    if model.is_empty() { return String::new(); }
    let groups = gemini_groups();
    // A name Antigravity no longer lists (such as one saved from an earlier version) falls back to its default.
    let Some(g) = groups.iter().find(|g| g.key == model) else { return if groups.is_empty() { model.to_string() } else { String::new() } };
    if g.efforts.is_empty() { return g.key.clone(); }
    let pick = g.efforts.iter().find(|(e, _)| e == effort).unwrap_or(&g.efforts[(g.efforts.len() - 1) / 2]);
    pick.1.clone()
}

/// Antigravity keeps its sign-in in the Windows credential store and has no status command, so LitePilot
/// remembers that a sign-in finished (or that a conversation was made) with a small marker file.
fn agy_marker() -> PathBuf { agy_dir().join("signed-in") }
pub fn mark_gemini_signed_in() {
    let _ = std::fs::create_dir_all(agy_dir());
    let _ = std::fs::write(agy_marker(), b"1");
}

/// Runs Google's official installer (downloaded here and run as text, like the Claude one).
fn install_agy() -> Result<(), String> {
    let script = super::http::fetch("https://antigravity.google/cli/install.ps1", 2 * 1024 * 1024).ok_or("Could not download Google's Antigravity installer. Check your connection.")?;
    let file = std::env::temp_dir().join("litepilot-install-agy.ps1");
    std::fs::write(&file, script).map_err(|e| format!("Could not save the installer: {e}"))?;
    let _ = hidden("powershell.exe").args(["-NoProfile", "-Command", "Invoke-Expression ([IO.File]::ReadAllText($env:LP_SCRIPT))"]).env("LP_SCRIPT", &file).status();
    let _ = std::fs::remove_file(&file);
    if find_agy().is_some() { Ok(()) } else { Err("Installing Antigravity failed.".into()) }
}

fn error_box(title: &str, e: &str) {
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(std::ptr::null_mut(), super::util::w(e).as_ptr(), super::util::w(title).as_ptr(), windows_sys::Win32::UI::WindowsAndMessaging::MB_OK | windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONERROR); }
}

/// Installs Antigravity if needed, then its own Google sign-in (`agy acp --login`) in a visible console.
fn gemini_sign_in() {
    use std::os::windows::process::CommandExt;
    if find_agy().is_none() {
        if let Err(e) = install_agy() { return error_box("Antigravity installation failed", &e); }
    }
    if is_signed_in("gemini") { return; }
    let Some(exe) = find_agy() else { return };
    let ok = std::process::Command::new(exe).args(["acp", "--login"]).creation_flags(0x10).status().is_ok_and(|s| s.success());
    // Only a sign-in Google really completed counts.
    if ok && super::secrets::other_exists(AGY_CRED) { mark_gemini_signed_in(); }
}

pub fn find(kind: &str) -> Option<PathBuf> {
    if kind == "gemini" { return find_agy(); }
    if kind == "meta" { return find_muse(); }
    let d = default_path(kind);
    if d.exists() { return Some(d); }
    if kind == "codex" {
        let local = litepilot_codex_dir().join(r"bin\codex.exe");
        if local.is_file() { return Some(local); }
    }
    let name = if kind == "claude" { "claude.exe" } else { "codex.exe" };
    std::env::split_paths(&std::env::var_os("PATH")?).map(|p| p.join(name)).find(|p| p.exists())
}

fn litepilot_codex_dir() -> PathBuf {
    env_path("LOCALAPPDATA", r"LitePilot\Codex")
}

/// Install OpenAI's published package without its junction-based installer. Existing Codex files and sign-in stay untouched.
fn install_codex() -> Result<PathBuf, String> {
    install_codex_to(&litepilot_codex_dir())
}

fn install_codex_to(root: &std::path::Path) -> Result<PathBuf, String> {
    let exe = root.join(r"bin\codex.exe");
    if exe.is_file() { return Ok(exe); }
    if root.exists() { return Err(format!("LitePilot's Codex folder already exists but is incomplete: {}. It was not changed.", root.display())); }
    let parent = root.parent().ok_or("Invalid Codex install folder.")?;
    std::fs::create_dir_all(parent).map_err(|e| format!("Could not create the Codex install folder: {e}"))?;
    let stage = parent.join(format!("Codex-install-{}", std::process::id()));
    unpack_codex_to(&stage, &|_, _| {})?;
    if let Err(e) = std::fs::rename(&stage, root) {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(format!("Could not finish installing Codex: {e}"));
    }
    Ok(exe)
}

fn unpack_codex_to(stage: &std::path::Path, on_progress: &dyn Fn(Option<u32>, &str)) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    use std::path::Component;
    on_progress(None, "Checking latest Codex package...");
    let target = if cfg!(target_arch = "aarch64") { "aarch64" } else { "x86_64" };
    let asset = format!("codex-package-{target}-pc-windows-msvc.tar.gz");
    let metadata = super::http::fetch("https://releases.openai.com/codex/channels/latest", 4 * 1024 * 1024)
        .ok_or("Could not download OpenAI's Codex release information.")?;
    let metadata: serde_json::Value = serde_json::from_slice(&metadata).map_err(|e| format!("Invalid Codex release information: {e}"))?;
    let item = metadata["assets"].as_array().and_then(|a| a.iter().find(|x| x["name"].as_str() == Some(&asset)))
        .ok_or("OpenAI's Codex package for this PC was not found.")?;
    let url = item["browser_download_url"].as_str().filter(|u| u.starts_with("https://releases.openai.com/codex/releases/") && u.ends_with(&asset))
        .ok_or("Invalid Codex package URL.")?;
    let expected = item["digest"].as_str().and_then(|s| s.strip_prefix("sha256:"))
        .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit())).ok_or("Missing Codex package checksum.")?;
    on_progress(Some(0), "Downloading Codex...");
    let bytes = super::http::fetch_progress(url, 384 * 1024 * 1024, |got, total| {
        if total > 0 {
            let pct = ((got.saturating_mul(100)) / total).min(100) as u32;
            let mb = |b: u64| b as f64 / (1024.0 * 1024.0);
            on_progress(Some(pct), &format!("Downloading Codex... {pct}% ({:.1} / {:.1} MB)", mb(got), mb(total)));
        } else {
            on_progress(None, &format!("Downloading Codex... {:.1} MB", got as f64 / (1024.0 * 1024.0)));
        }
    }).ok_or("Could not download the Codex package.")?;
    on_progress(None, "Verifying and unpacking Codex...");
    let actual = format!("{:x}", Sha256::digest(&bytes));
    if !actual.eq_ignore_ascii_case(expected) { return Err("The Codex package checksum did not match. Nothing was installed.".into()); }
    std::fs::create_dir(&stage).map_err(|e| format!("Could not create temporary Codex folder {}: {e}", stage.display()))?;
    let result = (|| -> Result<(), String> {
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bytes.as_slice()));
        let entries = archive.entries().map_err(|e| format!("Invalid Codex archive: {e}"))?;
        for entry in entries {
            let mut entry = entry.map_err(|e| format!("Invalid Codex archive entry: {e}"))?;
            let path = entry.path().map_err(|e| format!("Invalid Codex archive path: {e}"))?.into_owned();
            if path.components().any(|c| !matches!(c, Component::Normal(_) | Component::CurDir)) { return Err("Unsafe path in Codex archive.".into()); }
            let ty = entry.header().entry_type();
            if !(ty.is_file() || ty.is_dir()) { return Err("Unexpected link or special file in Codex archive.".into()); }
            if !entry.unpack_in(&stage).map_err(|e| format!("Could not unpack Codex: {e}"))? { return Err("Unsafe path in Codex archive.".into()); }
        }
        let staged_exe = stage.join(r"bin\codex.exe");
        if !staged_exe.is_file() || !stage.join("codex-package.json").is_file() { return Err("The downloaded Codex package is incomplete.".into()); }
        let status = hidden(staged_exe.to_str().ok_or("Invalid Codex executable path.")?).arg("--version").status()
            .map_err(|e| format!("Could not start the downloaded Codex: {e}"))?;
        if !status.success() { return Err("The downloaded Codex did not pass its startup check.".into()); }
        Ok(())
    })();
    if result.is_err() { let _ = std::fs::remove_dir_all(&stage); }
    result
}

/// First `d.d.d...` version token in a CLI's `--version` output.
pub fn parse_version(s: &str) -> Option<String> {
    s.split(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '-'))
        .find(|t| t.contains('.') && t.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .map(String::from)
}

/// Installed version of a login engine (`codex`, `claude`, `gemini`), or None if not installed/unreadable.
pub fn engine_version(kind: &str) -> Option<String> {
    if kind == "codex" && !litepilot_codex_dir().join(r"bin\codex.exe").is_file() { return None; }
    let mut c = command(kind)?;
    let o = c.arg("--version").stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().ok()?;
    parse_version(&String::from_utf8_lossy(&o.stdout))
}

/// Latest published version of a login engine (`codex`, `claude`, `gemini`).
pub fn latest_engine_version(kind: &str) -> Option<String> {
    match kind {
        "codex" => {
            let b = super::http::fetch("https://releases.openai.com/codex/channels/latest", 4 * 1024 * 1024)?;
            let v: serde_json::Value = serde_json::from_slice(&b).ok()?;
            v["tag_name"].as_str().map(|t| t.trim_start_matches("rust-v").trim_start_matches('v').to_string())
        }
        "claude" => {
            let b = super::http::fetch("https://downloads.claude.ai/claude-code-releases/latest", 1024)?;
            parse_version(&String::from_utf8_lossy(&b))
        }
        "gemini" => {
            let plat = if cfg!(target_arch = "aarch64") { "win32-arm64" } else { "win32-x64" };
            let url = format!("https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/{plat}.json");
            let b = super::http::fetch(&url, 1024 * 1024)?;
            let v: serde_json::Value = serde_json::from_slice(&b).ok()?;
            v["version"].as_str().map(String::from)
        }
        _ => None,
    }
}

/// Updates an installed login engine and refreshes its model list. Caller should stop `resident` first.
pub fn update_engine(kind: &str, on_progress: &dyn Fn(Option<u32>, &str)) -> Result<(), String> {
    match kind {
        "codex" => {
            let root = litepilot_codex_dir();
            let parent = root.parent().ok_or("Invalid Codex install folder.")?;
            let stage = parent.join(format!("Codex-update-{}", std::process::id()));
            let old = parent.join(format!("Codex-old-{}", std::process::id()));
            unpack_codex_to(&stage, on_progress)?;
            on_progress(None, "Installing new Codex version...");
            let _ = std::fs::remove_dir_all(&old);
            if root.exists() {
                if let Err(e) = std::fs::rename(&root, &old) {
                    let _ = std::fs::remove_dir_all(&stage);
                    return Err(format!("Could not replace the running Codex folder: {e}"));
                }
            }
            if let Err(e) = std::fs::rename(&stage, &root) {
                let _ = std::fs::rename(&old, &root);
                let _ = std::fs::remove_dir_all(&stage);
                return Err(format!("Could not finish updating Codex: {e}"));
            }
            let _ = std::fs::remove_dir_all(&old);
            on_progress(None, "Refreshing available ChatGPT models...");
            *CODEX_MODELS_AT.lock().unwrap_or_else(|e| e.into_inner()) = None;
            CODEX_MODELS.lock().unwrap_or_else(|e| e.into_inner()).clear();
            let _ = fetch_codex(false, true);
            Ok(())
        }
        "claude" => {
            on_progress(None, "Downloading and installing Claude update...");
            let mut c = command("claude").ok_or("Claude CLI not found.")?;
            let st = c.arg("update").stdin(std::process::Stdio::null()).status().map_err(|e| format!("Could not run claude update: {e}"))?;
            if st.success() { Ok(()) } else { Err("Claude update did not succeed.".into()) }
        }
        "gemini" => {
            on_progress(None, "Downloading and installing Gemini (Antigravity)...");
            install_agy()?;
            on_progress(None, "Refreshing available Gemini models...");
            *GEMINI_MODELS_AT.lock().unwrap_or_else(|e| e.into_inner()) = None;
            if let Some(mut c) = command("gemini") {
                if let Ok(o) = c.arg("models").output() {
                    let list: Vec<(String, String)> = String::from_utf8_lossy(&o.stdout).lines()
                        .filter_map(|l| l.split_once('\t')).map(|(i, n)| (i.trim().to_string(), n.trim().to_string()))
                        .filter(|(i, _)| !i.is_empty() && !i.contains(' ')).collect();
                    if !list.is_empty() {
                        let _ = std::fs::create_dir_all(agy_dir());
                        let _ = std::fs::write(agy_dir().join("models.json"), serde_json::to_string(&list).unwrap_or_default());
                        *GEMINI_MODELS.lock().unwrap_or_else(|e| e.into_inner()) = list;
                        crate::core::models::bump_generation();
                    }
                }
            }
            Ok(())
        }
        _ => Err("Unsupported engine.".into()),
    }
}

static CODEX_MODELS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
static CODEX_MODELS_AT: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
static CODEX_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn codex_cache_file() -> PathBuf {
    match std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        Some(h) => PathBuf::from(h).join("models_cache.json"),
        None => env_path("USERPROFILE", r".codex\models_cache.json"),
    }
}

fn filter_codex_slug(s: &str) -> bool { !s.contains("auto-review") && !s.contains("terra") }

/// ChatGPT models the installed Codex knows about, from the live `model/list` or its local cache.
pub fn codex_models() -> Vec<String> {
    let g = CODEX_MODELS.lock().unwrap_or_else(|e| e.into_inner());
    if !g.is_empty() { return g.clone(); }
    drop(g);
    let Some(v) = std::fs::read_to_string(codex_cache_file()).ok().and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()) else { return vec![] };
    v["models"].as_array().map(|a| a.iter()
        .filter(|m| m["visibility"].as_str() != Some("hide"))
        .filter_map(|m| m["slug"].as_str())
        // Terra is listed by Codex but doesn't work, so it isn't offered.
        .filter(|s| filter_codex_slug(s))
        .map(String::from).take(15).collect()).unwrap_or_default()
}

fn store_codex_models(list: Vec<String>) {
    *CODEX_MODELS_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
    if list.is_empty() { return; }
    *CODEX_MODELS.lock().unwrap_or_else(|e| e.into_inner()) = list;
    crate::core::models::bump_generation();
}

fn codex_models_stale() -> bool {
    let mut at = CODEX_MODELS_AT.lock().unwrap_or_else(|e| e.into_inner());
    if at.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(4 * 3600)) { return false; }
    if at.is_none() {
        let fresh = std::fs::metadata(codex_cache_file()).and_then(|m| m.modified()).ok()
            .and_then(|t| t.elapsed().ok()).is_some_and(|e| e.as_secs() < 4 * 3600);
        if fresh { *at = Some(std::time::Instant::now()); return false; }
    }
    true
}

/// Refreshes ChatGPT's model list via `codex app-server` (`model/list`) in the background when the cache is over 4 hours old.
pub fn refresh_codex_models() {
    if !codex_models_stale() || find("codex").is_none() || !codex_auth_file().is_file() { return; }
    if CODEX_BUSY.swap(true, std::sync::atomic::Ordering::SeqCst) { return; }
    std::thread::spawn(|| { fetch_codex(false, true); CODEX_BUSY.store(false, std::sync::atomic::Ordering::SeqCst); });
}

/// Asks Codex for the ChatGPT plan's usage in the background (a short-lived `codex app-server`), unless a check
/// is already running. Also refreshes the model list if stale. The answer lands in core::usage; the model menu picks it up.
pub fn refresh_codex_usage() {
    if CODEX_BUSY.swap(true, std::sync::atomic::Ordering::SeqCst) { return; }
    let want_models = codex_models_stale();
    std::thread::spawn(move || { fetch_codex(true, want_models); CODEX_BUSY.store(false, std::sync::atomic::Ordering::SeqCst); });
}

/// Gemini's plan usage, the same way: `agy -p /usage` prints the 5-hour and weekly limits left per model group.
/// Runs in the background (a few seconds), at most one at a time; the model menu picks the answer up.
pub fn refresh_agy_usage() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static BUSY: AtomicBool = AtomicBool::new(false);
    if !is_signed_in("gemini") || BUSY.swap(true, Ordering::SeqCst) { return; }
    std::thread::spawn(|| {
        if let Some(mut c) = command("gemini") {
            c.args(["-p", "/usage", "--print-timeout", "30s"]).current_dir(std::env::temp_dir())
                .stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null());
            if let Ok(o) = c.output() {
                for (k, u) in crate::core::usage::from_agy(&String::from_utf8_lossy(&o.stdout)) { crate::core::usage::set(k, u); }
            }
        }
        BUSY.store(false, Ordering::SeqCst);
    });
}

fn fetch_codex(want_usage: bool, want_models: bool) -> Option<()> {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;
    let exe = find("codex")?;
    let mut child = hidden(exe.to_str()?).arg("app-server").current_dir(std::env::temp_dir())
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut stdin = child.stdin.take()?;
    let out = BufReader::new(child.stdout.take()?);
    // Lines arrive on their own thread, so a server that never answers can't hold this one up.
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || { for l in out.lines().map_while(Result::ok) { if tx.send(l).is_err() { break; } } });
    let wait_for = |id: &str| -> Option<String> {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while let Some(left) = end.checked_duration_since(std::time::Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(l) => { crate::core::usage::observe(&l); if l.contains(id) { return Some(l); } }
                Err(_) => return None,
            }
        }
        None
    };
    let mut ok = stdin.write_all(b"{\"id\":1,\"method\":\"initialize\",\"params\":{\"clientInfo\":{\"name\":\"LitePilot\",\"version\":\"1\"}}}\n").is_ok()
        && wait_for("\"id\":1").is_some()
        && stdin.write_all(b"{\"method\":\"initialized\"}\n").is_ok();
    if ok && want_usage {
        ok = stdin.write_all(b"{\"id\":2,\"method\":\"account/rateLimits/read\",\"params\":{}}\n").is_ok()
            && wait_for("\"id\":2").is_some();
    }
    if ok && want_models {
        ok = stdin.write_all(b"{\"id\":3,\"method\":\"model/list\",\"params\":{}}\n").is_ok();
        if ok {
            if let Some(line) = wait_for("\"id\":3") {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                    let list: Vec<String> = v["result"]["data"].as_array().map(|a| a.iter()
                        .filter(|m| m["hidden"].as_bool() != Some(true))
                        .filter_map(|m| m["id"].as_str().or_else(|| m["model"].as_str()))
                        .filter(|s| filter_codex_slug(s))
                        .map(String::from).take(15).collect()).unwrap_or_default();
                    store_codex_models(list);
                }
            } else { ok = false; }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    ok.then_some(())
}

pub fn install_url(kind: &str) -> &'static str {
    match kind {
        "claude" => "https://claude.ai/install.ps1",
        "gemini" => "https://antigravity.google/cli/install.ps1",
        "meta" => "https://dev.meta.ai/install.ps1",
        _ => "https://releases.openai.com/codex/channels/latest",
    }
}

/// Where Antigravity keeps its Google sign-in (Windows Credential Manager, generic). `/logout` deletes it.
const AGY_CRED: &str = "gemini:antigravity";

/// Codex's own sign-in file (CODEX_HOME, else ~/.codex).
fn codex_auth_file() -> PathBuf {
    match std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        Some(h) => PathBuf::from(h).join("auth.json"),
        None => env_path("USERPROFILE", r".codex\auth.json"),
    }
}

pub fn is_signed_in(kind: &str) -> bool {
    // Gemini counts only while LitePilot was signed in to it (the marker) and Google's sign-in really exists.
    if kind == "gemini" { return find(kind).is_some() && agy_marker().is_file() && super::secrets::other_exists(AGY_CRED); }
    // Muse has no status command: the sign-in is the file the CLI writes on `muse login` (removed on logout).
    if kind == "meta" { return find(kind).is_some() && muse_auth_file().metadata().is_ok_and(|m| m.is_file() && m.len() > 0); }
    let Some(exe) = find(kind) else { return false };
    let mut c = hidden(exe.to_str().unwrap_or_default());
    if kind == "claude" { c.args(["auth", "status"]); } else { c.args(["login", "status"]); }
    let Ok(o) = c.output() else { return false };
    let t = String::from_utf8_lossy(&o.stdout).to_string() + &String::from_utf8_lossy(&o.stderr);
    if kind == "claude" {
        serde_json::from_str::<serde_json::Value>(&t).is_ok_and(|v| v["loggedIn"] == true)
    } else {
        t.contains("Logged in")
    }
}

/// Runs the official installer if needed, then its login, in a visible console. Blocks until closed.
pub fn sign_in(kind: &str) {
    use std::os::windows::process::CommandExt;
    if kind == "gemini" { return gemini_sign_in(); }
    let exe = if kind == "codex" {
        match find(kind).map(Ok).unwrap_or_else(install_codex) {
            Ok(p) => p,
            Err(e) => { unsafe { windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(std::ptr::null_mut(), super::util::w(&e).as_ptr(), super::util::w("Codex installation failed").as_ptr(), windows_sys::Win32::UI::WindowsAndMessaging::MB_OK | windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONERROR); } return; }
        }
    } else { find(kind).unwrap_or_else(|| default_path(kind)) };
    let login = if kind == "claude" { "auth login" } else { "login" };
    // The official installer script is fetched here and saved to a temp file; PowerShell then runs it in a
    // visible console. No execution-policy override is needed: it is run as text, not as a script file.
    let script_file = std::env::temp_dir().join(format!("litepilot-install-{kind}.ps1"));
    let fetched = kind != "codex" && super::http::fetch(install_url(kind), 2 * 1024 * 1024).is_some_and(|b| std::fs::write(&script_file, b).is_ok());
    let install = if fetched { "Invoke-Expression ([IO.File]::ReadAllText($env:LP_SCRIPT))" } else { "Write-Host 'Could not download the installer. Check your connection.' -ForegroundColor Red; throw 'download failed'" };
    let script = format!(
        "$ErrorActionPreference='Stop'; try {{ if (-not (Test-Path $env:LP_EXE)) {{ {install} }}; & $env:LP_EXE {login} }} catch {{ Write-Host $_ -ForegroundColor Red; pause }}"
    );
    let _ = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-Command", &script])
        .env("LP_EXE", &exe)
        .env("LP_SCRIPT", &script_file)
        .creation_flags(0x10) // CREATE_NEW_CONSOLE
        .status();
    if fetched { let _ = std::fs::remove_file(&script_file); }
}

/// Signs out for real: the running chat engine (which holds its session in memory) is ended first, then the
/// official sign-out runs, and if that left the sign-in behind, the file or credential holding it is removed.
pub fn sign_out(kind: &str) {
    super::resident::reset();
    super::resident::stop();
    if kind == "gemini" {
        // Antigravity has no sign-out command outside its own prompt; `/logout` there deletes this credential.
        let _ = std::fs::remove_file(agy_marker());
        super::secrets::other_delete(AGY_CRED);
        return;
    }
    if let Some(exe) = find(kind) {
        let mut c = hidden(exe.to_str().unwrap_or_default());
        if kind == "claude" { c.args(["auth", "logout"]); } else { c.arg("logout"); }
        let _ = c.output();
    }
    if is_signed_in(kind) {
        match kind {
            "meta" => { let _ = std::fs::remove_file(muse_auth_file()); }
            "codex" => { let _ = std::fs::remove_file(codex_auth_file()); }
            _ => {}
        }
    }
}

pub use super::resident::{set_diag_tools, set_memory_tool, claude_memory_dir, configure, reset, run, stop, warm};

#[cfg(test)]
mod tests {
    #[test]
    fn muse_labels_keep_version_and_lane() {
        assert_eq!(super::muse_label("muse-wonder-1.0"), "Wonder 1.0");
        assert_eq!(super::muse_label("muse-ember-1.0"), "Ember 1.0");
        assert_eq!(super::muse_label("muse-spark-1.3"), "Spark 1.3");
        // Two versions of a family must never read the same in the menu.
        assert_ne!(super::muse_label("muse-spark-1.3"), super::muse_label("muse-spark-1.2"));
        assert_eq!(super::muse_label("muse-spark-1.3-contributor"), "Spark 1.3 Contributor");
        assert_eq!(super::muse_label("muse-spark"), "Spark");
    }
    #[test]
    #[ignore = "needs a signed-in Muse on this machine"]
    fn muse_catalog_lists_models() {
        eprintln!("find muse: {:?}", super::find_muse());
        eprintln!("signed in: {}", super::is_signed_in("meta"));
        super::refresh_muse_models();
        let mut got = vec![];
        for _ in 0..40 {
            got = super::muse_models();
            if !got.is_empty() { break }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        eprintln!("models: {got:?}");
        assert!(!got.is_empty(), "catalog empty");
    }
    #[test]
    #[ignore = "downloads the current OpenAI Codex package"]
    fn installs_official_codex_without_junctions() {
        let root = std::env::temp_dir().join(format!("litepilot-codex-test-{}", std::process::id()));
        let exe = super::install_codex_to(&root).unwrap();
        assert!(exe.is_file());
        assert!(super::install_codex_to(&root).is_ok());
        std::fs::remove_dir_all(root).unwrap();
    }
}
