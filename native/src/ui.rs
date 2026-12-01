//! Slice 1b: the "Transmitir" window. Picker (monitors + windows), 60 Hz preview of the captured
//! source and the button that runs this same exe headless (slice 1a) as a child process.
//!
//! Preview: WGC frame → BGRA copy → D3D11 video processor (scale + letterbox to PW×PH) → target:
//!   femtovg | skia : pool of D3D11 textures shared with our wgpu DX12 device (no CPU copy, as
//!                    e2e/bench/proto07), Slint redraws the whole window per frame;
//!   partial        : Slint software renderer (dirty regions only), frame read back to the CPU;
//!   swapchain      : own DXGI flip swap chain on a child HWND over the preview area; Slint only
//!                    redraws when the UI itself changes.
//! `--bench <s>`: after 3 s of warm-up, prints {"cpuCorePct", "workingSetMB", ...} and quits.
use std::io::{BufRead, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use slint::wgpu_30::wgpu;
use slint::{ComponentHandle, Model};
use windows::core::{Interface, BOOL, PCWSTR};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureSession};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HMODULE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONULL};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
use windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::capture::{self, FPS};
use crate::Args;

/// Preview size (= the preview area at 100 % scale).
const PW: u32 = 960;
const PH: u32 = 540;
const POOL: usize = 3;
const GENERIC_ALL: u32 = 0x1000_0000;
const WARMUP: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Render {
    Femtovg,
    Skia,
    Partial,
    Swapchain,
}

impl Render {
    pub fn parse(s: &str) -> Option<Render> {
        Some(match s {
            "femtovg" => Render::Femtovg,
            "skia" => Render::Skia,
            "partial" => Render::Partial,
            "swapchain" => Render::Swapchain,
            _ => return None,
        })
    }
}

slint::slint! {
    // Ticket 18: o App vem das telas medidas (ui/app.slint); a interface com este arquivo é a mesma.
    export { App, Person, AudioApp } from "ui/app.slint";
    export { SidePerson, ChatMsg } from "ui/side-panel.slint";
    export { SourceItem, AudioApp as SrcApp } from "ui/source.slint";
    export { PassTarget, MenuItem } from "ui/overlays.slint";
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Src {
    Monitor(usize),
    Window(isize),
}

impl Src {
    fn args(self) -> Vec<String> {
        match self {
            Src::Monitor(i) => vec!["--monitor".into(), i.to_string()],
            Src::Window(h) => vec!["--window".into(), h.to_string()],
        }
    }

    /// Live switch for the running child (main.rs `source` command).
    fn cmd(self) -> serde_json::Value {
        match self {
            Src::Monitor(i) => json!({"cmd": "source", "monitor": i}),
            Src::Window(h) => json!({"cmd": "source", "window": h}),
        }
    }
}

/// Apps the person switched off in "Áudio da tela inteira", by executable name (the web's
/// audioAllow, inverted): a name never seen is allowed. One name per line.
fn audio_off_path() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into())).join("stream-p2p").join("native-audio-off.txt")
}

fn load_audio_off() -> Vec<String> {
    std::fs::read_to_string(audio_off_path()).unwrap_or_default().lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()
}

fn set_allowed(off: &mut Vec<String>, name: &str, on: bool) {
    off.retain(|n| !n.eq_ignore_ascii_case(name));
    if !on {
        off.push(name.to_string());
    }
}

fn app_rows(apps: Vec<crate::sysaudio::AppAudio>, off: &[String]) -> Vec<AudioApp> {
    apps.into_iter()
        .map(|a| AudioApp {
            on: !off.iter().any(|n| n.eq_ignore_ascii_case(&a.name)),
            uses: [a.sound.then_some("som"), a.mic.then_some("microfone")].into_iter().flatten().collect::<Vec<_>>().join(" · ").into(),
            name: a.name.into(),
        })
        .collect()
}

/// Monitors ("Tela 1 (2560×1440)") then visible top-level windows with a title.
fn sources() -> Vec<(Src, String)> {
    let mut v = vec![];
    for (i, m) in capture::monitors().into_iter().enumerate() {
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = unsafe { GetMonitorInfoW(m, &mut mi) };
        let r = mi.rcMonitor;
        v.push((Src::Monitor(i), format!("Tela {} ({}×{})", i + 1, r.right - r.left, r.bottom - r.top)));
    }
    unsafe extern "system" fn push(h: HWND, list: LPARAM) -> BOOL {
        let list = &mut *(list.0 as *mut Vec<(Src, String)>);
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
        let tool = GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
        let owned = GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid());
        let mut buf = [0u16; 256];
        let n = GetWindowTextW(h, &mut buf) as usize;
        if IsWindowVisible(h).as_bool() && cloaked == 0 && !tool && !owned && n > 0 {
            list.push((Src::Window(h.0 as isize), format!("Janela: {}", String::from_utf16_lossy(&buf[..n]))));
        }
        true.into()
    }
    unsafe {
        let _ = EnumWindows(Some(push), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// Target rect of a sw×sh picture scaled to fit pw×ph, centered (letterbox / pillarbox).
pub(crate) fn letterbox(sw: u32, sh: u32, pw: u32, ph: u32) -> RECT {
    let s = (pw as f64 / sw as f64).min(ph as f64 / sh as f64);
    let (w, h) = (((sw as f64 * s).round() as i32).min(pw as i32), ((sh as f64 * s).round() as i32).min(ph as i32));
    let (l, t) = ((pw as i32 - w) / 2, (ph as i32 - h) / 2);
    RECT { left: l, top: t, right: l + w, bottom: t + h }
}

fn cpu_s() -> f64 {
    let (mut a, mut b, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u).unwrap() };
    let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e7;
    t(k) + t(u)
}

pub(crate) fn working_set_mb() -> f64 {
    let mut c = PROCESS_MEMORY_COUNTERS::default();
    unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut c, std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32).unwrap() };
    c.WorkingSetSize as f64 / 1048576.0
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    let mut f = std::pin::pin!(f);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::yield_now();
    }
}

fn tex(d11: &ID3D11Device, w: u32, h: u32, fmt: DXGI_FORMAT, bind: u32, usage: D3D11_USAGE, cpu: u32, misc: u32) -> ID3D11Texture2D {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: fmt,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: misc,
    };
    let mut t = None;
    unsafe { d11.CreateTexture2D(&desc, None, Some(&mut t)).unwrap() };
    t.unwrap()
}

/// 60 Hz cadence over a faster source (e.g. 144 Hz display ticks): a frame is taken when its
/// slot is due; slots advance by exactly 1/60 s so the average holds at 60.
struct Pace {
    next: Instant,
}

impl Pace {
    const STEP: Duration = Duration::from_nanos(1_000_000_000 / FPS as u64);
    fn take(&mut self, now: Instant) -> bool {
        if now < self.next {
            return false;
        }
        self.next = if now - self.next > Self::STEP { now + Self::STEP } else { self.next + Self::STEP };
        true
    }
}

/// GPU sync between the D3D11 writer and wgpu's D3D12 queue (pool mode), as in proto07.
struct Sync {
    f11: ID3D11Fence,
    f11_in12: ID3D12Fence,
    f12: ID3D12Fence,
    f12_in11: ID3D11Fence,
    render_done: [AtomicU64; POOL],
    /// (texture index, D3D11 fence value it is ready at), read by the render notifier.
    cur: Mutex<(usize, u64)>,
    renders: AtomicU64,
}

enum Target {
    Pool(Vec<ID3D11Texture2D>, Arc<Sync>),
    Readback(ID3D11Texture2D, ID3D11Texture2D),
    Swapchain(Option<IDXGISwapChain1>),
}

enum Msg {
    Frame,
    Source(Src, i32),
    Stop,
    Hwnd(isize),
}

struct Cap {
    pool: Direct3D11CaptureFramePool,
    _session: GraphicsCaptureSession,
    bgra: ID3D11Texture2D,
    vp: ID3D11VideoProcessor,
    venum: ID3D11VideoProcessorEnumerator,
    iv: ID3D11VideoProcessorInputView,
}

impl Drop for Cap {
    fn drop(&mut self) {
        let _ = self._session.Close();
        let _ = self.pool.Close();
    }
}

fn open(src: Src, d11: &ID3D11Device, c11: &ID3D11DeviceContext, tx: &Sender<Msg>) -> windows::core::Result<Cap> {
    let item = match src {
        Src::Monitor(i) => capture::item(Some(i), None)?,
        Src::Window(h) => capture::item(None, Some(h))?,
    };
    let size = item.Size()?;
    let (sw, sh) = (size.Width as u32, size.Height as u32);
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&capture::winrt_device(d11)?, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size)?;
    let tx = Mutex::new(tx.clone());
    pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
        let _ = tx.lock().unwrap().send(Msg::Frame);
        Ok(())
    }))?;
    let session = pool.CreateCaptureSession(&item)?;
    let _ = session.SetIsBorderRequired(false);
    let _ = session.SetIsCursorCaptureEnabled(true);
    let _ = session.SetMinUpdateInterval(windows::Foundation::TimeSpan { Duration: 10_000 }); // 1 ms; Pace caps at 60 Hz
    let vdev: ID3D11VideoDevice = d11.cast()?;
    let vctx: ID3D11VideoContext = c11.cast()?;
    let cd = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
        InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        InputFrameRate: DXGI_RATIONAL { Numerator: FPS, Denominator: 1 },
        InputWidth: sw,
        InputHeight: sh,
        OutputFrameRate: DXGI_RATIONAL { Numerator: FPS, Denominator: 1 },
        OutputWidth: PW,
        OutputHeight: PH,
        Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
    };
    let bgra = tex(d11, sw, sh, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET.0 as u32, D3D11_USAGE_DEFAULT, 0, 0);
    unsafe {
        let venum = vdev.CreateVideoProcessorEnumerator(&cd)?;
        let vp = vdev.CreateVideoProcessor(&venum, 0)?;
        let lb = letterbox(sw, sh, PW, PH);
        vctx.VideoProcessorSetOutputTargetRect(&vp, true, Some(&lb));
        let black = D3D11_VIDEO_COLOR { Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } } };
        vctx.VideoProcessorSetOutputBackgroundColor(&vp, false, &black);
        let ivd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
        };
        let mut iv = None;
        vdev.CreateVideoProcessorInputView(&bgra, &venum, &ivd, Some(&mut iv))?;
        session.StartCapture()?;
        eprintln!("prévia: {sw}x{sh} → {PW}x{PH}");
        Ok(Cap { pool, _session: session, bgra, vp, venum, iv: iv.unwrap() })
    }
}

