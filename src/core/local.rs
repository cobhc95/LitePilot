//! Local models run by LitePilot itself: GGUF files on this PC (LM Studio's downloads folder and others), served by
//! llama.cpp's own `llama-server`, which LitePilot downloads once from llama.cpp's GitHub releases when first needed.
//! No other app has to run. This part has no Windows calls: where files are, which download, how a model is named.
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The built-in engine's address. Only this app uses it, so a fixed, unusual port on the loopback address.
pub const PORT: u16 = 39281;
pub const BASE_URL: &str = "http://127.0.0.1:39281/v1";
/// llama.cpp's release list (its Windows builds are published as pre-releases named b1234).
pub const RELEASES_API: &str = "https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=10";
pub const DOWNLOAD_PREFIX: &str = "https://github.com/ggml-org/llama.cpp/releases/download/";

pub fn is_builtin(base: &str) -> bool { base.trim().trim_end_matches('/') == BASE_URL }

/// A file to download, with the SHA-256 GitHub reports for it.
#[derive(Debug, PartialEq)]
pub struct Engine { pub tag: String, pub url: String, pub sha256: String, pub size: u64 }

/// The newest llama.cpp release with a Windows x64 build: Vulkan (runs on any GPU's driver) when the PC has Vulkan,
/// otherwise the CPU build. Only llama.cpp's own release folder is accepted.
pub fn pick_engine(json: &str, vulkan: bool) -> Option<Engine> {
    let releases: Value = serde_json::from_str(json).ok()?;
    let want = if vulkan { "-bin-win-vulkan-x64.zip" } else { "-bin-win-cpu-x64.zip" };
    for r in releases.as_array()?.iter().filter(|r| !r["draft"].as_bool().unwrap_or(false)) {
        let Some(a) = r["assets"].as_array().and_then(|a| a.iter().find(|a| a["name"].as_str().is_some_and(|n| n.starts_with("llama-") && n.ends_with(want)))) else { continue };
        let (Some(url), Some(sha)) = (a["browser_download_url"].as_str(), a["digest"].as_str().and_then(|d| d.strip_prefix("sha256:"))) else { continue };
        if !url.starts_with(DOWNLOAD_PREFIX) { continue; }
        return Some(Engine { tag: r["tag_name"].as_str().unwrap_or("").into(), url: url.into(), sha256: sha.into(), size: a["size"].as_u64().unwrap_or(0) });
    }
    None
}

/// A model file found on disk. `id` is its path under `root`, with forward slashes (what the chat menu stores).
#[derive(Debug, PartialEq, Clone)]
pub struct Gguf { pub id: String, pub name: String, pub path: PathBuf }

/// Folders that hold GGUF models, with existing roots first to preserve saved model IDs.
pub fn model_roots(home: &Path, data: &Path) -> Vec<PathBuf> {
    let mut v = vec![data.join("models")];
    v.extend(Settings::load(data).dirs.into_iter().map(PathBuf::from));
    let lms = std::fs::read_to_string(home.join(".lmstudio").join("settings.json")).ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v["downloadsFolder"].as_str().map(PathBuf::from));
    v.push(lms.unwrap_or_else(|| home.join(".lmstudio").join("models")));
    v.push(home.join(".cache").join("lm-studio").join("models"));
    v.push(home.join(".lmstudio").join("models"));
    v.push(home.join(".cache").join("huggingface").join("hub"));
    v.push(home.join(".unsloth").join("studio").join("cache").join("huggingface").join("hub"));
    v.push(home.join(".unsloth").join("studio").join("exports"));

    let env_path = |name| std::env::var_os(name).filter(|p| !p.is_empty()).map(PathBuf::from);
    v.extend(env_path("HF_HUB_CACHE"));
    v.extend(env_path("HUGGINGFACE_HUB_CACHE"));
    v.extend(env_path("HF_HOME").map(|p| p.join("hub")));
    v.extend(env_path("XDG_CACHE_HOME").map(|p| p.join("huggingface").join("hub")));
    v.extend(env_path("LLAMA_CACHE"));
    v.extend(env_path("LOCALAPPDATA").map(|p| p.join("llama.cpp")));
    if let Some(roaming) = env_path("APPDATA") {
        let jan = roaming.join("Jan").join("data");
        v.push(jan.join("llamacpp").join("models"));
        v.push(jan.join("models"));
    }
    let mut seen = std::collections::HashSet::new();
    v.retain(|p| seen.insert(p.clone()));
    v
}

