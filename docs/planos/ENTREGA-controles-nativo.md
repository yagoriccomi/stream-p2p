# ENTREGA — controles-nativo

| Campo | Valor |
|---|---|
| **Tarefa** | `controles-nativo` |
| **Plano** | [`PLANO-controles-nativo.md`](PLANO-controles-nativo.md) |
| **Modo** | 🔁 Loop |
| **Data** | `2026-11-26` |
| **Branch / Commits** | `feature/app-nativo-pixel-19` — `e848380`, `a72926f`, `e12f077`, `e3e4029`, `ba2f929` |
| **Status** | ⚠️ Entregue com pendências (ressalva `ov-connecting-1` no `pixel-all.py` e validação humana pendente) |

---

## 1. O que foi feito

Os 14 controles copiados da UI web que estavam sem ação no app nativo foram resolvidos conforme `answers/2026_11_25 app-nativo-pixel 001.md`:

- **Ocultados no app real:** botão "App Windows" + aviso na Home (`show-download: false`) e botão "Buscar" atualização em Ajustes (`show-app-check: false`), preservando defaults `true` nos componentes Slint para não quebrar o comparador pixel a pixel.
- **Ligados ponta a ponta:** volume (0..400%) e mudo do stream assistido; seletor de microfone e ganho (0..200%); regras da sala (`locked`, `autoApprove`, `presenterCanPass`) e "Encerrar sala"; "Som da tela" antes de começar e ao vivo; abas Monitor/Janela e edição manual de Upload; seletor de Atraso (`auto`, `80`, `150`, `300`).

## 2. Arquivos alterados

| Arquivo | Mudança |
|---|---|
| `native/src/viewer.rs` | Alterado: comando `streamAudio` (`volume` 0..4, `muted`) e aplicação de ganho/mudo no PCM |
| `native/src/audio.rs` | Alterado: `set_enabled(&mut self, on: bool)` para alternar áudio da tela ao vivo |
| `native/src/main.rs` | Alterado: `--latency` e comandos stdin `settings`, `end`, `setLatency`, `streamAudio` |
| `native/src/voice.rs` | Alterado: `inputs()`, seleção de `micDev` e ganho `micGain` (0..2) no PCM + teste unitário |
| `native/ui/home.slint` | Alterado: propriedade `show-download` (default `true`) |
| `native/ui/drawers.slint` | Alterado: propriedade `show-app-check` (default `true`) |
| `native/ui/app.slint` | Alterado: `show-download: false`, `show-app-check: false` e repasse de props/callbacks |
| `native/src/ui.rs` | Alterado: ligação de todos os callbacks, stdin do viewer, lista de mics, filtro Monitor/Janela, upload manual e ciclo de latência |
| `docs/planos/PARIDADE-app-nativo.md` | Alterado: seção final atualizada registrando a resolução dos controles |
| `docs/planos/PLANO-controles-nativo.md` | Criado: plano de execução em 4 fatias (19a–19d) |
| `docs/planos/ENTREGA-controles-nativo.md` | Criado: este relatório |

## 3. Como validar

1. Rodar a suíte Rust em `native/`.
2. Gerar build release e abrir `native.exe` lado a lado com a web (Ticket 06).
3. Conferir na Home que "App Windows" e aviso não aparecem; em Ajustes > Atualizar, que "Buscar" não aparece; e testar volume/mudo como espectador, troca de mic + ganho, regras da sala + encerrar como dono, som da tela antes/ao vivo, abas Monitor/Janela, Upload manual e seletor de Atraso.

**Comandos:**

```bash
cargo test --manifest-path native/Cargo.toml
cargo build --release --manifest-path native/Cargo.toml
NODE_PATH=S:/Projetos/stream-p2p/node_modules python native/tools/pixel/pixel-all.py --web S:/Projetos/stream-p2p/web
```

## 4. Verificações executadas

- [x] Build — `cargo build --release` passou sem erros em `feature/app-nativo-pixel-19`
- [x] Testes — `cargo test` passou: **84 passed; 0 failed**
- [x] Verificação independente (`verification`) — **PASS** (incluiu probe de protocolo WS/stdin para presenter e viewer)
- [ ] `pixel-all.py` — retornou `rc=1` por um único recorte: `palco/conectando` `ov-connecting-1` em **12.61%** (teto `EXC` = `12.5%`, antialias de fonte fora das telas tocadas). Todas as telas alteradas (`home/*`, `ajustes/*`) passaram. Não foi re-executado sobre a base `cc229ed` para confirmar se já ocorria antes.
- [ ] Aplicação subiu e comportamento foi conferido por humano — **não verificado**: testes automatizados não exercitam a janela Slint nem áudio real (microfone físico e volume/mudo ouvidos por pessoa).

## 5. ⚠️ Premissas assumidas (revisar)

| # | Premissa | Por quê | Como mudar se estiver errada |
|---|---|---|---|
| P1 | `show-download` e `show-app-check` têm default `true` nos componentes Slint e viram `false` só no `App` real (`app.slint`) | Mantém `pixel-all.py` comparando contra a web sem alterar `capture-web.mjs` | Ajustar flag em `pixel.rs` e atualizar referência web |
| P2 | Fatias 19a–19d executadas por subagentes `medio` em worktrees paralelas | Cada fatia segue convenções já existentes no módulo | Nenhuma mudança necessária (revisadas e integradas) |

## 6. Decisão visual

- **Mockup:** não — layout já é cópia pixel a pixel da web (`web/` e `native/ui/*.slint`).
- **`design-de-interface-projeto`:** não aplicável.

## 7. Pendências e fora de escopo

- **Não verificado em runtime real:** abertura da janela Slint, troca física de microfone, audição real de volume/mudo do stream e validação visual humana (Ticket 06).
- **`ov-connecting-1` (12.61% vs 12.5%):** fora das telas editadas; avaliar se já falha em `cc229ed` ou se merece ajuste do teto em `EXC` (`native/tools/pixel/pixel-all.py`).
- **`option-toggled("ns"|"ec")`:** fora da lista de 14 controles pendentes decididos.
- **Worktrees extras:** existem ~13 worktrees `agent-*` em `.openclaude/worktrees/` + worktrees `stream-p2p-ctrl-{a,b,c,19}` — limpeza aguarda confirmação explícita do usuário.
- **Git:** sem push, sem PR e sem merge em `main` (regra do usuário).

## 8. Próximo passo natural

1. Ticket 06 — validação humana rodando `native.exe` lado a lado com a web (`.scratch/app-nativo-pixel/06-validacao-humana.md`).
2. Opcional: confirmar limpeza das worktrees temporárias (`agent-*` e `stream-p2p-ctrl-*`).

## 9. Rastreabilidade

- **Jira:** não aplicável (repositório sem Jira)
- **Arquivo de regras do projeto (`CLAUDE.md`):** não alterado (regra do usuário)
