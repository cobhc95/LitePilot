//! The built-in local engine (see core::local): downloads llama.cpp's `llama-server` once, after asking, and runs it
//! hidden with the chosen GGUF model. It lives in a job object, so it ends with LitePilot; picking another model
//! restarts it with that one.
use super::util::{data_dir, hidden, job_for, w};
use crate::core::local::{self as l, Gguf};
use std::path::PathBuf;
use std::sync::Mutex;

struct Running { model: String, args: Vec<String>, child: std::process::Child, job: windows_sys::Win32::Foundation::HANDLE }
unsafe impl Send for Running {}
static SERVER: Mutex<Option<Running>> = Mutex::new(None);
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
pub fn sees_images(id: &str) -> bool { models().into_iter().find(|m| m.id == id).is_some_and(|m| projector(&m.path).is_some()) }

/// The local models that can see images, by name.
pub fn vision_models() -> Vec<String> { models().into_iter().filter(|m| projector(&m.path).is_some()).map(|m| m.name).collect() }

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
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let args = l::server_args(&l::Settings::load(&data_dir()).opts(model), threads);
    let mut g = SERVER.lock().unwrap_or_else(|e| e.into_inner());
    // Already serving this model with these options: nothing to do. Changed options restart it.
    if let Some(r) = g.as_mut() {
        if r.model == model && r.args == args && matches!(r.child.try_wait(), Ok(None)) { return Ok(()); }
    }
    if let Some(r) = g.take() { stop(r); }
    let m = models().into_iter().find(|m| m.id == model)
        .ok_or_else(|| format!("The model file \u{201C}{model}\u{201D} wasn't found. Pick a model again from the list."))?;
    if !server_exe().exists() { install(phase)?; }
    phase(&format!("Loading {}", m.name));
    // A vision model's add-on goes with it, so it can be sent images (and pasted screenshots).
    // (Kept out of `args`, which is what a running engine is compared against.)
    let mut run_args = args.clone();
    if let Some(p) = projector(&m.path) { run_args.extend(["--mmproj".into(), p.to_string_lossy().into_owned()]); }
    let log = std::fs::File::create(log_file()).map_err(|e| format!("Couldn't write the engine log: {e}"))?;
    let mut c = hidden(&server_exe().to_string_lossy());
    c.current_dir(engine_dir())
        .args(["--host", "127.0.0.1", "--port", &l::PORT.to_string(), "-m"]).arg(&m.path)
        // The model's own options (Settings > Local models), with chat templates that understand tool calls.
        .args(&run_args).args(["--alias", model])
        .stdin(std::process::Stdio::null()).stdout(log.try_clone().map_err(|e| e.to_string())?).stderr(log);
    let child = c.spawn().map_err(|e| format!("Couldn't start the local engine: {e}"))?;
    let job = job_for(&child);
    let total = model_bytes(&m.path).max(1);
    set_loading(Some((model.to_string(), 0)));
    let r = wait_ready(model, &args, child, job, total);
    set_loading(None);
    *g = Some(r?);
    Ok(())
}

/// Waits until the engine answers /health, keeping the loading bar up to date. A big model can take minutes.
fn wait_ready(model: &str, args: &[String], mut child: std::process::Child, job: windows_sys::Win32::Foundation::HANDLE, total: u64) -> Result<Running, String> {
    let args = args.to_vec();
    // Ready when /health says so; a big model can take minutes to load.
    let end = std::time::Instant::now() + std::time::Duration::from_secs(600);
    let health = format!("http://127.0.0.1:{}/health", l::PORT);
    loop {
        if let Ok(Some(_)) = child.try_wait() {
            stop(Running { model: model.into(), args: args.clone(), child, job });
            return Err(format!("The local engine stopped while loading the model. {}", last_error()));
        }
        if super::http::get_text(&health, &[]).is_ok() { break; }
        let pct = (working_set(&child).saturating_mul(100) / total).min(99) as u8;
        // Never backwards: memory can dip as parts move to the GPU.
        let shown = loading(model).unwrap_or(0).max(pct);
        set_loading(Some((model.to_string(), shown)));
        if std::time::Instant::now() > end {
            stop(Running { model: model.into(), args: args.clone(), child, job });
            return Err("The model took more than 10 minutes to load.".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
    Ok(Running { model: model.into(), args, child, job })
}

/// Starts loading `model` in the background right away (it was just picked), so the first message doesn't wait.
/// Any error shows when a message is sent, which tries again.
pub fn preload(model: &str) {
    if any_loading() || running().as_deref() == Some(model) { return; }
    let m = model.to_string();
    // Shown at once, before the engine has even started.
    set_loading(Some((m.clone(), 0)));
    std::thread::spawn(move || { let _ = ensure(&m, &|_| {}); set_loading(None); });
}

/// The engine log's last meaningful line (why it failed: out of memory, unknown model type...).
fn last_error() -> String {
    let t = std::fs::read_to_string(log_file()).unwrap_or_default();
    let line = t.lines().rev().find(|l| { let l = l.to_lowercase(); l.contains("error") || l.contains("failed") }).or_else(|| t.lines().rev().find(|l| !l.trim().is_empty()));
    line.map(|l| format!("It said: {}", l.trim().chars().take(300).collect::<String>())).unwrap_or_default()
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
    let text = format!(
        "Local models need an engine to run them. LitePilot can download llama.cpp's server (open source, {} MB, release {}) from github.com/ggml-org/llama.cpp. It is kept in LitePilot's folder and only used by LitePilot.\n\nDownload it now?",
        (e.size + 999_999) / 1_000_000, e.tag);
    // The live test runs unattended; the app always asks.
    let yes = cfg!(test) || unsafe { MessageBoxW(std::ptr::null_mut(), w(&text).as_ptr(), w("LitePilot: download the local engine?").as_ptr(), MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2 | MB_SETFOREGROUND) } == IDYES;
    if !yes { return Err("Local models need the engine. It wasn't downloaded.".into()); }
    phase("Downloading the local engine");
    let bytes = super::http::fetch(&e.url, 400_000_000).ok_or("The engine download failed. Check your connection and try again.")?;
    use sha2::{Digest, Sha256};
    if format!("{:x}", Sha256::digest(&bytes)) != e.sha256.to_lowercase() { return Err("The engine download didn't match its checksum, so it wasn't used.".into()); }
    phase("Unpacking the local engine");
    let tmp = data_dir().join("engine-new");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let zip = tmp.join("engine.zip");
    std::fs::write(&zip, &bytes).map_err(|e| format!("Couldn't save the engine: {e}"))?;
    // Windows' own tar unpacks ZIP files.
    let mut c = hidden("tar.exe");
    c.arg("-xf").arg(&zip).arg("-C").arg(&tmp);
    super::util::run_for(c, 120)?;
    let _ = std::fs::remove_file(&zip);
    // The files may sit in a subfolder: use the folder that holds llama-server.exe.
    let found = walk_for(&tmp, "llama-server.exe").ok_or("The download had no llama-server.exe.")?;
    let src = found.parent().map(PathBuf::from).unwrap_or(tmp.clone());
    let _ = std::fs::remove_dir_all(engine_dir());
    std::fs::rename(&src, engine_dir()).map_err(|e| format!("Couldn't install the engine: {e}"))?;
    let _ = std::fs::remove_dir_all(&tmp);
    let _ = std::fs::write(engine_dir().join("version.txt"), &e.tag);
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

/// Downloads the engine now (Settings button). Blocks.
pub fn install_now() -> Result<(), String> { if server_exe().exists() { Ok(()) } else { install(&|_| {}) } }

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