/// Capture thread: owns the WGC session, wakes on FrameArrived, writes the preview target.
fn worker(rx: Receiver<Msg>, tx: Sender<Msg>, d11: ID3D11Device, c11: ID3D11DeviceContext, mut target: Target, app: slint::Weak<App>, frames: Arc<AtomicU64>) {
    unsafe {
        let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
    }
    let vdev: ID3D11VideoDevice = d11.cast().unwrap();
    let vctx: ID3D11VideoContext = c11.cast().unwrap();
    let c11_4: ID3D11DeviceContext4 = c11.cast().unwrap();
    let mut cap: Option<Cap> = None;
    let mut ovs: Vec<ID3D11VideoProcessorOutputView> = vec![];
    let (mut k, mut sig) = (0usize, 0u64);
    let mut pace = Pace { next: Instant::now() };
    let mut generation = 0;
    let mut shown = false; // swapchain: placeholder text hidden after the first present
    let ovd = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
    };
    let view = |t: &ID3D11Texture2D, venum: &ID3D11VideoProcessorEnumerator| unsafe {
        let mut ov = None;
        vdev.CreateVideoProcessorOutputView(t, venum, &ovd, Some(&mut ov)).map(|_| ov.unwrap())
    };
    while let Ok(m) = rx.recv() {
        match m {
            Msg::Source(src, id) => {
                generation = id;
                shown = false;
                cap = None;
                match open(src, &d11, &c11, &tx) {
                    Ok(c) => {
                        ovs = match &target {
                            Target::Pool(t, _) => t.iter().map(|t| view(t, &c.venum).unwrap()).collect(),
                            Target::Readback(t, _) => vec![view(t, &c.venum).unwrap()],
                            Target::Swapchain(_) => vec![],
                        };
                        cap = Some(c);
                    }
                    Err(e) => {
                        let msg = format!("Não deu para capturar isso ({e}). Escolha outra tela ou janela.");
                        let _ = app.upgrade_in_event_loop(move |a| a.set_status(msg.into()));
                    }
                }
            }
            Msg::Stop => {
                cap = None;
                ovs.clear();
            }
            Msg::Hwnd(h) => {
                if let Target::Swapchain(sc) = &mut target {
                    let desc = DXGI_SWAP_CHAIN_DESC1 {
                        Width: PW,
                        Height: PH,
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                        BufferCount: 2,
                        Scaling: DXGI_SCALING_STRETCH,
                        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                        ..Default::default()
                    };
                    let f: IDXGIFactory2 = unsafe { CreateDXGIFactory1().unwrap() };
                    *sc = Some(unsafe { f.CreateSwapChainForHwnd(&d11, HWND(h as _), &desc, None, None).unwrap() });
                }
            }
            Msg::Frame => {
                let Some(c) = &cap else { continue };
                let mut frame = None;
                while let Ok(f) = c.pool.TryGetNextFrame() {
                    if let Some(old) = frame.replace(f) {
                        let _ = old.Close();
                    }
                }
                let Some(f) = frame else { continue };
                // 1 ms of slack: a 144 Hz tick lands a hair before the slot
                if !pace.take(Instant::now() + Duration::from_millis(1)) {
                    let _ = f.Close();
                    continue;
                }
                unsafe {
                    let surface = f.Surface().unwrap();
                    let t: ID3D11Texture2D = surface.cast::<IDirect3DDxgiInterfaceAccess>().unwrap().GetInterface().unwrap();
                    c11.CopyResource(&c.bgra, &t);
                    let _ = surface.Close();
                    let _ = f.Close();
                    let blt = |ov: &ID3D11VideoProcessorOutputView| {
                        let streams = [D3D11_VIDEO_PROCESSOR_STREAM { Enable: true.into(), pInputSurface: std::mem::ManuallyDrop::new(Some(c.iv.clone())), ..Default::default() }];
                        let r = vctx.VideoProcessorBlt(&c.vp, ov, 0, &streams);
                        let [mut s] = streams;
                        std::mem::ManuallyDrop::drop(&mut s.pInputSurface);
                        r
                    };
                    let id = generation;
                    match &target {
                        Target::Pool(_, sy) => {
                            // reuse texture k only after D3D12 finished the last render that sampled it
                            k = (k + 1) % POOL;
                            let done = sy.render_done[k].load(Ordering::Acquire);
                            if done > 0 {
                                c11_4.Wait(&sy.f12_in11, done).unwrap();
                            }
                            let _ = blt(&ovs[k]);
                            sig += 1;
                            c11_4.Signal(&sy.f11, sig).unwrap();
                            c11_4.Flush();
                            let (sy, kk, s) = (sy.clone(), k, sig);
                            let _ = app.upgrade_in_event_loop(move |a| {
                                if a.get_preview_generation() != id { return; }
                                *sy.cur.lock().unwrap() = (kk, s);
                                a.set_local_preview(IMAGES.with(|v| v.borrow()[kk].clone()));
                                a.set_preview_ready(true);
                            });
                        }
                        Target::Readback(rgba, staging) => {
                            let _ = blt(&ovs[0]);
                            c11.CopyResource(staging, rgba);
                            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                            if c11.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut m)).is_ok() {
                                let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(PW, PH);
                                let dst = buf.make_mut_bytes();
                                let row = PW as usize * 4;
                                for y in 0..PH as usize {
                                    std::ptr::copy_nonoverlapping((m.pData as *const u8).add(y * m.RowPitch as usize), dst[y * row..].as_mut_ptr(), row);
                                }
                                c11.Unmap(staging, 0);
                                let _ = app.upgrade_in_event_loop(move |a| {
                                    if a.get_preview_generation() != id { return; }
                                    a.set_local_preview(slint::Image::from_rgba8(buf));
                                    a.set_preview_ready(true);
                                });
                            }
                        }
                        Target::Swapchain(Some(sc)) => {
                            let bb: ID3D11Texture2D = sc.GetBuffer(0).unwrap();
                            if let Ok(ov) = view(&bb, &c.venum) {
                                let _ = blt(&ov);
                            }
                            let _ = sc.Present(1, DXGI_PRESENT(0));
                            if !shown {
                                shown = true;
                                let _ = app.upgrade_in_event_loop(move |a| if a.get_preview_generation() == id { a.set_preview_ready(true); });
                            }
                        }
                        Target::Swapchain(None) => {}
                    }
                }
                frames.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

thread_local! {
    static IMAGES: std::cell::RefCell<Vec<slint::Image>> = const { std::cell::RefCell::new(Vec::new()) };
    static BLURS: std::cell::RefCell<Vec<slint::Image>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// wgpu DX12 device handed to Slint, D3D11 on the same adapter, shared pool + fences (proto07).
fn wgpu_setup(pool: bool) -> (ID3D11Device, ID3D11DeviceContext, Option<Target>) {
    let mut idesc = wgpu::InstanceDescriptor::new_without_display_handle();
    idesc.backends = wgpu::Backends::DX12;
    let instance = wgpu::Instance::new(idesc);
    let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions { power_preference: wgpu::PowerPreference::HighPerformance, ..Default::default() })).expect("sem adaptador DX12");
    let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("sp2p-ui"), memory_hints: wgpu::MemoryHints::MemoryUsage, ..Default::default() })).unwrap();
    let (dxgi_adapter, d3d12): (IDXGIAdapter, ID3D12Device) = unsafe {
        let a = adapter.as_hal::<wgpu::hal::api::Dx12>().unwrap();
        let d = device.as_hal::<wgpu::hal::api::Dx12>().unwrap();
        (a.as_raw().cast().unwrap(), d.raw_device().clone())
    };
    let (mut d11, mut c11) = (None, None);
    unsafe {
        D3D11CreateDevice(&dxgi_adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut d11), None, Some(&mut c11)).unwrap();
    }
    let (d11, c11): (ID3D11Device, ID3D11DeviceContext) = (d11.unwrap(), c11.unwrap());
    unsafe {
        let _ = d11.cast::<ID3D11Multithread>().unwrap().SetMultithreadProtected(true);
    }
    slint::BackendSelector::new()
        .require_wgpu_30(slint::wgpu_30::WGPUConfiguration::Manual { instance, adapter, device: device.clone(), queue: queue.clone() })
        // Skia by default (ticket 08: ~16% vs ~60% CPU core with the preview at 30+ fps; text closer to Chrome).
        .renderer_name(if std::env::var_os("SP2P_FEMTOVG").is_some() { "femtovg-wgpu" } else { "skia-wgpu" }.into())
        .select()
        .expect("Slint sobre wgpu");
    if !pool {
        return (d11, c11, None);
    }
    let sync = unsafe {
        let d11_5: ID3D11Device5 = d11.cast().unwrap();
        let mut f11: Option<ID3D11Fence> = None;
        d11_5.CreateFence(0, D3D11_FENCE_FLAG_SHARED, &mut f11).unwrap();
        let f11 = f11.unwrap();
        let h = f11.CreateSharedHandle(None, GENERIC_ALL, None).unwrap();
        let mut f11_in12: Option<ID3D12Fence> = None;
        d3d12.OpenSharedHandle(h, &mut f11_in12).unwrap();
        let _ = CloseHandle(h);
        let f12: ID3D12Fence = d3d12.CreateFence(0, D3D12_FENCE_FLAG_SHARED).unwrap();
        let h = d3d12.CreateSharedHandle(&f12, None, GENERIC_ALL, None).unwrap();
        let mut f12_in11: Option<ID3D11Fence> = None;
        d11_5.OpenSharedFence(h, &mut f12_in11).unwrap();
        let _ = CloseHandle(h);
        Arc::new(Sync { f11, f11_in12: f11_in12.unwrap(), f12, f12_in11: f12_in11.unwrap(), render_done: Default::default(), cur: Mutex::new((0, 0)), renders: AtomicU64::new(0) })
    };
    let mut texs = vec![];
    let mut images = vec![];
    let mut wts = vec![];
    for _ in 0..POOL {
        let misc = (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32;
        let t = tex(&d11, PW, PH, DXGI_FORMAT_R8G8B8A8_UNORM, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32, D3D11_USAGE_DEFAULT, 0, misc);
        unsafe {
            let h: HANDLE = t.cast::<IDXGIResource1>().unwrap().CreateSharedHandle(None, 0x8000_0000 | 1, None).unwrap();
            let mut r: Option<ID3D12Resource> = None;
            d3d12.OpenSharedHandle(h, &mut r).unwrap();
            let _ = CloseHandle(h);
            let size = wgpu::Extent3d { width: PW, height: PH, depth_or_array_layers: 1 };
            let hal = wgpu::hal::dx12::Device::texture_from_raw(r.unwrap(), wgpu::TextureFormat::Rgba8Unorm, wgpu::TextureDimension::D2, size, 1, 1);
            let wt = device.create_texture_from_hal::<wgpu::hal::api::Dx12>(
                hal,
                &wgpu::TextureDescriptor { label: Some("preview"), size, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Rgba8Unorm, usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT, view_formats: &[] },
                wgpu::TextureUses::UNINITIALIZED,
            );
            wts.push(wt.clone());
            images.push(slint::Image::try_from(wt).expect("textura da prévia no Slint"));
        }
        texs.push(t);
    }
    IMAGES.with(|v| *v.borrow_mut() = images);
    let blur = crate::blur::Blur::new(&device, &queue, &wts, PW, PH);
    BLURS.with(|v| *v.borrow_mut() = blur.images.clone());
    let mut blurred = 0;
    let sy = sync.clone();
    let raw = move || unsafe { queue.as_hal::<wgpu::hal::api::Dx12>().unwrap().as_raw().clone() };
    POOL_NOTIFIER.with(|n| {
        *n.borrow_mut() = Some(Box::new(move |state: &slint::RenderingState| match state {
            slint::RenderingState::BeforeRendering => {
                let (k, ready) = *sy.cur.lock().unwrap();
                if ready > 0 {
                    unsafe { raw().Wait(&sy.f11_in12, ready).unwrap() };
                    if ready != blurred {
                        blur.run(k);
                        blurred = ready;
                    }
                }
            }
            slint::RenderingState::AfterRendering => {
                let v = sy.renders.fetch_add(1, Ordering::Relaxed) + 1;
                unsafe { raw().Signal(&sy.f12, v).unwrap() };
                let (tex, _) = *sy.cur.lock().unwrap();
                sy.render_done[tex].store(v, Ordering::Release);
            }
            _ => {}
        }));
    });
    (d11, c11, Some(Target::Pool(texs, sync)))
}