/// Every chat model under the roots: vision add-ons (mmproj) and later parts of a split model are left out, since
/// llama-server loads those parts from the first one.
pub fn find(roots: &[PathBuf]) -> Vec<Gguf> {
    let mut out: Vec<Gguf> = vec![];
    for root in roots {
        let mut stack = vec![(root.clone(), 0)];
        while let Some((dir, depth)) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() { if depth < 4 { stack.push((p, depth + 1)); } continue; }
                let Some(file) = p.file_name().and_then(|f| f.to_str()) else { continue };
                if !is_main_gguf(file) || !p.is_file() { continue; }
                let rel = p.strip_prefix(root).unwrap_or(&p).to_string_lossy().replace('\\', "/");
                if !out.iter().any(|g| g.id == rel || g.path == p) { out.push(Gguf { id: rel, name: short_name(file), path: p }); }
            }
        }
    }
    // Two files of one model (different quantizations) would share a short name: those keep the file's own name.
    let names: Vec<String> = out.iter().map(|g| g.name.clone()).collect();
    for g in out.iter_mut() {
        if names.iter().filter(|n| **n == g.name).count() > 1 {
            let file = g.path.file_name().and_then(|f| f.to_str()).unwrap_or("");
            g.name = file_stem_name(file);
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

/// A short name for a model file: "gemma-4-12B-it-QAT-Q4_0.gguf" → "Gemma 4 12B QAT". The parts that only say how
/// the file was packed (quantization, "it", "GGUF", Unsloth's "UD") are left out.
pub fn short_name(file: &str) -> String {
    let stem = file_stem_name(file);
    let keep: Vec<&str> = stem.split(['-', ' ']).filter(|t| !t.is_empty() && !packing(t)).collect();
    if keep.is_empty() { return stem; }
    let mut s = keep.join(" ");
    if let Some(c) = s.get(0..1) { s = c.to_uppercase() + &s[1..]; }
    s
}

fn packing(t: &str) -> bool {
    let l = t.to_ascii_lowercase();
    let quant = |p: &str| l.strip_prefix(p).is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()));
    matches!(l.as_str(), "it" | "instruct" | "gguf" | "ud" | "f16" | "bf16" | "f32" | "imat" | "imatrix") || quant("q") || quant("iq")
}

fn is_main_gguf(file: &str) -> bool {
    let l = file.to_ascii_lowercase();
    if !l.ends_with(".gguf") || l.contains("embed") || ["mmproj", "imatrix", "dflash-", "dspark-", "ggml-vocab-"].iter().any(|p| l.starts_with(p)) { return false; }
    // "x-00002-of-00003.gguf": only part 1 is listed.
    match split_part(&l) { Some(n) => n == 1, None => true }
}

/// The vision add-on (mmproj) for a model, from the files in its folder: one naming the model wins over a generic
/// "mmproj-F32.gguf", and a smaller precision (BF16, F16) over F32. None for a text-only model.
pub fn pick_projector(model_file: &str, files: &[String]) -> Option<String> {
    let stem = file_stem_name(model_file).to_ascii_lowercase();
    // The model's name without its packing ("qwen4-35b-a3b"), to match "mmproj-Qwen4-35B-A3B-BF16.gguf".
    let base: Vec<&str> = stem.split(['-', ' ']).filter(|t| !t.is_empty() && !packing(t)).collect();
    files.iter().filter(|f| { let l = f.to_ascii_lowercase(); l.starts_with("mmproj") && l.ends_with(".gguf") })
        .min_by_key(|f| {
            let l = f.to_ascii_lowercase();
            let words: Vec<&str> = l.trim_end_matches(".gguf").split(['-', ' ']).collect();
            let named = !base.is_empty() && base.iter().all(|b| words.contains(b));
            (!named, l.contains("f32"), l.len())
        }).cloned()
}

