# Nayuta Conversion Engine Specification (`nayuta-engine`)

本仕様書は `~/products/Nayuta` (v0.2.23) の Kotlin 実装と **アルゴリズム・定数・バイナリ読み込み仕様を 100% 一致させる** ためのリファレンスである。

参照元ソース（すべて `~/products/Nayuta/android/app/src/main/java/com/nayuta/ime/converter/` 配下）:
- `Converter.kt`
- `dict/Dictionary.kt`, `dict/BigramLM.kt`, `dict/EnglishLexicon.kt`, `dict/UserDictionary.kt`
- `dict/Lattice.kt`, `dict/LatticeConverter.kt`
- `bert/CharVocab.kt`, `bert/BertScorer.kt`, `bert/SurfaceRefiner.kt`, `bert/OnlineLearner.kt`

---

## 1. Public Engine Contract

```rust
pub struct Segment {
    pub start: usize,           // 読みの文字（char / UTF-16 code unit; かなは BMP なので同一）添字
    pub end: usize,
    pub candidates: Vec<String>, // 0 番目は必ず採用表記（ライブ変換結果）
    pub ambiguous: bool,
    pub ambiguity_score: f32,
}

pub trait Converter: Send + Sync {
    fn convert(&self, reading: &str, context: &str) -> Vec<String>;
    fn segments(&self, reading: &str, context: &str) -> Vec<Segment>;
    fn candidates_for(&self, reading: &str) -> Vec<String>;
    fn learn(&self, context: &str, reading: &str, candidates: &[String], chosen: usize);
}
```

※ 注意: `reading` の添字（`start`, `end`）は **文字数（`char` インデックス）** とする。日本語ひらがな・カタカナ・BMP 記号では Kotlin の UTF-16 `String.length` と 1:1 対応する。内部で UTF-8 バイト位置と混同しないこと（必ず `Vec<char>` または文字境界スライスで扱う）。

---

## 2. Binary & Text Asset Formats

### 2.1 `dict/lexicon.ndict` (`NDX2`)
Little-endian、4バイト境界整列、64バイトヘッダ。`memmap2::Mmap` で読み取り専用マップする。

| Offset | Type | Field | 備考 |
|---|---|---|---|
| 0 | `u32` | `magic` | `0x3258444E` (`b"NDX2"`) |
| 4 | `u32` | `version` | `1` |
| 8 | `u32` | `reading_count` (`rc`) | 読みの総数 |
| 12 | `u32` | `entry_count` (`ec`) | 全エントリ数 |
| 16 | `u32` | `max_reading_len` | 読みの最大文字数（例: `24`） |
| 20 | `u32` | `reading_chars_off` | UTF-16LE 配列のバイトオフセット |
| 24 | `u32` | `reading_chars_len` | UTF-16 コード単位数 |
| 28 | `u32` | `surface_chars_off` | UTF-16LE 配列のバイトオフセット |
| 32 | `u32` | `surface_chars_len` | UTF-16 コード単位数 |
| 36 | `u32` | `reading_offsets_off` | `rc + 1` 個の `u32`（`reading_chars` 内のコード単位オフセット） |
| 40 | `u32` | `entry_start_off` | `rc` 個の `u32` |
| 44 | `u32` | `entry_count_off` | `rc` 個の **`u16`**（**符号なし必須**: 32768 以上で負にしないこと） |
| 48 | `u32` | `surface_offsets_off` | `ec + 1` 個の `u32`（`surface_chars` 内のコード単位オフセット） |
| 52 | `u32` | `costs_off` | `ec` 個の **`i16`**（`-logP * 100`, 1/100 nat 単位） |

**重要仕様**:
- 読みの二分探索（`index_of_reading`）は **UTF-16 コード単位（`u16`）の辞書順** でソートされている。検索時はクエリ文字列を `encode_utf16()` して `u16` 単位で比較すること（UTF-8 バイト順と混同しない）。
- 同一読み内のエントリは **コスト順ではなく Unicode 順** で格納されているため、`candidates_for` では必ず `cost` 昇順で安定ソート（`sort_by_key`）すること。
- `unknown_cost = 2500`。
- 単体テスト用にメモリ上で `NDX2` バッファを組み立てる `Dictionary::pack_for_test(...)` を実装すること。