type Notifier = Box<dyn FnMut(&slint::RenderingState)>;
thread_local! {
    static POOL_NOTIFIER: std::cell::RefCell<Option<Notifier>> = const { std::cell::RefCell::new(None) };
}

/// Voice state of the window to the presenter child (stdin `{"cmd":"voice",..}`, main.rs).
fn voice_cmd(c: &mut Child, a: &App) {
    let master = if a.get_voice_muted() { 0.0 } else { a.get_voice_level() };
    let i = a.get_output_index(); // 0 = "Padrão do sistema"
    let out = if i > 0 { OUTS.with(|o| o.borrow().get(i as usize - 1).cloned()).unwrap_or_default() } else { String::new() };
    let mic_dev = MIC_ID.with(|id| id.borrow().clone());
    let mic_gain = a.get_mic_gain() / 100.0;
    cmd(c, json!({"cmd": "voice", "mic": a.get_mic_on(), "deaf": a.get_deaf(), "ptt": a.get_ptt(), "pttDown": a.get_ptt_down(), "master": master, "out": out, "micDev": mic_dev, "micGain": mic_gain}));
}

/// "Silenciar mic" of the tray: same as the M key / mic button, so the child gets `{"cmd":"voice","mic"}`
/// and the server `{"type":"mic"}`. Called by the tray's `Remote::Mute` (shell.rs).
pub fn toggle_mic(a: &App) {
    a.set_mic_on(!a.get_mic_on());
    a.invoke_voice_changed();
}

/// Window state (slice 15b): "x y w h maximized" in physical pixels, in the Tauri app's folder
/// (slice 9 keeps server.txt there too). ponytail: one window, one line; add keys when there are more.
fn placement_file() -> std::path::PathBuf {
    std::env::var_os("APPDATA").map(std::path::PathBuf::from).unwrap_or_default().join("app.streamp2p.desktop").join("native-window.txt")
}

fn parse_placement(s: &str) -> Option<(i32, i32, u32, u32, bool)> {
    let v: Vec<&str> = s.split_whitespace().collect();
    let [x, y, w, h, m] = v[..] else { return None };
    let (x, y, w, h, m) = (x.parse().ok()?, y.parse().ok()?, w.parse::<u32>().ok()?, h.parse::<u32>().ok()?, m.parse::<u8>().ok()?);
    // A real window: at least 200 px, at most 16384 px (beyond any D3D11 surface / display).
    ((200..=16384).contains(&w) && (200..=16384).contains(&h)).then_some((x, y, w, h, m == 1))
}

fn restore_placement(a: &App) {
    let Some((x, y, w, h, max)) = std::fs::read_to_string(placement_file()).ok().as_deref().and_then(parse_placement) else { return };
    // A monitor that is gone would open the window off screen: keep Windows' default then.
    let on_screen = unsafe { !MonitorFromPoint(windows::Win32::Foundation::POINT { x: x + 40, y: y + 20 }, MONITOR_DEFAULTTONULL).is_invalid() };
    if on_screen {
        a.window().set_position(slint::PhysicalPosition::new(x, y));
    }
    a.window().set_size(slint::PhysicalSize::new(w, h));
    a.window().set_maximized(max);
}

fn save_placement(a: &App) {
    let win = a.window();
    if win.is_minimized() {
        return; // -32000: nothing worth restoring
    }
    let (p, z) = (win.position(), win.size());
    let path = placement_file();
    let _ = std::fs::create_dir_all(path.parent().unwrap()).and_then(|_| std::fs::write(&path, format!("{} {} {} {} {}", p.x, p.y, z.width, z.height, win.is_maximized() as u8)));
}

/// One stdin line to the presenter child (main.rs reads JSON commands).
fn cmd(c: &mut Child, v: serde_json::Value) {
    use std::io::Write;
    if let Some(i) = c.stdin.as_mut() {
        let _ = writeln!(i, "{v}");
    }
}

thread_local! {
    /// Slice 6b: chat log, volumes the user set (id → 0..2), last session snapshot + my id.
    static CHAT: std::rc::Rc<slint::VecModel<slint::SharedString>> = Default::default();
    // ponytail: the whole formatted line goes in `text`; split name/time when room::chat_line returns parts.
    static MSGS: std::rc::Rc<slint::VecModel<ChatMsg>> = Default::default();
    static VOLS: std::cell::RefCell<std::collections::HashMap<String, f32>> = Default::default();
    static SESSION: std::cell::RefCell<(serde_json::Value, String)> = Default::default();
    /// Output device ids, in the order of the "Saída" list after "Padrão do sistema".
    static OUTS: std::cell::RefCell<Vec<String>> = Default::default();
    /// Input devices ("", "Padrão") followed by voice::inputs(), and currently selected mic id.
    static MICS: std::cell::RefCell<Vec<(String, String)>> = Default::default();
    static MIC_ID: std::cell::RefCell<String> = Default::default();
}

fn set_apps(a: &App, rows: Vec<AudioApp>) {
    let src: Vec<SrcApp> = rows.iter().map(|r| SrcApp { name: r.name.clone(), usage: r.uses.clone(), on: r.on }).collect();
    a.set_src_apps(std::rc::Rc::new(slint::VecModel::from(src)).into());
    a.set_apps(std::rc::Rc::new(slint::VecModel::from(rows)).into());
}

fn render_people(a: &App) {
    let rows = SESSION.with(|s| {
        let (s, me) = &*s.borrow();
        VOLS.with(|v| crate::room::people(s, me, |id| v.borrow().get(id).copied().unwrap_or(1.0)))
    });
    // Ticket 18: the same rows feed the side panel, the pass-turn dialog and the context menu.
    let ini = |n: &str| n.split_whitespace().filter_map(|w| w.chars().next()).take(2).collect::<String>().to_uppercase();
    let side: Vec<SidePerson> = rows.iter().map(|p| SidePerson {
        name: p.name.clone(), initials: ini(&p.name).into(), live: p.live, queue: 0, role: p.role.clone(),
        volume: (p.vol * 50.0).round() as i32, mic: p.mic, actions: p.can_mute || p.can_pass || p.can_kick || p.can_ban,
    }).collect();
    let pass: Vec<&Person> = rows.iter().filter(|p| p.can_pass).collect();
    a.set_pass_targets(std::rc::Rc::new(slint::VecModel::from(pass.iter().map(|p| PassTarget { name: p.name.clone(), initials: ini(&p.name).into(), asked: false }).collect::<Vec<_>>())).into());
    a.set_pass_ids(std::rc::Rc::new(slint::VecModel::from(pass.iter().map(|p| p.id.clone()).collect::<Vec<_>>())).into());
    a.set_side_people(std::rc::Rc::new(slint::VecModel::from(side)).into());
    a.set_people(std::rc::Rc::new(slint::VecModel::from(rows)).into());
}

/// Context menu of person `i`: only the actions this user may take on them.
fn open_menu(a: &App, i: i32) {
    use slint::Model;
    let Some(p) = a.get_people().row_data(i as usize) else { return };
    let all = [(p.can_mute, "muteForAll", "Silenciar para todos", false), (p.can_pass, "passTurn", "Passar a vez", false),
        (p.can_kick, "kick", "Remover da sessão", true), (p.can_ban, "ban", "Bloquear", true)];
    let on: Vec<_> = all.iter().filter(|x| x.0).collect();
    a.set_menu_items(std::rc::Rc::new(slint::VecModel::from(on.iter().map(|x| MenuItem { label: x.2.into(), icon: Default::default(), red: x.3 }).collect::<Vec<_>>())).into());
    a.set_menu_keys(std::rc::Rc::new(slint::VecModel::from(on.iter().map(|x| slint::SharedString::from(x.1)).collect::<Vec<_>>())).into());
}

/// Redrawn per session snapshot and once a second, so an expired grant drops on its own.
fn render_turn(a: &App) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let t = SESSION.with(|s| {
        let (s, me) = &*s.borrow();
        crate::room::turn(s, me, now)
    });
    a.set_turn_label(t.label.into());
    a.set_turn_action(t.action.into());
    a.set_presenting(t.presenting);
    a.set_paused(t.paused);
    a.set_req_text(t.banner.into());
    a.set_req_id(t.next.into());
}

