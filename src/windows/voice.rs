//! Built-in dictation (see core::voice). The microphone is recorded here, in a small background thread, with
//! Windows' own audio calls: 16 kHz mono, handed over 100 ms at a time. Speech is split at pauses and each phrase is
//! written down by whisper.cpp's command-line tool while the next one is spoken: the tool starts hidden for under a
//! second per phrase and exits, so dictation holds no memory while it isn't writing. The sound itself is kept only
//! until its phrase is written. The tool and its speech model are downloaded once, after asking.
use super::util::{data_dir, hidden, w};
use crate::core::voice::{self as v, Seg, Segmenter};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};

/// The microphone's loudness just now, 0 to 100, for the mic button's ring.
static LEVEL: AtomicU8 = AtomicU8::new(0);
/// How the listening session should end: RUN keeps going, FINISH writes down what is left, CANCEL drops it.
static SESSION: Mutex<Option<Arc<AtomicU8>>> = Mutex::new(None);
const RUN: u8 = 0;
const FINISH: u8 = 1;
const CANCEL: u8 = 2;

pub fn level() -> u8 { LEVEL.load(Ordering::Relaxed) }

fn dir() -> PathBuf { data_dir().join("whisper") }
fn exe() -> PathBuf { dir().join("whisper-cli.exe") }
fn model() -> PathBuf { dir().join(v::MODEL_FILE) }
pub fn installed() -> bool { exe().exists() && model().exists() }

/// What a listening session reports, from its own thread.
pub enum Ev {
    /// A phrase, written down.
    Phrase(String),
    /// A phrase couldn't be written down.
    Failed(String),
    /// Listening ended: the speaker went quiet, pressed stop, cancelled, or 5 minutes passed. `heard` is false when
    /// nothing was said at all.
    Ended { heard: bool },
}

/// Starts listening to the default microphone. Fails at once when there is none. Each phrase is written down as the
/// speaker pauses, and listening ends by itself after 3 seconds of quiet. `on` is called from a background thread.
pub fn listen(on: impl Fn(Ev) + Send + 'static) -> Result<(), String> {
    let mut g = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_some() { return Ok(()); }
    let (tx, blocks) = std::sync::mpsc::channel();
    let (ready_tx, ready) = std::sync::mpsc::channel();
    let rec_stop = Arc::new(AtomicBool::new(false));
    let s = rec_stop.clone();
    LEVEL.store(0, Ordering::Relaxed);
    let rec = std::thread::spawn(move || record(&s, &ready_tx, &tx));
    match ready.recv() {
        Ok(Ok(())) => {}
        Ok(Err(e)) => { let _ = rec.join(); return Err(e); }
        Err(_) => return Err("The microphone couldn't be opened.".into()),
    }
    let mode = Arc::new(AtomicU8::new(RUN));
    *g = Some(mode.clone());
    drop(g);
    std::thread::spawn(move || {
        let heard = run(&mode, &blocks, &rec_stop, rec, &on);
        SESSION.lock().unwrap_or_else(|e| e.into_inner()).take();
        LEVEL.store(0, Ordering::Relaxed);
        on(Ev::Ended { heard });
    });
    Ok(())
}

/// Stops listening; what was said last is still written down.
pub fn finish() { if let Some(m) = SESSION.lock().unwrap_or_else(|e| e.into_inner()).as_ref() { m.store(FINISH, Ordering::Relaxed); } }
/// Stops listening and drops anything not yet written down.
pub fn cancel() { if let Some(m) = SESSION.lock().unwrap_or_else(|e| e.into_inner()).as_ref() { m.store(CANCEL, Ordering::Relaxed); } }

/// The session: feeds the pause detector and writes down each phrase it finds. Returns whether anything was said.
fn run(mode: &AtomicU8, blocks: &Receiver<Vec<i16>>, rec_stop: &AtomicBool, rec: std::thread::JoinHandle<()>, on: &dyn Fn(Ev)) -> bool {
    let mut seg = Segmenter::new();
    let mut w = Writer::default();
    let mut ended = false;
    while !ended {
        let m = mode.load(Ordering::Relaxed);
        if m != RUN { break; }
        match blocks.recv_timeout(std::time::Duration::from_millis(100)) {
            Ok(b) => for s in seg.push(&b) {
                match s {
                    Seg::Phrase(p) => if mode.load(Ordering::Relaxed) != CANCEL { w.write(&p, on) },
                    Seg::Done => ended = true,
                }
            },
            Err(RecvTimeoutError::Timeout) => {}
            // The recorder stopped by itself: the 5-minute limit.
            Err(RecvTimeoutError::Disconnected) => ended = true,
        }
    }
    rec_stop.store(true, Ordering::Relaxed);
    let _ = rec.join();
    if mode.load(Ordering::Relaxed) != CANCEL {
        // What was said after the last pause: the sound already waiting, then the phrase being spoken.
        for b in blocks.try_iter() {
            for s in seg.push(&b) { if let Seg::Phrase(p) = s { w.write(&p, on); } }
        }
        if let Some(p) = seg.flush() { w.write(&p, on); }
    }
    seg.heard()
}

