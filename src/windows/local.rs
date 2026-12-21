//! The built-in local engine (see core::local): downloads llama.cpp's `llama-server` once, after asking, and runs it
//! hidden with the chosen GGUF model. It lives in a job object, so it ends with LitePilot; picking another model
//! restarts it with that one.
pub mod backend;
use super::util::{data_dir, hidden, job_for, w};
use crate::core::local::{self as l, Gguf};
use std::path::PathBuf;
use std::sync::Mutex;

struct Running { model: String, opts: l::Opts, child: std::process::Child, job: windows_sys::Win32::Foundation::HANDLE }
unsafe impl Send for Running {}
static SERVER: Mutex<Option<Running>> = Mutex::new(None);
static GPU_CHECK: Mutex<Option<(u32, std::sync::mpsc::Receiver<(u64, u64)>)>> = Mutex::new(None);

// Windows reports shared allocations per process and adapter. Sample once after
// loading and ignore small staging buffers and adapters with only shared memory.
fn check_gpu_memory(pid: u32) {
    let (send, receive) = std::sync::mpsc::channel();
    *GPU_CHECK.lock().unwrap_or_else(|e| e.into_inner()) = Some((pid, receive));
    std::thread::spawn(move || {
        let mut cmd = hidden("powershell.exe");
        let script = format!(r#"Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUProcessMemory -Filter "Name LIKE 'pid_{pid}_%'" | ForEach-Object {{ "$($_.DedicatedUsage) $($_.SharedUsage)" }}"#);
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
        if let Ok((output, _)) = super::util::run_for(cmd, 10) {
            let bytes = output.lines().filter_map(|line| {
                let (dedicated, shared) = line.trim().split_once(' ')?;
                Some((dedicated.parse::<u64>().ok()?, shared.parse::<u64>().ok()?))
            }).fold((0, 0), |(d, s), (dedicated, shared)| (d + dedicated, s + shared));
            let _ = send.send(bytes);
        }
    });
}

/// Poll from the existing load timer. A pending sample keeps the timer alive.
pub fn gpu_warning(model: &str) -> Result<Option<String>, ()> {
    let mut pending = GPU_CHECK.lock().unwrap_or_else(|e| e.into_inner());
    let Some((pid, receiver)) = pending.as_ref() else { return Ok(None) };
    let (dedicated, bytes) = match receiver.try_recv() {
        Err(std::sync::mpsc::TryRecvError::Empty) => return Err(()),
        Err(_) => (0, 0),
        Ok(bytes) => bytes,
    };
    let pid = *pid;
    *pending = None;
    drop(pending);
    if bytes < 512 * 1024 * 1024 { return Ok(None); }
    let Ok(server) = SERVER.try_lock() else { return Ok(None) };
    if !server.as_ref().is_some_and(|r| r.child.id() == pid && r.model == model) { return Ok(None); }
    Ok(Some(format!("GPU memory: {:.1} GiB dedicated, {:.1} GiB shared. Shared memory may slow replies. Try Auto GPU layers or free some VRAM.", dedicated as f64 / 1073741824.0, bytes as f64 / 1073741824.0)))
}
/// The model loading now and how far along (0 to 99), for the bar in the model chip.
static LOADING: Mutex<Option<(String, u8)>> = Mutex::new(None);

/// How far the model `id` has loaded (0 to 99), while it is loading.
pub fn loading(id: &str) -> Option<u8> { LOADING.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|l| l.0 == id).map(|l| l.1) }
pub fn any_loading() -> bool { LOADING.lock().unwrap_or_else(|e| e.into_inner()).is_some() }
fn set_loading(v: Option<(String, u8)>) { *LOADING.lock().unwrap_or_else(|e| e.into_inner()) = v; }

