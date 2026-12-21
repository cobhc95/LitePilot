//! What each settings page contains: titles, toggles, choices, fields and the rows built from them.
use super::*;

// ---- What each page contains ----

pub(super) fn page_title(p: Page) -> &'static str {
    match p {
        Page::Home => "Settings",
        Page::Subs => "Models and accounts",
        Page::Local => "Local models",
        Page::LocalModel => "Local model",
        Page::Login("claude") => "Claude",
        Page::Login("gemini") => "Gemini",
        Page::Login("meta") => "Meta",
        Page::Login(_) => "ChatGPT",
        Page::Api => "API key",
        Page::Models(_) => "Models in the menu",
        Page::Startup => "Keys and startup",
        Page::Appearance => "Look and feel",
        Page::Keys => "All keyboard shortcuts",
        Page::Memory => "Speed and memory use",
        Page::ChatMem => "Chat memory",
        Page::ManageMem => "Manage memory",
        Page::Tidy => "Tidy memories",
        Page::ImpExp => "Import and export",
        Page::Limits => "Limits and sharing",
        Page::Sync => "Sync with Google",
        Page::Backup => "Back up and move to another PC",
        Page::Data => "Memory and data",
        Page::Files => "Files on this PC",
    }
}

pub(super) fn toggle_meta(t: Tog) -> (&'static str, &'static str, &'static str) {
    match t {
        Tog::Share => ("\u{E902}", "Share facts across models", "On: every account uses one list. Off: each account keeps its own"),
        Tog::Copilot => ("\u{E7F4}", "Open with the Copilot key", "Requires Win+Shift+F23 to be available"),
        Tog::CopilotHook => ("\u{E7F4}", "Copilot key: global hook fallback", "On by default: intercepts the shortcut if registration fails"),
        Tog::Autostart => ("\u{E7E8}", "Start with Windows", "Keeps LitePilot ready after you sign in to Windows"),
        Tog::Blur => ("\u{E8A7}", "Hide when clicking outside", "Hides the popup when you click another window"),
        Tog::Taskbar => ("\u{E8FC}", "Hide from the taskbar and Alt+Tab", "Open it with the shortcut or the tray icon"),
        Tog::Web => ("\u{E774}", "Let AI agents search the web", "Finds pictures and current facts. Adds a little time"),
        Tog::Wrap => ("\u{E8A5}", "Wrap wide tables to fit", "Off: wide tables keep their width and the chat scrolls sideways"),
        Tog::Mic => ("\u{E720}", "Allow dictation", "Mic button and shortcut. Speech is turned into text on this PC"),
        Tog::Polish => ("\u{E8D2}", "Fix dictated text with AI", "The chat model adds punctuation and fixes misheard words"),
        Tog::OnTop => ("\u{E718}", "Keep on top of other windows", "Stays above other windows"),
        Tog::Arrows => ("\u{E74B}", "Up and Down scroll the chat", "When the typing box is empty or has one line, the arrow keys scroll the chat"),
        Tog::KeyTips => ("\u{E765}", "Show shortcut tooltips when holding Alt", "Hold Alt briefly to see each button's shortcut. Off: holding Alt does nothing"),
        Tog::Updates => ("\u{E896}", "Check for new versions once a day", "Asks before installing. Off: LitePilot never checks"),
        Tog::Trim => ("\u{E9D9}", "Compress its memory when idle", ""),
        Tog::Close => ("\u{E7E8}", "Close it after being idle", ""),
        Tog::Warm => ("\u{E945}", "Get it ready when the window opens", ""),
        Tog::TidyOn => ("\u{E9F5}", "Tidy memories with AI", "Off by default. Uses the model you choose"),
        Tog::TidyAuto => ("\u{E895}", "Tidy again after each import", "Off by default. Applies only merges that pass the safety checks"),
        Tog::LocalShow => ("\u{E71D}", "Show in the model menu", "Off: hidden from the menu, the file stays"),
        Tog::GAuto => ("\u{E895}", "Sync automatically", "After each change, and to get other PCs' changes. Off: only Sync now"),
    }
}

pub(super) fn toggle_on(t: Tog) -> bool {
    let c = &app().cfg;
    match t {
        Tog::Share => c.share_memory,
        Tog::Copilot => c.copilot_key,
        Tog::CopilotHook => c.copilot_hook_fallback,
        Tog::Autostart => c.start_with_windows,
        Tog::Blur => c.hide_on_blur,
        Tog::Taskbar => c.hide_from_taskbar,
        Tog::Web => c.web_search,
        Tog::Wrap => c.wrap_tables,
        Tog::Updates => c.check_updates,
        Tog::GAuto => super::super::gsync::options().0,
        Tog::Arrows => c.arrow_scroll,
        Tog::KeyTips => c.key_tips,
        Tog::Mic => c.dictation,
        Tog::Polish => c.dictation_polish,
        Tog::OnTop => c.on_top,
        Tog::Trim => c.trim_idle,
        Tog::Close => c.close_idle,
        Tog::Warm => c.prewarm,
        Tog::TidyOn => c.tidy_on,
        Tog::TidyAuto => c.tidy_auto,
        Tog::LocalShow => local_sel().is_some_and(|m| crate::windows::local::profile(c).is_none_or(|p| !crate::core::models::hidden(&app().data, &p.id).contains(&m.id))),
    }
}

/// API-key accounts (the Local models account has its own page).
pub(super) fn api_profiles() -> Vec<Profile> { app().cfg.profiles.iter().filter(|p| !p.is_login() && !crate::core::local::is_builtin(&p.base_url)).cloned().collect() }

