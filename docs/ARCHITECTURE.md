# Nayuta Desktop Architecture

## 1. Goals & Platform Priority

Android IME **Nayuta** (`~/products/Nayuta`, v0.2.23) の変換エンジン（`.ndict` mmap 辞書 + Bigram 誘導ビーム + 1段目文字レベル BERT + 2段目表記 Refiner BERT + オンライン学習）をデスクトップ向けマルチプラットフォーム IME として移植する。

### 優先順位
1. **Linux (`fcitx5`, `ibus`)** — 最優先・本命ターゲット
2. **Windows (`TSF`)** — Beta ターゲット
3. **macOS (`IMKit`)** — 低優先度・Beta（将来対応、プロトコルと C ABI で備える）

---

## 2. Core Architectural Decision: Rust Daemon + Shared Rust IPC Client (C ABI)

```
┌───────────────────────────┐   C ABI (staticlib)
│ frontends/fcitx5 (C++20)  │─────────────────────┐
└───────────────────────────┘                     │
                                                  ▼
┌───────────────────────────┐   Rust crate    ┌──────────────────┐     UDS / Named Pipe      ┌────────────────────────┐
│ frontends/ibus   (Rust)   │────────────────▶│  nayuta-client   │◀─────────────────────────▶│     nayuta-daemon      │
└───────────────────────────┘                 │ (+ client-ffi)   │   u32 LE len + postcard   │  ├─ nayuta-session     │
                                              └──────────────────┘                           │  └─ nayuta-engine      │
┌───────────────────────────┐   C ABI             ▲                                          │      ├─ lexicon.ndict  │
│ frontends/windows (C++)   │─────────────────────┤                                          │      ├─ bigram.bin     │
│ frontends/macos   (Swift) │─────────────────────┘                                          │      ├─ english.tsv    │
└───────────────────────────┘                                                                │      ├─ scorer.onnx    │
                                                                                             │      ├─ refiner.onnx?  │
                                                                                             │      ├─ user_dict.tsv  │
                                                                                             │      └─ online.json    │
                                                                                             └────────────────────────┘
```

### なぜこの構成なのか
1. **メモリ・プロセス分離**: 50万語 `.ndict` (23MB) + `bigram.bin` (23MB) + ONNX モデル (`scorer.onnx` 14MB + 任意 `surface_refiner.onnx`) をマシン全体で 1 プロセス (`nayuta-daemon`) に集約する。
   - Windows TSF では全アプリに DLL がロードされるため、インプロセス実装はメモリ爆発と AppContainer サンドボックスによる学習データ書込不可を引き起こす。
   - fcitx5 でもアドオン内で推論クラッシュが起きると入力環境全体が落ちるのを防げる。
2. **Dumb Frontend 原則**: ローマ字変換・文節分割/伸縮・ライブ変換状態・曖昧語ジャンプ（`p_err`）はすべて `nayuta-session`（デーモン側）に集約する。フロントエンドは「OS キー → 論理キー送信」「`UiUpdate` 描画」のみを行う。
3. **IPC 実装の 1 箇所集約 (`nayuta-client` + `nayuta-client-ffi`)**:
   - ソケット接続・再接続・デーモン自動起動・フレーミング・シリアライズはすべて Rust の `nayuta-client` に 1 度だけ実装する。
   - C++ (`fcitx5`, `windows`) や Swift (`macos`) は `nayuta-client-ffi`（`cbindgen` 生成ヘッダ + 静的ライブラリ）をリンクするだけでよく、外部プロトコルコンパイラ（`protoc`）や各言語ごとの IPC 実装が不要になる。
4. **完全同期 Request-Response + フロント側ワンショットタイマー**:
   - ライブ変換のために双方向非同期 push IPC を導入すると、fcitx5 / IBus / TSF / IMKit 各々のイベントループとスレッド競合を起こしやすい。
   - 代わりに `UiUpdate.live_convert_after_ms: Option<u32>` を返し、フロント側がネイティブタイマー（fcitx5 `EventSourceTime`、IBus timer、Win32 `SetTimer`、macOS `Timer`）で `TriggerLiveConvert` を呼ぶ方式に統一する。

