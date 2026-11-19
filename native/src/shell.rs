//! Slice 9: what the Tauri shell did around the window (app/src-tauri/src/main.rs): command line
//! (cli.rs), single instance with argv forwarded to the first one, tray, `streamp2p://` deep link,
//! `--status`, and the updater. The presenter child (`--server ... --audio ...`) never comes here.
use std::cell::{Cell, RefCell};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use slint::ComponentHandle;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::cli::{self, Open, Query, Remote};
use crate::ui::App;

// The public server; --server or the installer's /SERVER= override it (same as the Tauri app).
const DEFAULT_SERVER: &str = "https://stream.yagoriccomi.com.br";
const OLD_DEFAULT_SERVER: &str = "https://stream-p2p-k72t.onrender.com";
// Same folder as the Tauri app, so the NSIS /SERVER= hook and server.txt keep working.
const IDENTIFIER: &str = "app.streamp2p.desktop";
const CLASS: PCWSTR = w!("app.streamp2p.native-sic");
const MUTEX: PCWSTR = w!("Local\\app.streamp2p.native");
const ARGV_MAGIC: usize = 0x5350_3250; // "SP2P": WM_COPYDATA from a second instance
const WM_TRAY: u32 = WM_APP + 1;
const STATUS_STALE_MS: u128 = 10_000; // written every 2 s
const EXIT_BAD_ARGS: i32 = 2;
const EXIT_NOT_RUNNING: i32 = 3;
const NO_WINDOW: u32 = 0x0800_0000;
const ICON_IDLE: &[u8] = include_bytes!("../assets/tray.png");
const ICON_LIVE: &[u8] = include_bytes!("../assets/tray-live.png");
// Same items and order as the Tauri tray; ids map to cli::Remote.
const MENU: [(u32, PCWSTR); 5] = [(1, w!("Abrir o Stream P2P")), (2, w!("Parar transmissão")), (3, w!("Silenciar mic")), (4, w!("Copiar convite")), (5, w!("Sair"))];

static SERVER: OnceLock<String> = OnceLock::new();
thread_local! {
    static APP: RefCell<slint::Weak<App>> = RefCell::new(Default::default());
    static FIRST: RefCell<Option<cli::Cli>> = const { RefCell::new(None) };
    static HIDDEN: Cell<HWND> = Cell::new(HWND::default());
}

fn config_dir() -> PathBuf {
    std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default().join(IDENTIFIER)
}

fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

fn write_status(status: &serde_json::Value) {
    let dir = config_dir();
    let tmp = dir.join("native-status.json.tmp");
    let ok = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&tmp, status.to_string()));
    if ok.is_ok() {
        let _ = std::fs::rename(&tmp, dir.join("native-status.json")); // atomic for --status readers
    }
}

fn read_status() -> serde_json::Value {
    let mut s = std::fs::read(config_dir().join("native-status.json")).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).unwrap_or_else(|| serde_json::json!({ "running": false }));
    if s["updatedAt"].as_u64().map_or(true, |t| now_ms().saturating_sub(t as u128) > STATUS_STALE_MS) {
        s["running"] = serde_json::json!(false);
        s["stale"] = serde_json::json!(true);
    }
    s
}

fn save_server(server: &str) {
    let _ = std::fs::create_dir_all(config_dir()).and_then(|_| std::fs::write(config_dir().join("server.txt"), server));
}

