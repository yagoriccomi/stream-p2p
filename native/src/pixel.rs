//! Test render mode (pixel tickets): `native.exe --render-screen <screen> <state> <out.png>`.
//! Slint software renderer, SP2P_PIXEL_SIZE (default 1920x1080) at scale 1, state forced by name; no window, no GPU.
//! native/tools/pixel/pixel-all.py compares the PNG with the web captured at the same size.
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::ComponentHandle;
use std::rc::Rc;

slint::slint! {
    export { Catalog } from "ui/catalog.slint";
    export { SidePanelScreen } from "ui/side-panel.slint";
    export { SessionBars } from "ui/session-bars.slint";
    export { SourceScreen } from "ui/source.slint";
    export { VolumeScreen, SettingsScreen } from "ui/drawers.slint";
    export { Avisos } from "ui/overlays.slint";
    import { HomeScreen, JoinScreen } from "ui/home.slint";
    import { Stage } from "ui/stage.slint";
    // Telas não herdam Window (o roteador as embute); aqui só as envelopa para renderizar.
    export component HomeShot inherits Window {
        in property <string> net-state <=> s.net-state;
        in property <string> net-text <=> s.net-text;
        in property <string> cap-state <=> s.cap-state;
        in property <string> cap-text <=> s.cap-text;
        in property <string> create-error <=> s.create-error;
        s := HomeScreen { width: 100%; height: 100%; }
    }
    export component JoinShot inherits Window {
        in-out property <string> code <=> s.code;
        in-out property <bool> code-shown <=> s.code-shown;
        in-out property <int> voice <=> s.voice;
        s := JoinScreen { width: 100%; height: 100%; }
    }
    export component StageScreen inherits Window {
        in property <string> state <=> s.state;
        in property <string> name <=> s.name;
        in property <bool> has-video;
        in property <image> video;
        in property <image> video-blur;
        s := Stage { width: 100%; height: 100%; }
        // Estado "video": quadro fixo + um vidro sobre ele, como o BlurCut de app.slint (blur 1/4 esticado).
        if has-video: Image { width: 100%; height: 100%; source: root.video; image-fit: contain; }
        if has-video: Rectangle {
            x: 300px; y: 240px; width: 520px; height: 200px;
            border-radius: 18px; clip: true;
            Image { x: -parent.x; y: -parent.y; width: root.width; height: root.height; source: root.video-blur; image-fit: contain; }
            Rectangle { background: #16161c9e; border-width: 1px; border-color: #ffffff17; border-radius: 18px; }
        }
    }
}

/// Render size: SP2P_PIXEL_SIZE=WxH (pixel-all passes it), default 1920x1080.
pub fn size() -> (u32, u32) {
    std::env::var("SP2P_PIXEL_SIZE").ok().and_then(|v| {
        let (w, h) = v.split_once('x')?;
        Some((w.parse().ok()?, h.parse().ok()?))
    }).unwrap_or((1920, 1080))
}
/// Screens and their states; pixel-all reads this list through `--render-screen list`.
pub const SCREENS: &[(&str, &[&str])] = &[
    ("catalogo", &["padrao", "erro"]),
    ("home", &["padrao", "dots-ruins", "erro"]),
    ("entrar", &["padrao", "ouvir-olho"]),
    ("palco", &["livre", "sua-vez", "vez-de", "conectando", "pausado", "tocando", "video"]),
    ("sessao", &["padrao", "ao-vivo", "pausado", "vez", "transmitindo", "recolhido", "atalho"]),
    ("painel", &["chat", "pessoas", "conexao", "escondido"]),
    ("fonte", &["padrao", "erro", "apps", "swap"]),
    ("volume", &["dono", "dono-fim", "participante", "participante-fim", "vazio"]),
    ("ajustes", &["padrao", "padrao-fim", "app", "app-fim"]),
    ("avisos", &["menus", "toasts", "faixas", "apelido", "passar"]),
];
/// App inteiro (roteador do ticket 09) forçado numa tela; fora do pixel-all (não há par web).
pub const APP_STATES: &[&str] = &["home", "entrar", "sessao", "sessao-aovivo"];

struct Headless(Rc<MinimalSoftwareWindow>);
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// argv after `--render-screen`. Returns the exit code.
pub fn main(argv: &[String]) -> i32 {
    unsafe {
        let _ = windows::Win32::System::Console::AttachConsole(windows::Win32::System::Console::ATTACH_PARENT_PROCESS);
    }
    if argv.first().map(String::as_str) == Some("list") {
        for (s, states) in SCREENS {
            println!("{s} {}", states.join(" "));
        }
        return 0;
    }
    let [screen, state, out] = argv else {
        eprintln!("uso: native.exe --render-screen <tela> <estado> <saida.png> | --render-screen list");
        return 2;
    };
    let known = SCREENS.iter().any(|(s, st)| s == screen && st.contains(&state.as_str())) || (screen == "app" && APP_STATES.contains(&state.as_str()));
    if !known {
        eprintln!("tela/estado desconhecido: {screen} {state} (veja --render-screen list)");
        return 2;
    }
    let skia = std::env::var("SP2P_PIXEL_RENDERER").as_deref() == Ok("skia");
    match if skia { render_skia(screen, state) } else { render(screen, state) } {
        Ok(rgba) => match save_png(out, &rgba) {
            Ok(()) => {
                let (w, h) = size();
                println!("{out} {w}x{h}");
                0
            }
            Err(e) => {
                eprintln!("{out}: {e}");
                1
            }
        },
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// Builds the screen and calls `$f(ui)`: the catalog, or the app router (ticket 09a) forced to it.
macro_rules! with_ui {
    ($screen:expr, $state:expr, $f:expr) => {{
        let st: &str = $state;
        let e = |e: slint::PlatformError| e.to_string();
        macro_rules! shot {
            ($t:ident) => {{
                let c = $t::new().map_err(e)?;
                c.set_state(st.into());
                $f(c)
            }};
        }
        match $screen {
            "catalogo" => shot!(Catalog),
            "painel" => shot!(SidePanelScreen),
            "sessao" => shot!(SessionBars),
            "fonte" => shot!(SourceScreen),
            "volume" => shot!(VolumeScreen),
            "ajustes" => shot!(SettingsScreen),
            "avisos" => shot!(Avisos),
            "palco" => {
                let c = StageScreen::new().map_err(e)?;
                c.set_state(st.into());
                c.set_name("Ana".into());
                if st == "video" {
                    let (w, h, px) = frame()?;
                    c.set_has_video(true);
                    c.set_video(rgb_image(w, h, &px));
                    let (bw, bh, b) = blur_quarter(w, h, &px);
                    c.set_video_blur(rgb_image(bw, bh, &b));
                }
                $f(c)
            }
            "home" => {
                let c = HomeShot::new().map_err(e)?;
                match st {
                    "dots-ruins" => {
                        c.set_net_state("warn".into());
                        c.set_net_text("Conectando…".into());
                        c.set_cap_state("bad".into());
                        c.set_cap_text("Só assistir".into());
                    }
                    "erro" => c.set_create_error("Digite um apelido. Ele aparece para quem entrar.".into()),
                    _ => {}
                }
                $f(c)
            }
            "entrar" => {
                let c = JoinShot::new().map_err(e)?;
                if st == "ouvir-olho" {
                    c.set_code("ABCD-1234".into());
                    c.set_code_shown(true);
                    c.set_voice(1);
                }
                $f(c)
            }
            "app" => {
                let a = crate::ui::App::new().map_err(e)?;
                a.set_screen(st.trim_end_matches("-aovivo").into());
                a.set_live(st.ends_with("-aovivo"));
                $f(a)
            }
            s => Err(format!("tela desconhecida: {s}")),
        }
    }};
}

/// Fixed video frame (tools/pixel/frame.png, 1280x720 RGB) for the "video" stage state.
fn frame() -> Result<(u32, u32, Vec<u8>), String> {
    let f = std::fs::File::open(concat!(env!("CARGO_MANIFEST_DIR"), "/tools/pixel/frame.png")).map_err(|e| e.to_string())?;
    let mut r = png::Decoder::new(std::io::BufReader::new(f)).read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; r.output_buffer_size().ok_or("png grande demais")?];
    let i = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
    if i.color_type != png::ColorType::Rgb || i.bit_depth != png::BitDepth::Eight {
        return Err("frame.png precisa ser RGB 8 bits".into());
    }
    buf.truncate(i.buffer_size());
    Ok((i.width, i.height, buf))
}

fn rgb_image(w: u32, h: u32, px: &[u8]) -> slint::Image {
    slint::Image::from_rgb8(slint::SharedPixelBuffer::clone_from_slice(px, w, h))
}

/// CPU twin of src/blur.rs: 1/DIV size, then 9 taps of 2 texels (sigma 4), horizontal then vertical.
/// The GPU samples bilinearly at the full-size texel centers; here a DIVxDIV box mean stands in.
fn blur_quarter(w: u32, h: u32, px: &[u8]) -> (u32, u32, Vec<u8>) {
    let d = crate::blur::DIV as usize;
    let (w, bw, bh) = (w as usize, w as usize / d, h as usize / d);
    let mut small = vec![0f32; bw * bh * 3];
    for y in 0..bh * d {
        for x in 0..bw * d {
            for c in 0..3 {
                small[((y / d) * bw + x / d) * 3 + c] += px[(y * w + x) * 3 + c] as f32 / (d * d) as f32;
            }
        }
    }
    let pass = |src: &[f32], dx: isize, dy: isize| {
        let mut out = vec![0f32; src.len()];
        for y in 0..bh as isize {
            for x in 0..bw as isize {
                let (mut acc, mut ws) = ([0f32; 3], 0f32);
                for k in -4..=4isize {
                    let t = (k * 2) as f32;
                    let wt = (-t * t / 32.0).exp();
                    let sx = (x + dx * k * 2).clamp(0, bw as isize - 1) as usize;
                    let sy = (y + dy * k * 2).clamp(0, bh as isize - 1) as usize;
                    for c in 0..3 {
                        acc[c] += src[(sy * bw + sx) * 3 + c] * wt;
                    }
                    ws += wt;
                }
                for c in 0..3 {
                    out[(y as usize * bw + x as usize) * 3 + c] = acc[c] / ws;
                }
            }
        }
        out
    };
    let b = pass(&pass(&small, 1, 0), 0, 1);
    (bw as u32, bh as u32, b.iter().map(|v| v.round() as u8).collect())
}

/// Straight RGBA, W*H*4 bytes.
pub fn render(screen: &str, state: &str) -> Result<Vec<u8>, String> {
    // One window per thread: the platform is set once, so later renders (tests) must reuse its window.
    thread_local!(static WIN: Rc<MinimalSoftwareWindow> = {
        let w = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let _ = slint::platform::set_platform(Box::new(Headless(w.clone())));
        w
    });
    let window = WIN.with(|w| w.clone());
    let (w, h) = size();
    window.set_size(slint::PhysicalSize::new(w, h));
    with_ui!(screen, state, |ui| draw(&window, ui))
}

fn draw(window: &MinimalSoftwareWindow, ui: impl ComponentHandle) -> Result<Vec<u8>, String> {
    ui.show().map_err(|e| e.to_string())?;
    let (w, h) = size();
    let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
    window.draw_if_needed(|r| {
        r.render(&mut buf, w as usize);
    });
    ui.hide().map_err(|e| e.to_string())?;
    Ok(buf.iter().flat_map(|p| unpremultiply(*p)).collect())
}

/// Same screen through the production text path (skia, DirectWrite-like shaping): hidden-ish winit
/// window at scale 1, snapshot of the first frame. Needs an unlocked desktop session.
fn render_skia(screen: &str, state: &str) -> Result<Vec<u8>, String> {
    std::env::set_var("SLINT_SCALE_FACTOR", "1");
    slint::BackendSelector::new().renderer_name("skia-software".into()).select().map_err(|e| e.to_string())?;
    with_ui!(screen, state, snapshot)
}

fn snapshot<C: ComponentHandle + 'static>(ui: C) -> Result<Vec<u8>, String> {
    let (sw, sh) = size();
    ui.window().set_size(slint::PhysicalSize::new(sw, sh));
    let out = Rc::new(std::cell::RefCell::new(Err("sem quadro".to_string())));
    let (o, weak) = (out.clone(), ui.as_weak());
    let t = slint::Timer::default();
    t.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(300), move || {
        let ui = weak.unwrap();
        *o.borrow_mut() = ui.window().take_snapshot().map_err(|e| e.to_string()).and_then(|b| {
            if (b.width(), b.height()) != (sw, sh) {
                return Err(format!("snapshot {}x{}, esperado {sw}x{sh} (escala do monitor?)", b.width(), b.height()));
            }
            Ok(b.as_bytes().to_vec())
        });
        let _ = slint::quit_event_loop();
    });
    ui.run().map_err(|e| e.to_string())?;
    out.replace(Err(String::new()))
}

