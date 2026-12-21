//! The modal prompt shown before selecting a local model. Settings are saved only on Load.
use super::util::{data_dir, message, w};
use crate::core::local::{self, Gguf, Opts};
use std::sync::mpsc::{self, Receiver};
use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const MODEL: i32 = 101;
const DEVICE: i32 = 102;
const LAYERS: i32 = 103;
const CONTEXT: i32 = 104;
const FLASH: i32 = 105;
const STATUS: i32 = 106;
const ESTIMATE: i32 = 107;
const VISION: i32 = 108;
const SPEED: i32 = 109;
const REASONING: i32 = 110;
const BACKEND: i32 = 111;
const DFLASH: i32 = 112;
const BENCHMARK: i32 = 113;
const ESTIMATE_TIMER: usize = 1;
const BENCH_TIMER: usize = 2;

struct Benchmark {
    progress: Receiver<String>,
    result: Receiver<Result<(Opts, String), String>>,
}

struct Dialog {
    model: Gguf,
    opts: Opts,
    devices: Vec<(String, String)>,
    layers: Vec<i32>,
    contexts: Vec<u32>,
    pending: Option<(Opts, Receiver<super::local::FitReport>)>,
    suggestion: Option<(Opts, String)>,
    prefill: bool,
    has_vision: bool,
    has_draft: bool,
    benchmark: Option<Benchmark>,
}

pub fn choose(owner: HWND, id: &str) -> bool {
    let Some(model) = super::local::models().into_iter().find(|m| m.id == id) else {
        message(owner, "The model file is no longer available.", MB_ICONERROR);
        return false;
    };
    let data = data_dir();
    let settings = local::Settings::load(&data);
    let mut opts = settings.opts(id);
    let has_draft = super::local::backend::draft(&model).is_some();
    opts.dflash &= has_draft;
    if opts.device == "cpu" { opts.backend = "cpu".into(); opts.device = "auto".into(); }
    let prefill = !settings.models.iter().any(|(model_id, _)| model_id == id);
    let mut devices = vec![("auto".into(), "Automatic GPU selection".into())];
    devices.extend(super::local::devices().into_iter().map(|(id, description)| {
        let name = description.split(" (").next().unwrap_or(&description).to_owned();
        (id, name)
    }));
    if opts.device != "cpu" && !devices.iter().any(|(id, _)| *id == opts.device) {
        devices.push((opts.device.clone(), opts.device.clone()));
    }
    let mut layers = local::LAYER_STEPS.to_vec();
    if !layers.contains(&opts.layers) { layers.push(opts.layers); }
    let mut contexts = local::CTX_STEPS.to_vec();
    if !contexts.contains(&opts.ctx) { contexts.push(opts.ctx); contexts.sort_unstable(); }
    let has_vision = super::local::has_projector(&model);
    let mut state = Dialog { model, opts, devices, layers, contexts, pending: None, suggestion: None, prefill, has_vision, has_draft, benchmark: None };
    let result = unsafe {
        DialogBoxParamW(GetModuleHandleW(std::ptr::null()), 201_usize as _, owner, Some(dialog_proc), &mut state as *mut Dialog as LPARAM)
    };
    if result == -1 {
        message(owner, "Couldn't open the local model load options.", MB_ICONERROR);
    }
    if result != IDOK as isize { return false; }
    if state.opts.backend == "cpu" {
        state.opts.device = "cpu".into();
        state.opts.backend = "auto".into();
        state.opts.dflash = false;
    }
    let mut settings = local::Settings::load(&data);
    settings.models.retain(|(key, _)| key != id);
    settings.models.push((id.into(), state.opts));
    if settings.save(&data) { return true; }
    message(owner, "Couldn't save the local model load options.", MB_ICONERROR);
    false
}

unsafe fn populate(h: HWND, control: i32, labels: impl IntoIterator<Item = String>, selected: usize) {
    for label in labels {
        SendDlgItemMessageW(h, control, CB_ADDSTRING, 0, w(&label).as_ptr() as LPARAM);
    }
    SendDlgItemMessageW(h, control, CB_SETCURSEL, selected, 0);
}

unsafe fn selection(h: HWND, control: i32) -> usize {
    SendDlgItemMessageW(h, control, CB_GETCURSEL, 0, 0).max(0) as usize
}