/// All the model's bytes: a split model ("x-00001-of-00003.gguf") counts every part.
fn model_bytes(p: &std::path::Path) -> u64 {
    let size = |q: &std::path::Path| std::fs::metadata(q).map_or(0, |m| m.len());
    let name = p.file_name().and_then(|f| f.to_str()).unwrap_or("");
    let Some(i) = name.find("-00001-of-") else { return size(p) };
    let (head, tail) = (&name[..i], &name[i + 10..]);
    let dir = p.parent().unwrap_or(std::path::Path::new("."));
    std::fs::read_dir(dir).map(|d| d.flatten().filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with(head) && n.ends_with(tail) && n.len() == name.len())).map(|e| size(&e.path())).sum()).unwrap_or(0)
}

/// The engine's memory in use. The model file is mapped into it as it loads, so this climbs to about the
/// model's size by the time it is ready: a real measure of progress, not a guess.
fn working_set(child: &std::process::Child) -> u64 {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    unsafe {
        let mut c: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        if K32GetProcessMemoryInfo(child.as_raw_handle() as _, &mut c, c.cb) == 0 { return 0; }
        c.WorkingSetSize as u64
    }
}

fn engine_dir() -> PathBuf { data_dir().join("engine") }
fn server_exe() -> PathBuf { engine_dir().join("llama-server.exe") }
fn log_file() -> PathBuf { engine_dir().join("server.log") }

fn home() -> PathBuf { PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()) }

/// The GGUF models on this PC.
pub fn models() -> Vec<Gguf> { l::find(&l::model_roots(&home(), &data_dir())) }

/// The vision add-on (mmproj) beside a model file, when it has one: then the model can be sent images.
fn projector(model: &std::path::Path) -> Option<PathBuf> {
    let dir = model.parent()?;
    let files: Vec<String> = std::fs::read_dir(dir).ok()?.flatten().filter_map(|e| e.file_name().to_str().map(String::from)).collect();
    l::pick_projector(model.file_name()?.to_str()?, &files).map(|f| dir.join(f))
}

/// Whether the local model `id` can see images (its folder has a vision add-on).
pub fn sees_images(id: &str) -> bool {
    l::Settings::load(&data_dir()).opts(id).vision
        && models().into_iter().find(|m| m.id == id).is_some_and(|m| has_projector(&m))
}

pub fn has_projector(model: &Gguf) -> bool { projector(&model.path).is_some() }

/// The local models that can see images, by name.
pub fn vision_models() -> Vec<String> {
    let settings = l::Settings::load(&data_dir());
    models().into_iter().filter(|m| settings.opts(&m.id).vision && has_projector(m)).map(|m| m.name).collect()
}

/// Ends the engine (another model was picked, or the app is closing).
fn stop(r: Running) {
    let mut r = r;
    unsafe {
        windows_sys::Win32::System::JobObjects::TerminateJobObject(r.job, 1);
        windows_sys::Win32::Foundation::CloseHandle(r.job);
    }
    let _ = r.child.wait();
}

/// Makes sure the engine is serving `model` and ready. Blocks (download, model load): call it off the window thread.
/// `phase` shows progress in the reply bubble.
pub fn ensure(model: &str, phase: &dyn Fn(&str)) -> Result<(), String> {
    ensure_with_update(model, phase, true)
}

