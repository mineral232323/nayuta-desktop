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
pub const PROTOCOL_VERSION: u32 = 1;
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
    },
    /// フロント側のワンショットタイマー満了時に呼ぶライブ変換トリガ
    TriggerLiveConvert {
        session_id: SessionId,
        surrounding_context: Option<String>,
    },
    /// 候補リストをマウスクリック等で直接選択したとき
    SelectCandidate {
        session_id: SessionId,
        index: usize,
        surrounding_context: Option<String>,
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
    Ok,
    Error {
        message: String,
    },
}
```

---

## 3. Session State Machine (`nayuta-session`)

### 3.1 Romaji-to-Kana (`RomajiState`)
[nayuta-linux/src/fcitx5/romaji.cpp](file:///home/ryouta/products/nayuta-linux/src/fcitx5/romaji.cpp) の仕様を完全移植する:
- `"n'"` → `ん`
- `"nn"` + 次文字（母音または `y`）→ 先頭 `n` だけ `ん` にし残りを次音節へ（`konnichiha` → `こんにちは`）；それ以外は `"nn"` を `ん` にする。`"nn"` 単独は次文字待ち（`pending_display()` は `"ん"` を返す）。
- `"n"` + 子音（母音でも `y` でもない）→ `ん`
- 同一促音子音の連続（`n/x/l/y/w` 以外）→ `っ`
- 最大 4 文字の最長一致テーブル（母音・各行・拗音・小書き `x`/`l`・`tch` 系・記号 `- . , ? ! [ ] / ~`・vim 風矢印 `zh/zj/zk/zl`）
- `backspace()`: `pending` が `"n"` / `"nn"` のときは 1 回で消去。それ以外は末尾 1 文字削除。
- `flush()`: 確定・変換開始時に末尾の `"n"` / `"nn"` を `"ん"` に確定する。

### 3.2 Input States
1. **`Idle`（未入力）**:
   - `Ctrl` / `Alt` / `Super` 付きキーはすべて `handled: false`（アプリへ素通し）。
   - 小文字ローマ字対象文字または全角かな/記号を受け取ると `Composing` へ遷移。
   - 大文字英字・数字・Space・Enter・Backspace 等は `handled: false` で素通し。
2. **`Composing`（読み入力中）**:
   - ローマ字入力で `reading` を更新し、`live_convert_after_ms = Some(live_delay_ms)`（未確定ローマ字が空または `"n"`/`"nn"` のとき）を返す。
   - `Backspace`: まず `romaji.backspace()`、空なら `reading` 末尾 1 文字を削除。空になれば `Idle` へ。
   - `Escape`: 全消去して `Idle` へ。
   - `Enter`: `romaji.flush()` して未変換のまま確定（`commit_text`）→ `Idle`。
   - `F6` / `F7`: 読みをひらがな / カタカナに一発変換して表示（または確定）。
   - `Space` / `Henkan`: `romaji.flush()` し、変換を実行して `Converting`（文節変換モード）または `WholeConverting` へ遷移。
   - `TriggerLiveConvert`（タイマー満了）: エンジン準備完了かつ変換可能読みなら変換を実行し **`LiveConverted`** 状態へ遷移（ライブ変換結果が読みと同一なら `Composing` のまま維持）。
3. **`LiveConverted`（ライブ変換済み）**:
   - 変換結果を `PreeditSpan`（文節ごと。`ambiguous == true` の文節は `PreeditStyle::Ambiguous`、それ以外は `Underline`）で表示し、候補ウィンドウは出さない（または設定により表示）。
   - **続けて文字キーを打った場合**: 確定せずに `Composing` へ戻し、入力文字を `reading` へ追加して再変換タイマーをセットする（Android / `nayuta-linux` と同じ直感的なライブ変換体験）。
   - `Enter`: 現在の変換結果を確定し、`learn()` を呼んで `Idle` へ。
   - `Space` / `Down` / `Tab`: **`SegmentConverting`**（文節ごとの候補選択モード）へ移行。
     - `Tab` の場合、曖昧語（`ambiguous == true`）があれば最初の曖昧語へフォーカス移動する。
   - `Escape` / `Backspace`: 変換解除して `Composing`（読み）へ戻る。
4. **`SegmentConverting`（文節ごとの変換・候補選択モード）**:
   - `segments: Vec<Segment>` と `focused_segment: usize`、`selected_candidate: Vec<usize>` を保持する。
   - `preedit` は各文節を出力し、`focused_segment` を `PreeditStyle::Selected`、他の曖昧文節を `PreeditStyle::Ambiguous`、その他を `PreeditStyle::Underline` とする。
   - 候補ウィンドウには `segments[focused_segment].candidates` を表示（`page_size = 9`）。
   - キー操作:
     - `Space` / `Down` / `PageDown`: フォーカス文節の次候補へ（循環）
     - `Up` / `PageUp`: 前候補へ（循環）
     - `1`..`9`: 該当候補を選択（単一文節なら即確定、複数文節なら選択を反映し次文節または次の曖昧語へ）
     - `Right` / `Left`（修飾なし）: フォーカス文節を右/左へ移動
     - `Shift + Right` / `Shift + Left`: フォーカス文節の区切りを 1 文字伸ばす / 縮める（`candidates_for` で候補引き直し）
     - `Tab` / `Shift+Tab`: 次の/前の曖昧語（`ambiguous == true`）へジャンプ（無ければ次/前の文節）
     - `Enter`: 全文節を結合して確定し、各文節（または確定語）に対して `learn()` を呼んで `Idle` へ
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
    const char *surrounding_context // nullable UTF-8
);
NayutaUiUpdate *nayuta_session_trigger_live_convert(
    NayutaClient *client,
    uint64_t session_id,
    const char *surrounding_context // nullable UTF-8
);
NayutaUiUpdate *nayuta_session_select_candidate(
    NayutaClient *client,
    uint64_t session_id,
    size_t index,
    const char *surrounding_context // nullable UTF-8
);
NayutaUiUpdate *nayuta_session_focus_out(NayutaClient *client, uint64_t session_id);
NayutaUiUpdate *nayuta_session_reset(NayutaClient *client, uint64_t session_id);

void nayuta_ui_update_free(NayutaUiUpdate *update);
```