unsafe fn select_options(h: HWND, state: &Dialog) {
    let opts = &state.opts;
    let selections = [
        (BACKEND, local::BACKENDS.iter().position(|v| *v == opts.backend)),
        (DEVICE, state.devices.iter().position(|(id, _)| *id == opts.device)),
        (LAYERS, state.layers.iter().position(|n| *n == opts.layers)),
        (CONTEXT, state.contexts.iter().position(|n| *n == opts.ctx)),
        (FLASH, local::FLASH.iter().position(|v| *v == opts.flash)),
        (REASONING, local::EFFORTS.iter().position(|v| *v == opts.reasoning)),
    ];
    for (control, index) in selections {
        SendDlgItemMessageW(h, control, CB_SETCURSEL, index.unwrap_or(0), 0);
    }
    SendDlgItemMessageW(h, VISION, BM_SETCHECK, usize::from(opts.vision && state.has_vision), 0);
    SendDlgItemMessageW(h, DFLASH, BM_SETCHECK, usize::from(opts.dflash), 0);
    EnableWindow(GetDlgItem(h, DFLASH), (state.has_draft && opts.backend != "cpu").into());
    EnableWindow(GetDlgItem(h, DEVICE), (opts.backend != "cpu").into());
    EnableWindow(GetDlgItem(h, LAYERS), (opts.backend != "cpu").into());
}

unsafe fn estimate(h: HWND, state: &mut Dialog) {
    if state.pending.is_some() { return; }
    let (send, receive) = mpsc::channel();
    let model = state.model.clone();
    let opts = state.opts.clone();
    state.pending = Some((opts.clone(), receive));
    state.suggestion = None;
    EnableWindow(GetDlgItem(h, ESTIMATE), 0);
    EnableWindow(GetDlgItem(h, BENCHMARK), 0);
    EnableWindow(GetDlgItem(h, SPEED), 0);
    SetDlgItemTextW(h, STATUS, w("Estimating from the model and available GPU memory…").as_ptr());
    SetTimer(h, ESTIMATE_TIMER, 100, None);
    std::thread::spawn(move || {
        super::local::scan_devices();
        let result = super::local::estimate_vram(&model, &opts);
        let _ = send.send(result);
    });
}