### 2.2 `dict/bigram.bin` (`NBGY`)
Little-endian CSR 形式。
1. `magic: u32` = `0x5947424E` (`b"NBGY"`)
2. `version: u32`（読み飛ばし）
3. `v: u32`（語彙数）
4. `p: u32`（ペア数）
5. `starts: [u32; v + 1]`
6. `rights: [u32; p]`
7. `costs: [i16; p]`（1/100 nat 単位）
8. 残り全バイト: UTF-8 改行（`\n`）区切りの語彙リスト。行番号 `i` (`0..v`) が語彙 ID。空行は無視。

検索 `cost(prev: Option<&str>, cur: &str) -> Option<i32>`:
- `prev` が `None` なら `None`。
- `p = word_id[prev]?`, `c = word_id[cur]?`。
- `rights[starts[p]..starts[p+1]]` を二分探索して `c` が見つかれば `Some(costs[mid] as i32)`、無ければ `None`。

### 2.3 `dict/english.tsv`
- UTF-8 テキスト（任意で `.tsv.gz` にも対応可）。
- **1 行目はヘッダとして無条件に読み飛ばす**。
- 空行・`#` 始まりをスキップし、最初の `\t` で `reading` と `surface` に分割して `HashMap<String, String>` に格納する。

### 2.4 `model/vocab.txt` (`CharVocab`)
- UTF-8 改行区切り。行番号 `i` がトークン ID（`i64`）。
- 特殊トークン ID:
  - `pad`: `map["[PAD]"]` (default `0`)
  - `unk`: `map["[UNK]"]` (default `0`)
  - `cls`: `map["[CLS]"]` (default `1`)
  - `sep`: `map["[SEP]"]` (default `2`)
- エンコード規則 `encode(text: &str) -> Vec<i64>`:
  - `text.chars()` の 1 文字 `ch` ごとに `unicode_normalization::UnicodeNormalization::nfkc` を適用。
  - NFKC 結果が **ちょうど 1 `char`** ならその文字列、そうでなければ元の `ch` の文字列をキーとして `map` を引き、無ければ `unk`。
  - これにより入力文字数とトークン ID 数が必ず **1:1 対応** する。

### 2.5 `model/unigram_vocab.tsv` (`UnigramVocab`, `vocab_type = "subword"` 時)
- UTF-8 TSV（`<piece>\t<score>`、空行を除く行番号 `0..N-1` がトークン ID）。
- SentencePiece Unigram 互換の Viterbi 分割をコードポイント単位で行う:
  - 半角スペース `' '` は `▁` (`U+2581`) に置換する（Metaspace 前処理）。
  - 未知コードポイントには `min_score - 10.0` を与え、UTF-8 バイト列 `<0xXX>` トークンへ展開する（`byte_fallback`）。
- 特殊トークン ID（`<s>`, `</s>`, `<pad>`, `<mask>`, `<unk>`）は TSV から解決し、`SurfaceRefiner` ロード時は ONNX メタデータ（`cls_id`, `sep_id`, `pad_id`, `mask_id`, `unk_id`）が存在すればそちらで上書きする。

---

## 3. Lattice & Beam Search (`Lattice.kt` & `LatticeConverter.kt`)

### 定数（`device` 既定プリセット = Android v0.2.17 完全一致）
- `BEAM = 32`
- `WANT = 48`
- `MAX_SPAN_LEN = 24`（`min(dict.max_reading_len, 24)`）
- `MAX_CANDIDATES = 8`
- `MAX_SUGGESTIONS = 9`
- `GEN_DELTA = 100`（1.0 nat）
- `BETA = 0.5_f32`
- `USER_COST = 0_i32`
- `UNKNOWN_COST = 2500_i32`
- `WORST_LOGPROB = -6.0_f32`
- `KEY_STRIDE = 1000_i64`（`span_key(start, end) = start * 1000 + end`）

