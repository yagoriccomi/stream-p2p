# PARIDADE — app-nativo (fatia 11, rascunho)

Fonte: [r10] `.scratch/app-nativo-vs-enxuto/research/10-paridade-tauri.md`. Uma linha por item, na mesma ordem.

Evidência = `arquivo:linha` no HEAD da branch `feature/app-nativo`, caminhos em `native/src/`. Itens de servidor (tipo **c** em [r10]) contam como feitos: servidor e protocolo não mudam [11].

| # | Item [r10] | Estado | Evidência |
|---|---|---|---|
| 1 | Listar telas/janelas com miniatura | feito | `native/src/ui.rs:584` (EnumWindows), `ui.rs:512` (`Src`). Ressalva: lista + prévia ao vivo da fonte escolhida; não tem miniatura por item |
| 2 | Picker escondido do Chromium | some | Captura direta por WGC, sem Chromium [ADR §2.1]; `native/src/capture.rs:63` |
| 3 | Captura de vídeo | feito | `native/src/capture.rs:63` (WGC monitor/HWND); e2e `e2e/native-1a.js` |
| 4 | Trocar fonte ao vivo (`replaceTrack`) | feito | `native/src/main.rs:726` (`{"cmd":"source"}`: mesmos peers, captura nova; doc em `main.rs:11-12`) |
| 5 | Áudio do sistema WASAPI loopback | feito | `native/src/sysaudio.rs:179` (`start`), `audio.rs:160`; e2e `native-1a.js` |
| 6 | Ponte áudio→track (fila) | feito | `native/src/audio.rs:2` (pacote de 20 ms, silêncio nos buracos) |
| 7 | Áudio só da janela (HWND) | feito | `native/src/audio.rs:158` (`sysaudio::start` com `Some(h)`) |
| 8 | Exclusão de apps do áudio | feito | `native/src/sysaudio.rs:56` (`set_exclude`), `audio.rs:131-135`, `audio.rs:162`; `ui.rs:1169` (`--exclude`) |
| 9 | Listar sessões de áudio | feito | `native/src/sysaudio.rs:147` (`list_sessions`), usado na tela em `ui.rs:1316` |
| 10 | Transmitir aos filhos (offer, codec, bitrate, SDP) | feito | `native/src/main.rs:131` (`--codec`), `main.rs:444` (bitrate ao vivo); fatias 1a, 7a, 8d PASS |
| 11 | Assistir (`acceptFrom`, jitter) | feito | `native/src/main.rs:118` (`--watch`), `viewer.rs:49` (PLI ≤ 1/500 ms), `viewer.rs:76` (jitter); e2e `e2e/native-2.js` |
| 12 | Repassar na árvore | feito | `native/src/viewer.rs:8-12` (relay aos filhos, fatia 3; 720p por filho, fatia 4); e2e `e2e/native-3.js`, `native-4.js` |
| 13 | Montagem da árvore e cota | feito | Servidor, `server/topology.js`, não muda |
| 14 | Prioridade qualidade/balanceado/fps | feito | `native/src/main.rs:290-321` (`Priority`, `degrade`), aplicada em `main.rs:810`; seletor via `--priority` (`ui.rs:1170`); escada em `rung.rs` |
| 15 | Codec preferido, atraso automático | feito | Codec: `native/src/main.rs:131`, `decode.rs:32` (SDP só com decoders que abrem). Atraso: alvo vindo do servidor (`viewer.rs:76-77`; ponytail: sem correção de deriva) |
| 16 | Recuperar conexão (10 s, `recover`) | feito | `native/src/net.rs:212`, `main.rs:1111` (re-offer) |
| 17 | WS com reconexão + voltar à sessão | feito | `native/src/ws.rs:13` (backoff 1/2/4/5 s), `main.rs:545` (`join` de volta); relay em `viewer.rs:541` |
| 18 | Remoção de conexão fantasma | feito | Servidor; o nativo manda `device` estável (`native/src/main.rs:162`) |
| 19 | Heartbeat WS (ping/isAlive) | feito | Servidor, não muda |
| 20 | Heartbeat de status do app | feito | `native/src/shell.rs:57` (`write_status`), lido por `--status` |
| 21 | Métricas (kbps, fps, RTT, `srcStats`) | feito | `native/src/main.rs:656` (`stats`), `main.rs:988-991` (`srcStats`) |
| 22 | Speedtest de upload | feito | `native/src/speedtest.rs:17` (`measure`), chamado em `ui.rs:1140`; resultado vai como `--upload` (`ui.rs:1171`) |
| 23 | Voz (mesh, AEC/NS, PTT V) | feito | `native/src/voice.rs:41`; e2e `e2e/native-6a-voz.js`. Ressalva: teste de eco com alto-falante precisa de humano |
| 24 | Mixer, volume por pessoa, boost, `setSinkId` | feito | Volume por pessoa `native/src/ui.rs:71`; boost até 200 % `ui.rs:170`; saída `ui.rs:175` (`output-index`), `ui.rs:1268` |
| 25 | Chat, renomear, sair, encerrar | feito | `native/src/room.rs:2-12`, `main.rs:643` (`ended`); "sair" = parar (`ui.rs:342`); e2e `e2e/native-6b-chat.js` 8/8 |
| 26 | Pedir/passar a vez, pausar | feito | Passar a vez `native/src/ui.rs:188`; pedir a vez `main.rs:688`; pausar `main.rs:698` |
| 27 | Moderação (silenciar, remover, banir, `CAN`) | feito | `native/src/room.rs:4`, `room.rs:31` (inclui `promote`/`transferOwner`), `ui.rs:73`; e2e `native-6b-chat.js` |
| 28 | Criar/entrar por código | feito | `native/src/cli.rs:136` (`create`), `main.rs:545` (`join`); `cli.rs` (`--create/--join`) |
| 29 | Copiar link de convite | feito | `native/src/shell.rs:251` (bandeja e `--copy-invite`) |
| 30 | Deep link `streamp2p://join` | feito | `native/src/cli.rs:194` (teste), `installer/installer.nsi:10` |
| 31 | Link do Discord (token de dono) | feito | Servidor, não muda |
| 32 | Identidade: `device` + apelido | feito | `native/src/main.rs:162` (`%LOCALAPPDATA%\stream-p2p
ative-device.txt`). Migrar o `device` do Tauri: fatia 12 |
| 33 | ICE/TURN (credencial REST, renova) | feito | `native/src/turn.rs:105` (`/ice.json`), `net.rs:180` (`renew`), `turn.rs:42` (TCP/TLS). Ressalva: TLS 443 só com teste de unidade; TURN fora: pendente (fatia 8b) |
| 34 | Bandeja (ícone ao vivo, parar, silenciar mic, copiar) | feito | `native/src/shell.rs:159` (`tray`); "Silenciar mic" ligado à voz (`shell.rs:250` → `ui::toggle_mic`). Conferir à mão |
| 35 | Instância única + repassar argumentos | feito | `native/src/shell.rs:114` (mutex), `shell.rs:139` (`forward`) |
| 36 | Estado da janela | feito | `native/src/ui.rs:1001-1013` (`placement_file`, `restore_placement`) |
| 37 | CLI com testes | feito | `native/src/cli.rs:165` em diante (`cargo test`) |
| 38 | Servidor configurável (`server.txt`) | feito | `native/src/shell.rs:76`, `installer.nsi:10` (`/SERVER=`). Migração do Tauri: fatia 12 |
| 39 | Flags do WebView2 | some | Sem WebView2 [ADR §2.1]. Obs.: `native/src/cli.rs:158` ainda monta `--disable-features=…msSmartScreenProtection`, sobra do Tauri |
| 40 | Permissões IPC para origem remota | some | Sem página remota nem IPC [ADR §2.1] |
| 41 | Instalador NSIS (por usuário, pt-BR, `/SERVER=`) | feito | `installer/installer.nsi`, `installer/build.ps1`; desinstalador corrigido em `41f513d` |
| 42 | Atualização assinada (minisign, `latest.json`) | feito | `native/src/update.rs:11` (mesmo endpoint), `update.rs:44` (`verify`) |
| 43 | SmartScreen | feito | Sem mudança: passo a passo em `/download` [ADR §2.9]; só certificado resolve |
| 44 | PWA/service worker | some | Só no navegador; a web/PWA continua [ADR §1] |
| 45 | `/download`, Worker que acorda o Render | feito | Servidor/Worker, não muda. Apontar o `/download` para o nativo: fatia 12 |
| 46 | Bot do Discord | feito | Servidor, não muda |