/// Writes phrases down one after another, each with the end of the last as context, in the language of the first.
#[derive(Default)]
struct Writer { context: String, lang: Option<String> }

impl Writer {
    fn write(&mut self, samples: &[i16], on: &dyn Fn(Ev)) {
        match transcribe(samples, &self.context, self.lang.as_deref()) {
            Ok((text, lang)) => {
                if self.lang.is_none() { self.lang = lang; }
                if text.is_empty() { return; }
                self.context.push(' ');
                self.context.push_str(&text);
                let skip = self.context.chars().count().saturating_sub(200);
                self.context = self.context.chars().skip(skip).collect();
                on(Ev::Phrase(text));
            }
            Err(e) => on(Ev::Failed(e)),
        }
    }
}

/// The recording loop: four 100 ms buffers that Windows fills in turn, each handed on as it fills and given back.
fn record(stop: &AtomicBool, ready: &Sender<Result<(), String>>, out: &Sender<Vec<i16>>) {
    use windows_sys::Win32::Media::Audio::*;
    const N: usize = 4;
    const LEN: usize = v::BLOCK;
    let fmt = WAVEFORMATEX { wFormatTag: WAVE_FORMAT_PCM as u16, nChannels: 1, nSamplesPerSec: v::RATE, nAvgBytesPerSec: v::RATE * 2, nBlockAlign: 2, wBitsPerSample: 16, cbSize: 0 };
    unsafe {
        let mut h: HWAVEIN = std::ptr::null_mut();
        let r = waveInOpen(&mut h, WAVE_MAPPER, &fmt, 0, 0, CALLBACK_NULL);
        if r != 0 {
            let _ = ready.send(Err(if waveInGetNumDevs() == 0 { "No microphone was found. Plug one in, or turn it on in Windows sound settings.".into() } else { format!("The microphone couldn't be opened (error {r}). Another app may be using it.") }));
            return;
        }
        let mut bufs = vec![vec![0i16; LEN]; N];
        let mut hdrs: Box<[WAVEHDR; N]> = Box::new(std::mem::zeroed());
        let size = std::mem::size_of::<WAVEHDR>() as u32;
        for i in 0..N {
            hdrs[i].lpData = bufs[i].as_mut_ptr() as _;
            hdrs[i].dwBufferLength = (LEN * 2) as u32;
            waveInPrepareHeader(h, &mut hdrs[i], size);
            waveInAddBuffer(h, &mut hdrs[i], size);
        }
        waveInStart(h);
        let _ = ready.send(Ok(()));
        let (max, mut total, mut next) = ((v::RATE * v::MAX_SECS) as usize, 0usize, 0);
        // Takes the filled buffers in the order Windows filled them; `requeue` hands each back for more.
        let mut drain = |hdrs: &mut [WAVEHDR; N], total: &mut usize, requeue: bool| {
            for _ in 0..N {
                let hd = &mut hdrs[next];
                if std::ptr::addr_of!(hd.dwFlags).read_unaligned() & WHDR_DONE == 0 { break; }
                let n = (std::ptr::addr_of!(hd.dwBytesRecorded).read_unaligned() / 2) as usize;
                let got = &bufs[next][..n.min(LEN)];
                LEVEL.store(v::level(got), Ordering::Relaxed);
                *total += got.len();
                if !got.is_empty() { let _ = out.send(got.to_vec()); }
                if requeue {
                    hd.dwBytesRecorded = 0;
                    hd.dwFlags &= !WHDR_DONE;
                    waveInAddBuffer(h, hd, size);
                }
                next = (next + 1) % N;
            }
        };
        while !stop.load(Ordering::Relaxed) && total < max {
            drain(&mut hdrs, &mut total, true);
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        waveInStop(h);
        // Hands back every buffer, the one being filled included, marked done.
        waveInReset(h);
        drain(&mut hdrs, &mut total, false);
        for hd in hdrs.iter_mut() { waveInUnprepareHeader(h, hd, size); }
        waveInClose(h);
    }
}

/// Writes one phrase down with whisper.cpp, with what was said just before as context. `lang` is the language to
/// expect; without one whisper detects it, and says which. Blocks for about a second: call it off the window thread.
pub fn transcribe(samples: &[i16], context: &str, lang: Option<&str>) -> Result<(String, Option<String>), String> {
    if v::is_silent(samples) { return Ok((String::new(), None)); }
    if !installed() { return Err("The speech engine isn't installed.".into()); }
    let wav = dir().join(format!("rec-{}.wav", std::process::id()));
    std::fs::write(&wav, v::wav(samples)).map_err(|e| format!("Couldn't save the recording: {e}"))?;
    // Physical cores do the work; more threads than that only slow whisper down.
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).div_ceil(2).clamp(2, 8);
    let mut c = hidden(&exe().to_string_lossy());
    c.current_dir(dir()).arg("-m").arg(model()).arg("-f").arg(&wav)
        .args(["-l", lang.unwrap_or("auto"), "-nt", "-t", &threads.to_string(), "-ac", &v::audio_ctx(samples.len()).to_string()]);
    if !context.trim().is_empty() { c.arg("--prompt").arg(context.trim()); }
    let r = super::util::run_for(c, 120);
    let _ = std::fs::remove_file(&wav);
    let (out, err) = r.map_err(|e| if e == "timeout" { "Writing it down took too long.".to_string() } else { format!("The speech engine couldn't start: {e}") })?;
    let text = v::clean_output(&out);
    if text.is_empty() && err.to_lowercase().contains("error") {
        return Err(format!("The speech engine failed: {}", err.lines().rev().find(|l| l.to_lowercase().contains("error")).unwrap_or("").trim().chars().take(200).collect::<String>()));
    }
    Ok((text, v::detected_language(&err)))
}