---

## 3. Monorepo Directory Layout

```text
nayuta-desktop/
├── Cargo.toml                  # Rust workspace root (pinned dependency versions)
├── README.md
├── docs/
│   ├── ARCHITECTURE.md         # 本ドキュメント
│   ├── ENGINE_SPEC.md          # Nayuta v0.2.23 変換コア移植仕様（100% パリティ基準）
│   └── PROTOCOL.md             # IPC プロトコル・セッション状態機械・C ABI 仕様
├── crates/
│   ├── nayuta-engine/          # 純粋変換エンジン（辞書, bigram, lattice, ONNX, オンライン学習）
│   ├── nayuta-proto/           # OS非依存キー型・IPC Request/Response 型定義・モード切替キーマップ (`keymap`)・除外アプリ規則 (`exclusion`)
│   ├── nayuta-session/         # ローマ字→かな変換・文節状態機械・ライブ変換状態
│   ├── nayuta-daemon/          # 常駐サーバーバイナリ（UDS / Named Pipe）
│   ├── nayuta-client/          # IPC クライアント（接続・自動起動・再接続）
│   ├── nayuta-client-ffi/      # C++ / Swift 向け C ABI 静的ライブラリ + cbindgen ヘッダ
│   └── nayuta-cli/             # 変換 CLI / REPL / パリティ検証 / デーモン制御 CLI
├── frontends/
│   ├── fcitx5/                 # C++20 + CMake (fcitx5 InputMethodEngineV2 アドオン)
│   ├── ibus/                   # Pure Rust (zbus D-Bus IBus Engine コンポーネント)
│   ├── windows/                # [Beta] C++ + CMake (TSF COM DLL + Win32/Direct2D 候補UI)
│   └── macos/                  # [Beta/Low] Swift (IMKit .app)
└── scripts/
    ├── setup_assets.sh         # ~/products/Nayuta からアセットをリンク/コピー
    └── verify_parity.py        # Python/Android 実装との一致率検証
```

---

## 4. Runtime Paths & Environment Variables

### アセット探索順 (`nayuta-engine`)
必要なファイル:
- 必須: `dict/lexicon.ndict`, `model/vocab.txt`
- 推奨（無くてもフォールバック動作）: `dict/bigram.bin`, `dict/english.tsv`, `model/scorer.onnx`, `model/surface_refiner.onnx`（`vocab_type="subword"` 時は `model/unigram_vocab.tsv` と組）

探索優先順:
1. CLI 引数 / 設定で明示指定されたディレクトリ
2. 環境変数 `NAYUTA_ASSETS_DIR`
3. 実行ファイルと同階層の `assets/` または `../share/nayuta/assets/`
4. ユーザーデータディレクトリ:
   - Linux: `$XDG_DATA_HOME/nayuta/assets`（既定 `~/.local/share/nayuta/assets`）
   - Windows: `%LOCALAPPDATA%\nayuta\assets`
   - macOS: `~/Library/Application Support/nayuta/assets`
5. システムディレクトリ (Linux): `/usr/share/nayuta/assets`

### ONNX Runtime 動的ライブラリ探索 (`ort` `load-dynamic` + `api-31`)
`ort` クレートは `default-features = false, features = ["std", "load-dynamic", "api-31"]` を使用する。
探索順:
1. 環境変数 `ORT_DYLIB_PATH`
2. Linux 既定候補: `/usr/lib/nayuta/libonnxruntime.so`, `/usr/lib/nayuta/libonnxruntime.so.1.31.1`, 実行ファイル同階層の `libonnxruntime.so`, システム標準 `libonnxruntime.so`
3. Windows 既定候補: 実行ファイル同階層の `onnxruntime.dll`
4. macOS 既定候補: 実行ファイル同階層の `libonnxruntime.dylib`

ONNX Runtime が見つからない・ロード失敗した場合はクラッシュせず、**辞書 + Bigram のみモード**へ安全にフォールバックし、`EngineStatus::Degraded`（またはログ出力）として動作を継続する。

