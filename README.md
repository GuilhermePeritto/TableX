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

## Gerar os instaladores

```sh
cargo app      # Mac: dist/TableX.app, dist/TableX-<versão>.dmg e o -mac.zip do atualizador
               # Windows: dist/TableX.exe e dist/TableX-Setup-<versão>.exe
```

No Windows o instalador precisa do Inno Setup 6 (`winget install JRSoftware.InnoSetup`).
Ele instala por usuário em `%LOCALAPPDATA%\Programs\TableX`, sem pedir administrador.
No Mac o app é assinado ad hoc e identificado por `app.tablex.TableX`, então as
permissões continuam valendo entre versões. Com certificado:
`TABLEX_SIGN_IDENTITY="Apple Development: …" cargo app`.

## Publicar uma versão (atualização automática)

```sh
cargo release 0.2.0
```

O comando troca a versão no `Cargo.toml`, faz o commit, cria a tag `v0.2.0` e envia
para o GitHub. O workflow `release.yml` gera o DMG/zip do Mac (Apple Silicon e Intel)
e o instalador do Windows, e publica a release com o `SHA256SUMS`. Os apps instalados
procuram versões novas ao abrir e a cada 6 horas, em Configurações › Sobre. Eles
baixam e conferem o hash, e no reinício trocam o app (Mac) ou rodam o instalador em
modo silencioso (Windows).

Logs: `~/Library/Application Support/TableX/tablex.log` (Mac) e
`%APPDATA%\TableX\tablex.log` (Windows).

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

## Jogos

Durante a sessão, `Ctrl+Alt+Shift+F11` (ou o botão de controle na barra) liga o
**modo jogo**: o mouse fica preso e só o movimento dele é enviado, então a câmera
gira sem parar na borda da tela. O mesmo atalho desliga. Os dois computadores
precisam desta versão.

## Autoteste

Os dois computadores precisam rodar a **mesma versão** (o protocolo mudou depois da
0.3.0; o app avisa para atualizar o outro lado).

Em Configurações, **Testar este computador** (ou `tablex selftest` no terminal)
verifica monitores, vídeo, uma sessão completa entre dois TableX no próprio
computador (sem mexer no teclado, no mouse nem na área de transferência), teclado,
som do sistema, reprodução e microfone, e diz o que falha em cada computador
(Ok / Aviso / Falha). O relatório fica salvo na pasta de dados do app, ao lado do
`tablex.log`. Para o teste de Mac, rode pelo app
(`open -n -W dist/TableX.app --args selftest`), que é quem tem as permissões.

Só a sessão completa, com fps e latência: `tablex bench --session --seconds 5`.

## Microfone TableX

No Mac, o microfone do Windows aparece como o dispositivo de áudio **TableX**
(driver AudioServerPlugIn em `mac-driver/`, gerado por `scripts/bundle-macos.sh`).
Escolha "TableX" como microfone no Meet/Zoom. O driver só é instalado quando você
clica em **Instalar** no autoteste (a senha de administrador é pedida uma vez).

Para desinstalar:

```sh
sudo rm -rf /Library/Audio/Plug-Ins/HAL/TableXAudio.driver && sudo killall coreaudiod
```

## Estado

- [x] Fase 1 — workspace, protocolo, rede QUIC simétrica, sessão, UI
- [x] Fase 2 — vídeo (captura, encode, FEC, decode, present) — macOS validado; Windows implementado, falta validar em máquina real
- [x] UI nova (igual nos dois SOs), configurações persistentes, código de acesso, descoberta mDNS
- [ ] Fase 3 — input, hotkey KVM, cursor local, clipboard
- [ ] Fase 4 — áudio e microfone
- [ ] Fase 5 — descoberta mDNS, pareamento, tray, multi-monitor, instaladores
- [ ] Fase 6 — tela de login/UAC, drivers de áudio próprios, USB, relay