### 3.1 `build_lattice`
入力読み（文字数 `n`）に対し、各開始位置 `i in 0..n` について `j in (i+1)..=min(n, i + max_span_len)`:
1. 辞書候補を先頭から最大 `max_candidates` 件（`dict` の格納順で `min(surface_count, max_candidates)` 件）、スパン `(i, j)` 内の重複表記を除いて `Arc { start: i, end: j, surface, cost, extra: 0 }` を追加。
   - **重要**: Kotlin `dictionarySource` は `0..min(surfaceCountOf(idx), limit)` をそのまま返している（ソートせずに先頭 `limit` 件を取る点まで一致させること！）。
2. ユーザー辞書 `user_entries(&reading[i..j])` の各表記 `u`:
   - すでに `(i, j)` に同じ表記の `Arc` があれば、その `cost` を `user_cost` (`0`) に差し替える。
   - 無ければ `Arc { start: i, end: j, surface: u, cost: user_cost, extra: 0 }` を追加。
3. 複合数詞弧 (`numeral::parse_compound`): `j - i >= 2` かつ `seen.len() < max_candidates` のとき、`Numeral.kt` と同一規則で複合数詞を算用数字へ変換した `Arc`（`DEFAULT_NUMERAL_COST = 1200`）を追加（単一の曖昧語 `に`, `せん`, `ご`, `じゅう` 等は除外）。
4. 未知語 1 文字弧: `(i, i+1)` に `reading[i..i+1]` と同じ表記の `Arc` が無ければ `Arc { start: i, end: i+1, surface: ch, cost: unknown_cost, extra: 0 }` を追加。
5. **英語弧はラティスに入れない**（読み全体一致のときだけ候補欄に追加する）。

### 3.2 `nbest` (Bigram 誘導ビーム探索)
- `beams[0] = [Hyp { cost: 0, surface: "", arcs: [] }]`
- `i in 0..n`:
  - `trim_beam(beams[i], beam)`: `cost` 昇順でソートし、出力文字列 `h.surface` が重複しないように先頭から最大 `beam` 本を残す。
  - 各 `h` と各 `arc in by_start[i]` について遷移コスト `step`:
    - `arc.cost == user_cost` → `arc.total()`
    - `prev.is_none()`（文頭）→ `arc.total()`
    - `lm.is_some()` → `lm.cost(prev, &arc.surface).unwrap_or(arc.total() + delta)`
    - `lm.is_none()` → `arc.total()`
  - `beams[arc.end].push(Hyp { cost: h.cost + step, surface: h.surface + arc.surface, arcs: h.arcs + [arc] })`
- `beams[n]` を `cost` 昇順ソートし、`surface` 重複除去して最大 `want` 本の経路を返す。

### 3.3 `build_span_surfaces`
- 挿入順を保持するマップ（`IndexMap` または順序保持ベクタ + HashMap）でスパン `(start, end)` ごとに候補表記リストを作る:
  1. `paths` 内に出現した表記を先に入れる（重複なし、最大 `max_candidates`）。
  2. 残りの枠を `dictionarySource` の上位候補で埋める（重複なし、最大 `max_candidates`）。

### 3.4 `log_softmax`
- 有効部分 `0..n` について `f64` 累積で `lse = maxv + ln(sum(exp((row[j] - maxv) as f64))) as f32`。
- `j < n` は `row[j] - lse`、それ以外は `WORST_LOGPROB (-6.0)`。

### 3.5 `rerank_scored`（1段目再ランク）
各経路 `path` のスコア `c: i32` を計算し昇順ソート:
```text
prev = None
for a in path:
    if a.cost == user_cost:
        c += user_cost
        prev = Some(a.surface)
        continue
    c += lm.cost(prev, a.surface).unwrap_or(a.cost)
    lp = logp[span_key(a.start, a.end)][a.surface].unwrap_or(WORST_LOGPROB)
    c += (-beta * lp * 100.0) as i32   // Kotlin Float.toInt() = 0方向切り捨て (Rust `as i32`)
    prev = Some(a.surface)
```

---

## 4. Stage 1: `BertScorer` (`model/scorer.onnx`)

