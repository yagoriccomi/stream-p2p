//! Test render mode (pixel tickets): `native.exe --render-screen <screen> <state> <out.png>`.
//! Slint software renderer, 1280x800 at scale 1, state forced by name; no window, no GPU.
//! native/tools/pixel/pixel-all.py compares the PNG with the web captured at the same size.
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::ComponentHandle;
use std::rc::Rc;

slint::slint! {
    export { Catalog } from "ui/catalog.slint";
    export { SessionBars } from "ui/session-bars.slint";
}

pub const W: u32 = 1280;
pub const H: u32 = 800;
/// Screens and their states; pixel-all reads this list through `--render-screen list`.
pub const SCREENS: &[(&str, &[&str])] = &[
    ("catalogo", &["padrao", "erro"]),
    ("sessao", &["padrao", "ao-vivo", "pausado", "vez", "transmitindo", "recolhido", "atalho"]),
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

/// Straight RGBA, W*H*4 bytes.
pub fn render(screen: &str, state: &str) -> Result<Vec<u8>, String> {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let _ = slint::platform::set_platform(Box::new(Headless(window.clone()))); // Err only when already set (tests)
    window.set_size(slint::PhysicalSize::new(W, H));
    let ui = build(screen, state)?;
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
    let ui: Rc<Box<dyn Shown>> = Rc::new(build(screen, state)?);
    ui.window().set_size(slint::PhysicalSize::new(W, H));
    let out = Rc::new(std::cell::RefCell::new(Err("sem quadro".to_string())));
    let (o, ui2) = (out.clone(), ui.clone());
    let t = slint::Timer::default();
    t.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(300), move || {
        *o.borrow_mut() = ui2.window().take_snapshot().map_err(|e| e.to_string()).and_then(|b| {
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

/// Component for a screen, already in the state; returned as the common window handle.
fn build(screen: &str, state: &str) -> Result<Box<dyn Shown>, String> {
    let e = |e: slint::PlatformError| e.to_string();
    Ok(match screen {
        "catalogo" => {
            let c = Catalog::new().map_err(e)?;
            c.set_state(state.into());
            Box::new(c)
        }
        "sessao" => {
            let c = SessionBars::new().map_err(e)?;
            c.set_state(state.into());
            Box::new(c)
        }
        _ => return Err(format!("tela desconhecida: {screen}")),
    })
}

trait Shown {
    fn show(&self) -> Result<(), slint::PlatformError>;
    fn hide(&self) -> Result<(), slint::PlatformError>;
    fn run(&self) -> Result<(), slint::PlatformError>;
    fn window(&self) -> &slint::Window;
}
impl<T: ComponentHandle> Shown for T {
    fn show(&self) -> Result<(), slint::PlatformError> { ComponentHandle::show(self) }
    fn hide(&self) -> Result<(), slint::PlatformError> { ComponentHandle::hide(self) }
    fn run(&self) -> Result<(), slint::PlatformError> { ComponentHandle::run(self) }
    fn window(&self) -> &slint::Window { ComponentHandle::window(self) }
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

    #[test]
    fn session_bars_render() {
        // Uma renderização por thread: a plataforma headless fica presa à primeira janela.
        let px = super::render("sessao", "transmitindo").unwrap();
        assert_eq!(&px[..3], &[0, 0, 0], "palco preto no canto");
        assert!(px.chunks(4).any(|p| p[..3] == [0xf2, 0xf2, 0xf4]), "texto pintado");
    }
}