fn ensure_with_update(model: &str, phase: &dyn Fn(&str), offer_update: bool) -> Result<(), String> {
    let mut opts = l::Settings::load(&data_dir()).opts(model);
    opts.reasoning.clear(); // sent with each request, so changing it needs no reload
    let mut g = SERVER.lock().unwrap_or_else(|e| e.into_inner());
    // Already serving this model with these options: nothing to do. Changed options restart it.
    if let Some(r) = g.as_mut() {
        if r.model == model && r.opts == opts && matches!(r.child.try_wait(), Ok(None)) { return Ok(()); }
    }
    if let Some(r) = g.take() { stop(r); }
    let m = models().into_iter().find(|m| m.id == model)
        .ok_or_else(|| format!("The model file \u{201C}{model}\u{201D} wasn't found. Pick a model again from the list."))?;
    if !server_exe().exists() { install(phase)?; }
    let mut attempt = opts.clone();
    let mut result = launch(&m, &attempt, phase);
    if result.is_err() && opts.backend == "auto" && matches!(backend::selected(&opts), "rocm" | "cuda") {
        phase("Retrying with Vulkan");
        attempt.backend = "vulkan".into();
        result = launch(&m, &attempt, phase);
    }
    let mut r = match result {
        Err(error) if offer_update && needs_engine_update(&error) && matches!(backend::selected(&attempt), "cpu" | "vulkan") => {
            let version = engine_version();
            install(phase).map_err(|update| format!("{error}\n{update}"))?;
            if engine_version() == version {
                return Err(format!("{error}\nLitePilot's llama.cpp engine is already on the latest available Windows build."));
            }
            launch(&m, &attempt, phase)?
        }
        result => result?,
    };
    r.opts = opts.clone();
    if opts.device != "cpu" { check_gpu_memory(r.child.id()); }
    *g = Some(r);
    Ok(())
}

fn needs_engine_update(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    error.contains("unknown projector type") || error.contains("unknown model architecture")
}

fn launch(m: &Gguf, opts: &l::Opts, phase: &dyn Fn(&str)) -> Result<Running, String> {
    let model = m.id.as_str();
    let (dir, runtime) = backend::runtime(opts, phase)?;
    phase(&format!("Loading {} Â· {}", m.name, runtime.device));
    let mut run_args = backend::arguments(m, &runtime)?;
    if runtime.layers < 0 && runtime.device != "cpu" {
        let margin = backend::fit_margin(&runtime, &dir);
        run_args.extend(["--fit-target".into(), margin.to_string()]);
    }
    run_args.extend(["--parallel".into(), "1".into()]);
    if opts.vision {
        if let Some(p) = projector(&m.path) { run_args.extend(["--mmproj".into(), p.to_string_lossy().into_owned()]); }
    }
    let log = std::fs::File::create(log_file()).map_err(|e| format!("Couldn't write the engine log: {e}"))?;
    let mut c = hidden(&dir.join("llama-server.exe").to_string_lossy());
    c.current_dir(dir)
        .args(["--host", "127.0.0.1", "--port", &l::PORT.to_string(), "-m"]).arg(&m.path)
        // The model's own options (Settings > Local models), with chat templates that understand tool calls.
        .args(&run_args).args(["--alias", model])
        .stdin(std::process::Stdio::null()).stdout(log.try_clone().map_err(|e| e.to_string())?).stderr(log);
    let child = c.spawn().map_err(|e| format!("Couldn't start the local engine: {e}"))?;
    let job = job_for(&child);
    let total = model_bytes(&m.path).max(1);
    set_loading(Some((model.to_string(), 0)));
    let r = wait_ready(model, opts, child, job, total);
    set_loading(None);
    r
}

pub struct FitReport {
    pub summary: String,
    pub prefill: Option<(l::Opts, String)>,
    pub suggestion: Option<(l::Opts, String)>,
}

struct Estimate {
    summary: String,
    host_weights: u64,
    over_budget: bool,
}

