# Nayuta for Windows (TSF text service)

`nayuta_tsf.dll` is the Windows Text Services Framework (TSF) frontend: a pure-Rust COM in-process
server that Windows loads into every application which activates the Nayuta Japanese input profile.
It talks to `nayuta-daemon.exe` over the `nayuta-client` named-pipe transport and renders whatever
`UiUpdate` the daemon returns.

```
frontends/windows/
├── Cargo.toml            # cdylib + rlib, windows 0.61 bindings
├── README.md
├── scripts/
│   ├── build.ps1         # release build into dist\nayuta-windows-x64\
│   ├── install.ps1       # copies to Program Files, registers the TIP
│   └── uninstall.ps1     # reverses install.ps1
└── src/
    ├── lib.rs            # DllMain / DllGetClassObject / DllCanUnloadNow / DllRegister(Un)Server
    ├── client.rs         # lazy nayuta-daemon connection (1 s reconnect cooldown)
    ├── candidate_window.rs # Win32 popup, GDI paint, click-to-select
    ├── display_attr.rs   # 3 TSF display attributes + enumerator
    ├── edit_session.rs   # surrounding-context read + UiUpdate render edit sessions
    ├── guids.rs          # stable COM/TSF GUIDs (never change after a release)
    ├── keys.rs           # VK → KeyEvent translation and OnTestKeyDown decision
    ├── layout.rs         # DPI-aware candidate geometry and hit-testing
    ├── log.rs            # tracing subscriber → %LOCALAPPDATA%\nayuta\tsf.log + OutputDebugStringW
    ├── register.rs       # HKCR class, TSF profile, TIP categories
    ├── text.rs           # UTF-16 helpers, preedit flattening, context capping
    ├── timer.rs          # one-shot live-conversion timer (message-only window)
    └── tsf.rs            # NayutaTextService (TIP, sinks) + IClassFactory
```

## Requirements

- Windows 10 1903 or newer (x64), Windows 11 recommended.
- Rust 1.80+ with the `x86_64-pc-windows-msvc` target (`rustup target add x86_64-pc-windows-msvc`).
- An MSVC toolchain (Visual Studio 2022 Build Tools, "Desktop development with C++").
- PowerShell 5.1 or PowerShell 7.

## Build

```powershell
# from the repository root
pwsh -File frontends\windows\scripts\build.ps1
```

The script builds release binaries and assembles a ready-to-install tree:

```
dist\nayuta-windows-x64\
├── nayuta-daemon.exe
├── nayuta-cli.exe
├── nayuta-settings.exe
├── nayuta_tsf.dll
├── install.ps1            # bundled so the tree can be zipped and installed elsewhere
├── uninstall.ps1
├── README.md
├── onnxruntime.dll        # optional, enables ONNX reranking
└── assets\dict, assets\model
```

`onnxruntime.dll` is not vendored in this repository: drop the 1.20+ win-x64 ONNX Runtime DLL next
to `nayuta-daemon.exe` (or into the repository root before running `build.ps1`, which copies it when
present). Without it the daemon starts in `Degraded` mode and uses the dictionary plus bigram
scoring only.

## Install

```powershell
# elevated PowerShell
pwsh -File frontends\windows\scripts\install.ps1
```

When `-SourceDir` is omitted, `install.ps1` uses the directory it lives in if `nayuta_tsf.dll` sits
next to it (an unzipped CI bundle), and otherwise `dist\nayuta-windows-x64` in the repository root.
It copies that tree to `C:\Program Files\Nayuta` (override with `-InstallDir`), grants
`ALL APPLICATION PACKAGES` and `ALL RESTRICTED APPLICATION PACKAGES` read and execute on that
directory with `icacls`, registers the text service with `regsvr32 /s`, adds `nayuta-daemon.exe` to
`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, and starts the daemon hidden.

After installing, open **Settings → Time & language → Language & region**, add (or open) **日本語**,
and make sure **Nayuta** is listed under *Keyboards*. Then:

| Keys | Action |
| --- | --- |
| `半角/全角` / `Alt` + `` ` `` | toggle Japanese input |
| romaji | hiragana composition with live conversion |
| `Space` | convert (or pick the next candidate) |
| `Shift` + `Space` | pick the previous candidate |
| `Enter` | commit |
| `Esc` | cancel the composition |
| `↑` `↓` / `1`–`9` / click | choose a candidate |