/// A server message the child forwarded (`Evento: {..}`, room.rs).
fn on_event(a: &App, m: serde_json::Value) {
    let in_session = a.get_screen() == "sessao";
    if let Some(t) = crate::room::conn_banner(&m, in_session) {
        a.set_conn_text(t.into());
    }
    if let Some(msg) = crate::room::rejoin_failed(&m, in_session) {
        a.set_conn_text("".into());
        a.set_live(false);
        a.set_starting(false);
        a.set_invite("".into());
        a.set_screen("home".into());
        a.set_status(msg.as_str().into());
        show_feedback(a, &msg, MB_ICONERROR);
        return;
    }
    match m["type"].as_str().unwrap_or_default() {
        "session" => {
            let s = &m["session"];
            let me = m["me"].as_str().unwrap_or_default();
            let is_owner = !me.is_empty()
                && (s["ownerId"].as_str() == Some(me)
                    || s["members"].as_array().into_iter().flatten().any(|p| p["id"] == me && p["role"] == "owner"));
            a.set_is_owner(is_owner);
            a.set_room_others(s["members"].as_array().map_or(0, |v| v.len().saturating_sub(1)) as i32);
            refresh_quota(a);
            if let Some(st) = s["settings"].as_object() {
                if let Some(v) = st.get("locked").and_then(|v| v.as_bool()) {
                    a.set_rule_locked(v);
                }
                if let Some(v) = st.get("autoApprove").and_then(|v| v.as_bool()) {
                    a.set_rule_auto_approve(v);
                }
                if let Some(v) = st.get("presenterCanPass").and_then(|v| v.as_bool()) {
                    a.set_rule_presenter_can_pass(v);
                }
            }
            SESSION.with(|ss| *ss.borrow_mut() = (s.clone(), me.into()));
            render_turn(a);
            if a.get_presenting() && a.get_starting() { a.set_starting(false); a.set_live(true); }
            return render_people(a);
        }
        "chat" => {
            CHAT.with(|c| {
                let line: slint::SharedString = crate::room::chat_line(&m, crate::room::tz_bias()).into();
                MSGS.with(|g| { g.push(ChatMsg { text: line.clone(), ..Default::default() }); if g.row_count() > 300 { g.remove(0); } });
                c.push(line);
                if c.row_count() > 300 {
                    c.remove(0); // web keeps the last 300 too
                }
            });
            return;
        }
        "forceMute" => a.set_mic_on(false), // the child already turned the mic off
        "ended" => {
            a.set_live(false);
            a.set_starting(false);
            a.set_invite("".into());
        }
        _ => {}
    }
    if let Some(t) = crate::room::status(&m) {
        a.set_status(t.as_str().into());
        // App.status is not rendered. Show server feedback even before the session opens.
        let icon = match m["type"].as_str() {
            Some("error") => MB_ICONERROR,
            Some("notice") => MB_ICONINFORMATION,
            _ => return,
        };
        show_feedback(a, &t, icon);
    }
}

fn show_feedback(a: &App, t: &str, icon: MESSAGEBOX_STYLE) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let window = a.window().window_handle();
    let parent = match window.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(w)) => Some(HWND(w.hwnd.get() as _)),
        _ => None,
    };
    let text: Vec<u16> = t.encode_utf16().chain([0]).collect();
    unsafe { MessageBoxW(parent, PCWSTR(text.as_ptr()), windows::core::w!("Stream P2P"), MB_OK | icon) };
}

/// web/stream.js PRIORITIES, in the ComboBox order; saved by name, balanced when unknown.
/// web/stream.js MODES: name and kbps per viewer.
pub(crate) const MODES: [(&str, u32); 3] = [("720p30", 4000), ("1080p60", 8000), ("1440p60", 15000)];

/// web/app.js q-quota: direct receivers from 80% of upload; warn when only one gets it direct.
fn quota_text(upload: u32, kbps: u32, others: usize) -> (String, bool) {
    if upload == 0 {
        return ("Informe o upload para calcular quantas pessoas recebem direto.".into(), false);
    }
    let quota = ((upload as u64 * 800) / kbps as u64).max(1) as usize;
    let rest = if others > quota { format!("as outras {} recebem via retransmissão (+30 ms por salto, compensado no buffer).", others - quota) } else { "todo mundo recebe direto.".into() };
    let mbps = kbps as f64 / 1000.0;
    (format!("{mbps} Mbps por pessoa. Seu upload envia direto para {quota} {}; {rest}", if quota == 1 { "pessoa" } else { "pessoas" }), quota == 1 && others > 1)
}

fn quality_args((name, kbps): (&str, u32)) -> [String; 4] {
    ["--mode".into(), name.into(), "--kbps".into(), kbps.to_string()]
}

fn refresh_quota(a: &App) {
    let up = parse_upload(&a.get_upload_input()).unwrap_or(0);
    let (t, w) = quota_text(up, MODES[a.get_quality_index().clamp(0, 2) as usize].1, a.get_room_others().max(0) as usize);
    a.set_quota_text(t.into());
    a.set_quota_warn(w);
}

const PRIORITIES: [&str; 3] = ["quality", "balanced", "fps"];
const CODECS: [&str; 5] = ["h264", "h265", "av1", "vp9", "vp8"];
const LATENCIES: [(&str, &str); 4] = [
    ("auto", "Automático (recomendado)"),
    ("80", "80 ms"),
    ("150", "150 ms"),
    ("300", "300 ms"),
];

fn next_latency(i: usize) -> usize {
    (i + 1) % LATENCIES.len()
}

fn filter_sources(all: &[(Src, String)], cat: i32) -> Vec<(Src, String)> {
    all.iter()
        .filter(|(s, _)| if cat == 0 { matches!(s, Src::Monitor(_)) } else { matches!(s, Src::Window(_)) })
        .cloned()
        .collect()
}

fn parse_upload(s: &str) -> Option<u32> {
    let v: f64 = s.trim().replace(',', ".").parse().ok()?;
    (v.is_finite() && v > 0.0).then(|| v.clamp(1.0, 1000.0).round() as u32)
}

fn save_upload(m: u32) {
    let path = upload_path();
    let _ = std::fs::create_dir_all(path.parent().unwrap());
    let _ = std::fs::write(&path, m.to_string());
}

fn apply_sources(a: &App, list: &[(Src, String)]) {
    let names: Vec<slint::SharedString> = list.iter().map(|(_, n)| n.into()).collect();
    let items: Vec<SourceItem> = names.iter().map(|n| SourceItem { name: n.clone(), ..Default::default() }).collect();
    a.set_source_items(std::rc::Rc::new(slint::VecModel::from(items)).into());
    a.set_sources(std::rc::Rc::new(slint::VecModel::from(names)).into());
}

fn codec_path() -> std::path::PathBuf {
    audio_off_path().with_file_name("native-codec.txt")
}

fn priority_path() -> std::path::PathBuf {
    audio_off_path().with_file_name("native-priority.txt")
}

fn upload_path() -> std::path::PathBuf {
    audio_off_path().with_file_name("native-upload.txt")
}

/// Last measured upload (Mbps), if any: the web's store 'upload' + 'uploadMeasured'.
fn load_upload() -> Option<u32> {
    std::fs::read_to_string(upload_path()).ok()?.trim().parse().ok().filter(|&m| m > 0)
}

/// Runs the speedtest off the UI thread, showing progress like the web, and saves the result.
fn measure_upload(server: String, app: slint::Weak<App>) {
    let _ = app.upgrade_in_event_loop(|a| {
        a.set_measuring(true);
        a.set_upload_text("Medindo seu upload…".into());
    });
    std::thread::spawn(move || {
        let mb = |n: u64| (n as f64 / (1 << 20) as f64).round() as u64;
        let progress = {
            let app = app.clone();
            move |sent, size| {
                let t = format!("Enviando {} de {} MB…", mb(sent), mb(size));
                let _ = app.upgrade_in_event_loop(move |a| a.set_upload_text(t.into()));
            }
        };
        let r = crate::speedtest::measure(&server, progress);
        if let Ok((m, _)) = r {
            save_upload(m);
        }
        let _ = app.upgrade_in_event_loop(move |a| {
            a.set_measuring(false);
            match r {
                Ok((m, over)) => {
                    a.set_measured(true);
                    a.set_upload_input(m.to_string().into());
                    refresh_quota(&a);
                    a.set_upload_text(if over { format!("Medido agora: mais de {} Mbps", crate::speedtest::MAX_MBPS) } else { format!("Medido agora: {m} Mbps") }.into());
                }
                Err(e) => a.set_upload_text(e.into()),
            }
        });
    });
}

fn priority_index(saved: &str) -> i32 {
    PRIORITIES.iter().position(|p| *p == saved.trim()).unwrap_or(1) as i32
}

#[derive(PartialEq)]
enum Role { Presenter, Viewer }

type ActiveChild = Arc<Mutex<Option<(Arc<Role>, Child)>>>;

fn guarded<T>(slot: &Mutex<Option<(Arc<Role>, T)>>, id: &Arc<Role>, action: impl FnOnce()) {
    // Only the UI thread changes the slot. Release the lock before calling Slint.
    let current = slot.lock().unwrap().as_ref().is_some_and(|(active, _)| Arc::ptr_eq(active, id));
    if current { action(); }
}

fn child_callback(presenter: &ActiveChild, id: &Arc<Role>, app: &slint::Weak<App>, action: impl FnOnce(App) + Send + 'static) {
    let (slot, id) = (presenter.clone(), id.clone());
    let _ = app.upgrade_in_event_loop(move |a| guarded(&slot, &id, || action(a)));
}

fn presenter_source_args(src: Option<Src>, voice: &str) -> Vec<String> {
    let mut args = src.map(Src::args).unwrap_or_else(|| vec!["--lobby".into()]);
    args.extend(["--voice".into(), voice.into()]);
    args
}

fn viewer_args<'a>(server: &'a str, code: &'a str, name: &'a str, voice: &'a str) -> [&'a str; 8] {
    ["--server", server, "--watch", code, "--name", name, "--voice", voice]
}

#[test]
fn child_voice_args() {
    for voice in ["off", "tone", "mic"] {
        assert_eq!(presenter_source_args(Some(Src::Window(123)), voice), ["--window", "123", "--voice", voice]);
        assert_eq!(viewer_args("local", "room", "viewer", voice), ["--server", "local", "--watch", "room", "--name", "viewer", "--voice", voice]);
    }
}

