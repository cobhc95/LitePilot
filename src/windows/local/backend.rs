//! Optional GPU engines live beside the base engine so each keeps its own runtime DLLs.
use super::{data_dir, devices, engine_dir, hidden, l, scan_devices, walk_for, Gguf};
use crate::windows::{http, util};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use windows_sys::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONQUESTION, MB_YESNO};

pub fn draft(model: &Gguf) -> Option<PathBuf> {
    let parent = model.path.parent()?;
    let name = model.path.file_name()?.to_str()?.to_ascii_lowercase();
    let mut candidates = Vec::new();
    for dir in [parent.to_owned(), parent.join("dflash")] {
        let Ok(files) = std::fs::read_dir(dir) else { continue };
        for file in files.flatten() {
            let lower = file.file_name().to_string_lossy().to_ascii_lowercase();
            let Some(stem) = lower.strip_prefix("dflash-").and_then(|s| s.strip_suffix(".gguf")) else { continue };
            let Some((base, quant)) = stem.rsplit_once('-') else { continue };
            if name.starts_with(&format!("{base}-")) && quant.starts_with('q') && file.path().is_file() {
                candidates.push((quant != "q4_k_m", file.path()));
            }
        }
    }
    candidates.sort();
    candidates.into_iter().next().map(|(_, path)| path)
}

pub(super) fn directory(kind: &str) -> PathBuf {
    match kind {
        "cuda" | "rocm" => data_dir().join(format!("engine-{kind}")),
        _ => engine_dir(),
    }
}

fn rocm_family(name: &str) -> Option<&'static str> {
    if name.contains("RX 90") { Some("gfx120X") }
    else if name.contains("RX 7") { Some("gfx110X") }
    else if name.contains("RX 6") { Some("gfx103X") }
    else { None }
}

pub fn automatic(opts: &l::Opts) -> &'static str {
    if opts.device == "cpu" { return "cpu"; }
    for (id, name) in devices() {
        if opts.device != "auto" && opts.device != id { continue; }
        let kind = if name.contains("NVIDIA") { "cuda" }
            else if rocm_family(&name).is_some() { "rocm" } else { continue };
        if directory(kind).join("llama-server.exe").is_file() { return kind; }
    }
    "vulkan"
}

pub fn selected(opts: &l::Opts) -> &str {
    if opts.device == "cpu" { "cpu" }
    else if opts.backend == "auto" { automatic(opts) }
    else { &opts.backend }
}

fn list(dir: &Path) -> Vec<(String, String)> {
    let mut cmd = hidden(&dir.join("llama-server.exe").to_string_lossy());
    cmd.current_dir(dir).arg("--list-devices");
    util::run_for(cmd, 20).map(|(out, err)| l::parse_devices(&format!("{out}\n{err}"))).unwrap_or_default()
}

/// Some Windows drivers report nearly the full capacity as free even when desktop
/// applications occupy several GiB. Only correct the budget for one identifiable
/// discrete GPU. Avoid assigning the usage of a different adapter to this model.
pub fn fit_margin(opts: &l::Opts, dir: &Path) -> u64 {
    if opts.device == "cpu" { return 1024; }
    let adapters = list(dir);
    let discrete: Vec<_> = adapters.iter().filter(|(_, name)| {
        name.contains("Radeon RX") || name.contains("NVIDIA")
    }).collect();
    let [(id, desc)] = discrete.as_slice() else { return 1024 };
    if opts.device != "auto" && &opts.device != id { return 1024; }
    let Some((total, available)) = desc.rsplit_once('(').and_then(|(_, s)| s.split_once(", ")) else { return 1024 };
    let mib = |s: &str| s.split_whitespace().next()?.parse::<u64>().ok();
    let (Some(capacity), Some(free)) = (mib(total), mib(available)) else { return 1024 };
    let mut cmd = hidden("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command",
        "Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUAdapterMemory | Select-Object -ExpandProperty DedicatedUsage"]);
    let Ok((out, _)) = util::run_for(cmd, 5) else { return 1024 };
    let usage: Vec<_> = out.lines().filter_map(|s| s.trim().parse::<u64>().ok())
        .map(|bytes| bytes / 1048576).filter(|mib| *mib > 512).collect();
    let [used] = usage.as_slice() else { return 1024 };
    // Preserve the engine's normal headroom when it already accounts for usage.
    free.saturating_sub(capacity.saturating_sub(*used)).saturating_add(256).max(1024)
}