unsafe extern "system" fn dialog_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(h, GWLP_USERDATA, lp);
        let state = &mut *(lp as *mut Dialog);
        let opts = &state.opts;
        let file = state.model.path.file_name().and_then(|v| v.to_str()).unwrap_or(&state.model.name);
        SetDlgItemTextW(h, MODEL, w(file).as_ptr());
        populate(h, BACKEND, ["Auto (installed engines)", "Vulkan", "AMD ROCm", "NVIDIA CUDA", "CPU only"].map(str::to_owned), 0);
        populate(h, DEVICE, state.devices.iter().map(|(_, name)| name.clone()), state.devices.iter().position(|(id, _)| *id == opts.device).unwrap_or(0));
        populate(h, LAYERS, state.layers.iter().map(|n| if *n < 0 { "Auto fit to available VRAM".into() } else { n.to_string() }), state.layers.iter().position(|n| *n == opts.layers).unwrap_or(0));
        populate(h, CONTEXT, state.contexts.iter().map(|n| local::fmt_ctx(*n)), state.contexts.iter().position(|n| *n == opts.ctx).unwrap_or(0));
        populate(h, FLASH, ["Auto", "On", "Off"].map(str::to_owned), local::FLASH.iter().position(|v| *v == opts.flash).unwrap_or(0));
        let glimmer = local::glimmer(&state.model.id);
        let efforts = if glimmer { vec!["Low", "Medium", "High", "Extra high"] } else { vec!["Model default"] };
        populate(h, REASONING, efforts.into_iter().map(str::to_owned), 0);
        EnableWindow(GetDlgItem(h, REASONING), glimmer.into());
        EnableWindow(GetDlgItem(h, VISION), state.has_vision.into());
        select_options(h, state);
        estimate(h, state);
        return 1;
    }
    let ptr = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut Dialog;
    let Some(state) = ptr.as_mut() else { return 0 };
    match msg {
        WM_COMMAND if state.benchmark.is_some() && (wp & 0xffff) as i32 != IDCANCEL => return 1,
        WM_COMMAND => match (wp & 0xffff) as i32 {
            IDOK => { EndDialog(h, IDOK as isize); }
            IDCANCEL => { EndDialog(h, IDCANCEL as isize); }
            ESTIMATE => estimate(h, state),
            BENCHMARK => {
                if state.pending.is_some() { return 1; }
                if super::app::app().streaming {
                    message(h, "Wait for the current reply to finish before benchmarking.", MB_ICONINFORMATION);
                    return 1;
                }
                let (tx, progress) = mpsc::channel();
                let (done, result) = mpsc::channel();
                let model = state.model.clone();
                let opts = state.opts.clone();
                state.benchmark = Some(Benchmark { progress, result });
                for id in [BACKEND, DEVICE, LAYERS, CONTEXT, FLASH, REASONING, VISION, DFLASH, BENCHMARK, SPEED, ESTIMATE, IDOK] {
                    EnableWindow(GetDlgItem(h, id), 0);
                }
                SetDlgItemTextW(h, STATUS, w("Comparing local engines. This can take a few minutes.").as_ptr());
                SetTimer(h, BENCH_TIMER, 200, None);
                std::thread::spawn(move || {
                    let _ = done.send(super::local::backend::benchmark(&model, &opts, &tx));
                });
            }
            REASONING if (wp >> 16) as u32 == CBN_SELCHANGE => {
                state.opts.reasoning = local::EFFORTS[selection(h, REASONING)].into();
            }
            SPEED => {
                let Some((opts, summary)) = state.suggestion.take() else { return 1 };
                let reasoning = state.opts.reasoning.clone();
                state.opts = opts;
                state.opts.reasoning = reasoning;
                select_options(h, state);
                SetDlgItemTextW(h, STATUS, w(&summary).as_ptr());
                EnableWindow(GetDlgItem(h, SPEED), 0);
            }
            control if ([VISION, DFLASH].contains(&control) && (wp >> 16) as u32 == BN_CLICKED)
                || ([BACKEND, DEVICE, LAYERS, CONTEXT, FLASH].contains(&control) && (wp >> 16) as u32 == CBN_SELCHANGE) => {
                state.prefill = false;
                state.opts.backend = local::BACKENDS[selection(h, BACKEND)].into();
                state.opts.dflash = state.opts.backend != "cpu" && SendDlgItemMessageW(h, DFLASH, BM_GETCHECK, 0, 0) != 0;
                state.opts.device = state.devices[selection(h, DEVICE)].0.clone();
                state.opts.layers = state.layers[selection(h, LAYERS)];
                state.opts.ctx = state.contexts[selection(h, CONTEXT)];
                state.opts.flash = local::FLASH[selection(h, FLASH)].into();
                if state.has_vision { state.opts.vision = SendDlgItemMessageW(h, VISION, BM_GETCHECK, 0, 0) != 0; }
                select_options(h, state);
                state.suggestion = None;
                EnableWindow(GetDlgItem(h, SPEED), 0);
                estimate(h, state);
            }
            _ => return 0,
        },
        WM_TIMER if wp == BENCH_TIMER => {
            let Some(bench) = &state.benchmark else { return 0 };
            for status in bench.progress.try_iter() { SetDlgItemTextW(h, STATUS, w(&status).as_ptr()); }
            let status = match bench.result.try_recv() {
                Ok(Ok((opts, summary))) => { state.opts = opts; summary }
                Ok(Err(error)) => error,
                Err(mpsc::TryRecvError::Empty) => return 1,
                Err(_) => "Benchmark interrupted.".into(),
            };
            state.benchmark = None;
            state.suggestion = None;
            KillTimer(h, BENCH_TIMER);
            for id in [BACKEND, CONTEXT, FLASH, ESTIMATE, BENCHMARK, IDOK] { EnableWindow(GetDlgItem(h, id), 1); }
            EnableWindow(GetDlgItem(h, REASONING), local::glimmer(&state.model.id).into());
            EnableWindow(GetDlgItem(h, VISION), state.has_vision.into());
            select_options(h, state);
            SetDlgItemTextW(h, STATUS, w(&status).as_ptr());
        }
        WM_TIMER if wp == ESTIMATE_TIMER => {
            let Some((opts, receiver)) = &state.pending else { return 0 };
            let report = match receiver.try_recv() {
                Ok(report) => Some(report),
                Err(mpsc::TryRecvError::Empty) => return 1,
                Err(mpsc::TryRecvError::Disconnected) => None,
            };
            let current = *opts == state.opts;
            for (id, description) in super::local::devices() {
                if state.devices.iter().any(|(existing, _)| *existing == id) { continue; }
                let name = description.split(" (").next().unwrap_or(&description).to_owned();
                SendDlgItemMessageW(h, DEVICE, CB_ADDSTRING, 0, w(&name).as_ptr() as LPARAM);
                state.devices.push((id, name));
            }
            state.pending = None;
            KillTimer(h, ESTIMATE_TIMER);
            EnableWindow(GetDlgItem(h, ESTIMATE), 1);
            EnableWindow(GetDlgItem(h, BENCHMARK), 1);
            if !current { estimate(h, state); return 1; }
            let Some(mut report) = report else {
                SetDlgItemTextW(h, STATUS, w("Couldn't estimate VRAM.").as_ptr());
                return 1;
            };
            if state.prefill {
                state.prefill = false;
                if let Some((opts, summary)) = report.prefill {
                    state.opts = opts;
                    select_options(h, state);
                    report.summary = format!("Speed settings prefilled. {summary}");
                    if report.suggestion.as_ref().is_some_and(|(opts, _)| *opts != state.opts) {
                        report.summary.push_str(" Use speed settings to load text only and free more VRAM.");
                    }
                }
            }
            state.suggestion = report.suggestion.filter(|(opts, _)| *opts != state.opts);
            EnableWindow(GetDlgItem(h, SPEED), state.suggestion.is_some().into());
            SetDlgItemTextW(h, STATUS, w(&report.summary).as_ptr());
        }
        WM_CLOSE => { EndDialog(h, IDCANCEL as isize); }
        _ => return 0,
    }
    1
}