/// The presenter (slice 1a) as a child process; its first stdout line is the invite.
fn start(server: &str, audio: &str, voice: &str, name: &str, src: Option<Src>, mode: (&str, u32), off: &[String], priority: &str, codec: &str, latency: &str, app: slint::Weak<App>, preview: Sender<Msg>, presenter: ActiveChild, id: Arc<Role>) -> std::io::Result<Child> {
    // Never measured: the presenter's 50 Mbps default, as the web before its first measurement.
    let upload = load_upload().map(|m| m.to_string());
    let name = if name.is_empty() { "Transmissor" } else { name };
    let mut a = vec!["--server".to_string(), server.into(), "--name".into(), name.into(), "--audio".into(), audio.into(), "--exit-on-stdin-eof".into()];
    a.extend(["--exclude".to_string(), off.join(",")]); // app by app from the start, so a switch applies live
    a.extend(["--priority".to_string(), priority.into(), "--codec".into(), codec.into(), "--latency".into(), latency.into()]);
    a.extend(quality_args(mode));
    a.extend(upload.into_iter().flat_map(|m| ["--upload".to_string(), m]));
    a.extend(presenter_source_args(src, voice));
    let mut child = Command::new(std::env::current_exe()?).args(&a).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let out = child.stdout.take().unwrap();
    let err = child.stderr.take().unwrap();
    // The GUI exe has no console: stderr goes to a log file, and its last error is the exit reason.
    let reason = std::thread::spawn(move || {
        let dir = std::path::PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into())).join("stream-p2p");
        record_stderr(std::io::BufReader::new(err), &dir)
    });
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
            if let Some(url) = line.strip_prefix("Convite: ") {
                let url = url.to_string();
                child_callback(&presenter, &id, &app, move |a| {
                    a.set_watch_code(url.rsplit("?code=").next().unwrap_or_default().into());
                    a.set_code_shown(true);
                    a.set_invite(url.into());
                    a.set_starting(false);
                    a.set_live(src.is_some());
                    a.set_screen("sessao".into());
                    a.set_status(if src.is_some() { "Ao vivo. Mande o convite para quem vai assistir." } else { "Sala criada. Compartilhe o convite." }.into());
                });
            } else if let Some(Ok(m)) = line.strip_prefix("Evento: ").map(serde_json::from_str) {
                child_callback(&presenter, &id, &app, move |a| on_event(&a, m));
            } else if let Some(n) = line.strip_prefix("Aviso: ") {
                let n = n.to_string();
                // Stacked under the current status, so a second notice does not hide the first.
                child_callback(&presenter, &id, &app, move |a| a.set_status(format!("{}
{n}", a.get_status()).into()));
            }
        }
        let slot = presenter.clone();
        let why = reason.join().ok().flatten();
        child_callback(&presenter, &id, &app, move |a| {
            slot.lock().unwrap().take();
            let _ = preview.send(Msg::Stop); // child gone: the preview capture goes with it
            a.set_conn_text("".into());
            let in_room = !a.get_invite().is_empty();
            a.set_invite("".into());
            if in_room || a.get_live() || a.get_starting() {
                a.set_live(false);
                a.set_starting(false);
                let message = match why {
                    Some(e) => format!("A transmissão parou: {e}"),
                    None => r"A transmissão parou. Veja o motivo em %LOCALAPPDATA%\stream-p2p\native.log.".into(),
                };
                a.set_status(message.as_str().into());
                show_feedback(&a, &message, MB_ICONERROR);
            }
        });
    });
    Ok(child)
}

/// Persist only local categories. Child stderr can contain multiline server text.
fn record_stderr(stderr: impl BufRead, dir: &std::path::Path) -> Option<&'static str> {
    let _ = std::fs::create_dir_all(dir);
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("native.log")).ok();
    let mut last = None;
    for line in stderr.lines().map_while(Result::ok) {
        let reason = if line.starts_with("sessão encerrada:") {
            "sessão encerrada pelo servidor"
        } else if let Some(error) = line.strip_prefix("erro: ") {
            match error {
                "nenhum dispositivo Direct3D 11 disponível" => "Direct3D 11 indisponível",
                s if s.starts_with("não foi possível capturar a tela:") => "falha na captura da tela",
                s if s.starts_with("nem o codificador H.264 de software abriu:") => "codificador H.264 indisponível",
                s if s.starts_with("UDP:") => "falha na conexão UDP",
                _ => "falha na transmissão",
            }
        } else {
            continue;
        };
        if let Some(f) = log.as_mut() {
            let _ = writeln!(f, "{reason}");
        }
        last = Some(reason);
    }
    last
}

fn preview_source(setup: bool, selected: Option<Src>, presenting: bool, committed: Option<Src>) -> Option<Src> {
    if setup { selected } else if presenting { committed } else { None }
}