fn packages(kind: &str) -> Result<Vec<l::Engine>, String> {
    let (repo, suffixes) = if kind == "rocm" {
        let family = devices().iter().find_map(|(_, name)| rocm_family(name))
            .ok_or("No supported Radeon RX 6000, 7000 or 9000 series GPU was detected.")?;
        ("lemonade-sdk/llamacpp-rocm", vec![format!("-windows-rocm-{family}-x64.zip")])
    } else {
        if !devices().iter().any(|(_, name)| name.contains("NVIDIA")) { return Err("No NVIDIA GPU was detected.".into()); }
        ("ggml-org/llama.cpp", vec!["-bin-win-cuda-12.4-x64.zip".into(), "cudart-llama-bin-win-cuda-12.4-x64.zip".into()])
    };
    let json = http::get_text(&format!("https://api.github.com/repos/{repo}/releases?per_page=5"), &[])?;
    let releases: Vec<Value> = serde_json::from_str(&json).map_err(|e| e.to_string())?;
    for release in releases {
        let Some(assets) = release["assets"].as_array() else { continue };
        let Some(tag) = release["tag_name"].as_str() else { continue };
        let found: Vec<_> = suffixes.iter().filter_map(|suffix| {
            let name = if suffix.starts_with('-') { format!("llama-{tag}{suffix}") } else { suffix.clone() };
            let asset = assets.iter().find(|a| a["name"] == name)?;
            let url = asset["browser_download_url"].as_str()?;
            if !url.starts_with(&format!("https://github.com/{repo}/releases/download/")) { return None; }
            Some(l::Engine { tag: tag.into(), url: url.into(), size: asset["size"].as_u64()?,
                sha256: asset["digest"].as_str()?.strip_prefix("sha256:")?.into() })
        }).collect();
        if found.len() == suffixes.len() { return Ok(found); }
    }
    Err(format!("No compatible {kind} build was found on GitHub. Choose Vulkan to continue."))
}

fn install(kind: &str, phase: &dyn Fn(&str)) -> Result<(), String> {
    phase("Looking for a compatible GPU engine");
    let files = packages(kind)?;
    let size = files.iter().map(|f| f.size).sum::<u64>().div_ceil(1_000_000);
    let source = if kind == "rocm" { "Lemonade SDK" } else { "ggml-org" };
    let prompt = format!("Download the {} engine from {source} on GitHub?\n\n{} · {size} MB", kind.to_uppercase(), files[0].tag);
    if util::message(std::ptr::null_mut(), &prompt, MB_YESNO | MB_ICONQUESTION) != IDYES {
        return Err("GPU engine download cancelled.".into());
    }
    let stage = data_dir().join(format!("engine-{kind}-new-{}", std::process::id()));
    std::fs::create_dir(&stage).map_err(|e| e.to_string())?;
    let result = (|| {
        let zip = stage.join("archive.zip");
        let mut dest = stage.clone();
        for (i, file) in files.iter().enumerate() {
            let bytes = http::fetch_progress(&file.url, 1_200_000_000, |done, _| {
                phase(&format!("Downloading {kind} · {} MB", done / 1_000_000));
            }).ok_or("GPU engine download failed.")?;
            if format!("{:x}", Sha256::digest(&bytes)) != file.sha256 { return Err("GPU engine checksum mismatch.".into()); }
            std::fs::write(&zip, bytes).map_err(|e| e.to_string())?;
            let mut tar = hidden("tar.exe");
            tar.arg("-xf").arg(&zip).arg("-C").arg(&dest);
            let (_, err) = util::run_for(tar, 180)?;
            if !err.trim().is_empty() { return Err(err); }
            std::fs::remove_file(&zip).map_err(|e| e.to_string())?;
            if i == 0 {
                dest = walk_for(&stage, "llama-server.exe").and_then(|p| p.parent().map(Path::to_owned))
                    .ok_or("Missing llama-server.exe.")?;
            }
        }
        if list(&dest).is_empty() { return Err(format!("The {kind} runtime found no compatible devices. Choose Vulkan.")); }
        std::fs::write(dest.join("version.txt"), &files[0].tag).map_err(|e| e.to_string())?;
        std::fs::rename(&dest, directory(kind)).map_err(|e| e.to_string())
    })();
    if stage.exists() { let _ = std::fs::remove_dir_all(stage); }
    result
}