- 定数: `MAX_CTX = 64`, `MAX_READ = 48`, `MAX_SURF = 12`, `MAX_CANDIDATES = 8`。
- `hidden` 次元は ONNX 入力 `"w"` の shape `[1, hidden]` から取得（取得不可時は `384`）。
- オンライン学習対応判定: ONNX モデルが入力 `"w"` と出力 `"extra"`, `"phi"` をすべて持つ場合のみ有効。`logits` のみを出力するモデル（例: v6 再適応スコアラー）では `"w"` を渡さず `"logits"` のみを取得し、`phi_for_span()` は `Ok(None)` を返して安全に no-op となる。
- 入力シーケンス:
  - `ctx` = `context` の末尾最大 `MAX_CTX` 文字
  - `read` = `reading` の先頭最大 `MAX_READ` 文字
  - `input_ids` = `[CLS] + encode(ctx) + [SEP] + encode(read) + [SEP]`（shape `[1, seq_len]`, `i64`）
  - `attention_mask` = all `1`（shape `[1, seq_len]`, `i64`）
  - `offset = 1 + ctx_ids.len() + 1`
  - `starts[i] = (offset + sp.start) as i64`, `ends[i] = (offset + sp.end) as i64`（shape `[1, W]`, `i64`）
  - `cand_ids` / `cand_mask`: shape `[1, W, K, MAX_SURF]`, `i64`。初期値 `0`、候補文字数 `min(ids.len(), MAX_SURF)` 分だけ ID と `1` を詰める。
  - `w`: shape `[1, hidden]`, `f32`（`OnlineLearner.w`）。
- 推論出力:
  - **`score()`**: 出力 `"logits"` `[1, W, K]` と `"extra"` `[1, W, K]` のみを要求。
    - `j < spans[i].surfaces.len()` なら `logits[0, i, j] + extra[0, i, j]`、それ以外は `-1e4_f32`。
  - **`phi_for_span()`**（学習用、`W = 1`）: `"logits"`, `"extra"`, `"phi"` `[1, 1, K, H]` を要求。

---

## 5. Stage 2: `SurfaceRefiner` (`model/surface_refiner.onnx`, Optional)

モデルが存在しない・設定で無効な場合は `None` とし、1段目のみで動作する。

- ONNX custom metadata からパラメータを読み込む（無効/未設定時の既定値）:
  - `vocab_type`: `"char"`（未設定時の既定、`CharVocab`）または `"subword"`（`UnigramVocab` + `model/unigram_vocab.tsv`）
  - `gamma_cand`: `1.0_f32`
  - `max_ctx`: `32_usize`
  - `k`: `8_usize`
  - `cand_len`: `12_usize`
  - `cls_id` / `sep_id` / `pad_id` / `mask_id` / `unk_id`（`vocab_type = "subword"` 時の特殊トークン ID 上書き）
  - Phase B/C 関連（未設定なら下記の既定値、ONNX の入出力名からも自動判定）:
    - `has_reading_emb`: `read_ids` / `read_mask` を受けるモデルか（既定 `false`）
    - `max_read_len`: `16_usize`（読み埋め込みの最大トークン数）
    - `mid_no_sep`: 文途中で `[SEP]` を省くモデルか（既定 `false`）
    - `max_right_ctx`: `16_usize`（右文脈の最大トークン数）
    - `has_path_head`: `path_logits` を返すモデルか（既定 `false`）
    - `path_w_cost` / `path_w_head` / `path_w_err` / `path_w_cand`: `1.0 / 1.0 / 0.5 / 0.5`
- エンコード (`encode_refiner_input_full`、Android v0.2.23 の `encode_refiner_input` と一致):
  - `[CLS] + encode_ctx(context, max_ctx) + [SEP] + s_0 + ... + s_{W-1} + [SEP] + encode_right_ctx(right_context, max_right_ctx) + [SEP]`
  - `mid_no_sep` かつ文脈が空でなく文末終端文字（`。．.！!？?…\n`）で終わらないときは、左/右の `[SEP]` を省いて文節へ直結する（右文脈側は**先頭**が終端文字のときに `[SEP]` を入れる）。
  - 文脈の切り詰めは `char` 語彙なら末尾 `max_ctx` 文字、`subword` 語彙なら末尾 `max(2 * max_ctx, max_ctx)` 文字を分割した上で末尾 `max_ctx` トークン。右文脈は先頭側で同じ規則（`encode_right_context`）。
  - 各文節 `w` が空表記なら `[UNK]` 1 トークンを挿入し、`1 <= starts[w] < ends[w] <= seq_len - 1` を保証。
  - `cand_ids`: `[B, W, K, cand_len]` を `vocab.pad` で初期化、`cand_mask`: `0` で初期化し有効文字に `1`。
  - `read_ids` / `read_mask`: `[B, W, max_read_len]`（`has_reading_emb` のときだけ）。読みを先頭 `max_read_len` トークンまで詰める。