### ユーザーデータ保存先（ユーザー辞書・オンライン学習）
- Linux: `$XDG_DATA_HOME/nayuta/`（既定 `~/.local/share/nayuta/`）
  - `user_dict.tsv`
  - `online_learner.json`（Android 版 [OnlineLearner.kt](file:///home/ryouta/products/Nayuta/android/app/src/main/java/com/nayuta/ime/converter/bert/OnlineLearner.kt) のエクスポート JSON 互換）
- 環境変数オーバーライド:
  - `NAYUTA_DATA_DIR`: データディレクトリ全体を上書き
  - `NAYUTA_ONLINE_LEARNING=0|off|false`: オンライン学習を無効化
  - `NAYUTA_LIVE_CONVERSION_MS=<u32>`: ライブ変換の待ち時間（既定 `500`、0 で無効）
  - `NAYUTA_SURFACE_REFINER=0|off|false`: 2段目 Refiner を無効化

### IPC エンドポイント
- Linux: `$XDG_RUNTIME_DIR/nayuta/daemon.sock`（`XDG_RUNTIME_DIR` 未設定時は `/tmp/nayuta-<uid>/daemon.sock`、ディレクトリ権限 `0700`）
- macOS: `$TMPDIR/nayuta-<uid>/daemon.sock`（権限 `0700`）
- Windows: `\\.\pipe\nayuta-daemon-<user-sid>`（AppContainer から接続可能にするため `S-1-15-2-1` `ALL APPLICATION PACKAGES` に R/W 許可を付与する計画）
- 環境変数オーバーライド: `NAYUTA_SOCKET_PATH`（テスト・ヘッドレス E2E 用に独立ソケットで起動可能にする）

---

## 5. Implementation Phases & Verification Gates

| Phase | 対象 | 完了条件（受け入れ基準） |
|---|---|---|
| **Phase 1** | `nayuta-engine`, `nayuta-cli` | 単体テスト全 PASS。`~/products/Nayuta` の実アセットで変換・`segments`・`candidates_for`・`learn` が動作。p50 レイテンシ計測と Nayuta 基準ケースとのパリティ確認。 |
| **Phase 2** | `nayuta-proto`, `nayuta-session`, `nayuta-daemon`, `nayuta-client`, `nayuta-client-ffi` | ローマ字・文節操作・ライブ変換・曖昧語ジャンプの単体テスト PASS。デーモン起動→クライアント往復→自動再接続の結合テスト PASS。`cbindgen` C ヘッダ生成と C テストリンク PASS。 |
| **Phase 3** | `frontends/fcitx5`, `frontends/ibus` | `fcitx5` アドオン CMake ビルド成功＆ヘッドレス fcitx5 E2E テスト PASS。`ibus` Pure Rust (`zbus`) バイナリのビルド＆ユニット/モック D-Bus テスト PASS。 |
| **Phase 4** | `frontends/windows` (Beta) | TSF COM DLL + Named Pipe (AppContainer ACL) + 最小 Win32 候補ウィンドウのクロス確認/ビルド整備。 |
| **Phase 5** | `frontends/macos` (Beta) | Swift IMKit パッケージ + `nayuta-client-ffi` 接続（実機入手後に検証）。 |

---

## 6. Coding & Quality Standards

- Rust edition 2021 以上、MSRV は現行ツールチェーン（1.99）で警告ゼロ（`cargo clippy --workspace --all-targets` クリーン）。
- FFI 境界（`nayuta-client-ffi`）では **`std::panic::catch_unwind` で全エントリポイントを囲み、絶対に panic を C/C++ 側へ漏らさない**。
- フロントエンドはデーモン未起動・切断・タイムアウト時に絶対にクラッシュせず、入力文字を素通しまたはかな直確定でフォールバックする。
- デーモンのモデル読み込みはバックグラウンドスレッドで行い、ソケット受付は即座に開始する（未ロード中は `EngineStatus::Loading` として応答し、UI をフリーズさせない）。