/// Compare faster presets against the requested configuration using current device memory.
pub fn estimate_vram(model: &Gguf, opts: &l::Opts) -> FitReport {
    let kind = backend::selected(opts);
    let dir = backend::directory(kind);
    let estimator = dir.join("llama-fit-params.exe");
    if matches!(kind, "rocm" | "cuda") && !dir.join("llama-server.exe").exists() {
        return FitReport { summary: format!("Select Load to download the {} engine. You can estimate VRAM after installation.", kind.to_uppercase()), prefill: None, suggestion: None };
    }
    if !estimator.is_file() {
        let summary = format!("Weights on disk: {:.1} GiB. Install the llama.cpp engine to estimate VRAM.", model_bytes(&model.path) as f64 / 1024_f64.powi(3));
        return FitReport { summary, prefill: None, suggestion: None };
    }
    let mut devices_cmd = hidden(&estimator.to_string_lossy());
    devices_cmd.current_dir(&dir).arg("--list-devices");
    let free = super::util::run_for(devices_cmd, 5).ok().map_or_else(Vec::new, |(out, err)| {
        l::parse_devices(&format!("{out}\n{err}")).into_iter().filter_map(|(id, desc)| {
            let (_, free) = desc.rsplit_once(", ")?;
            Some((id, free.split_whitespace().next()?.parse::<u64>().ok()?))
        }).collect()
    });
    let vision_mib = projector(&model.path).and_then(|path| std::fs::metadata(path).ok())
        .map_or(0, |meta| meta.len().div_ceil(1024 * 1024));
    let draft_mib = if opts.dflash { backend::draft(model).and_then(|p| std::fs::metadata(p).ok()).map_or(0, |m| m.len().div_ceil(1024 * 1024)) } else { 0 };
    let margin = if running().is_some() { 1024 } else {
        backend::runtime(opts, &|_| {}).map_or(1024, |(dir, resolved)| backend::fit_margin(&resolved, &dir))
    };
    let estimate = |options: &l::Opts| {
        let (dir, resolved) = backend::runtime(options, &|_| {})?;
        estimate_configuration(model, &resolved, draft_mib + if options.vision { vision_mib } else { 0 }, &free, &dir, margin)
    };
    let baseline = estimate(opts);
    let mut summary = match &baseline { Ok(result) => result.summary.clone(), Err(error) => error.clone() };
    if baseline.as_ref().is_ok_and(|result| !result.over_budget && result.host_weights < 1024) {
        return FitReport { summary, prefill: None, suggestion: None };
    }

    let mut faster = opts.clone();
    if kind == "cpu" { faster.device = "auto".into(); faster.backend = "auto".into(); }
    faster.ctx = faster.ctx.min(4096);
    faster.layers = -1;
    if faster.flash == "off" { faster.flash = "auto".into(); }
    let mut best = baseline.ok();
    let mut prefill = None;
    let mut suggestion = None;
    let modes: &[bool] = if opts.vision && vision_mib > 0 { &[true, false] } else { std::slice::from_ref(&opts.vision) };
    for &vision in modes {
        faster.vision = vision;
        if faster == *opts { continue; }
        let Ok(result) = estimate(&faster) else { continue };
        if result.over_budget || !best.as_ref().is_none_or(|current| current.over_budget || result.host_weights.saturating_add(128) < current.host_weights) { continue; }
        if vision == opts.vision { prefill = Some((faster.clone(), result.summary.clone())); }
        suggestion = Some((faster.clone(), result.summary.clone()));
        best = Some(result);
        if best.as_ref().is_some_and(|result| result.host_weights < 1024) { break; }
    }
    if let Some((candidate, _)) = &suggestion {
        let mode = if opts.vision && !candidate.vision { " and text-only mode" } else { "" };
        summary.push_str(&format!(" Try {} context with Auto GPU layers{mode}.", l::fmt_ctx(candidate.ctx)));
    } else {
        summary.push_str(" No faster fit found. Free GPU memory or use a smaller model.");
    }
    FitReport { summary, prefill, suggestion }
}

