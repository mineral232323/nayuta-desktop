# Windows 実機検証 引き継ぎ (HANDOFF)

最終更新: 2026-12-05 / 対象: `feat(windows)` マージ後の `main`

このドキュメントは **Windows 実機を持っているエージェント** が、Nayuta Desktop の Windows TSF
IME を実機で検証し、発見した問題を修正して PR を出すための引き継ぎ資料です。

まず `docs/HANDOFF.md` (プロジェクト全体・ユーザー方針) と `frontends/windows/README.md`
(ビルド/インストール/トラブルシュート) を読んでください。本ドキュメントは **Windows 実機作業** に
限定した手順・チェックリスト・既知リスクをまとめたものです。

---

## 1. 現在の状態 (作業開始時点)

| 項目 | 状態 |
| --- | --- |
| GitHub | `https://github.com/mineral232323/nayuta-desktop` (public) |
| `main` | `3ef100f` — `feat(windows)` を squash マージ済み (PR #3) |
| リモートブランチ | `main` のみ (`feat/linux` / `feat/windows` は削除済み) |
| オープン PR / Issue | 0 / 0 |
| リポジトリ設定 | `delete_branch_on_merge = true` 有効 |
| Windows CI | `main` push で実行中/実行済み (`.github/workflows/windows.yml`) |
| CI Artifact | `nayuta-windows-x64.zip` (約 5.7 MB、30 日保持) — **辞書未同梱** |
| タグ / リリース | なし |
| Linux 側 | fcitx5 / IBus は実機検証済み (`docs/HANDOFF.md` §4 参照) |

> Linux ホストでは `cargo test` / `clippy` / MSVC ターゲット向け clippy は通っているが、
> **TSF DLL は実際の Windows アプリに読み込ませた検証が一切できていない**。今回の作業の中心はここ。

---

## 2. 最初にやること (セットアップ)

### 2.1 リポジトリ取得

```powershell
git clone https://github.com/mineral232323/nayuta-desktop.git
cd nayuta-desktop
git log --oneline -3    # 3ef100f が先頭であること
```

### 2.2 ツールチェーン

```powershell
rustup target add x86_64-pc-windows-msvc
# Visual Studio 2022 Build Tools + "Desktop development with C++" (MSVC, dumpbin, rc)
# PowerShell 5.1 以上 (pwsh 7 推奨)
```

`cargo --version` が 1.80 以上であることを確認。CI は `dtolnay/rust-toolchain@stable`。

### 2.3 辞書アセット (`assets/`) — **最重要**

`assets/` はリポジトリにコミットされていません (`.gitignore` 対象)。Windows 実機には
`scripts/setup_assets.sh` が使えない (bash + 上流 Android リポジトリ前提) ため、**手動で配置**します。

必要なレイアウト (デーモンは exe 隣の `assets/` を自動探索 —
`crates/nayuta-engine/src/assets.rs` の `candidates()`):

```
C:\Program Files\Nayuta\
├── nayuta-daemon.exe
├── nayuta-cli.exe
├── nayuta_tsf.dll
├── nayuta-settings.exe
├── onnxruntime.dll          # 任意 (無いと Degraded = 辞書+bigram のみ)
└── assets\
    ├── dict\
    │   ├── lexicon.ndict    # 必須 (23.8 MB)
    │   ├── bigram.bin       # 23.7 MB
    │   └── english.tsv      # 0.9 MB
    └── model\
        ├── scorer.onnx      # 14.2 MB
        ├── vocab.txt
        └── surface_refiner.onnx   # 任意 (上流 feat/surface-refiner ブランチのみ)
```

Linux ワークスペース `/home/ryouta/orca/workspaces/nayuta-desktop/copepod/assets` は
`/home/ryouta/products/Nayuta/android/app/src/main/assets` へのシンボリックリンク (計 60 MB)。
Windows 実機へは zip / USB / クラウド経由でこの 3 ファイル + 2 ファイルをコピーしてください。
`NAYUTA_ASSETS_DIR` 環境変数で明示指定も可能。

`onnxruntime.dll` は 1.20+ win-x64 を
[ONNX Runtime releases](https://github.com/microsoft/onnxruntime/releases) から取得し、
`nayuta-daemon.exe` の隣に置きます (動的ロード。無い場合 `nayuta-cli status` が `Degraded`)。

---

## 3. ビルドとインストール

```powershell
# リポジトリルートで
pwsh -File frontends\windows\scripts\build.ps1 `
     -OnnxRuntime C:\path\to\onnxruntime.dll
# -> dist\nayuta-windows-x64\ に一式が揃う

# 管理者 PowerShell
pwsh -File dist\nayuta-windows-x64\install.ps1
```

`install.ps1` が行うこと (`frontends/windows/scripts/install.ps1`):

1. 実行中の `nayuta-daemon` を停止
2. `C:\Program Files\Nayuta` へコピー (`-InstallDir` で変更可)
3. `icacls` で `*S-1-15-2-1:(OI)(CI)RX` (ALL APPLICATION PACKAGES) と
   `*S-1-15-2-2:(OI)(CI)RX` (ALL RESTRICTED APPLICATION PACKAGES) を付与
4. `regsvr32 /s nayuta_tsf.dll` で TIP 登録
5. `HKCU\...\Run` に `NayutaDaemon` を追加し、デーモンを hidden 起動

有効化: **設定 → 時刻と言語 → 言語と地域 → 日本語 → キーボード** に `Nayuta` を追加。

> **注意**: `build.ps1` はリポジトリの `assets\` を自動コピーしますが、CI の zip には
> **assets が入っていません** (`windows.yml` の assemble ステップで警告のみ)。CI zip を使う場合は
> 展開後に手動で `assets\` と `onnxruntime.dll` を追加してから `install.ps1` を実行すること。

---

## 4. デーモン単体の動作確認 (IME より先にこれ)

IME のデバッグは難しいので、まずデーモン/CLI が動くことを確認します。

```powershell
Get-Process nayuta-daemon -ErrorAction SilentlyContinue

& "C:\Program Files\Nayuta\nayuta-cli.exe" status
# 期待: engine: ready, has_scorer: true, has_refiner: false
#   (今の assets には scorer.onnx しか無く、surface_refiner.onnx は無いため)

& "C:\Program Files\Nayuta\nayuta-cli.exe" convert --text "きょうはいいてんき"
& "C:\Program Files\Nayuta\nayuta-cli.exe" convert --text "きょうはいいてんき" --json
& "C:\Program Files\Nayuta\nayuta-cli.exe" segments --text "とうきょうにいく"
& "C:\Program Files\Nayuta\nayuta-cli.exe" config path
& "C:\Program Files\Nayuta\nayuta-cli.exe" config show
```

- `engine: degraded` → `onnxruntime.dll` が見つかっていない。配置場所と
  `%ProgramFiles%\Nayuta\onnxruntime.dll` を確認。
- 起動失敗 → `NAYUTA_LOG=debug` を設定して手動起動し、stderr を見る。

Named Pipe 名は `\\.\pipe\nayuta-daemon-<USERNAME>` (`crates/nayuta-proto/src/endpoint.rs`)。
`NAYUTA_SOCKET_PATH` で上書き可能 (テスト用)。

---

## 5. 実機検証チェックリスト

各項目について **期待動作 / 実際の動作 / 再現手順** を記録してください。失敗したら
`docs/HANDOFF_WINDOWS_FINDINGS.md` (新規作成) に追記し、修正後に PR を出します。

### 5.1 登録・表示

- [ ] 「設定 → 時刻と言語 → 言語と地域 → 日本語 → キーボード」に **Nayuta** が出る
- [ ] タスクトレイ/入力インジケータに Nayuta が表示される
- [ ] `regsvr32 /u` → 再 `regsvr32` で登録/解除が冪等に成功する
- [ ] `HKCR\CLSID\{8C4D3B2A-6E1F-4A95-9B3C-7D2E5F1A4B01}\InprocServer32` が存在する
- [ ] `HKCU\Software\Microsoft\CTF\TIP\{...}\LanguageProfile\0x00000411\{8C4D3B2A-...-4B02}` が存在する

```powershell
reg query "HKCR\CLSID\{8C4D3B2A-6E1F-4A95-9B3C-7D2E5F1A4B01}\InprocServer32" /ve
icacls "C:\Program Files\Nayuta" | Select-String "APPLICATION PACKAGES"
# 各行に *S-1-15-2-1:(OI)(CI)(RX) と *S-1-15-2-2:(OI)(CI)(RX) が出ること
```

### 5.2 アプリ別の入力 (最重要)

それぞれで「あ」入力 → Space 変換 → Enter 確定 ができるか:

- [ ] **メモ帳 (Win11 UWP / AppContainer)** — `IMMERSIVESUPPORT` カテゴリと `icacls` 両方が効いているか
- [ ] **Edge** (AppContainer)
- [ ] **Windows Terminal** (ConPTY 経由)
- [ ] **VS Code** (Electron)
- [ ] **Chrome** (デスクトップ)
- [ ] **Outlook / Word** (リッチエディット、TSF の edit session 挙動が違う)
- [ ] **設定アプリの検索ボックス** (UWP)
- [ ] 管理者権限で動くアプリ (UIPI。DLL が読めない場合は入力が素通りするのが仕様)

### 5.3 キー操作 (`frontends/windows/src/keys.rs` の仕様)

モード切替キーは `nayuta-proto` の `keymap` モジュール (`Keymap::default()`) が決めます。
フロントエンド側は VK → `KeyName` の正規化だけを行います (`keys::key_name`)。

| キー | 期待 |
| --- | --- |
| `半角/全角` | 日本語入力 ON/OFF トグル (`Action::ToggleOpen`) |
| `Alt` + `` ` `` | 同上 (US 配列) |
| `英数` | 日本語入力 OFF (`Action::ToAlphanumeric`) |
| `かな` | 日本語入力 ON (`Action::ToHiragana`) |
| `Ctrl+Space` | **既定では未割当** (アプリのショートカットを奪わない)。`keymap` で明示的に割当可能 |
| ローマ字 | ひらがなプリエディット + ライブ変換 |
| `Space` | 変換 / 次候補 |
| `Enter` | 確定 |
| `Esc` | プリエディット破棄 |
| `↑` `↓` / `1`–`9` / クリック | 候補選択 |
| `Backspace` | ローマ字プレフィックス再吸収 (`たいpk`→BS→`ingu`=`たいぴんぐ`) |
| `Shift+Enter` | ひらがな確定 |
| `無変換` | キャンセル |

- [ ] JIS キーボードで `半角/全角` (VK_KANJI `0x19` / VK_OEM_AUTO `0xF3` / VK_OEM_ENLW `0xF4`) が効く
- [ ] US キーボードで `Alt+~` が効く
- [ ] `英数` で閉じ、`かな` で開く (トグルではなく方向つき)
- [ ] Win+Space / タスクバーの入力インジケータで切り替えても、あ/A 表示と実挙動がズレない
- [ ] 変換中に `半角/全角` を押すと、プリエディットが **消えずに確定** される
- [ ] `OnTestKeyDown` が副作用なしで、IME オフ時にキーを素通りさせる (他 IME と競合しない)
- [ ] デッドキー (US 配列の `` ` `` `^` 等) が壊れない
- [ ] Ctrl/Alt/Win 併用ショートカットが奪われない (`Ctrl+C`, `Alt+Tab`, `Win+.` 等)

### 5.3.1 ユーザー定義キーマップ (`keymap_cache.rs`)

キーマップは `NayutaConfig::keymap` にあり、TSF DLL は **`config.toml` を直接読まない**。
理由は 2 つ:

1. Win11 のメモ帳 / Edge は AppContainer で動き、`%APPDATA%\nayuta\config.toml` は
   リダイレクトされて空に見える。読むと既定値に落ち、最初に試すアプリで割り当てが効かない。
2. TSF のコールバックはホストの STA スレッドで走る。`GetConfig` はソケット往復で
   `CONNECT_TIMEOUT = 2s` を持っているので、同期で呼ぶとフォーカス変更が固まる。

代わりに `frontends/windows/src/keymap_cache.rs` の `KeymapCache` が値を持ち、
バックグラウンドスレッド (`nayuta-keymap-refresh`) が 60 秒ごとに `GetConfig` で更新します。
デーモンに繋がらない間は直前のキーマップ (無ければ既定値) を保持し、1 秒から倍々で
最大 60 秒までバックオフします。スレッドは `Activate` で起動し、`Deactivate` で停止します。
停止待ちは `SHUTDOWN_GRACE` (250ms) までで、それを超えたスレッドは切り離して自然終了に任せます
(`Deactivate` はホストの UI スレッドで走るため、ここで待つとアプリ切替が固まる)。

- [ ] 設定アプリで `Ctrl+Space` を割り当て → **メモ帳 (AppContainer) でも** 60 秒以内に効く
- [ ] 設定アプリを閉じてデーモンを停止 → キー操作が固まらず、既定キーマップのまま動く
- [ ] デーモン無しでアプリを起動 → ログに `keymap refresh could not reach nayuta-daemon` が出て、
      設定アプリを起動した後 (`nayuta-daemon` が自動起動) に割り当てが反映される
- [ ] わざと `Ctrl+C` を割り当て → 設定アプリが衝突警告を出し、保存後に行が「保存されません」になる
- [ ] デーモンを応答不能にしてから Alt+Tab → 切替が 250ms 以上引っかからない (`SHUTDOWN_GRACE`)

同じスナップショット (`CachedSettings`) に**除外アプリ**も載っている。同じスレッドが
`GetConfig` 1 回で両方を更新するので、キー入力経路で設定のための IPC は発生しない。

### 5.3.2 除外アプリ (`frontends/windows/src/app_filter.rs`)

`NayutaConfig::exclusions` に載っているアプリでは、TSF は**キーを一切奪わない**。判定は
`GetForegroundWindow` → `GetWindowThreadProcessId` → `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)`
→ `QueryFullProcessImageNameW`。結果は HWND 単位でキャッシュし、フォーカスが動いたときだけ引き直す。
プロセスを開けないホスト (保護されたプロセス) では**失敗もそのウィンドウのあいだ記憶する** —
キー入力ごとに開き直すと、成功しないまま毎回待たされる。

除外に入った時点で TSF の open 状態を閉じ (あ/A 表示も閉じる)、そのアプリを離れたら元の状態へ戻す
(`excluded_suppression`)。つまり「ゲームの間だけ日本語入力が切れ、戻ると復帰する」。
判定できないときは**除外しない** — 日本語入力が黙って効かなくなる方が事故として重い。

- [ ] 設定アプリ「除外アプリ」に `notepad.exe` を追加 → メモ帳で半角/全角を押しても切り替わらない
- [ ] 除外アプリから別のアプリへ Alt+Tab → 日本語入力が元の状態に戻る
- [ ] 保護されたプロセス (管理者権限のアプリ) 上でタイピング → 1 打鍵あたりの遅延が増えない
- [ ] `*steam*` のようなワイルドカードで除外できる
- [ ] 除外中も IME のロゴ (言語バー) が「あ」のまま残らない

### 5.4 UI / 描画

- [ ] 候補ウィンドウが **キャレット直下**に出る (左上に出ない、フォーカスを奪わない)
- [ ] 画面下端付近でキャレットがあるとき、候補が上にフリップする (`frontends/windows/src/layout.rs`)
- [ ] マルチモニタ + 異なる DPI (100%/150%/200%) で位置がずれない (Per-Monitor V2)
- [ ] 候補のクリック選択が動く (`WM_MOUSEACTIVATE` → `MA_NOACTIVATE`)
- [ ] プリエディットの下線 (DisplayAttribute) が表示される:
  - 入力中 (Underline) / 変換中セグメント (focused) / 曖昧 (ambiguous)
- [ ] 確定後にキャレットが確定文字列の**後ろ**に来る (edit_session.rs の既知修正点)
- [ ] span のシフト / range リークがない (長文連続入力でクラッシュしない)

### 5.5 フォーカス・セッション

- [ ] アプリ切替 (Alt+Tab) でプリエディットが破棄/確定され、宙に浮かない
      (`ITfThreadMgrEventSink::OnSetFocus` と `ITfKeyEventSink::OnSetFocus(FALSE)` の両方)
- [ ] 同じアプリ内で別ウィンドウ/別入力欄へフォーカス移動しても壊れない
- [ ] デーモン未起動状態でタイピング → 素通りし、デーモン起動後に自動で復帰する
      (`frontends/windows/src/client.rs` の 1 秒クールダウン再接続)
- [ ] デーモンを `Stop-Process` で落としても IME がハングしない
- [ ] ライブ変換タイマー (`HWND_MESSAGE` + `SetTimer`) が暴走しない

### 5.6 設定アプリ / アンインストール

- [ ] `nayuta-settings.exe` が起動し、デーモンに接続して状態を表示する
- [ ] 設定変更 → 保存 → 再起動しても保持される (`config.toml`)
- [ ] 「キー割り当て」タブで `Ctrl+Space` を追加 → 保存 → 再起動しても残る
- [ ] 「既定に戻す」で `半角/全角`・`Alt+` + `` ` ``・`英数`・`かな` の 4 件に戻る
- [ ] ウィンドウを閉じたら **プロセスが完全終了**する (常駐禁止の制約)
- [ ] `uninstall.ps1` で DLL 登録解除・Run キー削除・プロセス停止が行われる
      (`%LOCALAPPDATA%\nayuta` / `%APPDATA%\nayuta` は残るのが仕様)

---

## 6. デバッグ手法

### 6.1 ログ

- **デーモン**: `NAYUTA_LOG=debug` (または `RUST_LOG`) を設定して `nayuta-daemon.exe` を
  コンソールから起動すると stderr に出力される (`crates/nayuta-daemon/src/main.rs` の `init_tracing`)。
- **TSF DLL**: `frontends/windows/src/log.rs` の軽量 `tracing::Subscriber` が
  `%LOCALAPPDATA%\nayuta\tsf.log` (失敗時は `%TEMP%\nayuta-tsf.log`) と `OutputDebugStringW`
  (DebugView) の両方へ 1 行ずつ即時フラッシュで書き出します。初期化は `DllGetClassObject` で
  一度だけ行います (`DllMain` はローダーロックのため不可)。
  - 既定レベルは `info` (通常のタイピングで `tsf.log` が肥大化しない)。`NAYUTA_TSF_LOG=debug` で
    キー判定の詳細まで記録します (`error|warn|info|debug|trace|off`)。
  - `Activate` の `client_id` / `read_open()` / `AdviseSink` / `AdviseKeyEventSink` 結果、
    `OnTestKeyDown` / `OnKeyDown` の vk・修飾キー・変換文字・open・composing・eat 判定、
    デーモン接続先と成否、`RequestEditSession` の HRESULT が記録されます。

### 6.2 使えるツール

| ツール | 用途 |
| --- | --- |
| DebugView (Sysinternals) | `OutputDebugString` / tracing の受け取り |
| Process Monitor (ProcMon) | `nayuta_tsf.dll` / `nayuta-daemon.exe` のファイル・レジストリ・パイプアクセス |
| Process Explorer | 「DLL」タブで各アプリに `nayuta_tsf.dll` がロードされているか確認 |
| `dumpbin /exports target\release\nayuta_tsf.dll` | 5 エントリポイントの確認 (CI と同じ) |
| `Get-WinEvent` / イベントビューア | アプリケーションエラー / WER crash |
| TSF サンプル (`SampleIME`) | Microsoft 公式 TSF サンプルと挙動を比較 |

`nayuta_tsf.dll` がロードされているかは Process Explorer の Lower Pane (Ctrl+L) → DLL で
`nayuta_tsf.dll` を検索すると確実です。**読み込まれていなければ登録/カテゴリ/ACL の問題**、
**読み込まれていて入力できないならクライアント接続かキー処理の問題**、と切り分けます。

### 6.3 ローダースナップショット (DLL 読み込み失敗の調査)

```powershell
# ロード失敗の詳細 (アクセス拒否、依存 DLL 欠落など)
$env:ODP_PROFILE = "1"   # 不要
```

`nayuta_tsf.dll` の依存は `windows` crate が静的リンクするもの + MSVC ランタイムのみ
(`frontends/windows/Cargo.toml`)。**MSVC ランタイムは静的リンクされているか要確認**
(デフォルトは動的。配布先に VC++ 再頒布可能パッケージが必要かもしれない)。

---

## 7. 既知のリスク / 予想される不具合

優先度順。修正 PR を出すときは 1 トピック 1 PR を推奨。

1. ~~**TSF DLL にログ出力がない** (§6.1)~~ → `src/log.rs` で解消済み。
2. **CI zip に `assets/` が入らない**。実機で `Degraded` になる / 変換が出ない、の主因。
   リリース時に assets を同梱する仕組み (`windows.yml` にダウンロードステップ追加 or
   release asset 化) を検討。
3. **`onnxruntime.dll` の取り扱い**。`build.ps1 -OnnxRuntime` でパス指定が必要。
4. **AppContainer からの Named Pipe 接続**。SDDL は
   `D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;GRGW;;;AC)(A;;GRGW;;;S-1-15-2-2)S:(ML;;NW;;;LW)`
   (`crates/nayuta-daemon/src/windows_acl.rs`)。Low IL クライアントからの接続が実際に通るか、
   `AC` (ALL APPLICATION PACKAGES) と `S-1-15-2-2` の両方が必要かの検証。
   - 可能性: Pipe の `PIPE_REJECT_REMOTE_CLIENTS`、`FILE_FLAG_FIRST_PIPE_INSTANCE`、
     インスタンス上限、メッセージモード/バイトモードの不一致
5. **`ITfThreadMgrEventSink::OnSetFocus` の条件**。
   `if pdimfocus.is_null() || !pdimprevfocus.is_null() { focus_out(...) }` — この条件が
   正しいか実機で確認 (同一プロセス内のウィンドウ間移動で毎回 composition が壊れないか)。
6. **DisplayAttribute の色**。`TF_CT_COLORREF` と `TfGuidAtom` の扱い。ダークモードで
   下線が見えない可能性。
7. **ライブ変換タイマー**。STA スレッド上の `HWND_MESSAGE` + `SetTimer(1ms 以上)`。
   入力中のちらつきや候補のちらつき。
8. **`nayuta-settings` の Tauri ビルド**。`apps/nayuta-settings` は
   `workspace.exclude` なので `--manifest-path` 指定が必要 (`build.ps1` は対応済み)。
   Windows で WebView2 ランタイムが必要。
9. **`nayuta-settings` の非 Linux 未使用コード**。`de81e7a` で警告は消しているが、
   Windows 専用パス (run key, プロセス起動, config fallback) の実機挙動は未検証。
10. **アイコン**。`apps/nayuta-settings/icons/icon.ico` は追加済みだが、TSF のプロファイル
    アイコンは DLL パスを指定している (`RegisterProfile` の `icon_file`)。DLL にアイコン
    リソースが無いので既定アイコンになる可能性。

---

## 8. 修正して PR を出すときの手順

1. `main` から作業ブランチを切る:
   ```powershell
   git checkout main && git pull
   git checkout -b fix/windows-<topic>
   ```
2. 修正 + ローカル検証:
   ```powershell
   cargo test --workspace
   cargo clippy --workspace --all-targets -- -D warnings
   cargo clippy --target x86_64-pc-windows-msvc --workspace --exclude nayuta-ibus --all-targets -- -D warnings
   ```
3. 実機で再検証 (該当チェックリスト項目を再実行)。
4. `docs/HANDOFF_WINDOWS_FINDINGS.md` に「症状 / 原因 / 修正 / 検証結果」を記録。
5. PR 作成 (`.github/workflows/windows.yml` が自動で走る。`windows-latest` で
   test / clippy / release build / `dumpbin /exports` 検証 / zip artifact 生成):
   ```powershell
   gh pr create --title "fix(windows): <topic>" --body "<症状・原因・修正・検証>"
   ```
6. CI グリーン + 実機 OK を確認してマージ (squash)。

### ブランチ運用
- `delete_branch_on_merge = true` なのでマージ後のリモートブランチ削除は自動。
- コミットメッセージは Conventional Commits (`fix(windows): ...`, `feat(windows): ...`)。

---

## 9. コードマップ (Windows 関連)

| パス | 役割 |
| --- | --- |
| `frontends/windows/src/lib.rs` | `DllMain` / `DllGetClassObject` / `DllCanUnloadNow` / `DllRegister(Un)Server`、panic guard、`MODULE_HANDLE` |
| `frontends/windows/src/tsf.rs` | `NayutaTextService` (TIP)、`ITfTextInputProcessorEx` / `ITfThreadMgrEventSink` / `ITfKeyEventSink` / `ITfCompositionSink` / `ITfCompartmentEventSink` / `ITfEditSession`、`IClassFactory` |
| `frontends/windows/src/keys.rs` | VK → `KeyEvent` / `KeyName` 変換、`mode_action`、`should_eat_key` (OS 非依存・テスト対象) |
| `frontends/windows/src/text.rs` | UTF-16 ヘルパ、プリエディット平坦化、コンテキスト 64 文字キャップ |
| `frontends/windows/src/layout.rs` | DPI 対応候補ウィンドウ配置・ヒットテスト (テスト対象) |
| `frontends/windows/src/candidate_window.rs` | Win32 ポップアップ (`WS_EX_NOACTIVATE`)、GDI 描画、クリック選択 |
| `frontends/windows/src/edit_session.rs` | surrounding context 読み取り + `UiUpdate` 描画 |
| `frontends/windows/src/display_attr.rs` | 3 種 DisplayAttribute + enumerator |
| `frontends/windows/src/timer.rs` | `HWND_MESSAGE` ワンショットライブ変換タイマー |
| `frontends/windows/src/register.rs` | `HKCR` クラス、TSF プロファイル、TIP カテゴリ 5 種 |
| `frontends/windows/src/guids.rs` | **リリース後は変更禁止**の GUID 群 |
| `frontends/windows/src/client.rs` | `nayuta-client` 遅延接続 (1 秒クールダウン) |
| `crates/nayuta-daemon/src/windows_acl.rs` | AppContainer Named Pipe SDDL |
| `crates/nayuta-daemon/src/signals.rs` | `SetConsoleCtrlHandler` (graceful shutdown) |
| `crates/nayuta-client/src/lib.rs` | `resolve_daemon_bin` (`ProgramFiles` / `LOCALAPPDATA` 探索)、`spawn_daemon` (`CREATE_NO_WINDOW \| DETACHED_PROCESS`) |
| `crates/nayuta-proto/src/endpoint.rs` | `\\.\pipe\nayuta-daemon-<USERNAME>`、`NAYUTA_SOCKET_PATH` |
| `.github/workflows/windows.yml` | Windows CI (test / clippy / build / dumpbin / zip artifact) |
| `frontends/windows/scripts/{build,install,uninstall}.ps1` | ビルド・登録・解除 |

### 固定 GUID (変更禁止)

```
CLSID_NAYUTA_TEXT_SERVICE      {8C4D3B2A-6E1F-4A95-9B3C-7D2E5F1A4B01}
GUID_NAYUTA_PROFILE (ja-JP)    {8C4D3B2A-6E1F-4A95-9B3C-7D2E5F1A4B02}
```

登録カテゴリ (`frontends/windows/src/register.rs` の `CATEGORIES`):
`GUID_TFCAT_TIP_KEYBOARD` / `GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT` /
`GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT` / `GUID_TFCAT_TIPCAP_UIELEMENTENABLED` /
`GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER`

> `windows 0.61` には `GUID_TFCAT_TIPCAP_IMMERSIVEENABLED` が無いため
> `IMMERSIVESUPPORT` を使用している。

---

## 10. 制約・方針 (必ず守る)

- **回答は日本語で簡潔に**。
- **`sudo` / 管理者権限の操作を勝手に実行しない**。管理者 PowerShell のコマンドはユーザーに提示する。
- **`/home/ryouta/products/Nayuta` (上流 Android リポジトリ) は参照専用・変更禁止**。
- 大規模な実装はワーカーエージェントに委譲し、親側でレビュー・検証してからコミットする方針
  (小規模修正・調査・CI 対応は直接で可)。
- `apps/nayuta-settings` は **常駐禁止 (ウィンドウを閉じたら完全終了)** かつ
  **Vanilla HTML/CSS/JS (Node / bundler 不要)** を維持。
- 変更後は必ず `cargo test --workspace` + 両ターゲットの `clippy -D warnings` を通す。
- 実機で見つけた問題は `docs/HANDOFF_WINDOWS_FINDINGS.md` に追記してから修正する
  (再現手順と期待/実際を残す)。

---

## 11. 完了条件 (Definition of Done)

- [ ] §4 のデーモン/CLI 確認がすべて通る (`engine: ready`)
- [ ] §5 のチェックリストがすべて「OK」または「理由付きで N/A」
- [ ] 見つかった不具合が修正済み・PR マージ済み (または別 Issue 化して記録)
- [ ] `docs/HANDOFF_WINDOWS_FINDINGS.md` に検証結果と修正内容がまとまっている
- [ ] main の Windows CI がグリーン
- [ ] (任意) `v0.1.0` タグ + リリース (assets 同梱 zip) を作成
