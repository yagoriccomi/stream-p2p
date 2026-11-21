//! Test render mode (pixel tickets): `native.exe --render-screen <screen> <state> <out.png>`.
//! Slint software renderer, 1280x800 at scale 1, state forced by name; no window, no GPU.
//! native/tools/pixel/pixel-all.py compares the PNG with the web captured at the same size.
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::ComponentHandle;
use std::rc::Rc;

slint::slint! {
    export { Catalog } from "ui/catalog.slint";
    import { Stage } from "ui/stage.slint";
    export component StageScreen inherits Window {
        in property <string> state <=> s.state;
        in property <string> name <=> s.name;
        width: 1280px; height: 800px;
        s := Stage { }
    }
}

pub const W: u32 = 1280;
pub const H: u32 = 800;
/// Screens and their states; pixel-all reads this list through `--render-screen list`.
pub const SCREENS: &[(&str, &[&str])] = &[
    ("catalogo", &["padrao", "erro"]),
    ("palco", &["livre", "sua-vez", "vez-de", "conectando", "pausado", "tocando"]),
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
    match screen {
        "catalogo" => {
            let c = Catalog::new().map_err(|e| e.to_string())?;
            c.set_state(state.into());
            draw(c, &window)
        }
        "palco" => {
            let c = StageScreen::new().map_err(|e| e.to_string())?;
            c.set_state(state.into());
            c.set_name("Ana".into());
            draw(c, &window)
        }
        _ => Err(format!("tela desconhecida: {screen}")),
    }
}

fn draw<C: ComponentHandle>(ui: C, window: &MinimalSoftwareWindow) -> Result<Vec<u8>, String> {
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
    match screen {
        "catalogo" => {
            let c = Catalog::new().map_err(|e| e.to_string())?;
            c.set_state(state.into());
            snap(c)
        }
        "palco" => {
            let c = StageScreen::new().map_err(|e| e.to_string())?;
            c.set_state(state.into());
            c.set_name("Ana".into());
            snap(c)
        }
        _ => Err(format!("tela desconhecida: {screen}")),
    }
}

fn snap<C: ComponentHandle + 'static>(ui: C) -> Result<Vec<u8>, String> {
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

    #[test]
    fn every_stage_state_renders() {
        for st in ["livre", "sua-vez", "vez-de", "conectando", "pausado", "tocando"] {
            let px = super::render("palco", st).unwrap();
            assert_eq!(px.len(), (super::W * super::H * 4) as usize, "{st}");
            let corner = ((super::H - 1) * super::W * 4) as usize; // canto inferior esquerdo, fora do glow (dim soma ~8)
            assert!(px[corner..][..3].iter().all(|&c| c < 12), "{st}: palco escuro no canto");
        }
    }
}