fn server_from_disk() -> Option<String> {
    let server = cli::valid_server(std::fs::read_to_string(config_dir().join("server.txt")).ok()?.trim()).ok()?;
    Some(if server == OLD_DEFAULT_SERVER { DEFAULT_SERVER.into() } else { server })
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn open_url(url: &str) {
    let url = wide(url);
    unsafe { ShellExecuteW(None, w!("open"), PCWSTR(url.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
}

/// argv without the program name. None: presenter/dev arguments, main.rs handles them as before.
pub fn main(argv: &[String]) -> Option<i32> {
    let args = match cli::parse(argv.iter().cloned()) {
        Ok(a) => a,
        Err(_) if crate::parse_args(argv.iter().cloned()).is_ok() => return None,
        Err(e) => {
            unsafe { let _ = AttachConsole(ATTACH_PARENT_PROCESS); }
            eprintln!("{e}\n\n{}\n\nDesenvolvimento: {}", cli::HELP, crate::USAGE);
            return Some(EXIT_BAD_ARGS);
        }
    };
    // A GUI-subsystem exe has no console; borrow the caller's so --help/--status and logs print there.
    unsafe { let _ = AttachConsole(ATTACH_PARENT_PROCESS); }
    if let Some(q) = args.query {
        match q {
            Query::Help => println!("{}", cli::HELP),
            Query::Version => println!("{}", env!("CARGO_PKG_VERSION")),
            Query::Status => println!("{}", serde_json::to_string_pretty(&read_status()).unwrap_or_default()),
        }
        return Some(0);
    }
    let _mutex = unsafe { CreateMutexW(None, false, MUTEX) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return Some(if forward(argv) { 0 } else { EXIT_NOT_RUNNING });
    }
    if args.open.is_none() && args.server.is_none() && !args.remote.is_empty() && !args.remote.contains(&Remote::Show) {
        eprintln!("O Stream P2P não está aberto.");
        return Some(EXIT_NOT_RUNNING);
    }
    if let Some(s) = &args.server {
        save_server(s);
    }
    let server = args.server.clone().or_else(server_from_disk).unwrap_or_else(|| DEFAULT_SERVER.into());
    let _ = SERVER.set(server.clone());
    let mut ui = vec!["--ui".to_string(), "--server".into(), server];
    if let Some(Open::Create { name } | Open::Join { name: Some(name), .. }) = &args.open {
        ui.extend(["--name".into(), name.clone()]);
    }
    FIRST.with(|f| *f.borrow_mut() = Some(args));
    crate::update::spawn_check();
    let ui = crate::parse_args(ui.into_iter()).expect("server already validated");
    crate::ui::run(&ui); // exits the process
    Some(0)
}

/// The first instance's hidden window may still be starting: retry for 3 s.
fn forward(argv: &[String]) -> bool {
    let data = argv.join("\0");
    for _ in 0..30 {
        if let Ok(h) = unsafe { FindWindowW(CLASS, PCWSTR::null()) } {
            let cds = COPYDATASTRUCT { dwData: ARGV_MAGIC, cbData: data.len() as u32, lpData: data.as_ptr() as _ };
            unsafe {
                let _ = AllowSetForegroundWindow(ASFW_ANY); // lets the first instance come to the front
                SendMessageW(h, WM_COPYDATA, Some(WPARAM(0)), Some(LPARAM(&cds as *const _ as isize)));
            }
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

fn icon(png: &[u8]) -> HICON {
    unsafe { CreateIconFromResourceEx(png, true, 0x0003_0000, 32, 32, LR_DEFAULTCOLOR).unwrap_or_default() }
}

fn tray(op: windows::Win32::UI::Shell::NOTIFY_ICON_MESSAGE, live: bool) {
    let mut nid = NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: HIDDEN.get(), uID: 1, uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP, uCallbackMessage: WM_TRAY, hIcon: icon(if live { ICON_LIVE } else { ICON_IDLE }), ..Default::default() };
    for (d, s) in nid.szTip.iter_mut().zip((if live { "Stream P2P · Ao vivo" } else { "Stream P2P" }).encode_utf16()) {
        *d = s;
    }
    unsafe {
        let _ = Shell_NotifyIconW(op, &nid);
        let _ = DestroyIcon(nid.hIcon); // the shell keeps its own copy
    }
}

/// Called by ui::run before the event loop. The returned timer must live as long as the loop.
pub fn attach(app: &App) -> Option<slint::Timer> {
    let server = SERVER.get()?; // dev `--ui` run: no tray, no single instance
    APP.with(|a| *a.borrow_mut() = app.as_weak());
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default().into();
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst, lpszClassName: CLASS, ..Default::default() });
        HIDDEN.set(CreateWindowExW(WINDOW_EX_STYLE(0), CLASS, w!("Stream P2P"), WS_OVERLAPPED, 0, 0, 0, 0, None, None, Some(hinst), None).unwrap_or_default());
    }
    tray(NIM_ADD, false);
    if let Some(first) = FIRST.with(|f| f.borrow_mut().take()) {
        apply(app, first);
    }
    // Tray colour follows the stream; --status reads what is written here.
    let (weak, server, last) = (app.as_weak(), server.clone(), Cell::new(false));
    let t = slint::Timer::default();
    t.start(slint::TimerMode::Repeated, Duration::from_secs(2), move || {
        let Some(a) = weak.upgrade() else { return };
        if a.get_live() != last.get() {
            last.set(a.get_live());
            tray(NIM_MODIFY, a.get_live());
        }
        write_status(&serde_json::json!({ "running": true, "server": server, "live": a.get_live(), "starting": a.get_starting(), "invite": a.get_invite().as_str(), "name": a.get_name().as_str(), "updatedAt": now_ms() as u64 }));
    });
    Some(t)
}

/// After the event loop: tray off, status off, a downloaded update installs.
pub fn detach() {
    if SERVER.get().is_some() {
        tray(NIM_DELETE, false);
        write_status(&serde_json::json!({ "running": false, "updatedAt": now_ms() as u64 }));
        crate::update::install_pending();
    }
}

fn defer(f: impl FnOnce(&App) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || APP.with(|a| a.borrow().upgrade().map(|a| f(&a))).unwrap_or_default());
}

/// Args a later instance passed (or the first one's own), like the Tauri single-instance callback.
fn apply(app: &App, args: cli::Cli) {
    if let Some(s) = &args.server {
        save_server(s); // ponytail: takes effect on the next start; the open window keeps its server
    }
    match &args.open {
        // ponytail: no viewer in the native app until slice 2, so a join opens the web viewer.
        Some(open @ Open::Join { .. }) => open_url(cli::start_url(args.server.as_deref().or(SERVER.get().map(String::as_str)).unwrap_or(DEFAULT_SERVER), open).as_str()),
        // ponytail: sets the name; the stream starts on "Começar" (the session is created then).
        Some(Open::Create { name }) => {
            app.set_name(name.as_str().into());
            remote(app, Remote::Show);
        }
        _ => {}
    }
    if args.remote.is_empty() && args.open.is_none() {
        remote(app, Remote::Show); // starting the app again just brings it forward
    }
    for r in args.remote {
        remote(app, r);
    }
}

fn remote(app: &App, r: Remote) {
    match r {
        Remote::Show => {
            let _ = app.window().show();
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(RawWindowHandle::Win32(h)) = app.window().window_handle().window_handle().map(|h| h.as_raw()) {
                let h = HWND(h.hwnd.get() as _);
                unsafe {
                    if IsIconic(h).as_bool() {
                        let _ = ShowWindow(h, SW_RESTORE);
                    }
                    let _ = SetForegroundWindow(h);
                }
            }
        }
        Remote::StopStream | Remote::Leave if app.get_live() || app.get_starting() => app.invoke_toggle(),
        Remote::StopStream | Remote::Leave => {}
        Remote::Mute => eprintln!("mic: o app nativo ainda não tem voz"), // ponytail: voice slice wires this
        Remote::CopyInvite => {
            let invite = app.get_invite();
            // ponytail: Windows' clip.exe instead of the clipboard API; the invite is ASCII.
            if let (false, Ok(mut c)) = (invite.is_empty(), Command::new("clip.exe").stdin(Stdio::piped()).creation_flags(NO_WINDOW).spawn()) {
                use std::io::Write;
                let _ = c.stdin.take().map(|mut s| s.write_all(invite.as_bytes()));
                let _ = c.wait();
            }
        }
        Remote::Quit => {
            let _ = slint::quit_event_loop();
        }
    }
}

fn menu(h: HWND) {
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        for (i, (id, label)) in MENU.iter().enumerate() {
            if i == 1 || i == 4 {
                let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
            }
            let _ = AppendMenuW(m, MF_STRING, *id as usize, *label);
        }
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let _ = SetForegroundWindow(h); // else the menu does not close on an outside click
        let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, None, h, None).0 as u32;
        let _ = PostMessageW(Some(h), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(m);
        let r = match id {
            1 => Remote::Show,
            2 => Remote::StopStream,
            3 => Remote::Mute,
            4 => Remote::CopyInvite,
            5 => Remote::Quit,
            _ => return,
        };
        defer(move |a| remote(a, r));
    }
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_COPYDATA => {
            let cds = &*(l.0 as *const COPYDATASTRUCT);
            if cds.dwData != ARGV_MAGIC {
                return LRESULT(0);
            }
            let bytes = if cds.cbData == 0 { &[][..] } else { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) };
            let text = String::from_utf8_lossy(bytes);
            let argv = text.split('\0').filter(|s| !s.is_empty()).map(String::from).collect::<Vec<_>>();
            match cli::parse(argv) {
                Ok(args) => defer(move |a| apply(a, args)),
                Err(e) => eprintln!("{e}"),
            }
            LRESULT(1)
        }
        WM_TRAY => {
            match l.0 as u32 & 0xffff {
                WM_LBUTTONUP => defer(|a| remote(a, Remote::Show)),
                WM_RBUTTONUP => menu(h),
                _ => {}
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(h, msg, w, l),
    }
}