fn unpremultiply(p: PremultipliedRgbaColor) -> [u8; 4] {
    if p.alpha == 0 {
        return [0, 0, 0, 0];
    }
    let f = |c: u8| ((c as u32 * 255 + p.alpha as u32 / 2) / p.alpha as u32).min(255) as u8;
    [f(p.red), f(p.green), f(p.blue), p.alpha]
}

fn save_png(path: &str, rgba: &[u8]) -> Result<(), String> {
    let f = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let (w, h) = size();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().and_then(|mut w| w.write_image_data(rgba)).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn catalog_renders_opaque_background() {
        let px = super::render("catalogo", "padrao").unwrap();
        assert_eq!(px.len(), { let (w, h) = super::size(); w * h * 4 } as usize);
        assert_eq!(&px[..4], &[0x0a, 0x0a, 0x0b, 0xff]); // Tokens.bg no canto
        assert!(px.chunks(4).any(|p| p[..3] == [0x7f, 0x00, 0xff])); // botão primary pintado
    }

    #[test]
    fn router_screens_differ() {
        let home = super::render("app", "home").unwrap();
        let entrar = super::render("app", "entrar").unwrap();
        let sessao = super::render("app", "sessao").unwrap();
        let blank = |p: &[u8]| p.chunks(4).all(|c| c == &p[..4]);
        assert!(!blank(&home) && !blank(&entrar) && !blank(&sessao), "tela vazia");
        assert!(home != entrar, "home==entrar");
        assert!(entrar != sessao, "entrar==sessao");
        assert!(home != sessao, "home==sessao");
    }
}