thread_local! { static LOCAL_SEL: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
/// Remembers which local model's page is open, for the rows that don't get the settings state.
pub(super) fn set_local_sel(st: &mut St, i: usize) { st.local_sel = i; LOCAL_SEL.set(i); }
/// The local model whose page is open.
pub(super) fn local_sel() -> Option<crate::core::local::Gguf> { crate::windows::local::models().into_iter().nth(LOCAL_SEL.get()) }
pub(super) fn local_opts() -> crate::core::local::Opts {
    local_sel().map(|m| crate::core::local::Settings::load(&app().data).opts(&m.id)).unwrap_or_default()
}
/// "On the GPU, 16K context" for a model's line.
fn opts_line(o: &crate::core::local::Opts) -> String {
    let dev = match o.device.as_str() { "cpu" => "On the CPU".to_string(), "auto" => "On the GPU".to_string(), d => format!("On {d}") };
    let dev = if o.device == "cpu" || o.backend == "auto" { dev } else { format!("{dev} ({})", o.backend.to_uppercase()) };
    format!("{dev}, {} context", crate::core::local::fmt_ctx(o.ctx))
}
fn fmt_size(b: u64) -> String { if b >= 1_000_000_000 { format!("{:.1} GB", b as f64 / 1e9) } else { format!("{} MB", b / 1_000_000) } }

pub(super) fn provider_names() -> Vec<String> {
    api_profiles().into_iter().map(|p| p.name).chain(PRESETS.iter().map(|p| format!("Add {}", p.0))).collect()
}

pub(super) fn palette_names() -> Vec<String> {
    std::iter::once("Theme default".to_string()).chain(PALETTES.iter().map(|p| p.0.to_string())).chain(std::iter::once("Custom".to_string())).collect()
}

pub(super) fn fmt_secs(v: u32) -> String { if v >= 60 { format!("{} min", v / 60) } else { format!("{v} sec") } }

pub(super) fn pick_values(p: Pick, st: &St) -> (Vec<String>, usize) {
    let c = &app().cfg;
    match p {
        Pick::Theme => (THEMES.iter().map(|x| x.0.to_string()).collect(), THEMES.iter().position(|x| x.1 == c.theme).unwrap_or(0)),
        Pick::Size => (SIZES.iter().map(|x| x.0.to_string()).collect(), SIZES.iter().position(|x| x.1 == c.text_size).unwrap_or(1)),
        Pick::Spacing => (SPACES.iter().map(|x| x.0.to_string()).collect(), SPACES.iter().position(|x| x.1 == c.spacing).unwrap_or(1)),
        Pick::Font => (FONTS.iter().map(|x| x.to_string()).collect(), FONTS.iter().position(|x| *x == c.font).unwrap_or(0)),
        Pick::Palette => {
            let i = if c.palette.is_empty() { 0 } else if c.palette == "Custom" { PALETTES.len() + 1 } else { PALETTES.iter().position(|x| x.0 == c.palette).map_or(0, |i| i + 1) };
            (palette_names(), i)
        }
        Pick::Provider => { let n = provider_names(); let i = st.api_sel.min(n.len().saturating_sub(1)); (n, i) }
        Pick::TrimAfter => (TRIM_STEPS.iter().map(|v| fmt_secs(*v)).collect(), nearest(&TRIM_STEPS, c.trim_idle_seconds)),
        Pick::GEvery => { let s = super::super::gsync::EVERY_STEPS; (s.iter().map(|m| if *m >= 60 { format!("{} hour", m / 60) } else { format!("{m} min") }).collect(), nearest(&s, super::super::gsync::options().1)) }
        Pick::CloseAfter => (CLOSE_STEPS.iter().map(|v| format!("{v} min")).collect(), nearest(&CLOSE_STEPS, c.close_idle_minutes)),
        Pick::MemLimit => (LIMIT_STEPS.iter().map(|v| v.to_string()).collect(), nearest(&LIMIT_STEPS, c.memory_limit)),
        Pick::TidyModel => {
            let ch = tidy::choices(&c.profiles);
            if ch.is_empty() { return (vec!["Sign in to an account first".to_string()], 0); }
            let i = ch.iter().position(|x| x.0 == c.tidy_profile && x.1 == c.tidy_model).unwrap_or(0);
            (ch.into_iter().map(|x| x.2).collect(), i)
        }
        Pick::MemMode => {
            let m = shared_mode();
            (memory::MODES.iter().map(|x| x.0.to_string()).collect(), memory::MODES.iter().position(|x| x.1 == m).unwrap_or(0))
        }
        Pick::LocalDevice => {
            let (ids, names) = device_choices();
            let cur = local_opts().device;
            (names, ids.iter().position(|d| *d == cur).unwrap_or(0))
        }
        Pick::LocalLayers => {
            let l = crate::core::local::LAYER_STEPS;
            (l.iter().map(|v| if *v < 0 { "All that fit".to_string() } else { v.to_string() }).collect(), l.iter().position(|v| *v == local_opts().layers).unwrap_or(0))
        }
        Pick::LocalCtx => {
            let c = crate::core::local::CTX_STEPS;
            (c.iter().map(|v| crate::core::local::fmt_ctx(*v)).collect(), nearest(&c, local_opts().ctx))
        }
        Pick::LocalFlash => (vec!["Auto".into(), "On".into(), "Off".into()], crate::core::local::FLASH.iter().position(|f| *f == local_opts().flash).unwrap_or(0)),
    }
}

/// Where a local model can run: (llama.cpp name, what Settings shows). Best GPU, each GPU the engine sees, or the CPU.
pub(super) fn device_choices() -> (Vec<String>, Vec<String>) {
    let mut ids = vec!["auto".to_string()];
    let mut names = vec!["Automatic GPU selection".to_string()];
    for (id, desc) in crate::windows::local::devices() {
        ids.push(id.clone());
        // "NVIDIA GeForce RTX 4080 (16376 MiB, 15000 MiB free)" -> "NVIDIA GeForce RTX 4080"
        names.push(desc.split(" (").next().unwrap_or(&desc).to_string());
    }
    // A device saved earlier that isn't listed now (another PC, or not scanned yet) stays choosable.
    let cur = local_opts().device;
    if !ids.contains(&cur) && cur != "cpu" { ids.push(cur.clone()); names.push(cur); }
    ids.push("cpu".into());
    names.push("CPU only".into());
    (ids, names)
}

pub(super) fn nearest(steps: &[u32], v: u32) -> usize {
    steps.iter().enumerate().min_by_key(|(_, s)| (**s as i64 - v as i64).abs()).map_or(0, |(i, _)| i)
}

pub(super) fn pick_meta(p: Pick) -> (&'static str, &'static str, &'static str) {
    match p {
        Pick::Theme => ("\u{E793}", "Theme", ""),
        Pick::Palette => ("\u{E790}", "Colors", ""),
        Pick::Font => ("\u{E8D2}", "Font", ""),
        Pick::Size => ("\u{E8E9}", "Text size", ""),
        Pick::Spacing => ("\u{E8E4}", "Spacing", ""),
        Pick::Provider => ("\u{E968}", "Provider", ""),
        Pick::TrimAfter => ("\u{E916}", "Compress after", "How long after a reply"),
        Pick::GEvery => ("\u{E916}", "Check for changes every", "How often to get what your other PCs added"),
        Pick::CloseAfter => ("\u{E916}", "Close after", "How long with no messages"),
        Pick::MemLimit => ("\u{E9D9}", "Memory limit", "Most facts that can be kept"),
        Pick::TidyModel => ("\u{E950}", "Model for tidying", "\u{2190} \u{2192} to choose"),
        Pick::MemMode => ("\u{E8F2}", "Memory mode", "For every account"),
        Pick::LocalDevice => ("\u{E7F8}", "Run on", "Choose a GPU or CPU"),
        Pick::LocalLayers => ("\u{E9D9}", "GPU layers", "Fewer leaves more of the model in RAM"),
        Pick::LocalCtx => ("\u{E8A5}", "Context length", "Longer chats, but more memory"),
        Pick::LocalFlash => ("\u{E945}", "Flash attention", "Faster and smaller on most GPUs"),
    }
}

pub(super) fn field_meta(f: Field) -> (&'static str, String) {
    match f {
        Field::Hotkey => ("\u{E765}", "Open shortcut".into()),
        Field::ApiName => ("\u{E8AC}", "Name".into()),
        Field::ApiUrl => ("\u{E71B}", "Address".into()),
        Field::ApiModel => ("\u{E950}", "Model".into()),
        Field::ApiKey => ("\u{E8D7}", "API key".into()),
        Field::SearchKey => ("\u{E721}", "Brave Search key".into()),
        Field::Custom(i) => ("\u{E790}", ["Background color", "Text color", "Accent color"][i].into()),
        Field::MemAdd => ("\u{E710}", "Add a memory".into()),
        Field::Passphrase => ("\u{E72E}", "Passphrase".into()),
    }
}

thread_local! { static KEY_SAVED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

/// Records whether the provider being edited already has a key in Credential Manager (shown as "Saved" instead of "empty").
pub(super) fn set_key_saved(v: bool) { KEY_SAVED.set(v); }

pub(super) fn search_key_saved() -> bool { !secrets::get(crate::core::tools::SEARCH_KEY).is_empty() }

pub(super) fn field_value(f: Field, st: &St) -> String {
    let c = &app().cfg;
    match f {
        Field::Hotkey => c.hotkey.clone(),
        Field::ApiName => st.api[0].clone(),
        Field::ApiUrl => st.api[1].clone(),
        Field::ApiModel => st.api[2].clone(),
        Field::ApiKey => if st.api[3].is_empty() { if KEY_SAVED.get() { "Saved (hidden)".to_string() } else { String::new() } } else { "\u{2022}".repeat(st.api[3].chars().count().min(24)) },
        Field::SearchKey => if search_key_saved() { "Saved (hidden)".to_string() } else { "Optional".to_string() },
        Field::Custom(i) => c.custom[i].clone(),
        Field::MemAdd => String::new(),
        Field::Passphrase => "\u{2022}".repeat(st.pass.chars().count().min(24)),
    }
}

pub(super) fn rows_for(page: Page, st: &St, query: &str) -> Vec<Row> {
    let c = &app().cfg;
    let g = Icon::G;
    let q = query.trim().to_lowercase();
    match page {
        Page::Home => vec![
            row(g("\u{E77B}"), "Models and accounts", "Local models on this PC, ChatGPT, Claude, Gemini, Meta, or an API key", Kind::Nav(Page::Subs)),
            row(g("\u{E790}"), "Look and feel", "Colors, font, text size", Kind::Nav(Page::Appearance)),
            row(g("\u{E7E8}"), "Keys and startup", "Open shortcut, Copilot key, start with Windows, every other key", Kind::Nav(Page::Startup)),
            row(g("\u{E8B7}"), "Memory and data", "What it remembers, Google sync, back up, files", Kind::Nav(Page::Data)),
            row(g("\u{E9D9}"), "Speed and memory use", "Free up RAM, close the chat engine when idle", Kind::Nav(Page::Memory)),
            match crate::windows::updater::pending() {
                Some(v) => row(g("\u{E895}"), &format!("Update {v} available"), &format!("You have LitePilot {}. Open the download page", crate::core::VERSION), Kind::Run(Run::UpdateCheck)),
                None => row(g("\u{E895}"), "Check for updates", &format!("You have LitePilot {}. Look for a newer version now", crate::core::VERSION), Kind::Run(Run::UpdateCheck)),
            },
        ],
        Page::Subs => {
            // The line under each name says what you can do now; the badge on the right says signed in or not.
            let sub = |k: &str, how: &str| match crate::windows::signin::status(k) {
                Some(true) if c.active == k => "In use for chats".to_string(),
                Some(true) => "Ready to use. Tab in the model menu switches to it".to_string(),
                Some(false) => how.to_string(),
                None => "Checking your sign-in\u{2026}".to_string(),
            };
            let apis: Vec<Profile> = api_profiles().into_iter().filter(crate::windows::signin::usable).collect();
            let api_sub = if apis.is_empty() { "OpenCode, DeepSeek, OpenAI, and others".to_string() } else {
                let names: Vec<String> = apis.iter().map(|p| if c.active == p.id { format!("{} (in use)", p.name) } else { p.name.clone() }).collect();
                names.join(", ")
            };
            let local = crate::windows::local::models().len();
            let local_sub = if local == 0 { "None found yet. Add a folder, or download models with LM Studio".to_string() }
                else if crate::windows::local::profile(c).is_some_and(|p| p.id == c.active) { "In use for chats. Runs on this PC, no account or internet needed".into() }
                else { "Runs on this PC, no account or internet needed".into() };
            vec![
                row(g("\u{E7F8}"), "Local models", &local_sub, Kind::Nav(Page::Local)),
                row(Icon::Chatgpt, "ChatGPT", &sub("codex", "Sign in with your plan"), Kind::Nav(Page::Login("codex"))),
                row(Icon::Claude, "Claude", &sub("claude", "Sign in with your plan"), Kind::Nav(Page::Login("claude"))),
                row(Icon::Gemini, "Gemini", &sub("gemini", "Sign in with your Google account"), Kind::Nav(Page::Login("gemini"))),
                row(Icon::Meta, "Meta", &sub("meta", "Sign in with your Meta account"), Kind::Nav(Page::Login("meta"))),
                row(g("\u{E8D7}"), "API key", &api_sub, Kind::Nav(Page::Api)),
            ]
        }
        Page::Login(k) => {
            let name = match k { "claude" => "Claude", "gemini" => "Gemini", "meta" => "Meta", _ => "ChatGPT" };
            let mut v = vec![row(g(if st.signed_in { "\u{E73E}" } else { "\u{E783}" }), if st.signed_in { "Signed in" } else { "Not signed in" }, &st.login_note, Kind::Info)];
            v.push(row(g("\u{E77B}"), &if st.signed_in { format!("Use {name} for chats") } else { format!("Sign in to {name}") }, if st.signed_in { "Chats will use this account" } else { "Opens your browser" }, Kind::Run(Run::SignIn)));
            if st.signed_in { v.push(row(g("\u{E7E8}"), "Sign out", "", Kind::Run(Run::SignOut))); }
            let tool = match k { "claude" => "Claude Code", "gemini" => "Antigravity CLI", "meta" => "Muse Code", _ => "Codex" };
            let note = if k == "gemini" {
                "Uses your Google account through the official Antigravity CLI, which keeps your sign-in safe. The first time, it downloads once (about 250 MB of disk). It stays ready between messages; change that under Speed and memory use. Gemini decides for itself when to search the web. Google's terms limit third-party use of Antigravity sign-ins, so use it at your own risk. To sign out fully, type /logout in Antigravity."
            } else if k == "meta" {
                "Uses your Meta plan through the official Muse Code app (`muse`), which keeps your sign-in safe. The first time, it downloads once (about 100 MB of disk) and puts `muse` on your PATH. Sign-in opens your browser to approve a code. Chats run through the Muse app with your sign-in; tools stay off and commands never run."
            } else { "" };
            if !note.is_empty() { v.push(hint(note)); } else {
                v.push(hint(&format!("Uses your {name} plan through the official {tool} app, which keeps your sign-in safe. The first time, it downloads once (about 330 MB of disk). It stays ready between messages; change that under Speed and memory use.")));
            }
            v.push(row(g(toggle_meta(Tog::Web).0), toggle_meta(Tog::Web).1, "", Kind::Toggle(Tog::Web)));
            if let Some(p) = c.profiles.iter().find(|p| p.kind == k) {
                let n = app::all_login_models(p).len();
                if n > 0 { v.push(row(g("\u{E71D}"), "Models in the menu", &format!("{n} found. Choose which to show"), Kind::Nav(Page::Models(Some(k))))); }
            }
            v
        }
        Page::Api => {
            // The provider's own mark when it has one (Meta's is the same as the Meta sign-in account's).
            let url = st.api[1].to_lowercase();
            let icon = if url.contains("meta.ai") || url.contains("llama.com") { Icon::Meta } else if url.contains("deepseek.com") { Icon::Deepseek }
                else if url.contains("api.anthropic.com") { Icon::Claude } else if url.contains("api.openai.com") { Icon::Chatgpt } else { g(pick_meta(Pick::Provider).0) };
            let mut v = vec![row(icon, "Provider", "", Kind::Pick(Pick::Provider))];
            for f in [Field::ApiName, Field::ApiUrl, Field::ApiModel, Field::ApiKey] { let m = field_meta(f); v.push(row(g(m.0), &m.1, "", Kind::Field(f))); }
            v.push(row(g("\u{E74E}"), "Save and use this provider", "", Kind::Run(Run::ApiSave)));
            if let Some(p) = api_profiles().get(st.api_sel) {
                let n = crate::core::models::load(&app().data, &p.id).len();
                if n > 0 { v.push(row(g("\u{E71D}"), "Models in the menu", &format!("{n} found. Choose which to show"), Kind::Nav(Page::Models(None)))); }
            }
            if api_profiles().get(st.api_sel).is_some() { v.push(row(g("\u{E74D}"), "Remove this provider and its key", "", Kind::Run(Run::ApiRemove))); }
            v.push(hint("Pay your provider directly. No extra downloads and no background apps. Your key is kept in Windows Credential Manager; leave it blank to keep the one already saved. Ctrl+S saves."));
            let m = field_meta(Field::SearchKey);
            v.push(row(g(m.0), &m.1, "", Kind::Field(Field::SearchKey)));
            if search_key_saved() { v.push(row(g("\u{E74D}"), "Remove the Brave Search key", "", Kind::Run(Run::SearchKeyRemove))); }
            v.push(hint("Optional, for every API account: with a key from brave.com/search/api, web searches use Brave's search API and find much better results. Without one, LitePilot reads search pages, which give apps poor results. Kept in Windows Credential Manager."));
            v
        }
        Page::Local => {
            let lp = crate::windows::local::profile(c).cloned();
            let found = crate::windows::local::models();
            let ls = crate::core::local::Settings::load(&app().data);
            let mut v = vec![];
            match crate::windows::local::engine_version() {
                Some(ver) => v.push(row(g("\u{E895}"), "Check for llama.cpp updates", &format!("Installed engine: llama.cpp {ver}"), Kind::Run(Run::LocalEngine))),
                None => {
                    v.push(row(g("\u{E896}"), "Download the engine now", "llama.cpp's server, about 40 MB. Otherwise it's offered the first time you chat with a local model", Kind::Run(Run::LocalEngine)));
                }
            }
            if let Some(m) = crate::windows::local::running() {
                let name = found.iter().find(|x| x.id == m).map_or(m.clone(), |x| x.name.clone());
                v.push(row(g("\u{E7E8}"), &format!("Unload {name}"), "Gives its memory back now. The next message loads it again", Kind::Run(Run::LocalUnload)));
            }
            if lp.as_ref().is_some_and(|p| p.id != c.active) && !found.is_empty() {
                v.push(row(g("\u{E77B}"), "Use local models for chats", "Or pick one from the model menu", Kind::Run(Run::LocalUse)));
            }
            if found.is_empty() { v.push(hint("No GGUF model files found. Download models with LM Studio, or add the folder where yours are below.")); }
            for (i, m) in found.iter().enumerate() {
                let in_use = lp.as_ref().is_some_and(|p| p.id == c.active && p.model == m.id);
                let size = std::fs::metadata(&m.path).map(|x| x.len()).unwrap_or(0);
                let line = format!("{}{}, {}", if in_use { "In use. " } else { "" }, opts_line(&ls.opts(&m.id)), fmt_size(size));
                v.push(row(g("\u{E950}"), &m.name, &line, Kind::LocalItem(i)));
            }
            v.push(row(g("\u{E838}"), "Add a model folder\u{2026}", "For models kept somewhere else. Subfolders are searched too", Kind::Run(Run::LocalAddDir)));
            for (i, d) in ls.dirs.iter().enumerate() { v.push(row(g("\u{E8B7}"), d, "Your folder. Delete removes it from the list (the files stay)", Kind::LocalDir(i))); }
            v.push(row(g("\u{E72C}"), "Look for models again", "New files also show up by themselves when the model menu opens", Kind::Run(Run::LocalRescan)));
            let home = std::path::PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default());
            let auto: Vec<String> = crate::core::local::model_roots(&home, &app().data).into_iter().map(|p| p.to_string_lossy().to_string())
                .filter(|p| !ls.dirs.contains(p)).collect();
            v.push(hint(&format!("Also searched: {}. Models run with llama.cpp on your GPU or CPU. Inference stays on this PC.", auto.join(", "))));
            v
        }
        Page::LocalModel => {
            let Some(m) = local_sel() else { return vec![hint("That model file is gone.")] };
            let o = local_opts();
            let size = std::fs::metadata(&m.path).map(|x| x.len()).unwrap_or(0);
            let mut v = vec![row(g("\u{E950}"), &m.name, &format!("{}, {}", m.path.to_string_lossy(), fmt_size(size)), Kind::Info)];
            v.push(row(g("\u{E77B}"), "Use this model for chats", "", Kind::Run(Run::LocalUseModel)));
            let t = toggle_meta(Tog::LocalShow);
            v.push(row(g(t.0), t.1, t.2, Kind::Toggle(Tog::LocalShow)));
            let mut picks = vec![Pick::LocalDevice];
            if o.device != "cpu" { picks.push(Pick::LocalLayers); }
            picks.extend([Pick::LocalCtx, Pick::LocalFlash]);
            for p in picks { let x = pick_meta(p); v.push(row(g(x.0), x.1, x.2, Kind::Pick(p))); }
            if crate::windows::local::engine_version().is_none() { v.push(hint("Your GPUs are listed here once the engine is downloaded.")); }
            let defaults = if crate::core::local::glimmer(&m.id) { "Auto fit, 4K context, flash attention on, text only, low reasoning" } else { "Automatic GPU and layer fit, 16K context, flash attention auto" };
            v.push(row(g("\u{E72C}"), "Back to the defaults", defaults, Kind::Run(Run::LocalReset)));
            v.push(hint("Changes apply to the next message: the model loads again with them. If it runs out of memory, try fewer GPU layers or a shorter context."));
            v
        }
        Page::Models(login) => {
            let Some((_, found)) = models_for(st, login) else {
                return vec![hint(if login.is_some() { "Sign in first." } else { "Save this provider first." })];
            };
            let words: Vec<String> = q.to_lowercase().split_whitespace().map(String::from).collect();
            let order: Vec<usize> = (0..found.len()).filter(|&i| {
                let hay = format!("{} {} {}", found[i].0, found[i].1, found[i].2).to_lowercase();
                words.iter().all(|w| hay.contains(w.as_str()))
            }).collect();
            let mut v = vec![];
            if words.is_empty() {
                v.push(row(g("\u{E73A}"), "Show every model", "", Kind::Run(Run::ModelsAll)));
                v.push(row(g("\u{E711}"), "Hide every model", "Except the one in use", Kind::Run(Run::ModelsNone)));
            }
            for i in order {
                v.push(row(g("\u{E950}"), &found[i].0, if found[i].0 == found[i].1 { "" } else { &found[i].1 }, Kind::ModelShow(i)));
            }
            if v.iter().all(|r| !matches!(r.kind, Kind::ModelShow(_))) { v.push(row(g(""), "", "No model matches.", Kind::Hint)); }
            v.push(hint("Only the models switched on appear in the model menu. Refreshing the model list keeps your choices."));
            v
        }
        Page::Startup => {
            let mut v = vec![row(g("\u{E765}"), "Open shortcut", "", Kind::Field(Field::Hotkey)), hint("Press Enter, then the keys you want. Esc cancels.")];
            for t in [Tog::Copilot, Tog::CopilotHook, Tog::Autostart, Tog::Blur, Tog::Taskbar, Tog::Web, Tog::Wrap, Tog::Mic, Tog::Polish, Tog::OnTop, Tog::Arrows, Tog::KeyTips, Tog::Updates] {
                let m = toggle_meta(t);
                // The dictation row shows whatever key it is bound to, never a fixed one.
                let sub = if t == Tog::Mic { let k = keys::resolve(&c.keys).into_iter().find(|x| x.0 == "dictate").map_or("not set".to_string(), |x| keys::format(&x.1)); format!("Mic button and the {k} shortcut. Change it under All keyboard shortcuts") } else { m.2.to_string() };
                v.push(row(g(m.0), m.1, &sub, Kind::Toggle(t)));
            }
            if !app().hotkey_warning.is_empty() { v.push(row(g("\u{E7BA}"), "Shortcut problem", &app().hotkey_warning.clone(), Kind::Info)); }
            v.push(row(g("\u{E765}"), "All keyboard shortcuts", "Change any key", Kind::Nav(Page::Keys)));
            v
        }
        Page::Appearance => {
            let mut v = vec![];
            for p in [Pick::Theme, Pick::Palette] { let m = pick_meta(p); v.push(row(g(m.0), m.1, m.2, Kind::Pick(p))); }
            if c.palette == "Custom" {
                for i in 0..3 { let m = field_meta(Field::Custom(i)); v.push(row(g(m.0), &m.1, "", Kind::Field(Field::Custom(i)))); }
            }
            for p in [Pick::Font, Pick::Size, Pick::Spacing] { let m = pick_meta(p); v.push(row(g(m.0), m.1, m.2, Kind::Pick(p))); }
            v.push(row(g(""), "Preview", "This is how replies will look.", Kind::Preview));
            v
        }
        Page::Keys => {
            let now = keys::resolve(&c.keys);
            let mut v: Vec<Row> = keys::ACTIONS.iter().enumerate().filter(|(_, (id, label, _))| {
                let k = now.iter().find(|x| x.0 == *id).map_or(String::new(), |x| keys::format(&x.1));
                let hay = format!("{label} {k}").to_lowercase();
                q.split_whitespace().all(|t| hay.contains(t))
            }).map(|(i, (_, label, _))| row(g("\u{E765}"), label, "", Kind::Key(i))).collect();
            v.push(row(g("\u{E72C}"), "Reset all shortcuts", "Back to the defaults", Kind::Run(Run::KeysReset)));
            v
        }
        Page::Memory => {
            let tm = toggle_meta(Tog::Trim);
            let cm = toggle_meta(Tog::Close);
            let wm = toggle_meta(Tog::Warm);
            let mut v = vec![hint("LitePilot itself needs only a few MB. Total memory depends on the engine you chat with. Claude runs the official Claude Code app (roughly 200 MB while it is running). ChatGPT runs the official Codex app (roughly 85 MB). An API key talks to the provider directly and adds almost nothing. The options below only affect Claude and ChatGPT."),
                row(g(wm.0), wm.1, "", Kind::Toggle(Tog::Warm)),
                hint("Starts the chat engine in the background as soon as you open the window, so your first reply is quicker. It uses about 75 MB for a few seconds, then gets compressed."),
                row(g(tm.0), tm.1, "", Kind::Toggle(Tog::Trim)),
                hint("Recommended. Moves most of the engine's memory out of RAM shortly after a reply, and Windows may compress it. The next reply starts a touch slower.")];
            if c.trim_idle { let m = pick_meta(Pick::TrimAfter); v.push(row(g(m.0), m.1, m.2, Kind::Pick(Pick::TrimAfter))); }
            v.push(row(g(cm.0), cm.1, "", Kind::Toggle(Tog::Close)));
            v.push(hint("Off by default, so replies stay quick. When on, the engine closes completely and gives back all its memory (about 20 to 200 MB). The first message after that takes a few seconds longer."));
            if c.close_idle { let m = pick_meta(Pick::CloseAfter); v.push(row(g(m.0), m.1, m.2, Kind::Pick(Pick::CloseAfter))); }
            v
        }
        Page::ChatMem => {
            let n = st.mem.len();
            let mut v = vec![];
            let m = pick_meta(Pick::MemMode);
            v.push(row(g(m.0), m.1, m.2, Kind::Pick(Pick::MemMode)));
            v.push(row(g("\u{E710}"), "Add a memory", "", Kind::Field(Field::MemAdd)));
            v.push(row(g("\u{E71D}"), "Your memories", &if n == 0 { "Nothing remembered yet".to_string() } else { format!("{n} remembered. Search, delete, or clear") }, Kind::Nav(Page::ManageMem)));
            v.push(row(g("\u{E8F1}"), "Import and export", "Clipboard, AI prompt, Downloads", Kind::Nav(Page::ImpExp)));
            v.push(row(g("\u{E9F5}"), "Tidy with AI", if c.tidy_on { "On. Merge repeats after you review them" } else { "Off" }, Kind::Nav(Page::Tidy)));
            v.push(row(g("\u{E9E9}"), "Limits and sharing", &format!("Up to {} facts, {}", c.memory_limit, if c.share_memory { "shared by every account" } else { "a list per account" }), Kind::Nav(Page::Limits)));

            v.push(hint("In the chat you can also type: remember that ..., forget about ..., remove ... from memories, delete all memories, manage memories, or tidy memories. A change can be undone from the chat."));
            v
        }
        Page::ImpExp => vec![
            row(g("\u{E77F}"), "Import from clipboard", "One fact per line", Kind::Run(Run::MemPaste)),
            row(g("\u{E8F2}"), "Copy prompt for ChatGPT or Claude", "Asks the AI to list its facts about you", Kind::Run(Run::MemPrompt)),
            row(g("\u{E74E}"), "Export to Downloads", "Saves your memories as a text file you can keep or upload", Kind::Run(Run::QuickExport)),
            hint("Paste the prompt into ChatGPT or Claude on the web, copy its answer, then choose Import from clipboard. For an encrypted copy of memories and settings, use Back up and move."),
        ],
        Page::Limits => {
            let m = pick_meta(Pick::MemLimit);
            let sm = toggle_meta(Tog::Share);
            vec![
                row(g(m.0), m.1, m.2, Kind::Pick(Pick::MemLimit)),
                row(g(sm.0), sm.1, sm.2, Kind::Toggle(Tog::Share)),
            ]
        }
        Page::Sync => {
            let i = super::super::gsync::info();
            let mut v = vec![];
            if !i.available {
                v.push(row(g("\u{E753}"), "Not available in this version yet", "Google sync is coming in an update", Kind::Info));
                return v;
            }
            if i.signed_in {
                v.push(row(g("\u{E77B}"), &format!("Signed in as {}", if i.email.is_empty() { "your Google account" } else { &i.email }), &sync_state(&i), Kind::Info));
                v.push(row(g("\u{E895}"), if i.busy { "Syncing\u{2026}" } else { "Sync now" }, "Sends new memories and gets the ones from your other PCs", Kind::Run(Run::GSyncNow)));
                let t = toggle_meta(Tog::GAuto);
                v.push(row(g(t.0), t.1, t.2, Kind::Toggle(Tog::GAuto)));
                if super::super::gsync::options().0 { let m = pick_meta(Pick::GEvery); v.push(row(g(m.0), m.1, m.2, Kind::Pick(Pick::GEvery))); }
                v.push(row(g("\u{E8D8}"), "Sign out", "Stops syncing. Memories stay on this PC and in Google Drive", Kind::Run(Run::GSignOut)));
                v.push(row(g("\u{E74D}"), "Remove memories from Google Drive", "Deletes LitePilot's copy there, then signs out", Kind::Run(Run::GRemove)));
                v.push(hint("Your memories are in a hidden LitePilot folder in your own Google Drive; LitePilot can't see your other files. Offline, memories are kept on this PC and sent once you're back online. A memory deleted on one PC is deleted on the others."));
            } else if i.waiting {
                v.push(row(g("\u{E753}"), "Waiting for the browser\u{2026}", "Choose your account and allow access, then come back", Kind::Info));
                v.push(row(g("\u{E711}"), "Cancel", "", Kind::Run(Run::GCancel)));
            } else {
                v.push(row(g("\u{E753}"), "Sign in with Google", if i.error.is_empty() { "Opens your browser. Off until you sign in" } else { &i.error }, Kind::Run(Run::GSignIn)));
                v.push(hint("Your memories are kept in a hidden LitePilot folder in your own Google Drive, so every PC where you sign in shares them. LitePilot can't see any of your other Drive files. Sign in with the same account on each PC."));
            }
            v
        }
        Page::Tidy => {
            let mut v = vec![];
            let t = toggle_meta(Tog::TidyOn);
            v.push(row(g(t.0), t.1, t.2, Kind::Toggle(Tog::TidyOn)));
            if c.tidy_on {
                let m = pick_meta(Pick::TidyModel);
                v.push(row(g(m.0), m.1, m.2, Kind::Pick(Pick::TidyModel)));
                let t = toggle_meta(Tog::TidyAuto);
                v.push(row(g(t.0), t.1, t.2, Kind::Toggle(Tog::TidyAuto)));
                v.push(row(g("\u{E9F5}"), if st.tidying { "Tidying\u{2026}" } else { "Tidy now" }, &format!("Looks for repeats among {} memories. Nothing changes until you apply", st.mem.len()), Kind::Run(Run::TidyNow)));
                if !st.plan.is_empty() {
                    v.push(row(g("\u{E73E}"), &format!("Apply {} merge{}", st.plan.len(), if st.plan.len() == 1 { "" } else { "s" }), "Replaces each group below with its merged fact", Kind::Run(Run::TidyApply)));
                    v.push(row(g("\u{E711}"), "Discard", "Changes nothing", Kind::Run(Run::TidyDiscard)));
                    for m in &st.plan { v.push(row(g("\u{E8F4}"), &m.to, &m.from.join("  +  "), Kind::Info)); }
                }
                if tidy::can_undo(&app::mem_dir()) { v.push(row(g("\u{E7A7}"), "Undo the last tidy", "Brings back the facts it merged, keeps anything added since", Kind::Run(Run::TidyUndo))); }
                v.push(hint("The model only suggests merges. LitePilot checks each one and refuses any that would lose a name, a number, or what a fact said. Facts that aren't repeats are never touched, and your old list is kept so you can undo."));
            }
            v
        }
        Page::ManageMem => {
            // Clearing sits at the top, in red; the facts follow and the search box filters them.
            let mut v = vec![];
            if st.mem.len() > 1 { v.push(row(g("\u{E9F5}"), "Tidy up repeats", "Removes facts that only repeat a more detailed one", Kind::Run(Run::MemTidy))); }
            if !st.mem.is_empty() { v.push(row(g("\u{E74D}"), if st.clear_armed { "Press Enter again to clear all" } else { "Clear all my facts" }, "", Kind::Run(Run::MemClear))); }
            if c.profiles.iter().any(|p| p.kind == "claude" && memory::effective(&p.memory, true) == "engine") {
                v.push(row(g("\u{E74D}"), if st.engine_armed { "Press Enter again to clear the AI's memory" } else if c.share_memory { "Clear the AI's own memory" } else { "Clear Claude's own memory" }, "", Kind::Run(Run::EngineClear)));
            }
            let q: Vec<String> = query.split_whitespace().map(|w| w.to_lowercase()).collect();
            for (i, m) in st.mem.iter().enumerate() {
                if q.iter().all(|w| m.to_lowercase().contains(w.as_str())) { v.push(row(g("\u{E70B}"), m, "", Kind::MemItem(i))); }
            }
            if st.mem.is_empty() { v.push(row(g(""), "", "Nothing remembered yet.", Kind::Hint)); }
            else if v.iter().all(|r| !matches!(r.kind, Kind::MemItem(_))) { v.push(row(g(""), "", "No memory matches.", Kind::Hint)); }
            v
        }
        Page::Data => {
            let d = &app().data;
            let (chats, attach) = (dir_stats(&d.join("chats")), dir_stats(&d.join("attachments")));
            vec![
                row(g("\u{E8F2}"), "Chat memory", &if st.mem.is_empty() { "Nothing remembered yet. Add, import, tidy".to_string() } else { format!("{} remembered. Add, search, import, tidy", st.mem.len()) }, Kind::Nav(Page::ChatMem)),
                row(g("\u{E753}"), "Sync with Google", &sync_line(), Kind::Nav(Page::Sync)),
                row(g("\u{E8F1}"), "Back up and move to another PC", "One encrypted file with your memories and settings", Kind::Nav(Page::Backup)),
                row(g("\u{E8B7}"), "Files on this PC", &format!("{} chats, {} attachments, {}. Open the folder or delete", chats.1, attach.1, fmt_bytes(chats.0 + attach.0)), Kind::Nav(Page::Files)),
            ]
        }
        Page::Files => {
            let d = &app().data;
            let stat = |sub: &str| { let (b, n) = dir_stats(&d.join(sub)); (fmt_bytes(b), n) };
            let (chats, attach) = (stat("chats"), stat("attachments"));
            let notes = stat("engine-memory");
            let facts = if st.mem.is_empty() { "None".to_string() } else { format!("{} facts", st.mem.len()) };
            let armed = |i: u8, idle: &str| if st.wipe_armed == Some(i) { "Press Enter again to delete".to_string() } else { idle.to_string() };
            vec![
                row(g("\u{E838}"), "Open the data folder", &d.to_string_lossy(), Kind::Run(Run::DataOpen)),
                row(g("\u{E8C8}"), "Copy its path", "", Kind::Run(Run::DataCopy)),
                row(g("\u{E74D}"), &armed(0, "Delete chats"), &format!("{} chats, {}", chats.1, chats.0), Kind::Run(Run::DataWipe(0))),
                row(g("\u{E74D}"), &armed(1, "Delete attachments"), &format!("{} files, {}", attach.1, attach.0), Kind::Run(Run::DataWipe(1))),
                row(g("\u{E74D}"), &armed(2, "Delete memories"), &facts, Kind::Run(Run::DataWipe(2))),
                row(g("\u{E74D}"), &armed(3, "Delete Claude's own notes"), &notes.0.to_string(), Kind::Run(Run::DataWipe(3))),
                row(g("\u{E74D}"), &armed(9, "Delete everything"), "Also your API keys, startup entry, and settings", Kind::Run(Run::DataWipe(9))),
                hint("Outside this folder: ChatGPT's own memory (.codex, shared with Codex) and your Claude and ChatGPT sign-ins, which those apps keep."),
            ]
        }
        Page::Backup => vec![
            row(g("\u{E72E}"), "Passphrase", "", Kind::Field(Field::Passphrase)),
            hint("At least 8 characters. You need the same passphrase to import. If it's lost, the file can't be opened."),
            row(g("\u{E896}"), "Quick export to Downloads", "Just your memories, as a plain text file. Not encrypted", Kind::Run(Run::QuickExport)),
            row(g("\u{E74E}"), "Export memories and settings\u{2026}", "Saves one encrypted file to move to another PC", Kind::Run(Run::Export)),
            row(g("\u{E8E5}"), "Import memories and settings\u{2026}", "Adds the memories to yours and uses its settings", Kind::Run(Run::Import)),
            hint("The file holds your settings, your saved facts and Claude's own memory. Sign-ins and API keys aren't included, so sign in and add keys again on the new PC. ChatGPT's own memory stays in that PC's .codex folder. Importing keeps this PC's window positions."),
        ],
    }
}

/// The Sync row's line on the Memory and data page.
fn sync_line() -> String {
    let i = super::super::gsync::info();
    if !i.signed_in { return "Off. Keep memories in your Google Drive, on every PC".into(); }
    format!("On, {}", if i.email.is_empty() { sync_state(&i) } else { i.email.clone() })
}

/// "Synced 3 min ago", "Syncing…", or the last problem.
fn sync_state(i: &super::super::gsync::Info) -> String {
    if i.busy { return "Syncing\u{2026}".into(); }
    if !i.error.is_empty() { return i.error.clone(); }
    if i.last == 0 { return "Not synced yet".into(); }
    let ago = (crate::core::usage::now() - i.last).max(0);
    match ago {
        0..=59 => "Synced just now".into(),
        60..=3599 => format!("Synced {} min ago", ago / 60),
        3600..=86399 => format!("Synced {} h ago", ago / 3600),
        _ => format!("Synced {} days ago", ago / 86400),
    }
}

/// Every setting with a name, for the home search: (page, position among that page's selectable rows, title, where).
pub(super) fn index(st: &St) -> Vec<(Page, usize, String, String)> {
    let mut out = vec![];
    for p in [Page::Local, Page::Login("codex"), Page::Login("claude"), Page::Login("gemini"), Page::Login("meta"), Page::Api, Page::Startup, Page::Appearance, Page::Keys, Page::Memory, Page::ChatMem, Page::Sync, Page::Data, Page::Files, Page::Backup] {
        let rows = rows_for(p, st, "");
        for (i, r) in rows.iter().filter(|r| r.kind.selectable()).enumerate() {
            out.push((p, i, r.title.clone(), page_title(p).to_string()));
        }
    }
    out
}

pub(super) fn build_rows(st: &St) -> Vec<Row> {
    if st.page == Page::Home && !st.query.trim().is_empty() {
        let q = st.query.to_lowercase();
        let mut v: Vec<Row> = rows_for(Page::Home, st, "").into_iter().filter(|r| format!("{} {}", r.title, r.sub).to_lowercase().split_whitespace().count() > 0 && q.split_whitespace().all(|t| format!("{} {}", r.title, r.sub).to_lowercase().contains(t))).collect();
        for (p, i, title, whr) in index(st) {
            if q.split_whitespace().all(|t| format!("{title} {whr}").to_lowercase().contains(t)) && !v.iter().any(|r| r.title == title && r.sub == whr) {
                v.push(row(Icon::G("\u{E713}"), &title, &whr, Kind::Jump(p, i)));
            }
        }
        // A row whose own name holds the whole search comes first ("chat memory" before "Speed and memory use").
        let whole = q.split_whitespace().collect::<Vec<_>>().join(" ");
        v.sort_by_key(|r| !r.title.to_lowercase().contains(&whole));
        if v.is_empty() { v.push(row(Icon::G(""), "", "No matching settings", Kind::Hint)); }
        return v;
    }
    rows_for(st.page, st, &st.query)
}

pub(super) fn first_selectable(rows: &[Row]) -> usize { rows.iter().position(|r| r.kind.selectable()).unwrap_or(0) }

pub(super) fn rebuild(st: &mut St) {
    st.rows = build_rows(st);
    if st.cursor >= st.rows.len() || !st.rows[st.cursor].kind.selectable() { st.cursor = first_selectable(&st.rows); }
}

pub(super) fn goto(st: &mut St, page: Page, sel_idx: usize) {
    close_picker(true);
    let from = st.page;
    st.page = page;
    st.query.clear();
    st.sel_all = false;
    st.edit = None;
    st.capture = None;
    st.scroll = 0;
    st.status.clear();
    // Coming back from the models list keeps whatever was typed and not yet saved.
    if page == Page::Api && !matches!(from, Page::Models(_)) { api_load(st); }
    // The Accounts page shows who is signed in: check again each time it opens (WM_SIGNINS redraws it).
    // The GPU list comes from the engine (a second or two), so it's fetched in the background the first time.
    if matches!(page, Page::Local | Page::LocalModel) {
        let h = app().settings as usize;
        std::thread::spawn(move || { if crate::windows::local::scan_devices() { unsafe { PostMessageW(h as HWND, WM_REBUILD, 0, 0); } } });
    }
    if page == Page::Subs { let a = app(); crate::windows::signin::refresh(&[a.settings as isize, a.hwnd as isize], true); }
    st.clear_armed = false;
    st.wipe_armed = None;
    st.engine_armed = false;
    st.plan.clear();
    st.mem = if matches!(page, Page::ChatMem | Page::ManageMem | Page::Tidy | Page::ImpExp | Page::Limits | Page::Data | Page::Files) { memory_store::load(&app::mem_dir()) } else { Vec::new() };
    st.rows = build_rows(st);
    st.cursor = st.rows.iter().enumerate().filter(|(_, r)| r.kind.selectable()).nth(sel_idx).map_or(first_selectable(&st.rows), |(i, _)| i);
}