pub fn runtime(opts: &l::Opts, phase: &dyn Fn(&str)) -> Result<(PathBuf, l::Opts), String> {
    scan_devices();
    let kind = selected(opts);
    let dir = directory(kind);
    let mut resolved = opts.clone();
    if kind == "cpu" { resolved.device = "cpu".into(); }
    if matches!(kind, "cuda" | "rocm") {
        if !dir.join("llama-server.exe").exists() { install(kind, phase)?; }
        let requested = devices().into_iter().find(|(id, _)| *id == opts.device);
        let candidates = list(&dir);
        let chosen = if opts.device == "auto" {
            candidates.iter().find(|(_, desc)| desc.contains("Radeon RX") || desc.contains("NVIDIA")).or(candidates.first())
        } else {
            candidates.iter().find(|(_, desc)| requested.as_ref().is_some_and(|(_, name)| desc.split(" (").next() == name.split(" (").next()))
        };
        if let Some((id, _)) = chosen { resolved.device = id.clone(); }
        else if opts.backend == "auto" { return Ok((engine_dir(), opts.clone())); }
        else { return Err(format!("The selected GPU is unavailable in {kind}. Choose Automatic GPU selection or Vulkan.")); }
    }
    Ok((dir, resolved))
}

pub fn arguments(model: &Gguf, opts: &l::Opts) -> Result<Vec<String>, String> {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let mut args = l::server_args(opts, threads);
    if opts.device.starts_with("ROCm") && l::glimmer(&model.id) {
        args.extend(["-ub".into(), "128".into(), "-b".into(), "256".into(), "--cache-ram".into(), "0".into()]);
    }
    if !opts.vision { args.push("--no-mmproj".into()); }
    if opts.dflash {
        let path = draft(model).ok_or("The matching DFlash draft file is missing. Turn off DFlash or restore the file.")?;
        args.extend(["-md".into(), path.to_string_lossy().into_owned(), "--spec-type".into(),
            "draft-dflash2".into(), "--spec-draft-n-max".into(), "4".into()]);
        if opts.device != "auto" && opts.device != "cpu" {
            args.extend(["--spec-draft-device".into(), opts.device.clone()]);
        }
    }
    Ok(args)
}