- バッチ（Phase C・`collate_refiner_batch`）: 上位 `REFINER_TOP_K_PATHS = 4` 経路を 1 回の forward にまとめる。
  `input_ids` は `pad`、それ以外は `0` でパディングし、`starts` / `ends` は経路ごとの文節数でずらす。
- 出力: `"err_logits"` → `err_probs[w] = sigmoid(err_logits[w])`, `"cand_logits"` → `[W][K]`、`has_path_head` なら `"path_logits"` → `path_logit`（未搭載時 `0.0`）。
- 統合ロジック（`Lattice.kt` 430–603 行と完全一致）:
  - 定数: `REFINER_TAU_ERR_APPLY = 0.15`, `REFINER_TAU_MARGIN = 0.0`, `REFINER_AMBIGUITY_ERR_THRESHOLD = 0.25`, `REFINER_DEFAULT_LOGP = -6.0`。
  - `build_refiner_span_candidates`: 辞書候補をコスト昇順で最大 `max_candidates` 件取り、`chosen.surface` が無ければ末尾を差し替え/追加。
  - `compute_span_local_scores`:
    - `conn_cost(lm, prev, cur, cur_unigram) = (lm.cost(prev, cur).unwrap_or(cur_unigram)) as f32 / 100.0`
    - `local = conn(prev, c) + (if next { conn(c, next) } else { 0 }) - beta * logp(w, c).unwrap_or(-6.0)`
    - `s1_local = -local`
  - `apply_surface_refiner`:
    - `fused[j] = s1[j] + gamma_cand * cand_logits[w][j]`
    - スキップ条件: `arc.cost == user_cost` / 有効候補数 < 2 / `p_err < tau_err_apply` / `fused[best_j] - fused[cur_j] < tau_margin`。
  - `fuse_path_score`（Phase C・`surface_refiner.fuse_path_scores` と一致）:
    - `score = -w_cost * base_cost + w_head * path_logit + w_err * Σ_w log σ(-err_logits[w]) + w_cand * Σ_{w: 有効候補数 >= 2} log p(cand_pred[w])`
    - `base_cost = cost_centi / 100.0`。上位 `REFINER_TOP_K_PATHS` 経路のうち `score` 最大の経路を採用する。
    - 採用経路が 1 位でない、または修正が入った場合はその経路を 1 位に挿入（表記重複除去）。

---

## 6. Segments, Ambiguity & `candidates_for`

### `segments(reading, context, right_context)`
1. `ranked_paths_with_logp` の 1 位経路 `best` の各 `Arc` ごとに `Segment` を生成。
2. `build_segment_candidates` の優先順（重複除去）:
   - `chosen_surface`（**必ず 0 番目**）
   - ユーザー辞書候補
   - 英語候補（`english.lookup(span)`）
   - スパン辞書候補:
     - `refiner_scores` あり: `refiner_score` 降順 → `logp` 降順 → `cost` 昇順
     - `refiner_scores` なし: `logp` 降順 → `cost` 昇順
   - `hira2kata(span)`（`0x3041..=0x3096` を `+0x60`）
   - `span`（ひらがなそのまま）