fn split_part(l: &str) -> Option<u32> {
    let stem = l.strip_suffix(".gguf")?;
    let (head, total) = stem.rsplit_once("-of-")?;
    let (_, part) = head.rsplit_once('-')?;
    (total.len() == 5 && part.len() == 5).then(|| part.parse().ok()).flatten()
}

/// "Qwen4-35B-A3B-UD-Q4_K_S-00001-of-00002.gguf" → "Qwen4-35B-A3B-UD-Q4_K_S".
fn file_stem_name(file: &str) -> String {
    let stem = &file[..file.len() - 5];
    match split_part(&file.to_ascii_lowercase()) {
        Some(_) => stem.rsplitn(4, '-').nth(3).unwrap_or(stem).to_string(),
        None => stem.to_string(),
    }
}

/// How one model is run. Saved per model in `local.json` beside the settings; a model not listed uses the defaults.
#[derive(Clone, Debug, PartialEq)]
pub struct Opts {
    /// "auto" (llama.cpp picks the GPUs), "cpu", or one device by its llama.cpp name ("Vulkan0").
    pub device: String,
    /// Context length in tokens.
    pub ctx: u32,
    /// Layers on the GPU: -1 is all that fit.
    pub layers: i32,
    /// Flash attention: auto | on | off.
    pub flash: String,
    /// Load a companion vision projector when one is available.
    pub vision: bool,
    pub reasoning: String,
    pub backend: String,
    pub dflash: bool,
}
impl Default for Opts { fn default() -> Self { Opts { device: "auto".into(), ctx: 16384, layers: -1, flash: "auto".into(), vision: true, reasoning: String::new(), backend: "auto".into(), dflash: false } } }

pub const BACKENDS: [&str; 5] = ["auto", "vulkan", "rocm", "cuda", "cpu"];

pub const EFFORTS: [&str; 4] = ["low", "medium", "high", "xhigh"];

pub fn glimmer(id: &str) -> bool {
    id.to_ascii_lowercase().contains("muse-glimmer")
}

impl Opts {
    pub fn for_model(id: &str) -> Self {
        if glimmer(id) {
            return Self { ctx: 4096, flash: "on".into(), vision: false, reasoning: "low".into(), ..Self::default() };
        }
        Self::default()
    }
}

pub const CTX_STEPS: [u32; 7] = [4096, 8192, 16384, 32768, 65536, 131072, 262144];
pub const LAYER_STEPS: [i32; 9] = [-1, 80, 64, 48, 32, 24, 16, 8, 0];
pub const FLASH: [&str; 3] = ["auto", "on", "off"];

/// The user's own model folders and each model's options.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings { pub dirs: Vec<String>, pub models: Vec<(String, Opts)> }