pub fn run(args: &Args) {
    let mode = args.render; // SP2P_FEMTOVG=1 swaps only the renderer (swapchain mode included)
    if mode == Render::Femtovg {
        std::env::set_var("SP2P_FEMTOVG", "1");
    }
    let (d11, c11, target) = match mode {
        Render::Femtovg | Render::Skia => {
            let (d, c, t) = wgpu_setup(true);
            (d, c, t.unwrap())
        }
        Render::Swapchain => {
            let (d, c, _) = wgpu_setup(false);
            (d, c, Target::Swapchain(None))
        }
        Render::Partial => {
            slint::BackendSelector::new().renderer_name("software".into()).select().expect("Slint software");
            let (d, c) = crate::d3d();
            let rgba = tex(&d, PW, PH, DXGI_FORMAT_R8G8B8A8_UNORM, D3D11_BIND_RENDER_TARGET.0 as u32, D3D11_USAGE_DEFAULT, 0, 0);
            let staging = tex(&d, PW, PH, DXGI_FORMAT_R8G8B8A8_UNORM, 0, D3D11_USAGE_STAGING, D3D11_CPU_ACCESS_READ.0 as u32, 0);
            (d, c, Target::Readback(rgba, staging))
        }
    };
    eprintln!("ui: renderizador {mode:?}");

    let mut all_sources = sources();
    if let Some(h) = args.window {
        if !all_sources.iter().any(|(s, _)| *s == Src::Window(h)) {
            all_sources.push((Src::Window(h), format!("Janela {h}")));
        }
    }
    let init_cat = if args.window.is_some() { 1 } else { 0 };
    let filtered = filter_sources(&all_sources, init_cat);
    let first = match (args.window, args.monitor) {
        (Some(h), _) => filtered.iter().position(|(s, _)| *s == Src::Window(h)).unwrap_or(0),
        (None, Some(m)) => filtered.iter().position(|(s, _)| *s == Src::Monitor(m)).unwrap_or(0),
        _ => 0,
    };
    let app = App::new().unwrap();
    app.set_app_version(format!("v{}", env!("CARGO_PKG_VERSION")).into());
    restore_placement(&app);
    {
        let weak = app.as_weak();
        app.window().on_close_requested(move || {
            if let Some(a) = weak.upgrade() {
                save_placement(&a);
            }
            slint::CloseRequestResponse::HideWindow
        });
    }
    app.set_monitor_count(all_sources.iter().filter(|(s, _)| matches!(s, Src::Monitor(_))).count() as i32);
    app.set_window_count(all_sources.iter().filter(|(s, _)| matches!(s, Src::Window(_))).count() as i32);
    app.set_source_category(init_cat);
    apply_sources(&app, &filtered);
    app.set_source_index(first as i32);
    app.set_name(args.name.clone().into());
    if args.bench.is_some() {
        app.set_screen("sessao".into()); // the bench measures the preview
    }
    // Dev hook for screenshots: SP2P_UI="screen=sessao,live,presenting,owner,drawer=volume,tab=people,setup,menu=0,confirm=kick".
    for kv in std::env::var("SP2P_UI").unwrap_or_default().split(',').filter(|s| !s.is_empty()) {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        match k {
            "screen" => app.set_screen(v.into()),
            "live" => app.set_live(true),
            "presenting" => app.set_presenting(true),
            "owner" => app.set_is_owner(true),
            "drawer" => app.set_drawer(v.into()),
            "tab" => app.set_tab(v.into()),
            "setup" => app.set_setup(true),
            "chip" => app.set_chip(true),
            "menu" => app.set_menu_for(v.parse().unwrap_or(0)),
            "confirm" => app.set_confirm(v.into()),
            _ => eprintln!("SP2P_UI: chave desconhecida {k}"),
        }
    }
    // Output and input lists re-read every 3 s so a device plugged in later shows up; selection kept by id.
    let set_outs = {
        let app = app.as_weak();
        move || {
            let Some(app) = app.upgrade() else { return };
            let outs = crate::voice::outputs();
            let ids: Vec<String> = outs.iter().map(|(id, _)| id.clone()).collect();
            if OUTS.with(|o| *o.borrow() != ids) || app.get_outputs().row_count() == 0 {
                let cur = OUTS.with(|o| o.borrow().get((app.get_output_index() - 1).max(-1) as usize).cloned());
                let names: Vec<slint::SharedString> = std::iter::once("Padrão do sistema".into()).chain(outs.iter().map(|(_, n)| n.into())).collect();
                app.set_outputs(std::rc::Rc::new(slint::VecModel::from(names)).into());
                app.set_output_index(cur.and_then(|c| ids.iter().position(|i| *i == c)).map_or(0, |i| i as i32 + 1));
                OUTS.with(|o| *o.borrow_mut() = ids);
            }
            let ins: Vec<(String, String)> = std::iter::once((String::new(), "Padrão".to_string())).chain(crate::voice::inputs()).collect();
            let cur_mic = MIC_ID.with(|id| id.borrow().clone());
            let label = ins.iter().find(|(id, _)| *id == cur_mic).map(|(_, n)| n.as_str()).unwrap_or_else(|| {
                MIC_ID.with(|id| id.borrow_mut().clear());
                "Padrão"
            });
            if app.get_mic_device().as_str() != label {
                app.set_mic_device(label.into());
            }
            MICS.with(|m| *m.borrow_mut() = ins);
        }
    };
    set_outs();
    let outs_timer = slint::Timer::default();
    outs_timer.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(3), set_outs);

    let renders = Arc::new(AtomicU64::new(0));
    {
        let renders = renders.clone();
        let mut pool_cb = POOL_NOTIFIER.with(|n| n.borrow_mut().take());
        let _ = app.window().set_rendering_notifier(move |state, _| {
            if let Some(cb) = pool_cb.as_mut() {
                cb(&state);
            }
            if matches!(state, slint::RenderingState::AfterRendering) {
                renders.fetch_add(1, Ordering::Relaxed);
            }
        });
    }

    let frames = Arc::new(AtomicU64::new(0));
    let (tx, rx) = channel();
    {
        let (tx, app, frames) = (tx.clone(), app.as_weak(), frames.clone());
        std::thread::spawn(move || worker(rx, tx, d11, c11, target, app, frames));
    }
    let filtered_sources = std::rc::Rc::new(std::cell::RefCell::new(filtered));
    let src_of = {
        let filtered_sources = filtered_sources.clone();
        move |i: i32| filtered_sources.borrow().get(i.max(0) as usize).map(|(s, _)| *s)
    };
    let committed = std::rc::Rc::new(std::cell::Cell::new(None));
    let child: ActiveChild = Default::default();

    // "Áudio da tela inteira": apps with sound or mic now, polled every 2 s while a monitor is
    // picked (a window is its program alone). A switch saves the choice and, live, tells the child.
    let off = std::rc::Rc::new(std::cell::RefCell::new(load_audio_off()));
    let audio_list = args.audio == "system";
    let on_monitor = Arc::new(std::sync::atomic::AtomicBool::new(matches!(src_of(first as i32), Some(Src::Monitor(_)))));
    app.set_show_apps(audio_list && on_monitor.load(Ordering::Relaxed));
    if audio_list {
        let (weak, on_monitor) = (app.as_weak(), on_monitor.clone());
        std::thread::spawn(move || loop {
            if on_monitor.load(Ordering::Relaxed) {
                match crate::sysaudio::list_sessions() {
                    Ok(apps) => {
                        let _ = weak.upgrade_in_event_loop(move |a| {
                            let rows = app_rows(apps, &load_audio_off());
                            set_apps(&a, rows);
                        });
                    }
                    Err(e) => eprintln!("ui: lista de apps com som falhou: {e}"),
                }
            }
            std::thread::sleep(Duration::from_secs(2));
        });
    }
    {
        let (off, child, weak) = (off.clone(), child.clone(), app.as_weak());
        app.on_app_toggled(move |name, on| {
            let mut off = off.borrow_mut();
            set_allowed(&mut off, &name, on);
            let path = audio_off_path();
            let _ = std::fs::create_dir_all(path.parent().unwrap());
            let _ = std::fs::write(&path, off.join("\n"));
            if let Some(stdin) = child.lock().unwrap().as_mut().filter(|(role, _)| **role == Role::Presenter).and_then(|(_, c)| c.stdin.as_mut()) {
                let _ = writeln!(stdin, "{}", json!({"cmd": "exclude", "names": *off}));
            }
            if let Some(a) = weak.upgrade() {
                let rows: Vec<AudioApp> = a.get_apps().iter().map(|mut r| {
                    if r.name == name {
                        r.on = on;
                    }
                    r
                }).collect();
                set_apps(&a, rows);
            }
        });
    }
    // First time on this machine: measure instead of guessing (web/app.js uploadMeasured).
    match load_upload() {
        Some(m) => {
            app.set_upload_input(m.to_string().into());
            app.set_measured(true);
            app.set_upload_text(format!("Medido antes: {m} Mbps").into());
        }
        None => measure_upload(args.server.clone(), app.as_weak()),
    }
    {
        let (server, weak) = (args.server.clone(), app.as_weak());
        app.on_measure(move || measure_upload(server.clone(), weak.clone()));
    }
    {
        let weak = app.as_weak();
        app.on_upload_edited(move |t| {
            if let Some(v) = parse_upload(&t) {
                save_upload(v);
            }
            weak.upgrade().inspect(refresh_quota);
        });
        let weak = app.as_weak();
        app.on_quality_changed(move |_| { weak.upgrade().inspect(refresh_quota); });
    }
    refresh_quota(&app);
    let saved = std::fs::read_to_string(codec_path()).unwrap_or_default();
    app.set_codec_index(CODECS.iter().position(|c| *c == saved.trim()).unwrap_or(0) as i32);
    app.on_codec_changed(|i| {
        let path = codec_path();
        let _ = std::fs::create_dir_all(path.parent().unwrap());
        let _ = std::fs::write(&path, CODECS[i.clamp(0, 4) as usize]);
    });
    let latency_idx = std::rc::Rc::new(std::cell::Cell::new(
        LATENCIES.iter().position(|(v, _)| *v == args.latency).unwrap_or(0),
    ));
    app.set_latency_label(LATENCIES[latency_idx.get()].1.into());
    {
        let (latency_idx, child, weak) = (latency_idx.clone(), child.clone(), app.as_weak());
        app.on_pick_latency(move || {
            let next = next_latency(latency_idx.get());
            latency_idx.set(next);
            let (val, label) = LATENCIES[next];
            if let Some(a) = weak.upgrade() {
                a.set_latency_label(label.into());
            }
            if let Some((_, c)) = child.lock().unwrap().as_mut() {
                cmd(c, json!({"cmd": "setLatency", "latency": val}));
            }
        });
    }
    app.set_priority_index(priority_index(&std::fs::read_to_string(priority_path()).unwrap_or_default()));
    {
        let child = child.clone();
        app.on_priority_changed(move |i| {
            let p = PRIORITIES[i.clamp(0, 2) as usize];
            let path = priority_path();
            let _ = std::fs::create_dir_all(path.parent().unwrap());
            let _ = std::fs::write(&path, p);
            if let Some(stdin) = child.lock().unwrap().as_mut().filter(|(role, _)| **role == Role::Presenter).and_then(|(_, c)| c.stdin.as_mut()) {
                let _ = writeln!(stdin, "{}", json!({"cmd": "priority", "value": p}));
            }
        });
    }
    {
        let (src_of, filtered_sources, on_monitor, weak) = (src_of.clone(), filtered_sources.clone(), on_monitor.clone(), app.as_weak());
        app.on_source_category_changed(move |cat| {
            let next = filter_sources(&all_sources, cat);
            *filtered_sources.borrow_mut() = next;
            if let Some(a) = weak.upgrade() {
                apply_sources(&a, &filtered_sources.borrow());
                a.set_source_index(0);
                if let Some(s) = src_of(0) {
                    on_monitor.store(matches!(s, Src::Monitor(_)), Ordering::Relaxed);
                    a.set_show_apps(audio_list && matches!(s, Src::Monitor(_)));
                }
            }
        });
    }
    {
        let (src_of, weak) = (src_of.clone(), app.as_weak());
        app.on_source_changed(move |i| {
            let Some(s) = src_of(i) else { return };
            on_monitor.store(matches!(s, Src::Monitor(_)), Ordering::Relaxed);
            if let Some(a) = weak.upgrade() {
                a.set_show_apps(audio_list && matches!(s, Src::Monitor(_)));
            }
        });
    }
    {
        let (src_of, child, weak, committed) = (src_of.clone(), child.clone(), app.as_weak(), committed.clone());
        app.on_apply_source(move || {
            let Some(a) = weak.upgrade() else { return };
            let Some(s) = src_of(a.get_source_index()) else { return };
            // Live: the child swaps its capture, same session and viewers (web's "Trocar fonte").
            if let Some(stdin) = child.lock().unwrap().as_mut().filter(|(role, _)| **role == Role::Presenter).and_then(|(_, c)| c.stdin.as_mut()) {
                if writeln!(stdin, "{}", s.cmd()).is_ok() {
                    committed.set(Some(s));
                    if let Some(a) = weak.upgrade() {
                        a.set_status("Fonte trocada. A transmissão continua.".into());
                    }
                }
            }
        });
    }
    {
        let child = child.clone();
        app.on_stream_audio_toggled(move |on| {
            if let Some((_, c)) = child.lock().unwrap().as_mut() {
                cmd(c, json!({"cmd": "streamAudio", "on": on}));
            }
        });
    }
    {
        let (child, weak, server, audio, off, latency_idx, tx, committed, src_of) = (child.clone(), app.as_weak(), args.server.clone(), args.audio.clone(), off.clone(), latency_idx.clone(), tx.clone(), committed.clone(), src_of.clone());
        let voice = args.voice.clone();
        app.on_toggle(move |create| {
            let a = weak.upgrade().unwrap();
            if !create && !a.get_live() && !a.get_invite().is_empty() {
                let Some(src) = src_of(a.get_source_index()) else { return };
                if let Some((role, c)) = child.lock().unwrap().as_mut() {
                    if **role != Role::Presenter { return; }
                    let mut v = src.cmd();
                    let (mode_name, kbps) = MODES[a.get_quality_index().clamp(0, 2) as usize];
                    v["cmd"] = json!("publish");
                    v["audio"] = json!(a.get_stream_audio());
                    v["priority"] = json!(PRIORITIES[a.get_priority_index().clamp(0, 2) as usize]);
                    v["codec"] = json!(CODECS[a.get_codec_index().clamp(0, 4) as usize]);
                    v["upload"] = json!(load_upload());
                    v["latency"] = json!(LATENCIES[latency_idx.get()].0);
                    v["mode"] = json!(mode_name);
                    v["kbps"] = json!(kbps);
                    cmd(c, v);
                    voice_cmd(c, &a);
                    committed.set(Some(src));
                    a.set_starting(true);
                }
                return;
            }
            let previous = child.lock().unwrap().take();
            if let Some((_, mut c)) = previous {
                committed.set(None);
                let _ = tx.send(Msg::Stop);
                let _ = c.kill();
                let _ = c.wait();
                if a.get_live() || a.get_starting() {
                    a.set_live(false);
                    a.set_starting(false);
                    a.set_invite("".into());
                    a.set_status("Transmissão encerrada.".into());
                    return;
                }
            }
            let src = if create { None } else { Some(match src_of(a.get_source_index()) { Some(s) => s, None => return }) };
            let audio_arg = if a.get_stream_audio() { audio.as_str() } else { "off" };
            let lat = LATENCIES[latency_idx.get()].0;
            let id = Arc::new(Role::Presenter);
            match start(&server, audio_arg, &voice, a.get_name().trim(), src, MODES[a.get_quality_index().clamp(0, 2) as usize], &off.borrow(), PRIORITIES[a.get_priority_index().clamp(0, 2) as usize], CODECS[a.get_codec_index().clamp(0, 4) as usize], lat, weak.clone(), tx.clone(), child.clone(), id.clone()) {
                Ok(mut c) => {
                    voice_cmd(&mut c, &a);
                    *child.lock().unwrap() = Some((id, c));
                    committed.set(src);
                    a.set_starting(true);
                    a.set_status("Criando a sessão no servidor…".into());
                }
                Err(e) => a.set_status(format!("Não deu para começar: {e}").into()),
            }
        });
    }

    {
        let (child, weak) = (child.clone(), app.as_weak());
        app.on_voice_changed(move || {
            if let (Some((_, c)), Some(a)) = (child.lock().unwrap().as_mut(), weak.upgrade()) {
                voice_cmd(c, &a);
            }
        });
    }
    {
        let (child, weak) = (child.clone(), app.as_weak());
        app.on_pick_mic(move || {
            let Some(a) = weak.upgrade() else { return };
            let label = MICS.with(|m| {
                let list = m.borrow();
                if list.is_empty() {
                    return "Padrão".to_string();
                }
                let cur = MIC_ID.with(|id| id.borrow().clone());
                let idx = list.iter().position(|(id, _)| *id == cur).unwrap_or(0);
                let (next_id, next_label) = &list[(idx + 1) % list.len()];
                MIC_ID.with(|id| *id.borrow_mut() = next_id.clone());
                next_label.clone()
            });
            a.set_mic_device(label.into());
            if let Some((_, c)) = child.lock().unwrap().as_mut() {
                voice_cmd(c, &a);
            }
        });
    }
    {
        let (child, weak) = (child.clone(), app.as_weak());
        app.on_mic_gain_changed(move |v| {
            let Some(a) = weak.upgrade() else { return };
            a.set_mic_gain(v);
            if let Some((_, c)) = child.lock().unwrap().as_mut() {
                voice_cmd(c, &a);
            }
        });
    }
    // ponytail: "Assistir" opens the viewer in its own process and window (native.exe --watch);
    // The active slot also guards callbacks queued before leave or restart.
    {
        let (child, weak, server, tx, committed) = (child.clone(), app.as_weak(), args.server.clone(), tx.clone(), committed.clone());
        let voice = args.voice.clone();
        app.on_watch(move || {
            let a = weak.upgrade().unwrap();
            let raw = a.get_watch_code().to_string();
            let code = raw.trim().rsplit("code=").next().unwrap_or_default().split(['&', '#']).next().unwrap_or_default().to_string();
            if let Some((_, mut c)) = child.lock().unwrap().take() {
                committed.set(None);
                let _ = tx.send(Msg::Stop);
                a.set_live(false);
                a.set_starting(false);
                a.set_invite("".into());
                let _ = c.kill();
                let _ = c.wait();
            }
            if code.is_empty() || !code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                a.set_join_status("Cole o código da sessão (ou o link do convite).".into());
                return;
            }
            let exe = std::env::current_exe().unwrap_or_else(|_| "native.exe".into());
            match std::process::Command::new(exe).args(viewer_args(&server, &code, a.get_name().trim(), &voice)).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn() {
                Ok(mut c) => {
                    cmd(&mut c, json!({"cmd": "streamAudio", "volume": a.get_stream_volume() / 100.0, "muted": a.get_stream_muted()}));
                    voice_cmd(&mut c, &a);
                    let out = c.stdout.take().unwrap();
                    let id = Arc::new(Role::Viewer);
                    *child.lock().unwrap() = Some((id.clone(), c));
                    let (slot, weak) = (child.clone(), weak.clone());
                    std::thread::spawn(move || {
                        let mut joined = false;
                        let mut rejected = false;
                        for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                            if let Some(Ok(m)) = line.strip_prefix("Evento: ").map(serde_json::from_str::<serde_json::Value>) {
                                let enter = !joined && m["type"] == "session";
                                joined |= enter;
                                let reject = m["type"] == "error" && m["op"] == "join";
                                rejected |= reject;
                                child_callback(&slot, &id, &weak, move |a| {
                                    if enter {
                                        a.set_join_status("".into());
                                        a.set_screen("sessao".into());
                                    } else if reject {
                                        a.set_join_status(m["reason"].as_str().unwrap_or("Entrada recusada.").into());
                                    }
                                    on_event(&a, m);
                                });
                            }
                        }
                        let done = slot.clone();
                        child_callback(&slot, &id, &weak, move |a| {
                            done.lock().unwrap().take();
                            a.set_conn_text("".into());
                            if joined && !rejected {
                                a.set_screen("home".into());
                                a.set_status("Espectador encerrado.".into());
                            } else if !rejected {
                                a.set_join_status("O espectador encerrou antes de entrar na sala.".into());
                            }
                        });
                    });
                    a.set_join_status(format!("Abrindo a sessão {code} numa janela própria…").into());
                }
                Err(e) => a.set_join_status(format!("Não deu para assistir: {e}").into()),
            }
        });
    }
    {
        let (child, weak) = (child.clone(), app.as_weak());
        app.on_stream_volume_changed(move |v| {
            if let (Some((_, c)), Some(a)) = (child.lock().unwrap().as_mut().filter(|(role, _)| **role == Role::Viewer), weak.upgrade()) {
                cmd(c, json!({"cmd": "streamAudio", "volume": v / 100.0, "muted": a.get_stream_muted()}));
            }
        });
    }
    {
        let (child, weak) = (child.clone(), app.as_weak());
        app.on_stream_mute_toggled(move |m| {
            if let (Some((_, c)), Some(a)) = (child.lock().unwrap().as_mut().filter(|(role, _)| **role == Role::Viewer), weak.upgrade()) {
                cmd(c, json!({"cmd": "streamAudio", "volume": a.get_stream_volume() / 100.0, "muted": m}));
            }
        });
    }
    {
        let child = child.clone();
        app.on_rule_toggled(move |k, v| {
            let mut patch = serde_json::Map::new();
            patch.insert(k.to_string(), json!(v));
            let payload = json!({"cmd": "settings", "patch": patch});
            if let Some((_, c)) = child.lock().unwrap().as_mut() {
                cmd(c, payload);
            }
        });
    }
    {
        let child = child.clone();
        app.on_end_all(move || {
            let payload = json!({"cmd": "end"});
            if let Some((_, c)) = child.lock().unwrap().as_mut() {
                cmd(c, payload);
            }
        });
    }

    app.set_chat(CHAT.with(|c| c.clone()).into());
    app.set_messages(MSGS.with(|c| c.clone()).into());
    app.on_open_menu({ let w = app.as_weak(); move |i| if let Some(a) = w.upgrade() { open_menu(&a, i) } });
    app.on_copy_invite({ let w = app.as_weak(); move || if let Some(a) = w.upgrade() {
        let t = if a.get_invite().is_empty() { a.get_watch_code() } else { a.get_invite() };
        if let Ok(mut c) = std::process::Command::new("clip").stdin(std::process::Stdio::piped()).spawn() {
            use std::io::Write;
            let _ = c.stdin.take().map(|mut i| i.write_all(t.as_bytes()));
            let _ = c.wait();
        }
    } });
    app.on_fullscreen({ let w = app.as_weak(); move || if let Some(a) = w.upgrade() { a.window().set_fullscreen(!a.window().is_fullscreen()) } });
    app.on_leave({ let (child, tx, committed, w) = (child.clone(), tx.clone(), committed.clone(), app.as_weak()); move || if let Some(a) = w.upgrade() {
        let previous = child.lock().unwrap().take();
        committed.set(None);
        if let Some((_, mut c)) = previous {
            let _ = tx.send(Msg::Stop);
            let _ = c.kill();
            let _ = c.wait();
        }
        a.set_live(false);
        a.set_starting(false);
        a.set_invite("".into());
        a.set_conn_text("".into());
        a.set_screen("home".into());
    } });
    {
        let child = child.clone();
        app.on_volume(move |id, v| {
            VOLS.with(|m| m.borrow_mut().insert(id.to_string(), v));
            if let Some((_, c)) = child.lock().unwrap().as_mut() {
                cmd(c, json!({"cmd": "voice", "volume": {"id": id.as_str(), "v": v}}));
            }
        });
    }
    {
        let (child, weak) = (child.clone(), app.as_weak());
        app.on_send_chat(move || {
            let (mut c, Some(a)) = (child.lock().unwrap(), weak.upgrade()) else { return };
            if let (Some((_, c)), false) = (c.as_mut(), a.get_draft().trim().is_empty()) {
                cmd(c, json!({"cmd": "chat", "text": a.get_draft().as_str()}));
                a.set_draft("".into());
            }
        });
    }
    {
        let (child, weak) = (child.clone(), app.as_weak());
        app.on_rename(move || {
            let (mut c, Some(a)) = (child.lock().unwrap(), weak.upgrade()) else { return };
            if let Some((_, c)) = c.as_mut() {
                cmd(c, json!({"cmd": "rename", "name": a.get_new_name().as_str()}));
                a.set_new_name("".into());
            }
        });
    }
    {
        let child = child.clone();
        app.on_act(move |action, id| {
            if let Some((_, c)) = child.lock().unwrap().as_mut() {
                let v = match action.as_str() {
                    "passTurn" | "declineRequest" => json!({"cmd": action.as_str(), "id": id.as_str()}),
                    "requestTurn" | "cancelRequest" | "startStream" => json!({"cmd": action.as_str()}),
                    "pause" => json!({"cmd": "pause"}), // the child flips its own state
                    a => json!({"cmd": "mod", "action": a, "id": id.as_str()}),
                };
                cmd(c, v);
            }
        });
    }
    // swapchain: child HWND over the preview area, moved with the layout
    let mut timers = vec![];
    {
        let mut current = None;
        let t = slint::Timer::default();
        let (weak, tx) = (app.as_weak(), tx.clone());
        let mut child_hwnd: Option<HWND> = None;
        let mut last = RECT::default();
        t.start(slint::TimerMode::Repeated, Duration::from_millis(32), move || {
            let Some(a) = weak.upgrade() else { return };
            let wanted = preview_source(a.get_setup(), src_of(a.get_source_index()), a.get_screen() == "sessao" && a.get_presenting() && a.get_live(), committed.get());
            if wanted != current {
                current = wanted;
                let id = a.get_preview_generation().wrapping_add(1);
                a.set_preview_generation(id);
                a.set_local_preview(Default::default());
                a.set_preview_ready(false);
                let _ = tx.send(wanted.map_or(Msg::Stop, |src| Msg::Source(src, id)));
            }
            if mode != Render::Swapchain { return; }
            let h = match child_hwnd {
                Some(h) => h,
                None => {
                    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                    let wh = a.window().window_handle();
                    let Ok(RawWindowHandle::Win32(w)) = wh.window_handle().map(|h| h.as_raw()) else { return };
                    let parent = HWND(w.hwnd.get() as _);
                    let h = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::w!("STATIC"), PCWSTR::null(), WS_CHILD | WS_DISABLED, 0, 0, PW as i32, PH as i32, Some(parent), None, None, None).unwrap() };
                    let _ = tx.send(Msg::Hwnd(h.0 as isize));
                    child_hwnd = Some(h);
                    h
                }
            };
            let s = a.window().scale_factor();
            let (x, y) = ((a.get_preview_x() * s).round() as i32 + 1, (a.get_preview_y() * s).round() as i32 + 1);
            let (w, hh) = ((a.get_preview_width() * s).round() as i32 - 2, (a.get_preview_width() * 9.0 / 16.0 * s).round() as i32 - 2);
            // Child HWND sits above Slint: only show it where the preview belongs (own stream in session).
            let on = wanted.is_some() && a.get_preview_ready() && w > 0 && hh > 0 && (a.get_setup() || a.get_stage_uncovered());
            let r = if on { RECT { left: x, top: y, right: w, bottom: hh } } else { RECT::default() };
            if r != last {
                last = r;
                unsafe {
                    let _ = ShowWindow(h, if on { SW_SHOWNA } else { SW_HIDE });
                    if on {
                        let _ = SetWindowPos(h, None, x, y, w, hh, SWP_NOZORDER | SWP_NOACTIVATE);
                    }
                }
            }
        });
        timers.push(t);
    }

    {
        let t = slint::Timer::default();
        let weak = app.as_weak();
        t.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
            if let Some(a) = weak.upgrade() {
                render_turn(&a);
            }
        });
        timers.push(t);
    }

    if let Some(secs) = args.bench {
        let t = slint::Timer::default();
        let (frames, renders) = (frames.clone(), renders.clone());
        let t0 = Instant::now();
        let mut base: Option<(f64, Instant, u64, u64)> = None;
        t.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
            if base.is_none() && t0.elapsed() >= WARMUP {
                base = Some((cpu_s(), Instant::now(), frames.load(Ordering::Relaxed), renders.load(Ordering::Relaxed)));
            }
            let Some((c0, i0, f0, r0)) = base else { return };
            let el = i0.elapsed().as_secs_f64();
            if el >= secs as f64 {
                println!("{}", json!({
                    "render": format!("{mode:?}").to_lowercase(), "seconds": (el * 10.0).round() / 10.0,
                    "cpuCorePct": ((cpu_s() - c0) / el * 1000.0).round() / 10.0,
                    "previewFps": ((frames.load(Ordering::Relaxed) - f0) as f64 / el * 10.0).round() / 10.0,
                    "uiRendersPerS": ((renders.load(Ordering::Relaxed) - r0) as f64 / el * 10.0).round() / 10.0,
                    "workingSetMB": (working_set_mb() * 10.0).round() / 10.0,
                }));
                let _ = slint::quit_event_loop();
            }
        });
        timers.push(t);
    }

    let _shell = crate::shell::attach(&app);
    app.run().unwrap();
    crate::shell::detach();
    if let Some((_, mut c)) = child.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
    }
    std::process::exit(0); // the capture thread and WGC callbacks die with the process
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_callbacks_cannot_touch_a_replacement() {
        let old = Arc::new(Role::Viewer);
        let slot = Mutex::new(Some((old.clone(), 1)));
        let delayed = || guarded(&slot, &old, || panic!("stale callback"));
        slot.lock().unwrap().take(); // stop or leave, before the UI drains its queue
        delayed();
        let new = Arc::new(Role::Presenter);
        *slot.lock().unwrap() = Some((new.clone(), 2));
        delayed();
        guarded(&slot, &new, || { assert_eq!(slot.lock().unwrap().take().unwrap().1, 2); });
        assert!(slot.lock().unwrap().is_none()); // exit leaves the first retry free to start
    }

    #[test]
    fn picker_preview_is_private_until_confirmed() {
        let old = Some(Src::Monitor(1));
        let picked = Some(Src::Window(2));
        assert_eq!(preview_source(true, picked, false, None), picked);
        assert_eq!(preview_source(false, picked, false, None), None);
        assert_eq!(preview_source(true, None, true, old), None);
        assert_eq!(preview_source(true, picked, true, old), picked);
        assert_eq!(preview_source(false, picked, true, old), old);
        assert_eq!(preview_source(false, picked, true, picked), picked);
    }

    #[test]
    fn codecs_parse() {
        for c in super::CODECS {
            assert!(crate::encode::Codec::parse(c).is_some(), "{c}");
        }
    }

    #[test]
    fn t09_child_quality() {
        for (i, (name, kbps)) in [("720p30", 4000), ("1080p60", 8000), ("1440p60", 15000)].into_iter().enumerate() {
            let argv = ["--server".into(), "http://localhost".into()].into_iter().chain(super::quality_args(super::MODES[i]));
            let args = crate::parse_args(argv).unwrap();
            assert_eq!((args.mode.as_str(), args.kbps), (name, kbps));
        }
    }

    #[test]
    fn t09_quota_matches_web() {
        assert_eq!(super::quota_text(20, 8000, 1), ("8 Mbps por pessoa. Seu upload envia direto para 2 pessoas; todo mundo recebe direto.".into(), false));
        assert_eq!(super::quota_text(5, 8000, 4), ("8 Mbps por pessoa. Seu upload envia direto para 1 pessoa; as outras 3 recebem via retransmissão (+30 ms por salto, compensado no buffer).".into(), true));
        assert_eq!(super::quota_text(20, 15000, 0).0, "15 Mbps por pessoa. Seu upload envia direto para 1 pessoa; todo mundo recebe direto.");
        assert!(!super::quota_text(0, 4000, 3).1);
    }

    #[test]
    fn priority_saved_by_name() {
        assert_eq!(super::priority_index("fps\n"), 2);
        assert_eq!(super::priority_index("quality"), 0);
        assert_eq!(super::priority_index(""), 1);
        assert_eq!(super::priority_index("x"), 1);
    }

    #[test]
    fn audio_apps_off_by_name() {
        let mut off = vec!["Discord".to_string()];
        set_allowed(&mut off, "discord", true);
        set_allowed(&mut off, "Spotify", false);
        set_allowed(&mut off, "Spotify", false);
        assert_eq!(off, ["Spotify"]);
        let apps = vec![
            crate::sysaudio::AppAudio { name: "spotify".into(), sound: true, mic: false },
            crate::sysaudio::AppAudio { name: "Discord".into(), sound: true, mic: true },
        ];
        let rows = app_rows(apps, &off);
        assert_eq!((rows[0].on, rows[0].uses.as_str()), (false, "som"));
        assert_eq!((rows[1].on, rows[1].uses.as_str()), (true, "som · microfone"));
    }

    #[test]
    fn live_source_command() {
        assert_eq!(Src::Monitor(1).cmd().to_string(), r#"{"cmd":"source","monitor":1}"#);
        assert_eq!(Src::Window(42).cmd().to_string(), r#"{"cmd":"source","window":42}"#);
    }

    #[test]
    fn placement_parse() {
        assert_eq!(parse_placement("-10 20 1440 900 1"), Some((-10, 20, 1440, 900, true)));
        assert_eq!(parse_placement("0 0 1000 820 0
"), Some((0, 0, 1000, 820, false)));
        assert_eq!(parse_placement("0 0 10 10 0"), None, "too small to be a real window");
        assert_eq!(parse_placement("0 0 1000"), None);
        assert_eq!(parse_placement("a b c d e"), None);
        assert_eq!(parse_placement("0 0 4294968296 900 0"), None, "u32 overflow must not wrap");
        assert_eq!(parse_placement("0 0 20000 900 0"), None, "above 16384");
        assert_eq!(parse_placement("0 0 -1000 900 0"), None);
        assert_eq!(parse_placement("0 0 16384 16384 0"), Some((0, 0, 16384, 16384, false)));
    }

    #[test]
    fn letterbox_centers_and_fits() {
        let r = |l, t, rr, b| RECT { left: l, top: t, right: rr, bottom: b };
        assert_eq!(letterbox(2560, 1440, 960, 540), r(0, 0, 960, 540));
        assert_eq!(letterbox(1000, 1000, 960, 540), r(210, 0, 750, 540));
        assert_eq!(letterbox(3440, 1440, 960, 540), r(0, 69, 960, 471));
        assert_eq!(letterbox(640, 360, 960, 540), r(0, 0, 960, 540)); // small windows are scaled up
    }

    #[test]
    fn pace_averages_60_over_144hz_ticks() {
        let t0 = Instant::now();
        let mut p = Pace { next: t0 };
        let tick = Duration::from_nanos(1_000_000_000 / 144);
        let taken = (0..1440).filter(|&i| p.take(t0 + tick * i + Duration::from_millis(1))).count();
        assert!((598..=602).contains(&taken), "{taken}");
    }

    #[test]
    fn render_parse() {
        assert_eq!(Render::parse("skia"), Some(Render::Skia));
        assert_eq!(Render::parse("gl"), None);
    }

    #[test]
    fn filter_sources_by_category() {
        let all = vec![
            (Src::Monitor(0), "Tela 1".into()),
            (Src::Monitor(1), "Tela 2".into()),
            (Src::Window(10), "Janela: A".into()),
        ];
        assert_eq!(filter_sources(&all, 0).len(), 2);
        assert_eq!(filter_sources(&all, 1), vec![(Src::Window(10), "Janela: A".into())]);
    }

    #[test]
    fn parse_upload_accepts_comma_and_clamps() {
        assert_eq!(parse_upload("20"), Some(20));
        assert_eq!(parse_upload(" 20,6 "), Some(21));
        assert_eq!(parse_upload("0.2"), Some(1));
        assert_eq!(parse_upload("5000"), Some(1000));
        assert_eq!(parse_upload("0"), None);
        assert_eq!(parse_upload("-5"), None);
        assert_eq!(parse_upload("NaN"), None);
        assert_eq!(parse_upload("abc"), None);
    }

    #[test]
    fn latency_cycles_all_options() {
        assert_eq!(next_latency(0), 1);
        assert_eq!(next_latency(1), 2);
        assert_eq!(next_latency(2), 3);
        assert_eq!(next_latency(3), 0);
        assert_eq!(LATENCIES.map(|(v, _)| v), ["auto", "80", "150", "300"]);
    }
}

#[cfg(test)]
mod stderr_tests {
    #[test]
    fn log_persists_only_local_categories() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("stream-p2p-t02-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let marker = "MARCADOR_FICTICIO_T02";
        let stderr = format!("ws <- {marker}\nrede: {marker}\nerro: UDP: {marker}\nerro: {marker}\nsessão encerrada: {marker}\r\n  {marker}\n{marker}\n");
        let reason = super::record_stderr(stderr.as_bytes(), &dir);
        let log = std::fs::read_to_string(dir.join("native.log")).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(reason, Some("sessão encerrada pelo servidor"));
        assert_eq!(log, "falha na conexão UDP\nfalha na transmissão\nsessão encerrada pelo servidor\n");
    }
}
