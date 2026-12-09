# Nayuta Desktop IPC Protocol, Session & C ABI Specification

本ドキュメントは `nayuta-proto`, `nayuta-session`, `nayuta-daemon`, `nayuta-client`, `nayuta-client-ffi` の契約を定義する。

---

## 1. Transport & Framing (`nayuta-proto`)

### Transport
- **Linux / macOS**: Unix Domain Socket (`$XDG_RUNTIME_DIR/nayuta/daemon.sock`)
- **Windows**: Named Pipe (`\\.\pipe\nayuta-daemon-<user-sid>`)
- `interprocess::local_socket` を用いて OS 差を吸収する。

### Wire Framing
- リクエスト・レスポンスともに **Length-Prefixed Binary Frame**:
  - `[length: u32 LE][payload: postcard-encoded bytes]`
  - `MAX_FRAME_SIZE = 4 * 1024 * 1024`（4 MiB 上限。超過フレームは即切断）
- 接続はセッション単位またはフロントエンドプロセス単位で 1 本張り、**完全同期 Request-Response** でやり取りする（1 Request に対して必ず 1 Response が返る）。

### Protocol Version
```rust
pub const PROTOCOL_VERSION: u32 = 3;
```
クライアントは初回接続時に `Request::Hello { protocol_version: PROTOCOL_VERSION, client_name: String }` を送り、デーモンが `Response::Hello { protocol_version, engine_status, daemon_pid }` を返す。バージョン不一致時は明確なエラーを返す。

---

## 2. Protocol Types (`nayuta-proto`)

