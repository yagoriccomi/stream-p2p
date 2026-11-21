# Entrega: app nativo pronto para testes

Branch `feature/app-nativo`, HEAD `76cf5be`. Commits só locais: sem push e sem merge no main.

## Verificado
- `cargo build --release` e `cargo test --release`: 75 testes.
- `server/ws-limit.test.js` (correção do bug de mensagens acima de 64 KB).
- e2e `native-1a`, `native-1a --priority` com teto de 1500 kbps, `native-6a-voz` e `native-6b-chat`: todos com saída 0.
- Paridade com o app Tauri em `PARIDADE-app-nativo.md`: 42 itens feitos e 4 que deixam de existir. As 92 refs conferem com o código.

## Não verificado ou falhando
- native-2: a latência sai `null`. A falha já existia antes do merge 3c. Causa provável: `GetFrameStatistics` sem dados quando roda sem janela visível. Não confirmado.
- native-3: o salto mede 84–92 ms, acima da meta.
- native-4: não volta a 1080p dentro do prazo.
- A UI nunca foi vista por um humano. Ver `VALIDACAO-HITL-app-nativo.md`.
- Encoders AMD e Intel: as correções levantadas em P1 não foram implementadas e as fontes não foram verificadas.
- No modo fps a 1500 kbps, o app usa só 500–700 kbps, e a imagem fica mais borrada.
- O teto pós-colapso fica fixo em 30 s.
- A miniatura (P2) ficou adiada.
- A saída de erro (exit code) de native-6b não foi checada à parte.