/// Estimate weights, context, and compute buffers without loading the model.
fn estimate_configuration(model: &Gguf, opts: &l::Opts, projector_mib: u64, free: &[(String, u64)], dir: &std::path::Path, margin: u64) -> Result<Estimate, String> {
    if opts.device == "cpu" {
        return Ok(Estimate { summary: "CPU only. Generation may be slow.".into(), host_weights: model_bytes(&model.path) / (1024 * 1024), over_budget: false });
    }
    let estimator = dir.join("llama-fit-params.exe");
    let mut args = l::server_args(opts, 1);
    args.retain(|arg| arg != "--jinja");
    args.extend(["--parallel".into(), "1".into()]);
    let run = |extra: &[String]| {
        let mut cmd = hidden(&estimator.to_string_lossy());
        cmd.current_dir(dir).arg("-m").arg(&model.path).args(&args).args(extra);
        super::util::run_for(cmd, 10).map_err(|_| "VRAM estimation did not finish.".to_owned())
    };
    let fitted = if opts.layers < 0 {
        let (stdout, _) = run(&["--fit-target".into(), (margin + projector_mib).to_string()])?;
        let fitted: Vec<String> = stdout.split_whitespace().map(str::to_owned).collect();
        if fitted.is_empty() { return Err("llama.cpp could not fit this configuration to currently available VRAM.".into()); }
        fitted
    } else { Vec::new() };
    let mut print = fitted;
    print.extend(["--fit-print".into(), "on".into()]);
    let (stdout, _) = run(&print)?;
    let rows: Vec<_> = stdout.lines().filter_map(memory_estimate).collect();
    if rows.is_empty() { return Err("This engine could not estimate VRAM for the selected model.".into()); }
    let host_weights = rows.iter().find(|(name, _, _)| *name == "Host").map_or(0, |(_, weights, _)| *weights);
    let mut over_budget = false;
    let estimates = rows.into_iter().filter(|(name, _, _)| *name != "Host").enumerate().map(|(i, (device, _, mib))| {
        let mib = mib + if i == 0 { projector_mib } else { 0 };
        over_budget |= free.iter().any(|(id, available)| id == device && mib > available.saturating_sub(margin.saturating_sub(1024)));
        format!("{device} {:.1} GiB", mib as f64 / 1024.0)
    }).collect::<Vec<_>>().join(", ");
    let mut summary = if estimates.is_empty() { "No estimated GPU offload.".into() } else { format!("Estimated VRAM: {estimates}.") };
    if projector_mib > 0 { summary.push_str(" Includes add-on weights. Extra buffers may use more."); }
    if over_budget { summary.push_str(" Exceeds currently free VRAM."); }
    if host_weights >= 1024 { summary.push_str(&format!(" {:.1} GiB of weights on CPU may slow generation.", host_weights as f64 / 1024.0)); }
    Ok(Estimate { summary, host_weights, over_budget })
}

fn memory_estimate(line: &str) -> Option<(&str, u64, u64)> {
    let mut fields = line.split_whitespace();
    let device = fields.next()?;
    let weights: u64 = fields.next()?.parse().ok()?;
    let context: u64 = fields.next()?.parse().ok()?;
    let compute: u64 = fields.next()?.parse().ok()?;
    if fields.next().is_some() { return None; }
    Some((device, weights, weights + context + compute))
}

#[test]
fn separates_host_weights_from_gpu_memory() {
    assert_eq!(memory_estimate("Vulkan0 11129 305 465"), Some(("Vulkan0", 11129, 11899)));
    assert_eq!(memory_estimate("Host 721 0 70"), Some(("Host", 721, 791)));
    assert_eq!(memory_estimate("invalid engine output"), None);
}

