# PARIDADE — app-nativo (fatia 11, rascunho)

Fonte: [r10] `.scratch/app-nativo-vs-enxuto/research/10-paridade-tauri.md`. Uma linha por item, na mesma ordem.

Evidência = `<worktree> arquivo:linha` no HEAD da branch (`2` assistir, `7b` codecs assistir, `8d` catálogo, `6b` chat/moderação, `9` instalador, `5b` TURN). Itens de servidor (tipo **c** em [r10]) contam como feitos: servidor e protocolo não mudam [11].

| # | Item [r10] | Estado | Evidência |
|---|---|---|---|
| 1 | Listar telas/janelas com miniatura | feito | `8d ui.rs:227` (EnumWindows), `ui.rs:190` (`Src`). Ressalva: lista + prévia ao vivo da fonte escolhida; não tem miniatura por item |
| 2 | Picker escondido do Chromium | some | Captura direta por WGC, sem Chromium [ADR §2.1]; `8d capture.rs:63` |
| 3 | Captura de vídeo | feito | `8d capture.rs:63` (WGC monitor/HWND); e2e `e2e/native-1a.js` |
| 4 | Trocar fonte ao vivo (`replaceTrack`) | falta | A fonte vai como argumento do processo filho (`8d ui.rs:190` `Src::args`). Seria preciso trocar o `GraphicsCaptureItem` sem derrubar os peers |
| 5 | Áudio do sistema WASAPI loopback | feito | `8d sysaudio.rs:182`, `audio.rs:37`; e2e `native-1a.js` |
| 6 | Ponte áudio→track (fila) | feito | `8d audio.rs:2` (pacote de 20 ms, silêncio nos buracos) |
| 7 | Áudio só da janela (HWND) | falta | `sysaudio::start` aceita `window` (`8d sysaudio.rs:182`), mas `audio.rs:37` passa `None`. Seria preciso passar o `--window` até ele |
| 8 | Exclusão de apps do áudio | falta | `set_exclude` existe (`8d sysaudio.rs:58`), sem chamada nem tela. Seria preciso ligar a uma opção na janela |
| 9 | Listar sessões de áudio | falta | `list_sessions` existe (`8d sysaudio.rs:150`), sem tela. Mesmo trabalho do item 8 |
| 10 | Transmitir aos filhos (offer, codec, bitrate, SDP) | feito | `8d main.rs:92` (`--codec`), `main.rs:442` (bitrate ao vivo); fatias 1a, 7a, 8d PASS |
| 11 | Assistir (`acceptFrom`, jitter) | feito | `7b main.rs:84` (`--watch`), `viewer.rs:32` (PLI ≤ 1/500 ms), `viewer.rs:400`; e2e `e2e/native-2.js` |
| 12 | Repassar na árvore | pendente (fatia 3) | — |
| 13 | Montagem da árvore e cota | feito | Servidor, `server/topology.js`, não muda |
| 14 | Prioridade qualidade/balanceado/fps | falta | Nenhuma ocorrência no nativo, e nenhuma fatia cobre. Seria preciso um seletor e a degradação do `stream.js:181-198` no encoder (resolução × fps) |
| 15 | Codec preferido, atraso automático | feito | Codec: `8d main.rs:92`, `7b decode.rs:32` (SDP só com decoders que abrem). Atraso: alvo vindo do servidor (`7b viewer.rs:44`; ponytail: sem correção de deriva) |
| 16 | Recuperar conexão (10 s, `recover`) | feito | `8d net.rs:122`, `main.rs:690` (re-offer) |
| 17 | WS com reconexão + voltar à sessão | feito | `8d ws.rs:13` (backoff 1/2/4/5 s), `main.rs:331` (`join` de volta). Lado relay: pendente (fatia 3) |
| 18 | Remoção de conexão fantasma | feito | Servidor; o nativo manda `device` estável (`8d main.rs:115`) |
| 19 | Heartbeat WS (ping/isAlive) | feito | Servidor, não muda |
| 20 | Heartbeat de status do app | feito | `9 shell.rs:57` (`write_status`), lido por `--status` |
| 21 | Métricas (kbps, fps, RTT, `srcStats`) | feito | `8d main.rs:433` (`stats`), `main.rs:634` (`srcStats`) |
| 22 | Speedtest de upload | falta | Só `--upload <Mbps>` manual (`8d main.rs:98`). Seria preciso medir contra `server/index.js:61-80` antes do `startStream` |
| 23 | Voz (mesh, AEC/NS, PTT V) | feito | `6b voice.rs:41`; e2e `e2e/native-6a-voz.js`. Ressalva: teste de eco com alto-falante precisa de humano |
| 24 | Mixer, volume por pessoa, boost, `setSinkId` | falta | Volume por pessoa feito (`6b ui.rs:71`). Faltam o boost acima de 100 % e a escolha do dispositivo de saída |
| 25 | Chat, renomear, sair, encerrar | feito | `6b room.rs:2-12`, `ui.rs:780` (`ended`); "sair" = parar (`8d ui.rs:174`); e2e `e2e/native-6b-chat.js` 8/8 |
| 26 | Pedir/passar a vez, pausar | falta | Passar a vez feito (`6b ui.rs:274`). Faltam pedir a vez e pausar (`server/index.js:347-391`) |
| 27 | Moderação (silenciar, remover, banir, `CAN`) | feito | `6b room.rs:4`, `ui.rs:73`; e2e `native-6b-chat.js`. Ponytail: promover/passar a dona, confirmar antes de remover |
| 28 | Criar/entrar por código | feito | `8d main.rs:302,331`; `9 cli.rs` (`--create/--join`) |
| 29 | Copiar link de convite | feito | `9 shell.rs:251` (bandeja e `--copy-invite`) |
| 30 | Deep link `streamp2p://join` | feito | `9 cli.rs:194` (teste), `installer/installer.nsi:10` |
| 31 | Link do Discord (token de dono) | feito | Servidor, não muda |
| 32 | Identidade: `device` + apelido | feito | `8d main.rs:115` (`%LOCALAPPDATA%\stream-p2p\native-device.txt`). Migrar o `device` do Tauri: fatia 12 |
| 33 | ICE/TURN (credencial REST, renova) | feito | `5b turn.rs:105` (`/ice.json`), `net.rs:137` (renova), `turn.rs:48` (TCP/TLS). Ressalva: TLS 443 só com teste de unidade; TURN fora: pendente (fatia 8b) |
| 34 | Bandeja (ícone ao vivo, parar, silenciar mic, copiar) | feito | `9 shell.rs:40`. Ressalvas: "Silenciar mic" ainda não ligado à voz (`9 shell.rs:250`, ponytail até juntar com 6a); conferir à mão |
| 35 | Instância única + repassar argumentos | feito | `9 shell.rs:114` (mutex), `shell.rs:139` (`forward`) |
| 36 | Estado da janela | falta | Nenhuma ocorrência. Seria preciso salvar/restaurar posição e tamanho (`GetWindowPlacement`) num arquivo do app |
| 37 | CLI com testes | feito | `9 cli.rs:173` em diante (`cargo test`) |
| 38 | Servidor configurável (`server.txt`) | feito | `9 shell.rs:75`, `installer.nsi:10` (`/SERVER=`). Migração do Tauri: fatia 12 |
| 39 | Flags do WebView2 | some | Sem WebView2 [ADR §2.1]. Obs.: `9 cli.rs:158` ainda monta `--disable-features=…msSmartScreenProtection`, sobra do Tauri |
| 40 | Permissões IPC para origem remota | some | Sem página remota nem IPC [ADR §2.1] |
| 41 | Instalador NSIS (por usuário, pt-BR, `/SERVER=`) | feito | `9 installer/installer.nsi`, `installer/build.ps1`; desinstalador corrigido em `41f513d` |
| 42 | Atualização assinada (minisign, `latest.json`) | feito | `9 update.rs:11` (mesmo endpoint), `update.rs:44` (`verify`) |
| 43 | SmartScreen | feito | Sem mudança: passo a passo em `/download` [ADR §2.9]; só certificado resolve |
| 44 | PWA/service worker | some | Só no navegador; a web/PWA continua [ADR §1] |
| 45 | `/download`, Worker que acorda o Render | feito | Servidor/Worker, não muda. Apontar o `/download` para o nativo: fatia 12 |
| 46 | Bot do Discord | feito | Servidor, não muda |

**Contagem:** feito 32 · some 4 · pendente 1 · falta 9.

**Antes de fechar a fatia:** as evidências estão em branches empilhadas e ainda não juntadas. Conferir de novo depois do merge, porque itens como o 34 (mic na bandeja × voz da 6a) só fecham juntos.