impl Settings {
    pub fn load(data: &Path) -> Settings {
        let Some(v) = std::fs::read_to_string(data.join("local.json")).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) else { return Settings::default() };
        Settings {
            dirs: v["dirs"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default(),
            models: v["models"].as_object().map(|o| o.iter().map(|(k, m)| {
                let d = Opts::for_model(k);
                let mut opts = Opts {
                device: m["device"].as_str().unwrap_or(&d.device).into(),
                ctx: m["ctx"].as_u64().map_or(d.ctx, |c| c.clamp(512, 1 << 20) as u32),
                layers: m["layers"].as_i64().map_or(d.layers, |l| l.clamp(-1, 999) as i32),
                flash: m["flash"].as_str().filter(|f| FLASH.contains(f)).unwrap_or(&d.flash).into(),
                vision: m["vision"].as_bool().unwrap_or(d.vision),
                reasoning: m["reasoning"].as_str().filter(|s| EFFORTS.contains(s)).unwrap_or(&d.reasoning).into(),
                backend: m["backend"].as_str().filter(|s| BACKENDS.contains(s)).unwrap_or("auto").into(),
                dflash: m["dflash"].as_bool().unwrap_or(false),
                };
                // Older builds saved the 64-layer Glimmer preset even when it exceeded VRAM.
                if glimmer(k) && m.get("reasoning").is_none() && opts.layers == 64 { opts.layers = -1; }
                (k.clone(), opts)
            }).collect()).unwrap_or_default(),
        }
    }
    pub fn save(&self, data: &Path) -> bool {
        let models: serde_json::Map<String, Value> = self.models.iter().map(|(k, o)| (k.clone(), serde_json::json!({
            "device": o.device, "ctx": o.ctx, "layers": o.layers, "flash": o.flash,
            "vision": o.vision, "reasoning": o.reasoning, "backend": o.backend, "dflash": o.dflash
        }))).collect();
        std::fs::write(data.join("local.json"), serde_json::to_string_pretty(&serde_json::json!({"dirs": self.dirs, "models": models})).unwrap_or_default()).is_ok()
    }
    pub fn opts(&self, id: &str) -> Opts { self.models.iter().find(|m| m.0 == id).map_or_else(|| Opts::for_model(id), |m| m.1.clone()) }
    pub fn set_opts(&mut self, id: &str, o: Opts) {
        self.models.retain(|m| m.0 != id);
        if o != Opts::for_model(id) { self.models.push((id.into(), o)); }
    }
}

/// llama-server's arguments for these options (besides the model, address and port).
pub fn server_args(o: &Opts, threads: usize) -> Vec<String> {
    let mut v: Vec<String> = vec![];
    if o.device == "cpu" { v.extend(["--device".into(), "none".into(), "-ngl".into(), "0".into()]); }
    else {
        if o.device != "auto" { v.extend(["--device".into(), o.device.clone()]); }
        if o.layers >= 0 { v.extend(["-ngl".into(), o.layers.to_string()]); }
    }
    v.extend(["-c".into(), o.ctx.to_string(), "-fa".into(), o.flash.clone(), "-t".into(), threads.to_string(), "--jinja".into()]);
    v
}

/// A GPU as `llama-server --list-devices` names it: ("Vulkan0", "NVIDIA GeForce RTX 4080 (16376 MiB, 15000 MiB free)").
pub fn parse_devices(out: &str) -> Vec<(String, String)> {
    out.lines().filter_map(|l| {
        let (name, desc) = l.trim().split_once(": ")?;
        (!name.is_empty() && !name.contains(' ') && name.chars().last()?.is_ascii_digit()).then(|| (name.to_string(), desc.trim().to_string()))
    }).collect()
}