3. `evaluate_segment_ambiguity`（`AMBIGUITY_MARGIN = 2.5`）:
   - 除外条件（`ambiguous = false, score = -inf`）:
     - `chosen_cost == user_cost`
     - スパン内のユニーク表記数 <= 1
     - `chosen_surface` が 1 文字のひらがな（`\u{3041}..=\u{3096}`）
   - Refiner の `p_err` がある場合: `(p_err >= 0.25, p_err)`
   - 無い場合: `score(s) = -(cost / 100.0) + beta * logp(s)`（`logp` 無しは `-(cost / 100.0)` のみ）で `margin = chosen_score - best_alt_score` を計算し、`(margin < 2.5, -margin)`。

### `candidates_for(reading)`
ユーザー辞書 → 英語候補 → 辞書候補（**必ず `cost` 昇順に安定ソート**） → `hira2kata(reading)` → `numeral::parse_compound(reading)` → `reading`（重複除去）。

---

## 7. Online Learning & User Dictionary

### `OnlineLearner`（Android v0.2.23 準拠）
- 定数: `LR = 0.1_f32`, `WEIGHT_DECAY = 1e-3_f32`, `MAX_ABS = 1.0_f32`, `ALGO_VERSION = 2`
  （旧 `3.0 / 1e-4 / 5.0` は学習が暴走しスコアを恒久的に歪めたため引き下げ）。
- 学習は設定 `online_learning` が有効なときだけ動く（**既定はオフ**）。
- `learn(context, reading, candidates, chosen)`:
  - `candidates.len() < 2` または `> MAX_CANDIDATES` の場合は何もしない。
  - `phi_for_span` で `logits`, `extra`, `phi` を取得し、`probs = softmax(logits + extra)` を計算。
  - `grad[d] = sum_k ((if k == chosen { probs[k] - 1.0 } else { probs[k] }) * phi[k][d])`
  - `w[d] = (w[d] - LR * (grad[d] + WEIGHT_DECAY * w[d])).clamp(-MAX_ABS, MAX_ABS)`
  - `update_count += 1`、JSON ファイルへアトミック保存（temp file + rename）。
- 世代管理:
  - `algoVersion` が現行 `ALGO_VERSION` 未満の状態は読み込み時にゼロ初期化して保存し直す
    （旧 LR 時代の重みを引き継がない）。
  - `sync_model_signature(scorer-<size>)`: 搭載 `scorer.onnx` が差し替わっていたら重みを破棄。
    旧モデルの特徴空間で学習した `w` が新モデルのスコアを歪めるのを防ぐ。
- JSON フォーマット（Android 版と完全互換。`algoVersion` / `modelSignature` は追加項目）:
  ```json
  {
    "type": "nayuta-online-learner",
    "version": 1,
    "hidden": 384,
    "updateCount": 12,
    "w": [0.0, ...],
    "algoVersion": 2,
    "modelSignature": "scorer-1234567"
  }
  ```

### `UserDictionary`
- TSV 形式 `reading\tsurface\n` をデータディレクトリ `user_dict.tsv` にアトミック保存。
- 新規追加時は先頭（最優先）に挿入、同一 `(reading, surface)` は重複登録しない。
- 自動登録（`auto_user_dict`）は `should_auto_learn_user_word` が真のときだけ行う:
  システム辞書・数詞・英語辞書に既存の語と読みそのものは覚えない（同音異義語の固定化を防ぐ）。
- `prune_once(flag, pred)`: アップグレード時に 1 回だけ該当エントリを掃除する。
  - フラグは `user_dict.tsv.flags` に記録し、ユーザーが後から登録し直した語は残す。
  - `pruned_auto_homophones_v1`: 旧バージョンが自動登録したシステム辞書内の一般語を除去。

---

## 8. CLI (`nayuta-cli`) Requirements

`nayuta-linux` の `nayuta-conv` と同等の使い勝手を提供する:
- `nayuta-cli convert --text <reading> [--context <ctx>] [--assets <dir>] [--json]`
- `nayuta-cli segments --text <reading> [--context <ctx>] [--assets <dir>] [--json]`
- `nayuta-cli repl [--assets <dir>]`（モデルロードは 1 回のみ、ベンチマークや対話テスト用）
- `nayuta-cli parity --input <jsonl> [--assets <dir>]`（複数文一括変換 + p50/p95 レイテンシ計測）
- Phase 2 以降: `nayuta-cli daemon-status`, `nayuta-cli user-dict add/remove/list`