/// Waits until the engine answers /health, keeping the loading bar up to date. A big model can take minutes.
fn wait_ready(model: &str, opts: &l::Opts, mut child: std::process::Child, job: windows_sys::Win32::Foundation::HANDLE, total: u64) -> Result<Running, String> {
    // Ready when /health says so; a big model can take minutes to load.
    let end = std::time::Instant::now() + std::time::Duration::from_secs(600);
    let health = format!("http://127.0.0.1:{}/health", l::PORT);
    loop {
        if let Ok(Some(_)) = child.try_wait() {
            stop(Running { model: model.into(), opts: opts.clone(), child, job });
            return Err(format!("The local engine stopped while loading the model. {}", last_error()));
        }
        if super::http::get_text(&health, &[]).is_ok() { break; }
        let pct = (working_set(&child).saturating_mul(100) / total).min(99) as u8;
        // Never backwards: memory can dip as parts move to the GPU.
        let shown = loading(model).unwrap_or(0).max(pct);
        set_loading(Some((model.to_string(), shown)));
        if std::time::Instant::now() > end {
            stop(Running { model: model.into(), opts: opts.clone(), child, job });
            return Err("The model took more than 10 minutes to load.".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
    Ok(Running { model: model.into(), opts: opts.clone(), child, job })
}

/// Starts loading `model` in the background right away (it was just picked), so the first message doesn't wait.
/// Any error shows when a message is sent, which tries again.
pub fn preload(model: &str) {
    if any_loading() { return; }
    let m = model.to_string();
    // Shown at once, before the engine has even started.
    set_loading(Some((m.clone(), 0)));
    std::thread::spawn(move || { let _ = ensure_with_update(&m, &|_| {}, false); set_loading(None); });
}

/// The engine log's last meaningful line (why it failed: out of memory, unknown model type...).
fn last_error() -> String {
    engine_error(&std::fs::read_to_string(log_file()).unwrap_or_default())
}

fn engine_error(log: &str) -> String {
    let errors = || log.lines().rev().filter(|line| line.contains(" E ") && !line.contains("exiting due to model loading error"));
    let line = errors().find(|line| needs_engine_update(line))
        .or_else(|| errors().find(|line| line.contains("error:")))
        .or_else(|| errors().next())
        .or_else(|| log.lines().rev().find(|l| !l.trim().is_empty()));
    line.map(|l| format!("It said: {}", l.trim().chars().take(300).collect::<String>())).unwrap_or_default()
}

#[test]
fn engine_error_identifies_unsupported_models_without_mistaking_allocation_failures() {
    let log = "0.06 E mtmd_init_from_file: error: unknown projector type: muse-glimmer-1.5\n0.07 E srv server_run_i: exiting due to model loading error";
    let error = engine_error(log);
    assert!(error.contains("muse-glimmer-1.5"));
    assert!(needs_engine_update(&error));
    assert!(needs_engine_update("unknown model architecture: example"));
    assert!(!needs_engine_update(&engine_error("0.06 E failed to allocate buffer")));
}

fn has_vulkan() -> bool {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("System32").join("vulkan-1.dll").exists()
}

/// Asks, then downloads llama.cpp's server from its GitHub releases, checks its SHA-256 and unpacks it.
fn install(phase: &dyn Fn(&str)) -> Result<(), String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    phase("Looking for the local engine");
    let json = super::http::get_text(l::RELEASES_API, &[("Accept".into(), "application/vnd.github+json".into())])?;
    let e = l::pick_engine(&json, has_vulkan()).ok_or("Couldn't find a Windows build of llama.cpp to download.")?;
    let current = engine_version();
    if current.as_deref() == Some(e.tag.as_str()) { return Ok(()); }
    let action = if current.is_some() { "Update the local engine" } else { "Download the local engine" };
    let text = format!(
        "{action} to llama.cpp {} ({} MB) from github.com/ggml-org/llama.cpp?",
        e.tag, (e.size + 999_999) / 1_000_000);
    // The live test runs unattended; the app always asks.
    let yes = cfg!(test) || unsafe { MessageBoxW(std::ptr::null_mut(), w(&text).as_ptr(), w("LitePilot: download the local engine?").as_ptr(), MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2 | MB_SETFOREGROUND) } == IDYES;
    if !yes { return Err("Engine download cancelled.".into()); }
    phase("Downloading the local engine");
    let bytes = super::http::fetch(&e.url, 400_000_000).ok_or("The engine download failed. Check your connection and try again.")?;
    use sha2::{Digest, Sha256};
    if format!("{:x}", Sha256::digest(&bytes)) != e.sha256.to_lowercase() { return Err("The engine download didn't match its checksum, so it wasn't used.".into()); }
    phase("Unpacking the local engine");
    let tmp = data_dir().join("engine-new");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let unpacked = tmp.join("unpacked");
    std::fs::create_dir(&unpacked).map_err(|e| e.to_string())?;
    let zip = tmp.join("engine.zip");
    std::fs::write(&zip, &bytes).map_err(|e| format!("Couldn't save the engine: {e}"))?;
    // Windows' own tar unpacks ZIP files.
    let mut c = hidden("tar.exe");
    c.arg("-xf").arg(&zip).arg("-C").arg(&unpacked);
    super::util::run_for(c, 120)?;
    let _ = std::fs::remove_file(&zip);
    // The files may sit in a subfolder: use the folder that holds llama-server.exe.
    let found = walk_for(&unpacked, "llama-server.exe").ok_or("The download had no llama-server.exe.")?;
    let src = found.parent().ok_or("Couldn't locate the unpacked engine folder.")?;
    std::fs::write(src.join("version.txt"), &e.tag).map_err(|e| e.to_string())?;
    let dest = engine_dir();
    let backup = data_dir().join("engine-previous");
    let had_engine = dest.exists();
    if had_engine {
        std::fs::rename(&dest, &backup).map_err(|e| format!("Couldn't move the existing engine: {e}"))?;
    }
    if let Err(e) = std::fs::rename(src, &dest) {
        if had_engine {
            std::fs::rename(&backup, &dest).map_err(|restore| format!("Couldn't install the engine: {e}. Couldn't restore it from {}: {restore}", backup.display()))?;
        }
        return Err(format!("Couldn't install the engine: {e}"));
    }
    if had_engine { let _ = std::fs::remove_dir_all(&backup); }
    let _ = std::fs::remove_dir_all(&tmp);
    *DEVICES.lock().unwrap_or_else(|e| e.into_inner()) = None;
    Ok(())
}

pub(super) fn walk_for(dir: &std::path::Path, name: &str) -> Option<PathBuf> {
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.is_dir() { if let Some(f) = walk_for(&p, name) { return Some(f); } }
        else if p.file_name().is_some_and(|f| f.eq_ignore_ascii_case(name)) { return Some(p); }
    }
    None
}

/// The model the engine is serving now, if it is running.
/// Never waits: while a model is loading (the lock is held for the whole load) this says None.
pub fn running() -> Option<String> {
    let mut g = match SERVER.try_lock() { Ok(g) => g, Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(), Err(_) => return None };
    let r = g.as_mut()?;
    matches!(r.child.try_wait(), Ok(None)).then(|| r.model.clone())
}

/// Ends the engine now and gives its memory back. True when one was running.
/// Never waits: a model still loading can't be unloaded yet (false).
pub fn unload() -> bool {
    let r = match SERVER.try_lock() { Ok(mut g) => g.take(), Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner().take(), Err(_) => None };
    r.map(stop).is_some()
}

/// The installed engine's release ("b13043"), or None before it is downloaded.
pub fn engine_version() -> Option<String> {
    server_exe().exists().then(|| std::fs::read_to_string(engine_dir().join("version.txt")).unwrap_or_else(|_| "installed".into()).trim().to_string())
}

static DEVICES: Mutex<Option<Vec<(String, String)>>> = Mutex::new(None);

/// The GPUs the engine can use, as it lists them. Empty until `scan_devices` has run (or with no engine).
pub fn devices() -> Vec<(String, String)> { DEVICES.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default() }

/// Asks the engine which GPUs it sees (a second or two), once per run of the app. Blocks: call it off the window thread.
pub fn scan_devices() -> bool {
    if DEVICES.lock().unwrap_or_else(|e| e.into_inner()).is_some() || !server_exe().exists() { return false; }
    let mut c = hidden(&server_exe().to_string_lossy());
    c.current_dir(engine_dir()).arg("--list-devices");
    let out = super::util::run_for(c, 30).map(|(o, e)| format!("{o}
{e}")).unwrap_or_default();
    *DEVICES.lock().unwrap_or_else(|e| e.into_inner()) = Some(l::parse_devices(&out));
    true
}

/// Checks for and installs an engine update from Settings, serialized with model loading.
pub fn install_now() -> Result<(), String> {
    let mut server = SERVER.try_lock().map_err(|_| "Wait for the current model to finish loading and try again.")?;
    if let Some(r) = server.take() { stop(r); }
    install(&|_| {})
}

/// Keeps the "Local models" account in step with the GGUF files on this PC: made when the first model is found,
/// its model list rewritten from what is on disk, and its model moved when that file is gone. True when the
/// settings changed and must be saved. Quick (a folder walk), so the model menu can call it each time it opens.
pub fn sync_profile(cfg: &mut crate::core::config::Config, data: &std::path::Path) -> bool {
    use crate::core::models::{self, Found};
    let found = models();
    let list: Vec<Found> = found.iter().map(|g| Found {
        id: g.id.clone(), name: g.name.clone(), format: crate::core::protocol::ApiFormat::OpenAi, base: l::BASE_URL.into(), vendor: models::vendor(&g.name, None), efforts: Some(vec![]),
    }).collect();
    let mut changed = false;
    let idx = match cfg.profiles.iter().position(|p| l::is_builtin(&p.base_url)) {
        Some(i) => i,
        None if list.is_empty() => return false,
        None => {
            cfg.profiles.push(crate::core::config::Profile { id: PROFILE_ID.into(), name: "Local models".into(), kind: "openai".into(), base_url: l::BASE_URL.into(), model: String::new(), effort: String::new(), memory: crate::core::memory::DEFAULT_MODE.into() });
            changed = true;
            cfg.profiles.len() - 1
        }
    };
    let p = &mut cfg.profiles[idx];
    if models::load(data, &p.id) != list { models::save(data, &p.id, &list); }
    if !list.iter().any(|m| m.id == p.model) {
        if let Some(m) = list.first() { p.model = m.id.clone(); changed = true; }
    }
    if l::glimmer(&p.model) {
        let effort = l::Settings::load(data).opts(&p.model).reasoning;
        if p.effort != effort { p.effort = effort; changed = true; }
    }
    changed
}

pub const PROFILE_ID: &str = "local";

/// The Local models account, when there is one.
pub fn profile(cfg: &crate::core::config::Config) -> Option<&crate::core::config::Profile> { cfg.profiles.iter().find(|p| l::is_builtin(&p.base_url)) }

#[cfg(test)]
mod live {
    /// Loads a real model in the background and prints the loading bar's values as they change.
    #[test]
    #[ignore = "loads a real local model"]
    fn progress_climbs_while_loading() {
        let m = super::models().into_iter().find(|m| m.name.to_lowercase().contains(&std::env::var("LP_LOCAL").unwrap_or_else(|_| "qwen".into()))).expect("model");
        println!("{} bytes={}", m.name, super::model_bytes(&m.path));
        super::unload();
        super::preload(&m.id);
        let (t0, mut seen) = (std::time::Instant::now(), vec![]);
        std::thread::sleep(std::time::Duration::from_millis(300));
        while super::running().as_deref() != Some(m.id.as_str()) && t0.elapsed().as_secs() < 300 {
            if let Some(p) = super::loading(&m.id) { if seen.last() != Some(&p) { seen.push(p); } }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        println!("{:?} in {:?}", seen, t0.elapsed());
        assert!(super::running().is_some() && seen.len() > 3 && seen.windows(2).all(|w| w[0] <= w[1]));
        assert!(!super::any_loading());
    }
}
