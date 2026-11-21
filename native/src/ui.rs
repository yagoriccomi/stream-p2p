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
    import { Button, ComboBox, LineEdit, ListView, Palette, Slider } from "std-widgets.slint";
    import { Tokens } from "ui/tokens.slint"; // embeds Inter/Archivo/JetBrains Mono (ticket 08)

    // Slice 6b: one row of the people panel (web .person: name, role, volume only for me, actions).
    export struct Person { id: string, name: string, you: bool, mic: bool, role: string, live: bool, vol: float,
        can-mute: bool, can-pass: bool, can-kick: bool, can-ban: bool }

    component PrimaryButton inherits Rectangle {
        in property <string> text;
        callback clicked;
        height: 44px;
        min-width: 220px;
        border-radius: 12px;
        border-width: fs.has-focus ? 2px : 0px;
        border-color: #cc99ff;
        background: ta.pressed ? #6a00d6 : ta.has-hover ? #8f1fff : #7f00ff;
        accessible-role: button;
        accessible-label: root.text;
        accessible-action-default => { root.clicked(); }
        fs := FocusScope {
            key-pressed(e) => {
                if (e.text == " " || e.text == "\n") { root.clicked(); return accept; }
                reject
            }
        }
        ta := TouchArea { clicked => { fs.focus(); root.clicked(); } }
        Text { text: root.text; color: #ffffff; font-size: 15px; font-weight: 600; horizontal-alignment: center; vertical-alignment: center; }
    }

    export struct AudioApp { name: string, uses: string, on: bool }

    // Same look as the web's .switch: label left, 44×26 track, violet when on.
    component AppSwitch inherits Rectangle {
        in property <string> name;
        in property <string> uses;
        in property <bool> on;
        callback toggled(bool);
        height: 40px;
        border-radius: 12px;
        border-width: fs.has-focus ? 2px : 0px;
        border-color: #cc99ff;
        accessible-role: switch;
        accessible-label: root.name;
        accessible-description: root.uses;
        accessible-checkable: true;
        accessible-checked: root.on;
        accessible-action-default => { root.toggled(!root.on); }
        fs := FocusScope {
            key-pressed(e) => {
                if (e.text == " " || e.text == "\n") { root.toggled(!root.on); return accept; }
                reject
            }
        }
        ta := TouchArea { clicked => { fs.focus(); root.toggled(!root.on); } }
        HorizontalLayout {
            padding-left: 8px;
            padding-right: 8px;
            spacing: 8px;
            Text { text: root.name; color: #f2f2f4; vertical-alignment: center; }
            Text { text: root.uses; color: #a1a1aa; font-size: 12px; vertical-alignment: center; horizontal-stretch: 1; }
            Rectangle {
                width: 44px;
                height: 26px;
                y: (parent.height - self.height) / 2;
                border-radius: 13px;
                background: root.on ? #7f00ff : #52525b;
                Rectangle {
                    width: 20px;
                    height: 20px;
                    border-radius: 10px;
                    background: #ffffff;
                    x: root.on ? 21px : 3px;
                    animate x { duration: 120ms; }
                }
            }
        }
    }

    export component App inherits Window {
        title: "Stream P2P · Transmitir";
        background: #0a0a0b;
        default-font-family: Tokens.font;
        min-width: root.live ? 1440px : 1000px;
        min-height: 820px;
        in-out property <string> screen: "home"; // "home" | "entrar" | "sessao"
        in property <image> video;
        in property <bool> has-video;
        // Ticket 17: blurred 1/4 copy of `video` for .glass over the stage (09b consumes it).
        in property <image> video-blur;
        in property <[string]> sources;
        in-out property <int> source-index;
        in-out property <string> name: "Transmissor";
        in property <bool> live;
        in property <bool> starting;
        in property <string> invite;
        in property <string> status: "Escolha o que compartilhar e clique em Começar a transmitir.";
        callback source-changed(int);
        callback toggle();
        // Voice (slice 6), same keys as the web: V push-to-talk (held), M mic, D deafen.
        in-out property <bool> mic-on: true;
        in-out property <bool> deaf;
        in-out property <bool> ptt;
        in-out property <bool> ptt-down;
        callback voice-changed();
        in-out property <string> watch-code;
        callback watch();
        // Mixer (web dlg-audio): "Voz da sessão" 0..2 (50 on the slider = 100 %, up to 200 % boost),
        // its mute, and the output device ("Padrão do sistema" first).
        in-out property <float> voice-level: 1;
        in-out property <bool> voice-muted;
        in property <[string]> outputs: ["Padrão do sistema"];
        in-out property <int> output-index;
        // Session (slice 6b): people with volume/actions, chat and rename, through the child's stdin.
        in property <[Person]> people;
        in property <[string]> chat;
        in-out property <string> draft;
        in-out property <string> new-name;
        // Two-click confirm for Remover/Bloquear, like the web confirm(): first click arms "kick<id>".
        in-out property <string> armed;
        // Armed button falls back to normal after 3 s, so a stray later click does not confirm.
        Timer { interval: 3s; running: root.armed != ""; triggered => { root.armed = ""; } }
        callback volume(string, float);
        callback send-chat();
        callback rename();
        callback act(string, string); // "passTurn" | "muteForAll" | "kick" | "ban" | "promote" | "demote" | "transferOwner" | "declineRequest", target id;
                                      // "requestTurn" | "cancelRequest" | "startStream" | "pause", ""
        // Turn (slice 15b, room::turn): footer button, presenter's pause, request banner.
        in property <string> turn-label;
        in property <string> turn-action;
        in property <bool> presenting;
        in property <bool> paused;
        in property <string> req-text;
        in property <string> req-id;
        in property <bool> show-apps;
        in property <[AudioApp]> apps;
        callback app-toggled(string, bool);
        in-out property <int> priority-index: 1;
        in-out property <int> codec-index;
        callback codec-changed(int);
        in property <string> upload-text: "Ainda não medido. Clique em Medir antes de transmitir.";
        in property <bool> measuring;
        in property <bool> measured;
        callback measure();
        callback priority-changed(int);
        out property <length> preview-x: preview.absolute-position.x;
        out property <length> preview-y: preview.absolute-position.y;
        init => { Palette.color-scheme = ColorScheme.dark; keys.focus(); }
        // Keys the focused widget does not take (LineEdit keeps its letters) bubble up to here.
        keys := FocusScope {
        key-pressed(e) => {
            if (e.text == "v" || e.text == "V") { if (!e.repeat && !root.ptt-down) { root.ptt-down = true; root.voice-changed(); } return accept; }
            if (e.repeat) { return reject; }
            if (e.text == "m" || e.text == "M") { root.mic-on = !root.mic-on; root.voice-changed(); return accept; }
            if (e.text == "d" || e.text == "D") { root.deaf = !root.deaf; root.voice-changed(); return accept; }
            reject
        }
        key-released(e) => {
            if (e.text == "v" || e.text == "V") { root.ptt-down = false; root.voice-changed(); return accept; }
            reject
        }
        // Push-to-talk only while the window has focus: switching away releases V (no stuck mic).
        focus-lost => { if (root.ptt-down) { root.ptt-down = false; root.voice-changed(); } }
        // Router (ticket 09a): web flow Home -> Entrar -> Sessão. The session stays instantiated
        // (visible toggles) so `preview` keeps its position binding for the swapchain.
        if root.screen == "home": Rectangle {
            VerticalLayout {
                alignment: center;
                spacing: 16px;
                padding: 40px;
                Text { text: "STREAM P2P"; font-size: 48px; font-weight: 900; color: #f2f2f4; horizontal-alignment: center; accessible-role: text; }
                HorizontalLayout {
                    alignment: center;
                    spacing: 12px;
                    PrimaryButton { text: "Transmitir"; clicked => { root.screen = "sessao"; } }
                    PrimaryButton { text: "Assistir"; clicked => { root.screen = "entrar"; } }
                }
            }
        }
        if root.screen == "entrar": Rectangle {
            VerticalLayout {
                alignment: center;
                spacing: 12px;
                padding: 40px;
                Text { text: "Assistir"; font-size: 22px; font-weight: 700; color: #f2f2f4; horizontal-alignment: center; accessible-role: text; }
                HorizontalLayout {
                    alignment: center;
                    spacing: 12px;
                    LineEdit { width: 300px; text <=> root.watch-code; placeholder-text: "abcd-ef ou o link do convite"; accessible-label: "Código da sessão"; accepted => { root.watch(); } }
                    PrimaryButton { text: "Assistir"; clicked => { root.watch(); } }
                    Button { text: "Voltar"; clicked => { root.screen = "home"; } }
                }
                Text { text: root.status; color: #a1a1aa; horizontal-alignment: center; wrap: word-wrap; accessible-role: text; }
            }
        }
        Rectangle {
        visible: root.screen == "sessao";
        VerticalLayout {
            x: 0;
            width: root.live ? 1000px : parent.width; // the side panel (6b) takes the rest while live
            padding: 20px;
            spacing: 14px;
            alignment: start;
            Rectangle {
                height: 56px;
                background: #141416;
                border-radius: 12px;
                border-width: 1px;
                border-color: #2a2a30;
                HorizontalLayout {
                    padding-left: 16px;
                    padding-right: 16px;
                    alignment: space-between;
                    Text { text: "STREAM P2P"; font-size: 24px; font-weight: 900; color: #f2f2f4; vertical-alignment: center; }
                    Text {
                        text: root.live ? "● AO VIVO" : root.starting ? "Conectando…" : "Fora do ar";
                        color: root.live ? rgb(46, 229, 157) : #a1a1aa;
                        font-weight: 600;
                        vertical-alignment: center;
                    }
                }
            }
            Text { text: "Transmitir"; font-size: 22px; font-weight: 700; color: #f2f2f4; accessible-role: text; }
            HorizontalLayout {
                spacing: 12px;
                alignment: start;
                Text { text: "O que compartilhar"; color: #a1a1aa; vertical-alignment: center; width: 150px; }
                ComboBox {
                    width: 810px;
                    model: root.sources;
                    current-index <=> root.source-index;
                    enabled: !root.starting;
                    accessible-label: root.live ? "Trocar fonte" : "O que compartilhar";
                    selected => { root.source-changed(self.current-index); }
                }
            }
            HorizontalLayout {
                spacing: 12px;
                alignment: start;
                Text { text: "Seu upload"; color: #a1a1aa; vertical-alignment: center; width: 150px; }
                PrimaryButton {
                    text: root.measuring ? "Medindo…" : root.measured ? "Medir de novo" : "Medir";
                    clicked => { if (!root.measuring) { root.measure(); } }
                }
                Text {
                    width: 578px;
                    text: root.upload-text;
                    color: root.measured && !root.measuring ? rgb(46, 229, 157) : #a1a1aa;
                    wrap: word-wrap; vertical-alignment: center; accessible-role: text;
                }
            }
            HorizontalLayout {
                spacing: 12px;
                alignment: start;
                Text { text: "Quando a rede apertar, priorizar"; color: #a1a1aa; vertical-alignment: center; width: 150px; wrap: word-wrap; }
                ComboBox {
                    width: 240px;
                    model: ["Qualidade (nitidez)", "Balanceado", "FPS (fluidez)"];
                    current-index <=> root.priority-index;
                    accessible-label: "Quando a rede apertar, priorizar";
                    accessible-description: "Qualidade mantém o texto nítido e baixa o fps; FPS mantém a fluidez e baixa a resolução. Muda na hora, sem reiniciar a transmissão.";
                    selected => { root.priority-changed(self.current-index); }
                }
                Text {
                    width: 558px;
                    text: "Qualidade mantém o texto nítido e baixa o fps; FPS mantém a fluidez e baixa a resolução. Muda na hora, sem reiniciar a transmissão.";
                    color: #a1a1aa; font-size: 12px; wrap: word-wrap; vertical-alignment: center;
                }
            }
            HorizontalLayout {
                spacing: 12px;
                alignment: start;
                Text { text: "Formato do vídeo"; color: #a1a1aa; vertical-alignment: center; width: 150px; wrap: word-wrap; }
                ComboBox {
                    width: 240px;
                    model: ["H.264", "H.265", "AV1", "VP9", "VP8"];
                    enabled: !root.live && !root.starting;
                    current-index <=> root.codec-index;
                    accessible-label: "Formato do vídeo";
                    accessible-description: "Vale na próxima transmissão. Se a placa ou quem assiste não aceitar, volta para H.264 e avisa.";
                    selected => { root.codec-changed(self.current-index); }
                }
                Text {
                    width: 558px;
                    text: "Vale na próxima transmissão. Se a placa ou quem assiste não aceitar, volta para H.264 e avisa.";
                    color: #a1a1aa; font-size: 12px; wrap: word-wrap; vertical-alignment: center;
                }
            }
            HorizontalLayout {
                alignment: start;
                preview := Rectangle {
                    width: 960px;
                    height: 540px;
                    background: #000000;
                    border-width: 1px;
                    border-color: #2a2a30;
                    Image {
                        width: 100%;
                        height: 100%;
                        source: root.video;
                        image-fit: contain;
                        accessible-role: image;
                        accessible-label: "Prévia do que você vai transmitir";
                    }
                    if !root.has-video: Text { text: "Sem prévia ainda"; color: #a1a1aa; }
                }
            }
            HorizontalLayout {
                spacing: 12px;
                alignment: start;
                Text { text: "Seu nome"; color: #a1a1aa; vertical-alignment: center; width: 150px; }
                LineEdit { width: 300px; text <=> root.name; placeholder-text: "Seu nome"; accessible-label: "Seu nome"; enabled: !root.live && !root.starting; }
                PrimaryButton {
                    text: root.live || root.starting ? "Parar de transmitir" : "Começar a transmitir";
                    clicked => { root.toggle(); }
                }
            }
            HorizontalLayout {
                spacing: 12px;
                alignment: start;
                Text { text: "Convite"; color: #a1a1aa; vertical-alignment: center; width: 150px; }
                LineEdit { width: 810px; read-only: true; text: root.invite; placeholder-text: "O link aparece aqui ao começar"; accessible-label: "Convite"; }
            }
            HorizontalLayout {
                spacing: 12px;
                alignment: start;
                Text { text: "Voz"; color: #a1a1aa; vertical-alignment: center; width: 150px; }
                PrimaryButton {
                    min-width: 200px;
                    text: root.mic-on ? "Microfone ligado (M)" : "Microfone desligado (M)";
                    clicked => { root.mic-on = !root.mic-on; root.voice-changed(); }
                }
                PrimaryButton {
                    min-width: 200px;
                    text: root.deaf ? "Voltar a ouvir (D)" : "Parar de ouvir (D)";
                    clicked => { root.deaf = !root.deaf; root.voice-changed(); }
                }
                PrimaryButton {
                    min-width: 260px;
                    text: !root.ptt ? "Aperte para falar: desligado" : root.ptt-down ? "Falando (V)" : "Aperte para falar: segure V";
                    clicked => { root.ptt = !root.ptt; root.voice-changed(); }
                }
            Text { text: "Assistir"; font-size: 22px; font-weight: 700; color: #f2f2f4; accessible-role: text; }
            HorizontalLayout {
                spacing: 12px;
                alignment: start;
                Text { text: "Código da sessão"; color: #a1a1aa; vertical-alignment: center; width: 150px; }
                LineEdit { width: 300px; text <=> root.watch-code; placeholder-text: "abcd-ef ou o link do convite"; accessible-label: "Código da sessão"; accepted => { root.watch(); } }
                PrimaryButton { text: "Assistir"; clicked => { root.watch(); } }
            }
            }
            Text { text: root.status; color: #a1a1aa; wrap: word-wrap; accessible-role: text; }
            if root.show-apps: VerticalLayout {
                spacing: 6px;
                Text { text: "Áudio da tela inteira"; font-size: 16px; font-weight: 700; color: #f2f2f4; accessible-role: text; }
                // ponytail: no scroll; a dozen apps fit, a ScrollView when someone has more.
                for a in root.apps: AppSwitch {
                    width: 480px;
                    name: a.name;
                    uses: a.uses;
                    on: a.on;
                    toggled(v) => { root.app-toggled(a.name, v); }
                }
                if root.apps.length == 0: Text {
                    text: "Nenhum app usando som ou microfone agora. Abra um jogo ou player e ele aparece aqui; o que você desligar fica fora da transmissão.";
                    color: #a1a1aa; font-size: 12px; wrap: word-wrap; accessible-role: text;
                }
            }
        }
        }
        // Side panel (web .side): people, then chat. Only while live: the session exists then.
        if root.live && root.screen == "sessao": Rectangle {
            x: 1000px;
            width: parent.width - 1000px;
            background: #0a0a0b;
            border-width: 1px;
            border-color: #2a2a30;
            VerticalLayout {
                padding: 16px;
                spacing: 10px;
                // web .request: violet-soft with a violet-border edge
                if root.req-text != "": Rectangle {
                    background: #22103d;
                    border-width: 1px;
                    border-color: #9a3dff;
                    border-radius: 12px;
                    HorizontalLayout {
                        padding: 12px;
                        spacing: 8px;
                        Text { text: root.req-text; color: #f2f2f4; wrap: word-wrap; vertical-alignment: center; horizontal-stretch: 1; accessible-role: text; }
                        PrimaryButton { min-width: 120px; text: "Passar a vez"; clicked => { root.act("passTurn", root.req-id); } }
                        Button { text: "Agora não"; clicked => { root.act("declineRequest", root.req-id); } }
                    }
                }
                HorizontalLayout {
                    spacing: 8px;
                    if root.turn-label != "": Button { text: root.turn-label; clicked => { root.act(root.turn-action, ""); } }
                    if root.presenting: Button {
                        text: root.paused ? "Retomar" : "Pausar";
                        accessible-label: root.paused ? "Retomar" : "Pausar";
                        accessible-checkable: true;
                        accessible-checked: root.paused;
                        clicked => { root.act("pause", ""); }
                    }
                }
                Text { text: "Mixer"; font-size: 16px; font-weight: 700; color: #f2f2f4; accessible-role: text; }
                HorizontalLayout {
                    spacing: 8px;
                    Text { text: "Voz da sessão"; color: #a1a1aa; vertical-alignment: center; width: 110px; }
                    Slider {
                        minimum: 0; maximum: 100; value: root.voice-level * 50; // web LISTEN_SCALE: 50 = 100 %
                        accessible-label: "Volume da voz";
                        changed(v) => { root.voice-level = v / 50; root.voice-changed(); }
                    }
                    Text { text: round(root.voice-level * 50); color: #f2f2f4; vertical-alignment: center; width: 28px; accessible-role: none; }
                    Button {
                        text: root.voice-muted ? "Ouvir voz" : "Silenciar voz";
                        accessible-label: "Silenciar voz";
                        accessible-checkable: true;
                        accessible-checked: root.voice-muted;
                        checkable: true;
                        checked <=> root.voice-muted;
                        clicked => { root.voice-changed(); }
                    }
                }
                HorizontalLayout {
                    spacing: 8px;
                    Text { text: "Saída"; color: #a1a1aa; vertical-alignment: center; width: 110px; }
                    ComboBox {
                        model: root.outputs;
                        current-index <=> root.output-index;
                        accessible-label: "Saída";
                        selected => { root.voice-changed(); }
                    }
                }
                Text { text: "Na sessão"; font-size: 16px; font-weight: 700; color: #f2f2f4; accessible-role: text; }
                HorizontalLayout {
                    spacing: 8px;
                    LineEdit { text <=> root.new-name; placeholder-text: "Novo apelido"; accessible-label: "Meu apelido"; accepted => { root.rename(); } }
                    Button { text: "Trocar apelido"; clicked => { root.rename(); } }
                }
                ListView {
                    height: 340px;
                    for p in root.people: VerticalLayout {
                        padding: 4px;
                        spacing: 2px;
                        Text {
                            text: p.name + (p.you ? " (você)" : "") + (p.role != "" ? " · " + p.role : "") + (p.live ? " · ao vivo" : "") + (p.mic ? "" : " · mic desligado");
                            color: #f2f2f4; font-weight: 600; accessible-role: text;
                        }
                        if !p.you: Slider {
                            minimum: 0; maximum: 100; value: p.vol * 50; // web LISTEN_SCALE: 50 = 100 %
                            accessible-label: "Volume de " + p.name + " só para mim";
                            changed(v) => { root.volume(p.id, v / 50); }
                        }
                        if p.can-pass || p.can-mute || p.can-kick || p.can-ban: HorizontalLayout {
                            spacing: 6px;
                            if p.can-pass: Button { text: "Passar a vez"; accessible-label: "Passar a vez para " + p.name; clicked => { root.act("passTurn", p.id); } }
                            if p.can-mute: Button { text: "Silenciar"; accessible-label: "Silenciar " + p.name + " para todos"; clicked => { root.act("muteForAll", p.id); } }
                            if p.can-kick: Button { text: root.armed == "kick" + p.id ? "Confirmar remoção" : "Remover"; accessible-label: "Remover " + p.name + " da sessão"; clicked => { if root.armed == "kick" + p.id { root.armed = ""; root.act("kick", p.id); } else { root.armed = "kick" + p.id; } } }
                            if p.can-ban: Button { text: root.armed == "ban" + p.id ? "Confirmar bloqueio" : "Bloquear"; accessible-label: "Bloquear " + p.name + " nesta sessão"; clicked => { if root.armed == "ban" + p.id { root.armed = ""; root.act("ban", p.id); } else { root.armed = "ban" + p.id; } } }
                            if p.can-ban && p.role == "": Button { text: "Tornar moderador(a)"; accessible-label: "Tornar " + p.name + " moderador(a)"; clicked => { root.act("promote", p.id); } }
                            if p.can-ban && p.role == "moderador(a)": Button { text: "Tirar moderação"; accessible-label: "Tirar moderação de " + p.name; clicked => { root.act("demote", p.id); } }
                            if p.can-ban: Button { text: root.armed == "own" + p.id ? "Confirmar passar a dona" : "Passar a dona"; accessible-label: "Passar a posse da sessão para " + p.name; clicked => { if root.armed == "own" + p.id { root.armed = ""; root.act("transferOwner", p.id); } else { root.armed = "own" + p.id; } } }
                        }
                    }
                }
                Text { text: "Chat"; font-size: 16px; font-weight: 700; color: #f2f2f4; accessible-role: text; }
                ListView {
                    vertical-stretch: 1;
                    for line in root.chat: Text { text: line; color: #d4d4d8; wrap: word-wrap; accessible-role: text; accessible-label: line; }
                }
                HorizontalLayout {
                    spacing: 8px;
                    LineEdit { text <=> root.draft; placeholder-text: "Mensagem"; accessible-label: "Mensagem"; accepted => { root.send-chat(); } }
                    Button { text: "Enviar"; clicked => { root.send-chat(); } }
                }
            }
        }
        }
    }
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
    Source(Src),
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
            Msg::Source(src) => {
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
                                *sy.cur.lock().unwrap() = (kk, s);
                                a.set_video(IMAGES.with(|v| v.borrow()[kk].clone()));
                                a.set_video_blur(BLURS.with(|v| v.borrow()[kk].clone()));
                                a.set_has_video(true);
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
                                    a.set_video(slint::Image::from_rgba8(buf));
                                    a.set_has_video(true);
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
                                let _ = app.upgrade_in_event_loop(|a| a.set_has_video(true));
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
    cmd(c, json!({"cmd": "voice", "mic": a.get_mic_on(), "deaf": a.get_deaf(), "ptt": a.get_ptt(), "pttDown": a.get_ptt_down(), "master": master, "out": out}));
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
    static VOLS: std::cell::RefCell<std::collections::HashMap<String, f32>> = Default::default();
    static SESSION: std::cell::RefCell<(serde_json::Value, String)> = Default::default();
    /// Output device ids, in the order of the "Saída" list after "Padrão do sistema".
    static OUTS: std::cell::RefCell<Vec<String>> = Default::default();
}

fn render_people(a: &App) {
    let rows = SESSION.with(|s| {
        let (s, me) = &*s.borrow();
        VOLS.with(|v| crate::room::people(s, me, |id| v.borrow().get(id).copied().unwrap_or(1.0)))
    });
    a.set_people(std::rc::Rc::new(slint::VecModel::from(rows)).into());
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
    match m["type"].as_str().unwrap_or_default() {
        "session" => {
            SESSION.with(|s| *s.borrow_mut() = (m["session"].clone(), m["me"].as_str().unwrap_or_default().into()));
            render_turn(a);
            return render_people(a);
        }
        "chat" => {
            CHAT.with(|c| {
                c.push(crate::room::chat_line(&m, crate::room::tz_bias()).into());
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
        a.set_status(t.into());
    }
}

/// web/stream.js PRIORITIES, in the ComboBox order; saved by name, balanced when unknown.
const PRIORITIES: [&str; 3] = ["quality", "balanced", "fps"];
const CODECS: [&str; 5] = ["h264", "h265", "av1", "vp9", "vp8"];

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
            let path = upload_path();
            let _ = std::fs::create_dir_all(path.parent().unwrap());
            let _ = std::fs::write(&path, m.to_string());
        }
        let _ = app.upgrade_in_event_loop(move |a| {
            a.set_measuring(false);
            match r {
                Ok((m, over)) => {
                    a.set_measured(true);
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

/// The presenter (slice 1a) as a child process; its first stdout line is the invite.
fn start(server: &str, audio: &str, name: &str, src: Src, off: &[String], priority: &str, codec: &str, app: slint::Weak<App>) -> std::io::Result<Child> {
    // Never measured: the presenter's 50 Mbps default, as the web before its first measurement.
    let upload = load_upload().map(|m| m.to_string());
    let name = if name.is_empty() { "Transmissor" } else { name };
    let mut a = vec!["--server".to_string(), server.into(), "--name".into(), name.into(), "--audio".into(), audio.into(), "--exit-on-stdin-eof".into()];
    a.extend(["--exclude".to_string(), off.join(",")]); // app by app from the start, so a switch applies live
    a.extend(["--priority".to_string(), priority.into(), "--codec".into(), codec.into()]);
    a.extend(upload.into_iter().flat_map(|m| ["--upload".to_string(), m]));
    a.extend(src.args());
    let mut child = Command::new(std::env::current_exe()?).args(&a).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn()?;
    let out = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
            if let Some(url) = line.strip_prefix("Convite: ") {
                let url = url.to_string();
                let _ = app.upgrade_in_event_loop(move |a| {
                    a.set_invite(url.into());
                    a.set_starting(false);
                    a.set_live(true);
                    a.set_screen("sessao".into());
                    a.set_status("Ao vivo. Mande o convite para quem vai assistir.".into());
                });
            } else if let Some(Ok(m)) = line.strip_prefix("Evento: ").map(serde_json::from_str) {
                let _ = app.upgrade_in_event_loop(move |a| on_event(&a, m));
            } else if let Some(n) = line.strip_prefix("Aviso: ") {
                let n = n.to_string();
                // Stacked under the current status, so a second notice does not hide the first.
                let _ = app.upgrade_in_event_loop(move |a| a.set_status(format!("{}
{n}", a.get_status()).into()));
            }
        }
        let _ = app.upgrade_in_event_loop(|a| {
            if a.get_live() || a.get_starting() {
                a.set_live(false);
                a.set_starting(false);
                a.set_status("A transmissão parou. Veja o motivo no registro (stderr).".into());
            }
        });
    });
    Ok(child)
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

    let list = sources();
    let mut list: Vec<(Src, String)> = list;
    if let Some(h) = args.window {
        if !list.iter().any(|(s, _)| *s == Src::Window(h)) {
            list.push((Src::Window(h), format!("Janela {h}")));
        }
    }
    let first = match (args.window, args.monitor) {
        (Some(h), _) => list.iter().position(|(s, _)| *s == Src::Window(h)).unwrap_or(0),
        (None, Some(m)) => list.iter().position(|(s, _)| *s == Src::Monitor(m)).unwrap_or(0),
        _ => 0,
    };
    let app = App::new().unwrap();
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
    let names: Vec<slint::SharedString> = list.iter().map(|(_, n)| n.into()).collect();
    app.set_sources(std::rc::Rc::new(slint::VecModel::from(names)).into());
    app.set_source_index(first as i32);
    app.set_name(args.name.clone().into());
    if args.bench.is_some() {
        app.set_screen("sessao".into()); // the bench measures the preview
    }
    // Output list re-read every 3 s so a device plugged in later shows up; selection kept by id.
    let set_outs = {
        let app = app.as_weak();
        move || {
            let Some(app) = app.upgrade() else { return };
            let outs = crate::voice::outputs();
            let ids: Vec<String> = outs.iter().map(|(id, _)| id.clone()).collect();
            if OUTS.with(|o| *o.borrow() == ids) && app.get_outputs().row_count() > 0 {
                return;
            }
            let cur = OUTS.with(|o| o.borrow().get((app.get_output_index() - 1).max(-1) as usize).cloned());
            let names: Vec<slint::SharedString> = std::iter::once("Padrão do sistema".into()).chain(outs.iter().map(|(_, n)| n.into())).collect();
            app.set_outputs(std::rc::Rc::new(slint::VecModel::from(names)).into());
            app.set_output_index(cur.and_then(|c| ids.iter().position(|i| *i == c)).map_or(0, |i| i as i32 + 1));
            OUTS.with(|o| *o.borrow_mut() = ids);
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
    let src_of = {
        let list = list.clone();
        move |i: i32| list.get(i.max(0) as usize).map(|(s, _)| *s)
    };
    if let Some(s) = src_of(first as i32) {
        let _ = tx.send(Msg::Source(s));
    }
    let child: std::rc::Rc<std::cell::RefCell<Option<Child>>> = Default::default();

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
                            a.set_apps(std::rc::Rc::new(slint::VecModel::from(rows)).into());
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
            if let Some(stdin) = child.borrow_mut().as_mut().and_then(|c| c.stdin.as_mut()) {
                let _ = writeln!(stdin, "{}", json!({"cmd": "exclude", "names": *off}));
            }
            if let Some(a) = weak.upgrade() {
                let rows: Vec<AudioApp> = a.get_apps().iter().map(|mut r| {
                    if r.name == name {
                        r.on = on;
                    }
                    r
                }).collect();
                a.set_apps(std::rc::Rc::new(slint::VecModel::from(rows)).into());
            }
        });
    }
    // First time on this machine: measure instead of guessing (web/app.js uploadMeasured).
    match load_upload() {
        Some(m) => {
            app.set_measured(true);
            app.set_upload_text(format!("Medido antes: {m} Mbps").into());
        }
        None => measure_upload(args.server.clone(), app.as_weak()),
    }
    {
        let (server, weak) = (args.server.clone(), app.as_weak());
        app.on_measure(move || measure_upload(server.clone(), weak.clone()));
    }
    let saved = std::fs::read_to_string(codec_path()).unwrap_or_default();
    app.set_codec_index(CODECS.iter().position(|c| *c == saved.trim()).unwrap_or(0) as i32);
    app.on_codec_changed(|i| {
        let path = codec_path();
        let _ = std::fs::create_dir_all(path.parent().unwrap());
        let _ = std::fs::write(&path, CODECS[i.clamp(0, 4) as usize]);
    });
    app.set_priority_index(priority_index(&std::fs::read_to_string(priority_path()).unwrap_or_default()));
    {
        let child = child.clone();
        app.on_priority_changed(move |i| {
            let p = PRIORITIES[i.clamp(0, 2) as usize];
            let path = priority_path();
            let _ = std::fs::create_dir_all(path.parent().unwrap());
            let _ = std::fs::write(&path, p);
            if let Some(stdin) = child.borrow_mut().as_mut().and_then(|c| c.stdin.as_mut()) {
                let _ = writeln!(stdin, "{}", json!({"cmd": "priority", "value": p}));
            }
        });
    }
    {
        let (tx, src_of, child, weak) = (tx.clone(), src_of.clone(), child.clone(), app.as_weak());
        app.on_source_changed(move |i| {
            let Some(s) = src_of(i) else { return };
            let _ = tx.send(Msg::Source(s));
            on_monitor.store(matches!(s, Src::Monitor(_)), Ordering::Relaxed);
            if let Some(a) = weak.upgrade() {
                a.set_show_apps(audio_list && matches!(s, Src::Monitor(_)));
            }
            // Live: the child swaps its capture, same session and viewers (web's "Trocar fonte").
            if let Some(stdin) = child.borrow_mut().as_mut().and_then(|c| c.stdin.as_mut()) {
                if writeln!(stdin, "{}", s.cmd()).is_ok() {
                    if let Some(a) = weak.upgrade() {
                        a.set_status("Fonte trocada. A transmissão continua.".into());
                    }
                }
            }
        });
    }
    {
        let (child, weak, server, audio, off) = (child.clone(), app.as_weak(), args.server.clone(), args.audio.clone(), off.clone());
        app.on_toggle(move || {
            let a = weak.upgrade().unwrap();
            if let Some(mut c) = child.borrow_mut().take() {
                let _ = c.kill();
                let _ = c.wait();
                a.set_live(false);
                a.set_starting(false);
                a.set_invite("".into());
                a.set_status("Transmissão encerrada.".into());
                return;
            }
            let Some(src) = src_of(a.get_source_index()) else { return };
            match start(&server, &audio, a.get_name().trim(), src, &off.borrow(), PRIORITIES[a.get_priority_index().clamp(0, 2) as usize], CODECS[a.get_codec_index().clamp(0, 4) as usize], weak.clone()) {
                Ok(mut c) => {
                    voice_cmd(&mut c, &a);
                    *child.borrow_mut() = Some(c);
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
            if let (Some(c), Some(a)) = (child.borrow_mut().as_mut(), weak.upgrade()) {
                voice_cmd(c, &a);
            }
        });
    }
    // ponytail: "Assistir" opens the viewer in its own process and window (native.exe --watch);
    // one at a time, killed with the app. A Slint watch screen comes when chat/voice need one.
    let viewer: std::rc::Rc<std::cell::RefCell<Option<Child>>> = Default::default();
    {
        let (viewer, weak, server) = (viewer.clone(), app.as_weak(), args.server.clone());
        app.on_watch(move || {
            let a = weak.upgrade().unwrap();
            let raw = a.get_watch_code().to_string();
            let code = raw.trim().rsplit("code=").next().unwrap_or_default().split(['&', '#']).next().unwrap_or_default().to_string();
            if code.is_empty() || !code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                a.set_status("Cole o código da sessão (ou o link do convite).".into());
                return;
            }
            if let Some(mut c) = viewer.borrow_mut().take() {
                let _ = c.kill();
                let _ = c.wait();
            }
            let exe = std::env::current_exe().unwrap_or_else(|_| "native.exe".into());
            match std::process::Command::new(exe).args(["--server", &server, "--watch", &code, "--name", a.get_name().trim()]).stdin(std::process::Stdio::null()).spawn() {
                Ok(c) => {
                    *viewer.borrow_mut() = Some(c);
                    a.set_status(format!("Abrindo a sessão {code} numa janela própria…").into());
                }
                Err(e) => a.set_status(format!("Não deu para assistir: {e}").into()),
            }
        });
    }

    app.set_chat(CHAT.with(|c| c.clone()).into());
    {
        let child = child.clone();
        app.on_volume(move |id, v| {
            VOLS.with(|m| m.borrow_mut().insert(id.to_string(), v));
            if let Some(c) = child.borrow_mut().as_mut() {
                cmd(c, json!({"cmd": "voice", "volume": {"id": id.as_str(), "v": v}}));
            }
        });
    }
    {
        let (child, weak) = (child.clone(), app.as_weak());
        app.on_send_chat(move || {
            let (mut c, Some(a)) = (child.borrow_mut(), weak.upgrade()) else { return };
            if let (Some(c), false) = (c.as_mut(), a.get_draft().trim().is_empty()) {
                cmd(c, json!({"cmd": "chat", "text": a.get_draft().as_str()}));
                a.set_draft("".into());
            }
        });
    }
    {
        let (child, weak) = (child.clone(), app.as_weak());
        app.on_rename(move || {
            let (mut c, Some(a)) = (child.borrow_mut(), weak.upgrade()) else { return };
            if let Some(c) = c.as_mut() {
                cmd(c, json!({"cmd": "rename", "name": a.get_new_name().as_str()}));
                a.set_new_name("".into());
            }
        });
    }
    {
        let child = child.clone();
        app.on_act(move |action, id| {
            if let Some(c) = child.borrow_mut().as_mut() {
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
    if mode == Render::Swapchain {
        let t = slint::Timer::default();
        let (weak, tx) = (app.as_weak(), tx.clone());
        let mut child_hwnd: Option<HWND> = None;
        let mut last = RECT::default();
        t.start(slint::TimerMode::Repeated, Duration::from_millis(250), move || {
            let Some(a) = weak.upgrade() else { return };
            let h = match child_hwnd {
                Some(h) => h,
                None => {
                    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                    let wh = a.window().window_handle();
                    let Ok(RawWindowHandle::Win32(w)) = wh.window_handle().map(|h| h.as_raw()) else { return };
                    let parent = HWND(w.hwnd.get() as _);
                    let h = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::w!("STATIC"), PCWSTR::null(), WS_CHILD | WS_VISIBLE | WS_DISABLED, 0, 0, PW as i32, PH as i32, Some(parent), None, None, None).unwrap() };
                    let _ = tx.send(Msg::Hwnd(h.0 as isize));
                    child_hwnd = Some(h);
                    h
                }
            };
            let s = a.window().scale_factor();
            let (x, y) = ((a.get_preview_x() * s).round() as i32 + 1, (a.get_preview_y() * s).round() as i32 + 1);
            let (w, hh) = ((PW as f32 * s).round() as i32 - 2, (PH as f32 * s).round() as i32 - 2);
            let r = RECT { left: x, top: y, right: w, bottom: hh };
            if r != last {
                last = r;
                unsafe {
                    let _ = SetWindowPos(h, None, x, y, w, hh, SWP_NOZORDER | SWP_NOACTIVATE);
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
    for c in [&child, &viewer] {
        if let Some(mut c) = c.borrow_mut().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
    std::process::exit(0); // the capture thread and WGC callbacks die with the process
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codecs_parse() {
        for c in super::CODECS {
            assert!(crate::encode::Codec::parse(c).is_some(), "{c}");
        }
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
}
