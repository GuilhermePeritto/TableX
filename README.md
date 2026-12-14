# TableX

KVM por rede: um monitor, um teclado, um mouse e um fone para duas máquinas
(Windows ⇄ macOS). O mesmo app, com a mesma interface, roda nos dois sistemas;
cada instância pode compartilhar a própria tela e controlar a outra.

Meta principal: **< 16 ms** de latência adicionada no vídeo e **< 2 ms** no
input, em LAN cabeada.

## Estrutura

| Crate | Função |
|---|---|
| `crates/proto` | Protocolo comum (mensagens de controle, input em HID usage, cabeçalho de vídeo) |
| `crates/net` | QUIC simétrico: todo peer escuta e disca da mesma porta (UDP 47300), TLS mútuo com fingerprint |
| `crates/session` | Máquina de estados do peer (controlando / compartilhando, ao mesmo tempo) + sincronização de relógio |
| `crates/capture` | Captura de tela — ScreenCaptureKit / DXGI |
| `crates/codec` | Encode/decode por hardware — VideoToolbox / Media Foundation |
| `crates/render` | Apresentação sem vsync — Metal / D3D11 |
| `crates/input` | Captura e injeção de teclado/mouse — CGEventTap+CGEventPost / hooks+SendInput |
| `crates/audio` | Áudio do sistema e microfone |
| `crates/clipboard` | Clipboard |
| `app` | Binário `tablex` com a UI (egui, idêntica nos dois SOs) |

Cada crate de plataforma tem um trait comum em `lib.rs` e uma implementação em
`macos.rs` / `win.rs`.

## Gerar o app do Mac

```sh
cargo app                      # gera dist/TableX.app e dist/TableX-<versão>.dmg (no Windows: dist/TableX.exe)
open dist/TableX.app
```

Copie `dist/TableX.app` para `/Applications` se quiser. Sem certificado o app é
assinado ad hoc e o macOS pede as permissões (Gravação de Tela, Acessibilidade)
de novo a cada build; com um certificado Apple Development elas ficam:
`TABLEX_SIGN_IDENTITY="Apple Development: …" cargo app`.

## Rodar

```sh
cargo run -p tablex            # nas duas máquinas
cargo test                     # testes
```

Na interface, digite o nome, o código ou o IP da outra máquina (ou escolha na
lista "dispositivos na rede") e clique em **Conectar**. Libere a porta UDP 47300
no firewall (no Windows, aceite o aviso do Defender para redes privadas).

Requisitos: macOS 13+ (permissão de Gravação de Tela); Windows 10 1903+ com
Rust/MSVC (`rustup` + Visual Studio Build Tools). HEVC no Windows exige encoder
de GPU e a extensão "HEVC Video Extensions"; sem ela o TableX usa H.264.

### Medir latência

```sh
tablex bench --synthetic       # padrão sintético, sem permissão
tablex bench --seconds 8       # tela real
TABLEX_SYNTHETIC=1 tablex      # app compartilhando o padrão sintético
```

### Ver a interface sem abrir o app

```sh
cargo test -p tablex snapshots -- --ignored   # PNGs em target/snapshots/
```

## Estado

- [x] Fase 1 — workspace, protocolo, rede QUIC simétrica, sessão, UI
- [x] Fase 2 — vídeo (captura, encode, FEC, decode, present) — macOS validado; Windows implementado, falta validar em máquina real
- [x] UI nova (igual nos dois SOs), configurações persistentes, código de acesso, descoberta mDNS
- [ ] Fase 3 — input, hotkey KVM, cursor local, clipboard
- [ ] Fase 4 — áudio e microfone
- [ ] Fase 5 — descoberta mDNS, pareamento, tray, multi-monitor, instaladores
- [ ] Fase 6 — tela de login/UAC, drivers de áudio próprios, USB, relay