/// "16384" → "16K", "131072" → "128K".
pub fn fmt_ctx(c: u32) -> String { if c >= 1024 && c % 1024 == 0 { format!("{}K", c / 1024) } else { c.to_string() } }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrate_old_glimmer_override_once() {
        let data = std::env::temp_dir().join(format!("lp-glimmer-{}", std::process::id()));
        std::fs::create_dir_all(&data).unwrap();
        let id = "Muse-Glimmer-1.5.gguf";
        std::fs::write(data.join("local.json"), r#"{"models":{"Muse-Glimmer-1.5.gguf":{"device":"Vulkan0","layers":64}}}"#).unwrap();
        let mut settings = Settings::load(&data);
        let mut opts = settings.opts(id);
        assert_eq!(opts.device, "Vulkan0");
        assert_eq!(opts.layers, -1);
        assert_eq!(opts.reasoning, "low");
        assert!(!opts.vision);
        assert!(!server_args(&opts, 8).iter().any(|arg| arg == "-ngl"));
        opts.layers = 64;
        opts.reasoning = "medium".into();
        settings.set_opts(id, opts.clone());
        assert!(settings.save(&data));
        assert_eq!(Settings::load(&data).opts(id), opts);
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn options_make_the_right_arguments() {
        let d = Opts::default();
        assert_eq!(server_args(&d, 8).join(" "), "-c 16384 -fa auto -t 8 --jinja");
        let cpu = Opts { device: "cpu".into(), ..Opts::default() };
        assert!(server_args(&cpu, 4).join(" ").starts_with("--device none -ngl 0"));
        let one = Opts { device: "Vulkan1".into(), layers: 24, ctx: 8192, flash: "off".into(), ..Opts::default() };
        assert_eq!(server_args(&one, 4).join(" "), "--device Vulkan1 -ngl 24 -c 8192 -fa off -t 4 --jinja");
    }

    #[test]
    fn reads_gpus_and_saves_settings() {
        let out = "ggml_vulkan: Found 1 Vulkan devices:
Available devices:
  Vulkan0: NVIDIA GeForce RTX 4080 (16376 MiB, 15000 MiB free)
";
        assert_eq!(parse_devices(out), vec![("Vulkan0".to_string(), "NVIDIA GeForce RTX 4080 (16376 MiB, 15000 MiB free)".to_string())]);
        assert_eq!(fmt_ctx(131072), "128K");
        let d = std::env::temp_dir().join(format!("lp-localset-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let mut s = Settings { dirs: vec!["D:/Models".into()], models: vec![] };
        s.set_opts("a.gguf", Opts { ctx: 8192, vision: false, ..Opts::default() });
        s.set_opts("b.gguf", Opts::default());
        assert!(s.save(&d));
        let back = Settings::load(&d);
        assert_eq!(back, s);
        assert_eq!(back.opts("a.gguf").ctx, 8192);
        assert_eq!(back.opts("zzz").ctx, 16384);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn picks_vulkan_or_cpu_from_llama_cpp_only() {
        let json = r#"[{"tag_name":"b2","draft":false,"assets":[
            {"name":"cudart-llama-bin-win-cuda-12.4-x64.zip","browser_download_url":"https://github.com/ggml-org/llama.cpp/releases/download/b2/c.zip","digest":"sha256:00"},
            {"name":"llama-b2-bin-win-cpu-x64.zip","browser_download_url":"https://github.com/ggml-org/llama.cpp/releases/download/b2/cpu.zip","digest":"sha256:aa","size":5},
            {"name":"llama-b2-bin-win-vulkan-x64.zip","browser_download_url":"https://github.com/ggml-org/llama.cpp/releases/download/b2/vk.zip","digest":"sha256:bb","size":7}]}]"#;
        assert_eq!(pick_engine(json, true).unwrap().sha256, "bb");
        assert_eq!(pick_engine(json, false).unwrap().sha256, "aa");
        let other = r#"[{"tag_name":"b2","assets":[{"name":"llama-b2-bin-win-vulkan-x64.zip","browser_download_url":"https://evil.example/vk.zip","digest":"sha256:bb"}]}]"#;
        assert!(pick_engine(other, true).is_none());
        assert!(pick_engine("nope", true).is_none());
    }

    #[test]
    fn lists_first_parts_and_skips_projectors() {
        assert!(is_main_gguf("gemma-4-12B-it-QAT-Q4_0.gguf"));
        assert!(is_main_gguf("Qwen4-35B-A3B-UD-Q4_K_S-00001-of-00002.gguf"));
        assert!(!is_main_gguf("Qwen4-35B-A3B-UD-Q4_K_S-00002-of-00002.gguf"));
        assert!(!is_main_gguf("mmproj-F32.gguf"));
        assert!(!is_main_gguf("dflash-Muse-Glimmer-Q4_K_M.gguf"));
        assert!(!is_main_gguf("imatrix_unsloth.gguf"));
        assert!(!is_main_gguf("nomic-embed-text-v1.5.Q8_0.gguf"));
        assert!(!is_main_gguf("readme.md"));
        assert_eq!(file_stem_name("Qwen4-35B-A3B-UD-Q4_K_S-00001-of-00002.gguf"), "Qwen4-35B-A3B-UD-Q4_K_S");
        assert_eq!(file_stem_name("gemma-4-12B-it-QAT-Q4_0.gguf"), "gemma-4-12B-it-QAT-Q4_0");
        assert_eq!(short_name("gemma-4-12B-it-QAT-Q4_0.gguf"), "Gemma 4 12B QAT");
        assert_eq!(short_name("Qwen4-35B-A3B-UD-Q4_K_S-00001-of-00002.gguf"), "Qwen4 35B A3B");
        assert_eq!(short_name("Bonsai-27B-Q1_0.gguf"), "Bonsai 27B");
        assert_eq!(short_name("Q4_K_M.gguf"), "Q4_K_M");
    }

    #[test]
    fn finds_models_in_nested_folders() {
        let d = std::env::temp_dir().join(format!("lp-local-{}", std::process::id()));
        let m = d.join("pub").join("Repo-GGUF");
        std::fs::create_dir_all(&m).unwrap();
        for f in ["a-Q4.gguf", "mmproj-a.gguf", "b-00001-of-00002.gguf", "b-00002-of-00002.gguf"] { std::fs::write(m.join(f), b"x").unwrap(); }
        let ids: Vec<String> = find(&[d.clone()]).into_iter().map(|g| g.id).collect();
        assert_eq!(ids, ["pub/Repo-GGUF/a-Q4.gguf", "pub/Repo-GGUF/b-00001-of-00002.gguf"]);
        // Two quantizations of one model keep their file names, so they can be told apart.
        std::fs::write(m.join("a-Q8_0.gguf"), b"x").unwrap();
        let names: Vec<String> = find(&[d.clone()]).into_iter().map(|g| g.name).collect();
        assert_eq!(names, ["a-Q4", "a-Q8_0", "B"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn discovers_gguf_in_the_default_huggingface_cache() {
        let home = std::env::temp_dir().join(format!("lp-hf-{}", std::process::id()));
        let cache = home.join(".cache").join("huggingface").join("hub");
        let snapshot = cache.join("models--unsloth--Example-GGUF").join("snapshots").join("revision").join("Q4_K_M");
        std::fs::create_dir_all(&snapshot).unwrap();
        std::fs::write(snapshot.join("Example-Q4_K_M.gguf"), b"x").unwrap();
        std::fs::write(snapshot.join("dflash-Example-Q4_K_M.gguf"), b"x").unwrap();
        let roots = model_roots(&home, &home.join("litepilot"));
        let found = find(&roots.into_iter().filter(|p| p.starts_with(&home)).collect::<Vec<_>>());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, snapshot.join("Example-Q4_K_M.gguf"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn picks_the_vision_add_on() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(pick_projector("Qwen4-35B-A3B-UD-Q4_K_S-00001-of-00002.gguf",
            &s(&["mmproj-F32.gguf", "mmproj-Qwen4-35B-A3B-BF16.gguf", "Qwen4-35B-A3B-UD-Q4_K_S-00001-of-00002.gguf"])).as_deref(), Some("mmproj-Qwen4-35B-A3B-BF16.gguf"));
        assert_eq!(pick_projector("gemma-4-12B-it-QAT-Q4_0.gguf", &s(&["gemma-4-12B-it-QAT-Q4_0.gguf", "mmproj-gemma-4-12B-it-QAT-BF16.gguf"])).as_deref(),
            Some("mmproj-gemma-4-12B-it-QAT-BF16.gguf"));
        assert_eq!(pick_projector("x-Q4.gguf", &s(&["mmproj-F32.gguf", "mmproj-F16.gguf"])).as_deref(), Some("mmproj-F16.gguf"));
        assert_eq!(pick_projector("gpt-oss-20b-MXFP4.gguf", &s(&["gpt-oss-20b-MXFP4.gguf"])), None);
    }

    #[test]
    fn builtin_url_is_recognised() {
        assert!(is_builtin("http://127.0.0.1:39281/v1/"));
        assert!(!is_builtin("http://localhost:1234/v1"));
    }
}
