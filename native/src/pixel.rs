//! Test render mode (pixel tickets): `native.exe --render-screen <screen> <state> <out.png>`.
//! Slint software renderer, 1280x800 at scale 1, state forced by name; no window, no GPU.
//! native/tools/pixel/pixel-all.py compares the PNG with the web captured at the same size.
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::ComponentHandle;
use std::rc::Rc;

slint::slint! {
    export { Catalog } from "ui/catalog.slint";
    import { HomeScreen, JoinScreen } from "ui/home.slint";
    // Telas não herdam Window (o roteador as embute); aqui só as envelopa para renderizar.
    export component HomeShot inherits Window {
        width: 1280px; height: 800px;
        in property <string> net-state <=> s.net-state;
        in property <string> net-text <=> s.net-text;
        in property <string> cap-state <=> s.cap-state;
        in property <string> cap-text <=> s.cap-text;
        in property <string> create-error <=> s.create-error;
        s := HomeScreen {}
    }
    export component JoinShot inherits Window {
        width: 1280px; height: 800px;
        in-out property <string> code <=> s.code;
        in-out property <bool> code-shown <=> s.code-shown;
        in-out property <int> voice <=> s.voice;
        s := JoinScreen {}
    }
}

pub const W: u32 = 1280;
pub const H: u32 = 800;
/// Screens and their states; pixel-all reads this list through `--render-screen list`.
pub const SCREENS: &[(&str, &[&str])] = &[
    ("catalogo", &["padrao", "erro"]),
    ("home", &["padrao", "dots-ruins", "erro"]),
    ("entrar", &["padrao", "ouvir-olho"]),
];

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
    if !SCREENS.iter().any(|(s, st)| s == screen && st.contains(&state.as_str())) {
        eprintln!("tela/estado desconhecido: {screen} {state} (veja --render-screen list)");
        return 2;
    }
    let skia = std::env::var("SP2P_PIXEL_RENDERER").as_deref() == Ok("skia");
    match if skia { render_skia(screen, state) } else { render(screen, state) } {
        Ok(rgba) => match save_png(out, &rgba) {
            Ok(()) => {
                println!("{out} {W}x{H}");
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

/// Builds `screen` forced into `state` and hands it to `$f` (generic over the component type).
macro_rules! with_screen {
    ($screen:expr, $state:expr, $f:expr) => {{
        let st: &str = $state;
        let e = |e: slint::PlatformError| e.to_string();
        match $screen {
            "catalogo" => {
                let c = Catalog::new().map_err(e)?;
                c.set_state(st.into());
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
            s => Err(format!("tela desconhecida: {s}")),
        }
    }};
}

/// Straight RGBA, W*H*4 bytes.
pub fn render(screen: &str, state: &str) -> Result<Vec<u8>, String> {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let _ = slint::platform::set_platform(Box::new(Headless(window.clone()))); // Err only when already set (tests)
    window.set_size(slint::PhysicalSize::new(W, H));
    with_screen!(screen, state, |ui| draw(&window, ui))
}

fn draw(window: &MinimalSoftwareWindow, ui: impl ComponentHandle) -> Result<Vec<u8>, String> {
    ui.show().map_err(|e| e.to_string())?;
    let mut buf = vec![PremultipliedRgbaColor::default(); (W * H) as usize];
    window.draw_if_needed(|r| {
        r.render(&mut buf, W as usize);
    });
    ui.hide().map_err(|e| e.to_string())?;
    Ok(buf.iter().flat_map(|p| unpremultiply(*p)).collect())
}

/// Same screen through the production text path (skia, DirectWrite-like shaping): hidden-ish winit
/// window at scale 1, snapshot of the first frame. Needs an unlocked desktop session.
fn render_skia(screen: &str, state: &str) -> Result<Vec<u8>, String> {
    std::env::set_var("SLINT_SCALE_FACTOR", "1");
    slint::BackendSelector::new().renderer_name("skia-software".into()).select().map_err(|e| e.to_string())?;
    with_screen!(screen, state, snapshot)
}

fn snapshot<C: ComponentHandle + 'static>(ui: C) -> Result<Vec<u8>, String> {
    ui.window().set_size(slint::PhysicalSize::new(W, H));
    let out = Rc::new(std::cell::RefCell::new(Err("sem quadro".to_string())));
    let (o, weak) = (out.clone(), ui.as_weak());
    let t = slint::Timer::default();
    t.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(300), move || {
        let ui = weak.unwrap();
        *o.borrow_mut() = ui.window().take_snapshot().map_err(|e| e.to_string()).and_then(|b| {
            if (b.width(), b.height()) != (W, H) {
                return Err(format!("snapshot {}x{}, esperado {W}x{H} (escala do monitor?)", b.width(), b.height()));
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
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), W, H);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().and_then(|mut w| w.write_image_data(rgba)).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn catalog_renders_opaque_background() {
        let px = super::render("catalogo", "padrao").unwrap();
        assert_eq!(px.len(), (super::W * super::H * 4) as usize);
        assert_eq!(&px[..4], &[0x0a, 0x0a, 0x0b, 0xff]); // Tokens.bg no canto
        assert!(px.chunks(4).any(|p| p[..3] == [0x7f, 0x00, 0xff])); // botão primary pintado
    }
}