/// A local benchmark uses only a fixed synthetic prompt. No conversation or saved
/// settings are changed until the user accepts the selected configuration.
pub fn benchmark(model: &Gguf, opts: &l::Opts, progress: &std::sync::mpsc::Sender<String>) -> Result<(l::Opts, String), String> {
    let mut server = super::SERVER.try_lock().map_err(|_| "A model is still loading.")?;
    if let Some(current) = server.take() { super::stop(current); }
    if !super::server_exe().exists() { super::install(&|_| {})?; }
    scan_devices();
    let mut kinds = vec!["vulkan"];
    for kind in ["rocm", "cuda"] {
        if directory(kind).join("llama-server.exe").exists() || opts.backend == kind { kinds.push(kind); }
    }
    if selected(opts) == "cpu" { kinds.push("cpu"); }
    let has_draft = draft(model).is_some();
    let mut results = Vec::new();
    let mut best = None;
    let mut fastest = 0.0;
    let mut failure = String::new();
    for kind in kinds {
        for dflash in [false, true] {
            if dflash && (!has_draft || kind == "cpu") { continue; }
            let mut config = opts.clone();
            config.backend = kind.into();
            config.dflash = dflash;
            if config.device == "cpu" { config.device = "auto".into(); }
            let label = format!("{kind}{}", if dflash { "+DFlash" } else { "" });
            if progress.send(format!("Testing {label}… {}", results.join(" · "))).is_err() { return Err("Cancelled".into()); }
            let instance = match super::launch(model, &config, &|_| {}) {
                Ok(instance) => instance,
                Err(error) => { failure = error; results.push(format!("{label} unavailable")); break; }
            };
            let measured = measure(model, &config);
            super::stop(instance);
            match measured {
                Ok(rate) => {
                    results.push(format!("{label} {rate:.1}"));
                    if rate > fastest { fastest = rate; best = Some(config); }
                }
                Err(error) => { failure = error; results.push(format!("{label} failed")); }
            }
        }
    }
    let winner = best.ok_or_else(|| format!("Benchmark failed. {failure}"))?;
    Ok((winner, format!("{} tok/s. Fastest selected. Choose Load to remember it.", results.join(" · "))))
}

fn measure(model: &Gguf, opts: &l::Opts) -> Result<f64, String> {
    let mut body = serde_json::json!({
        "model":model.id, "messages":[{"role":"user","content":"Explain how a rainbow forms in simple language."}],
        "max_tokens":48, "temperature":0, "ignore_eos":true, "cache_prompt":false
    });
    if l::glimmer(&model.id) { body["chat_template_kwargs"] = serde_json::json!({"reasoning_effort":opts.reasoning}); }
    let url = format!("{}/chat/completions", l::BASE_URL);
    let mut rates = 0.0;
    for _ in 0..2 {
        let (status, text) = http::request("POST", &url, &[("Content-Type".into(),"application/json".into())], body.to_string().as_bytes())?;
        if status != 200 { return Err(format!("Local benchmark returned HTTP {status}.")); }
        let result: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let timing = &result["timings"];
        if opts.dflash && timing["draft_n"].as_u64().unwrap_or_default() == 0 {
            return Err("The engine did not report any draft tokens.".into());
        }
        let rate = timing["predicted_per_second"].as_f64().filter(|rate| *rate > 0.0).ok_or("Missing generation timing.")?;
        rates += rate;
    }
    Ok(rates / 2.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_matches_model_and_version() {
        let dir = std::env::temp_dir().join(format!("lp-draft-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let model = Gguf { name: "Muse".into(), id: "Muse-Glimmer-1.5-30B".into(), path: dir.join("Muse-Glimmer-1.5-30B-UD-Q2_K_XL.gguf") };
        std::fs::write(dir.join("dflash-Muse-Glimmer-30B-Q4_K_M.gguf"), []).unwrap();
        assert!(draft(&model).is_none());
        let file = dir.join("dflash-Muse-Glimmer-1.5-30B-Q4_K_M.gguf");
        std::fs::write(&file, []).unwrap();
        assert_eq!(draft(&model), Some(file));
        let opts = l::Opts { device: "ROCm0".into(), dflash: true, ..l::Opts::for_model(&model.id) };
        let args = arguments(&model, &opts).unwrap();
        assert!(args.windows(2).any(|pair| pair == ["--spec-type", "draft-dflash2"]));
        assert!(!args.iter().any(|arg| arg == "-ngl"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    #[ignore = "benchmarks a local Glimmer model with installed GPU engines"]
    fn benchmark_glimmer() {
        let model = super::super::models().into_iter().find(|m| m.id.contains("Muse-Glimmer-1.5-30B-UD-Q2_K_XL")).unwrap();
        let opts = l::Settings::load(&data_dir()).opts(&model.id);
        let (send, receive) = std::sync::mpsc::channel();
        let (winner, summary) = benchmark(&model, &opts, &send).unwrap();
        drop(send);
        for line in receive { println!("{line}"); }
        println!("{summary} {winner:?}");
    }
}