## Test

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --target x86_64-pc-windows-msvc --workspace --exclude nayuta-ibus -- -D warnings
```

`nayuta-tsf` keeps everything that can be tested without Windows in OS-independent modules
(`keys`, `text`, `layout`, `guids`, `client`), so those unit tests also run on Linux and macOS CI.

## Logging

`nayuta_tsf.dll` installs its own `tracing` subscriber (there is no console inside the host app), so
every diagnostic event goes to:

- `%LOCALAPPDATA%\nayuta\tsf.log` (created on demand; falls back to `%TEMP%\nayuta-tsf.log`), and
- `OutputDebugStringW`, i.e. Sysinternals DebugView.

Lines are `YYYY-MM-DD HH:MM:SS.mmm [pid] LEVEL target: fields` and are flushed immediately. The
subscriber is installed once, from `DllGetClassObject` (and idempotently from
`NayutaTextService::activate`) — never from `DllMain`, whose loader lock must not open files.

The default level is `debug`; override it in the host application's environment with
`NAYUTA_TSF_LOG=error|warn|info|debug|trace|off`. A quick triage from a log:

| Line | Meaning |
| --- | --- |
| `nayuta_tsf logging started` | The DLL loaded and the logger works at all. |
| `advised ITfKeyEventSink` | TSF will call `OnKeyDown`/`OnTestKeyDown`. If missing, the TIP was activated but is not receiving keys (`AdviseKeyEventSink failed` says why). |
| `OnTestKeyDown … eat=false` | The IME saw the key but chose to pass it through: compare `open`, `composing`, `translated`. |
| `OnKeyDown: no daemon update` | The daemon was unreachable for that key, so raw text went to the app. |
| `connected to nayuta-daemon` | The named-pipe connection succeeded; the daemon is not the problem. |
| `TSF rejected the render edit session` | The daemon answered but the host refused the edit session (`TF_ES_SYNCHRONOUS` / read-only context). |

## Troubleshooting

**The service does not appear in the language list.** `regsvr32` reports a failure: run it from an
elevated prompt and check the exit code. Registration writes `HKCR\CLSID\{8C4D3B2A-…}`, the input
profile and five TIP categories; a partial failure rolls the whole registration back.

**Notepad, Edge or other UWP/AppContainer apps ignore the IME.** AppContainer processes can only
load a DLL they can read, and they can only use a TIP registered under
`GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT`. Verify both:

```powershell
icacls "C:\Program Files\Nayuta" | Select-String "APPLICATION PACKAGES"
```

Each line must show `*S-1-15-2-1:(OI)(CI)(RX)` (ALL APPLICATION PACKAGES) and
`*S-1-15-2-2:(OI)(CI)(RX)` (ALL RESTRICTED APPLICATION PACKAGES). Re-run `install.ps1` after copying
files by hand, because `icacls` only runs on the install directory it manages.

**Typing does nothing / input falls back to the plain keyboard.** The daemon is not reachable, so
the service deliberately passes every key through. Check that `nayuta-daemon.exe` runs and that
`nayuta-cli.exe status` answers:
```powershell
Get-Process nayuta-daemon -ErrorAction SilentlyContinue
& "C:\Program Files\Nayuta\nayuta-cli.exe" status
```

The text service resolves the daemon from its own directory (`GetModuleFileNameW` on the module
handle captured in `DllMain`), not from the host executable, and it retries the connection at most
once per second.

**Candidates appear in the wrong place.** The popup is DPI-aware and clamped to the monitor work
area, flipping above the caret near the bottom edge. Per-monitor DPI changes take effect on the next
composition.

**The ONNX stage never runs.** `onnxruntime.dll` is loaded dynamically from the daemon's directory;
if it is missing, `nayuta-cli.exe status` reports `Degraded`.

**Uninstall** (elevated):

```powershell
pwsh -File frontends\windows\scripts\uninstall.ps1
```

User data in `%LOCALAPPDATA%\nayuta` and `%APPDATA%\nayuta` is preserved; delete those folders to
reset the learned dictionary.

## Design notes

- Nothing panics across a COM or DLL boundary: every vtable method returns an `HRESULT` and the DLL
  entry points are wrapped in `catch_unwind`.
- The service never takes focus: the candidate window is a `WS_EX_NOACTIVATE` popup that answers
  `WM_MOUSEACTIVATE` with `MA_NOACTIVATE`.
- The live-conversion timer is a hidden `HWND_MESSAGE` window on the TSF STA thread, so `WM_TIMER`
  can open an edit session directly with no COM marshalling.
- `OnTestKeyDown` is side-effect free by construction: it only consults modifier state, the
  open/closed flag and whether a composition is active.