### OS-Independent Logical Key
OS 固有のキーコード（X11 KeySym, Windows VK, macOS keyCode）は **各フロントエンドで論理キーへ正規化** してから送信する。

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub super_key: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyCode {
    Char(char),      // 印字可能文字（ASCII 小文字/大文字/数字/記号、全角かな・記号含む）
    Space,
    Enter,
    Backspace,
    Delete,
    Escape,
    Tab,
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    F6,              // ひらがな変換
    F7,              // 全角カタカナ変換
    F8,              // 半角カタカナ / 半角英数
    F9,              // 全角英数
    F10,             // 半角英数
    Muhenkan,
    Henkan,
    HiraganaKatakana,
    Eisu,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyEvent {
    pub code: KeyCode,
    pub modifiers: Modifiers,
}
```

### Requests & Responses

```rust
pub type SessionId = u64;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Request {
    Hello {
        protocol_version: u32,
        client_name: String,
    },
    Status,
    CreateSession,
    DestroySession {
        session_id: SessionId,
    },
    ProcessKey {
        session_id: SessionId,
        key: KeyEvent,
        /// カーソル直前の確定済み文脈（最大 64 文字程度でフロント側が切り出してよい）
        surrounding_context: Option<String>,
        /// カーソル直後の確定済み文脈（最大 32 文字・改行まで）。2 段目 Refiner の右文脈。
        /// 機密入力欄（パスワード等）ではフロント側が空を送る。
        #[serde(default)]
        surrounding_context_after: Option<String>,
    },
    /// フロント側のワンショットタイマー満了時に呼ぶライブ変換トリガ
    TriggerLiveConvert {
        session_id: SessionId,
        surrounding_context: Option<String>,
        #[serde(default)]
        surrounding_context_after: Option<String>,
    },
    /// 候補リストをマウスクリック等で直接選択したとき
    SelectCandidate {
        session_id: SessionId,
        index: usize,
        surrounding_context: Option<String>,
        #[serde(default)]
        surrounding_context_after: Option<String>,
    },
    FocusOut {
        session_id: SessionId,
    },
    Reset {
        session_id: SessionId,
    },
    UserDictAdd {
        reading: String,
        surface: String,
    },
    UserDictRemove {
        reading: String,
        surface: String,
    },
    UserDictList,
    /// 日本語入力 / 直接入力の切り替え (詳細は「入力モード」)。
    SetInputMode {
        session_id: SessionId,
        mode: InputMode,
    },
    GetConfig,
    SetConfig(NayutaConfig),
    ResetLearning,
    EnglishWordsGet,
    EnglishWordsSet {
        content: String,
    },
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EngineStatus {
    Loading,
    Ready,
    Degraded, // ONNX 未ロードだが辞書+Bigram で動作中
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PreeditStyle {
    Plain,      // 通常の未確定テキスト
    Underline,  // 通常の変換済み/入力中テキスト
    Selected,   // 単語モードで現在フォーカス中の文節（反転/ハイライト）
    Ambiguous,  // 2段目 Refiner が誤変換候補 (p_err >= 0.25) と判定した文節
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreeditSpan {
    pub text: String,
    pub style: PreeditStyle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateItem {
    pub surface: String,
    pub annotation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateList {
    pub items: Vec<CandidateItem>,
    pub cursor: usize,
    pub page_size: usize, // 既定 9
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiUpdate {
    /// true の場合、フロントエンドはキーイベントを消費（アプリに渡さない）
    pub handled: bool,
    /// Some(text) の場合、アプリへ確定文字列をコミットする
    pub commit_text: Option<String>,
    /// 空ならプリエディット消去
    pub preedit: Vec<PreeditSpan>,
    /// 補助メッセージ（例: エンジン読み込み中表示）
    pub aux_text: Option<String>,
    /// Some なら候補ウィンドウ表示、None なら非表示
    pub candidates: Option<CandidateList>,
    /// Some(ms) ならフロント側タイマーを ms 後にセット、None ならタイマー解除
    pub live_convert_after_ms: Option<u32>,
    /// Some ならセッションの入力モードが確定した（インジケータ描画用）
    pub mode: Option<InputMode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Response {
    Hello {
        protocol_version: u32,
        engine_status: EngineStatus,
        daemon_pid: u32,
    },
    Status {
        engine_status: EngineStatus,
        has_scorer: bool,
        has_refiner: bool,
        online_updates: u64,
        user_dict_entries: usize,
    },
    SessionCreated {
        session_id: SessionId,
    },
    Ui(UiUpdate),
    UserDictEntries(Vec<(String, String)>),
    Config(NayutaConfig),
    EnglishWords(String),
    Ok,
    Error {
        message: String,
    },
}
```

### 入力モード (`InputMode`)

```rust
pub enum InputMode { Hiragana, Alphanumeric }
```

- モードは**セッション単位**。`SetInputMode` はセッションを日本語⇄直接入力に切り替え、応答の `UiUpdate.mode` に反映後の値を返す。
- `Alphanumeric` のセッションはどのキーも消費せず `handled = false` で返す。つまり日本語入力が実際に止まる（ラベルだけ変わるのではない）。
- 変換中に切り替えると、保留中の読みを**確定してから**モードを変える（MS-IME と同じ）。プリエディットは破棄しない。
- 結果が変わらない `SetInputMode` は何もせず、現在の `UiUpdate` を `handled = true` で返す。

どのキーがモード切替かは各フロントエンドではなく `nayuta-proto` の `keymap` (`NayutaConfig::keymap`) が決める。Windows TSF は TSF の open/close コンパートメントを真実の源にし、fcitx5 / IBus はこの `InputMode` を真実の源にする（詳細は `docs/HANDOFF_WINDOWS.md` §5.3 と各フロントエンドの README）。

### Configuration (`NayutaConfig`)

`GetConfig` / `SetConfig` は設定ファイルの内容そのものを往復させる。`SetConfig` はデーモン側で `sanitized()` を通してから保存・適用されるため、返ってくる `Response::Ok` の後に `GetConfig` を呼ぶと**実際に採用された値**が得られる（GUI はこれを表示する）。

```rust
pub struct NayutaConfig {
    pub live_conversion: bool,
    pub live_conversion_ms: u32,          // sanitized: <= MAX_LIVE_CONVERSION_MS (5000)
    pub shift_latin: bool,
    pub auto_english: bool,
    pub auto_return_to_japanese: bool,
    pub online_learning: bool,            // 既定 false（Android v0.2.23 準拠・オプトイン）
    pub intra_threads: usize,             // sanitized: 1..=MAX_INTRA_THREADS (32)
    pub keymap: Keymap,                   // モード切替キー（下記）
    pub exclusions: AppExclusions,        // 除外アプリ（下記）
}
```

設定ファイルは TOML。欠けているテーブル・キーは既定値で補われる（`serde(default)`）。

#### `keymap`: モード切替キー

ひらがな／英字の切り替えを担うキー割り当て。**先頭ほど優先**され、修飾キー `shift` は一致判定に影響しない（Shift 併用でも同じ割り当てが反応する）。

```toml
[[keymap.bindings]]
chord  = { key = "zenkaku_hankaku", mods = {} }
action = "toggle_open"

[[keymap.bindings]]
chord  = { key = { char = "`" }, mods = { alt = true } }
action = "toggle_open"

[[keymap.bindings]]
chord  = { key = "space", mods = { ctrl = true } }   # 既定では未割り当て
action = "toggle_open"
```

- `key`: 名前付きキー `zenkaku_hankaku` / `eisu` / `kana` / `muhenkan` / `henkan` / `space` / `enter` / `escape` / `tab` / `backspace` / `delete`、または任意文字 `{ char = "x" }`。
- `action`: `toggle_open`（ON/OFF 反転） / `to_alphanumeric`（英字へ） / `to_hiragana`（日本語へ） / `to_hiragana_only`（日本語へ、閉じない）。
- `keymap` テーブル自体を書かなければ既定の割り当てになる。

`SetConfig` 時に `Keymap::repair(MAX_KEYMAP_BINDINGS = 32)` が適用される:

1. **予約キーを落とす** — `Ctrl`/`Win` + 英数字、`Alt` + 英数字、修飾なしの印字可能キー、修飾なしの `Space`/`Enter`/`Tab`/`Backspace`/`Delete`/`Escape`。これらを奪うとホストアプリの編集操作が壊れるため。`Ctrl+Space` は予約ではないので割り当て可能。
2. **重複を落とす** — 同じキーの組は先勝ち。
3. **件数を 32 に切る**。
4. 結果が空になったら（全滅したら）既定の割り当てに戻す。日本語入力に到達できない状態を作らないため。

GUI は保存前に `keymap_conflicts`（`Keymap::conflicts()`）で予約キーを問い合わせ、該当行に警告を出す。保存後の `Response::Config` には repair 後の内容が入っているので、画面はそれを再描画する。

#### `exclusions`: 除外アプリ

特定のアプリでは日本語入力に切り替わらないようにする。ゲーム・リモートデスクトップ・独自の補完を持つエディタなど、IME がキーを奪うと壊れるアプリのための逃げ道。

```toml
[exclusions]
apps = ["notepad.exe", "*steam*", 'C:\\Games\\game.exe']
```

一致規則（`nayuta_proto::exclusion::AppExclusions`、全 OS で単体テスト済み）:

- **大文字小文字を区別しない**。
- 素の名前は**プロセス名**にだけ一致する（`notepad.exe`）。パスには一致しない。
- `/` または `\` を含む、あるいは `.exe` / `.app` で終わるものは**実行ファイルパス**として扱い、パスの末尾一致で判定する。`C:\Games\game.exe` はインストール先が変わっても効く。
- パスを書いても、そのファイル名だけの一致も同時に試す（ホストがプロセス名しか教えない場合があるため。そこで一致を諦めると除外が黙って効かなくなる）。
- `*` が唯一のワイルドカード（任意の文字列）。`?` も使える。
- `sanitized()` が空白除去・重複除去・`MAX_EXCLUSIONS = 128` 件への切り詰めを行う。

**対応範囲**: Windows TSF と fcitx5 が対応する。IBus の `FocusIn` は D-Bus シグナルにアプリ情報を運ばないため未対応（`IBusEngine` の `FocusIn` は引数を取らない）。素の `IBus` でも `org.freedesktop.IBus` 側の情報で拡張できるが、現状は未実装である旨をここに明記しておく。

- Windows: `GetForegroundWindow` → `GetWindowThreadProcessId` → `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` → `QueryFullProcessImageNameW`。結果は HWND 単位でキャッシュし、フォーカスが動いたときだけ引き直す（キー入力ごとにプロセスを開かない。保護されたホストでは失敗も同じウィンドウのあいだ記憶する）。除外中はキーを一切奪わず、TSF の open 状態を閉じる。そのアプリを離れたら元の状態に戻す。
- fcitx5: `InputContext::program()` / `programPath()` を FFI `nayuta_keymap_excludes_app` に渡す。除外中は `keyEvent` が即座に戻り、モードキーも奪わない。

---

## 3. Session State Machine (`nayuta-session`)

### 3.1 Romaji-to-Kana (`RomajiState`)
[nayuta-linux/src/fcitx5/romaji.cpp](file:///home/ryouta/products/nayuta-linux/src/fcitx5/romaji.cpp) の仕様を完全移植する:
- `"n'"` → `ん`
- `"nn"` + 次文字（母音または `y`）→ 先頭 `n` だけ `ん` にし残りを次音節へ（`konnichiha` → `こんにちは`）；それ以外は `"nn"` を `ん` にする。`"nn"` 単独は次文字待ち（`pending_display()` は `"ん"` を返す）。
- `"n"` + 子音（母音でも `y` でもない）→ `ん`
- 同一促音子音の連続（`n/x/l/y/w` 以外）→ `っ`
- 最大 4 文字の最長一致テーブル（母音・各行・拗音・小書き `x`/`l`・`tch` 系・記号 `- . , ? ! [ ] / ~`・vim 風矢印 `zh/zj/zk/zl`）。`c` 行は一般的な日本語 IME に合わせて `ca`→`か` / `ci`→`し` / `cu`→`く` / `ce`→`せ` / `co`→`こ` も持つ（`cha` / `cya` 系と併存し、`cco` は `っこ`）。
- `backspace()`: `pending` が `"n"` / `"nn"` のときは 1 回で消去。それ以外は末尾 1 文字削除。
- `flush()`: 確定・変換開始時に末尾の `"n"` / `"nn"` を `"ん"` に確定する。

### 3.2 Input States
1. **`Idle`（未入力）**:
   - `Ctrl` / `Alt` / `Super` 付きキーはすべて `handled: false`（アプリへ素通し）。
   - 小文字ローマ字対象文字または全角かな/記号を受け取ると `Composing` へ遷移。
   - 大文字英字・数字・Space・Enter・Backspace 等は `handled: false` で素通し。
2. **`Composing`（読み入力中）**:
   - ローマ字入力でカーソル位置へ `reading` を挿入・更新し、カーソルが末尾かつ未確定ローマ字が空または `"n"`/`"nn"` のときに `live_convert_after_ms = Some(live_delay_ms)` を返す。
   - `Left` / `Right` / `Home` / `End`: 未確定読み内のカーソルを移動し、`preedit_cursor` でフロントエンドへカーソル位置を伝える（途中編集中はライブ変換タイマーを止める）。
   - `Backspace` / `Delete`: まず `romaji.backspace()`、空ならカーソル前後 1 文字を削除。空になれば `Idle` へ。
   - `Escape`: 全消去して `Idle` へ。
   - `Enter`: `romaji.flush()` して未変換のまま確定（`commit_text`）→ `Idle`。
   - `F6` / `F7`: 読みをひらがな / カタカナに一発変換して表示（または確定）。
   - `Space` / `Henkan`: `romaji.flush()` し、変換を実行して `Converting`（文節変換モード）または `WholeConverting` へ遷移。
   - `TriggerLiveConvert`（タイマー満了）: エンジン準備完了かつ変換可能読みなら変換を実行し **`LiveConverted`** 状態へ遷移（ライブ変換結果が読みと同一なら `Composing` のまま維持）。
3. **`LiveConverted`（ライブ変換済み）**:
   - 変換結果を `PreeditSpan`（文節ごと。`ambiguous == true` の文節は `PreeditStyle::Ambiguous`、それ以外は `Underline`）で表示し、通常は候補ウィンドウを出さない。`live_ambiguous_candidates` が有効で曖昧な文節がある場合は、最初の曖昧文節を `PreeditStyle::Selected` としてその候補ウィンドウを自動で開く。
   - **続けて文字キーを打った場合**: 確定せずに `Composing` へ戻し、入力文字を `reading` へ追加して再変換タイマーをセットする（Android / `nayuta-linux` と同じ直感的なライブ変換体験）。
   - `Enter`: 現在の変換結果を確定し、`learn()` を呼んで `Idle` へ。
   - `Space` / `Down` / `Tab`: **`SegmentConverting`**（文節ごとの候補選択モード）へ移行（候補ウィンドウが既に開いている場合は `Space` / `Down` で次候補へ進み、`1`..`9`・クリック・`Right`/`Left`・`Tab` もそのまま文節操作として機能する）。
     - `ambiguous_focus` が有効（既定）の場合、`Space` / `Down` でも最初の曖昧語（曖昧語が無ければ曖昧さスコア最大の文節）へフォーカスする。`Tab` は常に最初の曖昧語へフォーカス移動する。
   - `Escape` / `Backspace`: 変換解除して `Composing`（読み）へ戻る。
4. **`SegmentConverting`（文節ごとの変換・候補選択モード）**:
   - `segments: Vec<Segment>` と `focused_segment: usize`、`selected_candidate: Vec<usize>` を保持する。
   - `ambiguous_focus` が有効（既定）のとき、変換開始時の初期フォーカスは最初の曖昧語（無ければ曖昧さスコア最大の文節）になる。
   - `preedit` は各文節を出力し、`focused_segment` を `PreeditStyle::Selected`、他の曖昧文節を `PreeditStyle::Ambiguous`、その他を `PreeditStyle::Underline` とする。
   - 候補ウィンドウには `segments[focused_segment].candidates` を表示（`page_size = 9`）。
   - キー操作:
     - `Space` / `Down` / `PageDown`: フォーカス文節の次候補へ（循環）
     - `Shift + Space` / `Up` / `PageUp`: 前候補へ（循環）
     - `1`..`9`: 該当候補を選択（単一文節なら即確定、複数文節なら `ambiguous_focus` 有効時は次の曖昧語へ進み、無ければ確定；無効時は次文節へ進み末尾で確定）
     - `Right` / `Left`（修飾なし）: フォーカス文節を右/左へ移動
     - `Shift + Right` / `Shift + Left`: フォーカス文節の区切りを 1 文字伸ばす / 縮める（該当文節を `candidates_for` で引き直し、残りの末尾は確定済み前半を文脈として `segments()` で再分割する）
     - `Tab` / `Shift+Tab`: 次の/前の曖昧語（`ambiguous == true`）へジャンプ（無ければ次/前の文節）
     - `Enter`: 全文節を結合して確定し、各文節（または確定語）に対して `learn()` を呼ぶ（`online_learning` 有効時のみ）とともに、`auto_user_dict` 有効時は手動変更した文節をユーザー辞書へ記憶して `Idle` へ。ただしシステム辞書・数詞・英語辞書に既にある語は `should_auto_learn_user_word` が偽を返すため記憶しない（同音異義語の固定化防止）
     - `Escape` / `Backspace`: `Composing`（読み）へ戻る
     - 文字キー（小文字ローマ字等）: 現在の変換結果を確定して `learn()` し、新しい文字から `Composing` を開始
5. **`FocusOut` / `Reset`**:
   - 未確定入力がある場合はクリーンにリセットし、`preedit` / `candidates` を空・タイマー解除で返す（`FocusOut` 時に設定で自動確定しない既定＝他IME互換の安全動作）。

---

## 4. Daemon Lifecycle & Client Auto-Start (`nayuta-daemon`, `nayuta-client`)

- **デーモン起動**:
  1. 起動直後にソケットをバインドして `Hello` / `Status` / `CreateSession` 等を受付開始する。
  2. 別スレッドで `NayutaEngine`（`.ndict`, `bigram.bin`, `scorer.onnx`, `surface_refiner.onnx`）をロードし、完了時に `EngineStatus` を `Loading` → `Ready`（ONNX 失敗時は `Degraded`）へ原子的に切り替える。
  3. 複数起動防止のため、起動前に既存ソケットへ `Ping/Hello` を試み、応答があれば即終了（0）する。応答しない古いソケットファイル（stale socket）は削除して再バインドする。
- **クライアント自動起動 (`nayuta-client`)**:
  - 接続失敗時、`nayuta-daemon` バイナリ（環境変数 `NAYUTA_DAEMON_BIN` → 同階層 → `PATH`）をデタッチドプロセスとして起動し、短いバックオフ（例: 20ms × 最大 15 回 = 300ms）で再接続を試みる。
  - それでも接続できない場合、フロントエンドへエラーを返し、フロントエンドはキーを素通しする（フリーズ・クラッシュ禁止）。

---

## 5. C ABI Specification (`nayuta-client-ffi`)

`cbindgen` で `include/nayuta_client.h` を生成する。すべての関数は `panic::catch_unwind` で保護し、NULL ポインタ安全にする。

```c
typedef struct NayutaClient NayutaClient;

typedef enum NayutaKeyCode {
    NAYUTA_KEY_CHAR = 0,
    NAYUTA_KEY_SPACE,
    NAYUTA_KEY_ENTER,
    NAYUTA_KEY_BACKSPACE,
    NAYUTA_KEY_DELETE,
    NAYUTA_KEY_ESCAPE,
    NAYUTA_KEY_TAB,
    NAYUTA_KEY_LEFT,
    NAYUTA_KEY_RIGHT,
    NAYUTA_KEY_UP,
    NAYUTA_KEY_DOWN,
    NAYUTA_KEY_PAGE_UP,
    NAYUTA_KEY_PAGE_DOWN,
    NAYUTA_KEY_HOME,
    NAYUTA_KEY_END,
    NAYUTA_KEY_F6,
    NAYUTA_KEY_F7,
    NAYUTA_KEY_F8,
    NAYUTA_KEY_F9,
    NAYUTA_KEY_F10,
    NAYUTA_KEY_MUHENKAN,
    NAYUTA_KEY_HENKAN,
    NAYUTA_KEY_HIRAGANA_KATAKANA,
    NAYUTA_KEY_EISU,
} NayutaKeyCode;

typedef struct NayutaKeyEvent {
    NayutaKeyCode code;
    uint32_t unicode_char; // code == NAYUTA_KEY_CHAR のとき有効 (UTF-32)
    bool shift;
    bool ctrl;
    bool alt;
    bool super_key;
} NayutaKeyEvent;

typedef enum NayutaPreeditStyle {
    NAYUTA_PREEDIT_PLAIN = 0,
    NAYUTA_PREEDIT_UNDERLINE = 1,
    NAYUTA_PREEDIT_SELECTED = 2,
    NAYUTA_PREEDIT_AMBIGUOUS = 3,
} NayutaPreeditStyle;

typedef struct NayutaPreeditSpan {
    const char *text; // UTF-8 NUL-terminated
    NayutaPreeditStyle style;
} NayutaPreeditSpan;

typedef struct NayutaCandidateItem {
    const char *surface;    // UTF-8 NUL-terminated
    const char *annotation; // nullable
} NayutaCandidateItem;

typedef struct NayutaUiUpdate {
    bool ok;                // false の場合通信失敗（フロントは素通し）
    bool handled;
    const char *commit_text; // nullable
    const char *aux_text;    // nullable
    const NayutaPreeditSpan *preedit;
    size_t preedit_len;
    const NayutaCandidateItem *candidates; // nullable
    size_t candidates_len;
    size_t candidate_cursor;
    size_t candidate_page_size;
    bool has_live_timer;
    uint32_t live_convert_after_ms;
} NayutaUiUpdate;

NayutaClient *nayuta_client_new(const char *client_name); // nullable socket override via env
void nayuta_client_free(NayutaClient *client);

uint64_t nayuta_session_create(NayutaClient *client); // 0 on failure
void nayuta_session_destroy(NayutaClient *client, uint64_t session_id);

NayutaUiUpdate *nayuta_session_process_key(
    NayutaClient *client,
    uint64_t session_id,
    NayutaKeyEvent key,
    const char *surrounding_context,       // nullable UTF-8（カーソル前）
    const char *surrounding_context_after  // nullable UTF-8（カーソル後）
);
NayutaUiUpdate *nayuta_session_trigger_live_convert(
    NayutaClient *client,
    uint64_t session_id,
    const char *surrounding_context,
    const char *surrounding_context_after
);
NayutaUiUpdate *nayuta_session_select_candidate(
    NayutaClient *client,
    uint64_t session_id,
    size_t index,
    const char *surrounding_context,
    const char *surrounding_context_after
);
NayutaUiUpdate *nayuta_session_focus_out(NayutaClient *client, uint64_t session_id);
NayutaUiUpdate *nayuta_session_reset(NayutaClient *client, uint64_t session_id);

void nayuta_ui_update_free(NayutaUiUpdate *update);
```