/// Downloads the speech engine if it isn't here yet (asking first). Blocks: call it off the window thread.
pub fn ensure_installed() -> Result<(), String> { if installed() { Ok(()) } else { install(&|_| {}) } }

/// Asks, then downloads whisper.cpp's command-line tool (from its GitHub releases) and the speech model (from
/// whisper.cpp's own Hugging Face folder), checks both against their SHA-256 and keeps them in LitePilot's folder.
fn install(phase: &dyn Fn(&str)) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    phase("Looking for the speech engine");
    let need_exe = !exe().exists();
    let e = if need_exe {
        let json = super::http::get_text(v::RELEASES_API, &[("Accept".into(), "application/vnd.github+json".into())])?;
        Some(v::pick_engine(&json).ok_or("Couldn't find a Windows build of whisper.cpp to download.")?)
    } else { None };
    let mb = (e.as_ref().map_or(0, |e| e.size) + if model().exists() { 0 } else { v::MODEL_SIZE } + 999_999) / 1_000_000;
    let text = format!(
        "Dictation turns your speech into text right on this PC, with whisper.cpp (open source). LitePilot can download it and its speech model ({mb} MB in all) from github.com/ggml-org/whisper.cpp and huggingface.co/ggerganov/whisper.cpp. It only runs while it turns a recording into text, then closes, and your voice never leaves this PC.\n\nDownload it now?");
    let yes = cfg!(test) || unsafe { MessageBoxW(std::ptr::null_mut(), w(&text).as_ptr(), w("LitePilot: download the speech engine?").as_ptr(), MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2 | MB_SETFOREGROUND) } == IDYES;
    if !yes { return Err("Dictation needs the speech engine. It wasn't downloaded.".into()); }
    let _ = std::fs::create_dir_all(dir());
    if let Some(e) = e {
        phase("Downloading the speech engine");
        let bytes = super::http::fetch(&e.url, 100_000_000).ok_or("The speech engine download failed. Check your connection and try again.")?;
        if format!("{:x}", Sha256::digest(&bytes)) != e.sha256.to_lowercase() { return Err("The speech engine download didn't match its checksum, so it wasn't used.".into()); }
        let tmp = data_dir().join("whisper-new");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
        let zip = tmp.join("whisper.zip");
        std::fs::write(&zip, &bytes).map_err(|e| format!("Couldn't save the speech engine: {e}"))?;
        drop(bytes);
        let mut c = hidden("tar.exe");
        c.arg("-xf").arg(&zip).arg("-C").arg(&tmp);
        super::util::run_for(c, 120)?;
        let found = super::local::walk_for(&tmp, "whisper-cli.exe").ok_or("The download had no whisper-cli.exe.")?;
        // Only the tool and the libraries beside it are kept; the other example programs are left out.
        for f in std::fs::read_dir(found.parent().unwrap_or(&tmp)).map_err(|e| e.to_string())?.flatten() {
            let n = f.file_name().to_string_lossy().to_lowercase();
            if n == "whisper-cli.exe" || n.ends_with(".dll") { let _ = std::fs::copy(f.path(), dir().join(f.file_name())); }
        }
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = std::fs::write(dir().join("version.txt"), &e.tag);
    }
    if !model().exists() {
        phase("Downloading the speech model");
        let bytes = super::http::fetch(v::MODEL_URL, (v::MODEL_SIZE + 1_000_000) as usize).ok_or("The speech model download failed. Check your connection and try again.")?;
        if format!("{:x}", Sha256::digest(&bytes)) != v::MODEL_SHA256 { return Err("The speech model didn't match its checksum, so it wasn't used.".into()); }
        let part = model().with_extension("part");
        std::fs::write(&part, &bytes).map_err(|e| format!("Couldn't save the speech model: {e}"))?;
        std::fs::rename(&part, model()).map_err(|e| format!("Couldn't save the speech model: {e}"))?;
    }
    if !exe().exists() { return Err("The speech engine didn't install.".into()); }
    Ok(())
}