**Contagem:** feito 42 · some 4 · pendente 0 · falta 0.

**Antes de fechar a fatia:** as evidências estão em branches empilhadas e ainda não juntadas. Conferir de novo depois do merge, porque itens como o 34 (mic na bandeja × voz da 6a) só fecham juntos.

## Controles só da web, visíveis no app e ainda sem ação (resolvido na fatia 19)

Todos os 14 controles pendentes da tela pixel a pixel foram resolvidos na fatia 19:

- **Ocultos no `App`** (2): `download-app` (`HomeScreen` com `show-download: false`) e `app-check` (`SettingsDrawer` com `show-app-check: false`, versão exibida via `app-version`).
- **Ligados ponta a ponta** (12): `stream-volume-changed`, `stream-mute-toggled` (stdin `streamAudio` no viewer), `pick-mic`, `mic-gain-changed` (`voice::inputs()` + `micDev`/`micGain` em `voice_cmd`), `rule-toggled` (`settings` no presenter/viewer + sync de `is-owner`/`rule-*`), `end-all` (`end` no presenter/viewer), `audio-toggled` (2×: antes via `--audio off` e ao vivo via `streamAudio`), `category-changed` (filtro Monitor/Janela com `monitor-count`/`window-count`), `upload-edited` (parse/clamp/persistência + sync de `upload-input`) e `pick-latency` (ciclo `auto`/`80`/`150`/`300`, `--latency` e `setLatency`).