#[cfg(test)]
mod live {
    /// Downloads the engine if needed, then transcribes a spoken WAV (LP_WAV, 16 kHz mono 16-bit) and prints it.
    #[test]
    #[ignore = "downloads whisper.cpp and runs it"]
    fn transcribes_a_wav() {
        super::ensure_installed().unwrap();
        let path = std::env::var("LP_WAV").expect("LP_WAV");
        let b = std::fs::read(path).unwrap();
        let samples: Vec<i16> = b[44..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        // Fed in real time order, as the microphone would, through the same session code.
        let (tx, rx) = std::sync::mpsc::channel();
        for c in samples.chunks(crate::core::voice::BLOCK) { tx.send(c.to_vec()).unwrap(); }
        drop(tx);
        let t0 = std::time::Instant::now();
        let got = std::sync::Mutex::new(vec![]);
        let mode = std::sync::atomic::AtomicU8::new(super::RUN);
        let heard = super::run(&mode, &rx, &std::sync::atomic::AtomicBool::new(false), std::thread::spawn(|| {}), &|e| if let super::Ev::Phrase(t) = e { println!("{:?}  {t}", t0.elapsed()); got.lock().unwrap().push(t); });
        let got = got.into_inner().unwrap();
        println!("{} phrases in {:?}", got.len(), t0.elapsed());
        assert!(heard && got.len() >= 2, "{got:?}");
    }

    /// Cleans up a raw transcript with the account named by LP_PROFILE (default: the active one) and prints it.
    #[test]
    #[ignore = "calls a real model"]
    fn polishes_with_the_chat_model() {
        let data = super::data_dir();
        let cfg = crate::core::config::Config::load(&data.join("config.json"));
        let p = std::env::var("LP_PROFILE").ok().and_then(|id| cfg.profiles.iter().find(|p| p.id == id).cloned()).unwrap_or_else(|| cfg.active_profile().clone());
        let key = if p.is_login() { String::new() } else { crate::windows::secrets::get(&p.id) };
        let c = crate::windows::tidy::Ctx { model: p.model.clone(), key, data: data.clone(), mem: data, profile: p };
        let raw = std::env::var("LP_RAW").unwrap_or_else(|_| "I'm so can you tell me what the weather is going to be like tomorrow in Dubai and also remind me to call my brother at 5.".into());
        let raw = raw.as_str();
        let t0 = std::time::Instant::now();
        let reply = crate::windows::tidy::oneshot_with(&c, crate::core::voice::POLISH_SYSTEM, &crate::core::voice::polish_prompt(raw)).unwrap();
        println!("{}: {reply}\nin {:?}", c.profile.name, t0.elapsed());
        assert!(crate::core::voice::accept_polish(raw, &reply).is_some());
    }

    /// Listens to the microphone for two seconds: the session opens, runs and ends cleanly when stopped.
    #[test]
    #[ignore = "uses the microphone"]
    fn records_two_seconds() {
        let (tx, rx) = std::sync::mpsc::channel();
        super::listen(move |e| { if let super::Ev::Ended { heard } = e { let _ = tx.send(heard); } }).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(2));
        println!("level {}", super::level());
        super::finish();
        let heard = rx.recv_timeout(std::time::Duration::from_secs(10)).expect("ended");
        println!("heard {heard}");
        assert!(super::SESSION.lock().unwrap().is_none());
    }
}
