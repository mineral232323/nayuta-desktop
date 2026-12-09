(() => {
  "use strict";

  const invoke = window.__TAURI__?.core?.invoke;

  let state = {
    daemon_connected: false,
    status: null,
    config: {
      live_conversion: true,
      live_conversion_ms: 500,
      shift_latin: true,
      auto_english: "auto",
      auto_return_to_japanese: true,
      online_learning: false,
      ambiguous_focus: true,
      live_ambiguous_candidates: false,
      auto_user_dict: true,
      english_conversion: true,
      surface_refiner: true,
      auto_update_check: true,
      include_prereleases: true,
      intra_threads: 2,
      keymap: { bindings: [] },
      exclusions: { apps: [] },
    },
    initial_intra_threads: 2,
    current_version: "-",
    latest_check: null,
    update_applied: null,
    update_busy: false,
    user_dict: [],
    english_words: "",
  };

  let saveTimer = null;
  let toastTimer = null;
  /** Chord captured in the 「キーを押して追加」 box, or null. */
  let capturedChord = null;

  const $ = (id) => document.getElementById(id);

  function showToast(message, isError = false) {
    const el = $("toast");
    el.textContent = message;
    el.classList.toggle("is-error", isError);
    el.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => {
      el.hidden = true;
    }, 2400);
  }

  function statusJapanese(raw) {
    switch (raw) {
      case "ready":
        return "稼働中";
      case "degraded":
        return "辞書のみ";
      case "loading":
        return "読込中";
      case "failed":
        return "起動失敗";
      default:
        return "オフライン";
    }
  }

  function renderStatus() {
    const pill = $("daemon-pill");
    const pillLabel = $("daemon-pill-label");

    if (!state.daemon_connected || !state.status) {
      pill.dataset.state = "offline";
      pillLabel.textContent = "オフライン";
      $("st-engine").textContent = "オフライン";
      $("st-scorer").textContent = "-";
      $("st-refiner").textContent = "-";
      $("st-updates").textContent = "-";
      $("st-pid").textContent = "-";
      $("st-dict-entries").textContent = "-";
      $("learning-count").textContent = "-";
    } else {
      const s = state.status;
      pill.dataset.state = s.engine_status;
      pillLabel.textContent = `デーモン ${statusJapanese(s.engine_status)}`;
      $("st-engine").textContent = statusJapanese(s.engine_status);
      $("st-scorer").textContent = s.has_scorer ? "有効" : "無効";
      $("st-refiner").textContent = s.has_refiner ? "有効" : "未導入";
      $("st-updates").textContent = `${s.online_updates} 回`;
      $("st-pid").textContent = String(s.daemon_pid);
      $("st-dict-entries").textContent = `${s.user_dict_entries} 件`;
      $("learning-count").textContent = String(s.online_updates);
    }

    $("st-version").textContent = state.current_version ? `v${state.current_version}` : "-";
    $("st-endpoint").textContent = state.endpoint || "-";
    $("st-config-path").textContent = state.config_path || "-";
  }

  // ---- Keymap -------------------------------------------------------------

  const KEY_LABELS = {
    space: "Space",
    enter: "Enter",
    escape: "Esc",
    tab: "Tab",
    backspace: "Backspace",
    delete: "Delete",
    zenkaku_hankaku: "半角/全角",
    eisu: "英数",
    kana: "かな",
    muhenkan: "無変換",
    henkan: "変換",
  };

  const ACTION_LABELS = {
    toggle_open: "ON/OFF を切り替え",
    to_alphanumeric: "英字入力へ",
    to_hiragana: "日本語入力へ",
    to_hiragana_only: "日本語入力へ（閉じない）",
  };

  /** serde shape: a named key is a string, a character key is `{ char: "a" }`. */
  function keyOf(chord) {
    return chord && chord.key;
  }

  /** serde shape: a plain enum variant is a string, a variant with data is `{ variant: value }`. */
  function unwrapVariant(value) {
    if (typeof value === "string") return value;
    if (value && typeof value === "object") {
      const entries = Object.entries(value);
      if (entries.length === 1) return entries[0];
    }
    return null;
  }

  function keyId(key) {
    return typeof key === "string" ? key : `char:${key.char}`;
  }

  function keyLabel(key) {
    if (typeof key === "string") return KEY_LABELS[key] || key;
    return key.char === " " ? "Space" : key.char.toUpperCase();
  }

  function actionId(action) {
    const unwrapped = unwrapVariant(action);
    if (typeof unwrapped === "string") return unwrapped;
    return unwrapped ? unwrapped[0] : String(unwrapped);
  }

  function modifierNames(mods) {
    const names = [];
    if (mods.ctrl) names.push("Ctrl");
    if (mods.alt) names.push("Alt");
    if (mods.super_key) names.push("Win");
    if (mods.shift) names.push("Shift");
    return names;
  }

  /** Chord as the sequence of key caps drawn in each row. */
  function chordCaps(chord) {
    const caps = modifierNames(chord.mods || {});
    caps.push(keyLabel(keyOf(chord)));
    return caps;
  }

  function chordText(chord) {
    return chordCaps(chord).join("+");
  }

  /** Structural identity of a chord, independent of display formatting. */
  function chordSignature(chord) {
    const mods = chord.mods || {};
    return [
      keyId(keyOf(chord)),
      mods.ctrl ? "c" : "",
      mods.alt ? "a" : "",
      mods.super_key ? "s" : "",
    ].join("|");
  }

  /** Signatures of the chords the backend refuses to bind. */
  async function findConflicts() {
    if (!invoke) return new Set();
    try {
      const list = await invoke("keymap_conflicts", { keymap: state.config.keymap });
      return new Set((Array.isArray(list) ? list : []).map(chordSignature));
    } catch {
      return new Set();
    }
  }

  async function renderKeymap() {
    if (!state.config.keymap || !Array.isArray(state.config.keymap.bindings)) {
      state.config.keymap = { bindings: [] };
    }
    const list = $("keymap-list");
    const empty = $("keymap-empty");
    const warning = $("keymap-warning");
    const bindings = state.config.keymap?.bindings || [];
    const conflicts = await findConflicts();

    list.replaceChildren();
    empty.hidden = bindings.length > 0;

    if (conflicts.size > 0) {
      warning.hidden = false;
      const labels = (state.config.keymap.bindings || [])
        .filter((b) => conflicts.has(chordSignature(b.chord)))
        .map((b) => chordText(b.chord));
      warning.textContent =
        `アプリのショートカットと衝突するため保存されないキー: ${labels.join(", ")}。` +
        "Ctrl+C や Ctrl+V などを割り当てても無効になります。";
    } else {
      warning.hidden = true;
    }

    bindings.forEach((binding, index) => {
      const chord = binding.chord;
      const id = chordText(chord);
      const isConflict = conflicts.has(chordSignature(chord));

      const row = document.createElement("li");
      row.className = "keymap-row";

      const chordCell = document.createElement("div");
      chordCell.className = "keymap-chord";
      const caps = chordCaps(chord);
      caps.forEach((label, i) => {
        if (i > 0) {
          const plus = document.createElement("span");
          plus.className = "keymap-arrow";
          plus.textContent = "+";
          chordCell.appendChild(plus);
        }
        const key = document.createElement("span");
        key.className = "keymap-key";
        key.textContent = label;
        if (isConflict) key.dataset.conflict = "true";
        chordCell.appendChild(key);
      });
      row.appendChild(chordCell);

      const arrow = document.createElement("span");
      arrow.className = "keymap-arrow";
      arrow.textContent = "→";
      row.appendChild(arrow);

      const select = document.createElement("select");
      select.className = "keymap-select";
      select.setAttribute("aria-label", `${id} の動作`);
      for (const [value, label] of Object.entries(ACTION_LABELS)) {
        const opt = document.createElement("option");
        opt.value = value;
        opt.textContent = label;
        if (value === actionId(binding.action)) opt.selected = true;
        select.appendChild(opt);
      }
      select.addEventListener("change", (e) => {
        state.config.keymap.bindings[index].action = e.target.value;
        scheduleSave(true);
      });
      row.appendChild(select);

      if (isConflict) {
        const note = document.createElement("span");
        note.className = "keymap-note";
        note.textContent = "保存されません";
        row.appendChild(note);
      }

      const actions = document.createElement("div");
      actions.className = "keymap-row-actions";

      const up = document.createElement("button");
      up.type = "button";
      up.className = "btn btn-ghost";
      up.textContent = "↑";
      up.title = "優先度を上げる";
      up.disabled = index === 0;
      up.addEventListener("click", () => moveBinding(index, -1));
      actions.appendChild(up);

      const down = document.createElement("button");
      down.type = "button";
      down.className = "btn btn-ghost";
      down.textContent = "↓";
      down.title = "優先度を下げる";
      down.disabled = index === bindings.length - 1;
      down.addEventListener("click", () => moveBinding(index, 1));
      actions.appendChild(down);

      const remove = document.createElement("button");
      remove.type = "button";
      remove.className = "btn btn-ghost";
      remove.textContent = "削除";
      remove.addEventListener("click", () => removeBinding(index));
      actions.appendChild(remove);

      row.appendChild(actions);
      list.appendChild(row);
    });
  }

  function moveBinding(index, delta) {
    const bindings = state.config.keymap.bindings;
    const target = index + delta;
    if (target < 0 || target >= bindings.length) return;
    const [moved] = bindings.splice(index, 1);
    bindings.splice(target, 0, moved);
    renderKeymap();
    scheduleSave(true);
  }

  function removeBinding(index) {
    state.config.keymap.bindings.splice(index, 1);
    renderKeymap();
    scheduleSave(true);
  }

  /** Turns one keyboard event into the serde chord shape, or null for a bare modifier. */
  function chordFromEvent(event) {
    const mods = {
      shift: event.shiftKey,
      ctrl: event.ctrlKey,
      alt: event.altKey,
      super_key: event.metaKey,
    };
    const named = {
      " ": "space",
      Space: "space",
      Spacebar: "space",
      Enter: "enter",
      Escape: "escape",
      Tab: "tab",
      Backspace: "backspace",
      Delete: "delete",
      Process: "zenkaku_hankaku",
      Convert: "henkan",
      NonConvert: "muhenkan",
      KanjiMode: "zenkaku_hankaku",
      KatakanaMode: "kana",
      HiraganaMode: "kana",
      RomajiMode: "eisu",
    };
    let key;
    if (event.code === "Space") {
      // Check physical `code` before `named["Process"]` so an active IME never turns Ctrl+Space
      // into `zenkaku_hankaku`.
      key = "space";
    } else if (named[event.key]) {
      key = named[event.key];
    } else if (event.key.length === 1) {
      key = { char: event.key };
    } else {
      return null;
    }
    // A bare character with no modifier would swallow ordinary typing, so require one.
    const isNamed = typeof key === "string";
    if (!isNamed && !mods.ctrl && !mods.alt && !mods.super_key) return null;
    return { key, mods };
  }

  async function addCapturedChord() {
    if (!capturedChord) return;
    const chord = capturedChord;
    const signature = chordSignature(chord);
    if (state.config.keymap.bindings.some((b) => chordSignature(b.chord) === signature)) {
      showToast("そのキーはすでに割り当てられています", true);
      return;
    }
    // Ask the backend before adding: it owns the "must not steal an editing shortcut" rule, and
    // adding a binding the daemon would drop on save would look like it silently failed.
    try {
      const rejected = await invoke("keymap_conflicts", {
        keymap: { bindings: [{ chord, action: "toggle_open" }] },
      });
      if (Array.isArray(rejected) && rejected.length > 0) {
        showToast(
          `${chordText(chord)} はアプリのショートカットと衝突するため登録できません`,
          true
        );
        return;
      }
    } catch {
      // A backend that cannot answer (old build) still lets the binding through; save will drop it.
    }
    state.config.keymap.bindings.push({ chord, action: "toggle_open" });
    closeCapture();
    await renderKeymap();
    scheduleSave(true);
  }

  function closeCapture() {
    capturedChord = null;
    $("keymap-capture").hidden = true;
    $("keymap-capture-chord").textContent = "-";
    $("btn-keymap-capture-save").disabled = true;
  }

  function openCapture() {
    capturedChord = null;
    $("keymap-capture").hidden = false;
    $("keymap-capture-chord").textContent = "-";
    $("btn-keymap-capture-save").disabled = true;
    $("btn-keymap-capture").focus();
  }

  function renderConfig() {
    const c = state.config;
    $("opt-live-conversion").checked = !!c.live_conversion;
    $("opt-live-ms").value = c.live_conversion_ms;
    $("opt-live-ms-range").value = Math.min(2000, Math.max(100, c.live_conversion_ms));
    $("row-live-ms").classList.toggle("is-disabled", !c.live_conversion);

    $("opt-ambiguous-focus").checked = c.ambiguous_focus !== false;
    $("opt-live-ambiguous-candidates").checked = !!c.live_ambiguous_candidates;
    $("row-live-ambiguous-candidates").classList.toggle("is-disabled", !c.live_conversion);

    $("opt-auto-update-check").checked = c.auto_update_check !== false;
    $("opt-include-prereleases").checked = c.include_prereleases !== false;

    $("opt-english-conversion").checked = c.english_conversion !== false;
    $("opt-surface-refiner").checked = c.surface_refiner !== false;
    $("opt-auto-user-dict").checked = c.auto_user_dict !== false;
    $("opt-online-learning").checked = !!c.online_learning;
    $("opt-intra-threads").value = c.intra_threads;
    $("btn-restart-for-threads").hidden =
      !state.daemon_connected || c.intra_threads === state.initial_intra_threads;

    $("opt-shift-latin").checked = !!c.shift_latin;
    document.querySelectorAll('input[name="auto_english"]').forEach((radio) => {
      radio.checked = radio.value === c.auto_english;
    });
    $("opt-auto-return").checked = !!c.auto_return_to_japanese;
    $("row-auto-return").classList.toggle("is-disabled", c.auto_english !== "auto");
  }

  function exclusionList() {
    if (!state.config.exclusions || !Array.isArray(state.config.exclusions.apps)) {
      state.config.exclusions = { apps: [] };
    }
    return state.config.exclusions.apps;
  }

  function renderApps() {
    const apps = exclusionList();
    $("nav-apps-count").textContent = String(apps.length);
    const list = $("apps-list");
    list.textContent = "";
    $("apps-empty").hidden = apps.length > 0;

    apps.forEach((pattern, index) => {
      const li = document.createElement("li");
      li.className = "apps-row";

      const name = document.createElement("span");
      name.className = "apps-name mono";
      name.textContent = pattern;
      li.appendChild(name);

      const kind = document.createElement("span");
      kind.className = "apps-kind";
      kind.textContent = /[\\/]/.test(pattern)
        ? "パス"
        : pattern.includes("*")
          ? "ワイルドカード"
          : "プロセス名";
      li.appendChild(kind);

      const action = document.createElement("button");
      action.type = "button";
      action.className = "btn btn-ghost";
      action.textContent = "削除";
      action.addEventListener("click", () => removeExclusion(index));
      li.appendChild(action);

      list.appendChild(li);
    });

    $("apps-warning").hidden = true;
  }

  async function addExclusion(pattern) {
    const apps = exclusionList();
    const trimmed = pattern.trim();
    if (!trimmed) return;
    // The daemon trims/dedupes on save; mirroring it here keeps the list from looking like the
    // entry was accepted when it will vanish.
    if (apps.some((seen) => seen.toLowerCase() === trimmed.toLowerCase())) {
      showToast("同じアプリがすでに登録されています", true);
      return;
    }
    apps.push(trimmed);
    await renderApps();
    scheduleSave(true);
  }

  async function removeExclusion(index) {
    const apps = exclusionList();
    const removed = apps[index];
    apps.splice(index, 1);
    await renderApps();
    scheduleSave(true);
    showToast(`「${removed}」を除外から外しました`);
  }

  function renderDict() {
    const query = ($("dict-search").value || "").trim().toLowerCase();
    const list = state.user_dict || [];
    $("nav-dict-count").textContent = String(list.length);

    const filtered = query
      ? list.filter(
          (e) =>
            e.reading.toLowerCase().includes(query) ||
            e.surface.toLowerCase().includes(query)
        )
      : list;

    $("dict-total-label").textContent = query
      ? `${filtered.length} / ${list.length} 件`
      : `${list.length} 件`;

    const tbody = $("dict-tbody");
    tbody.replaceChildren();

    if (filtered.length === 0) {
      const tr = document.createElement("tr");
      const td = document.createElement("td");
      td.colSpan = 3;
      td.className = "empty-cell";
      td.textContent = query
        ? "一致する単語がありません"
        : "登録されている単語はありません";
      tr.appendChild(td);
      tbody.appendChild(tr);
      return;
    }

    for (const entry of filtered) {
      const tr = document.createElement("tr");

      const tdReading = document.createElement("td");
      tdReading.textContent = entry.reading;
      tr.appendChild(tdReading);

      const tdSurface = document.createElement("td");
      tdSurface.textContent = entry.surface;
      tr.appendChild(tdSurface);

      const tdAction = document.createElement("td");
      tdAction.className = "col-action";
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "btn btn-ghost";
      btn.textContent = "削除";
      btn.addEventListener("click", () => removeDictEntry(entry.reading, entry.surface));
      tdAction.appendChild(btn);
      tr.appendChild(tdAction);

      tbody.appendChild(tr);
    }
  }

  async function loadState(silent = false) {
    if (!invoke) {
      showToast("Tauri API が利用できません", true);
      return;
    }
    try {
      const data = await invoke("get_state");
      state = {
        ...data,
        initial_intra_threads: data.config.intra_threads,
      };
      $("english-words-editor").value = data.english_words || "";
      renderStatus();
      renderConfig();
      renderKeymap();
      renderApps();
      renderDict();
      if (!silent && !data.daemon_connected) {
        showToast("デーモン未接続のため config.toml を直接編集します", true);
      }
      if (silent && state.config.auto_update_check !== false && !state.latest_check) {
        runUpdateCheck({ silent: true });
      }
    } catch (err) {
      showToast(`読み込みエラー: ${err}`, true);
    }
  }

  async function persistConfig() {
    if (!invoke) return;
    try {
      const res = await invoke("save_config", { config: state.config });
      state.config = res.config;
      state.daemon_connected = res.daemon_connected;
      renderConfig();
      // The daemon repairs the keymap (drops reserved chords, caps the count) and tidies the
      // exclusion list, so what was saved can differ from what was edited: show the result instead
      // of quietly keeping stale rows.
      renderKeymap();
      renderApps();
      showToast(res.daemon_connected ? "設定を反映しました" : "config.toml に保存しました");
    } catch (err) {
      showToast(`保存エラー: ${err}`, true);
    }
  }

  function scheduleSave(immediate = true) {
    clearTimeout(saveTimer);
    if (immediate) {
      persistConfig();
    } else {
      saveTimer = setTimeout(persistConfig, 240);
    }
  }

  async function removeDictEntry(reading, surface) {
    try {
      state.user_dict = await invoke("user_dict_remove", { reading, surface });
      if (state.status) {
        state.status.user_dict_entries = state.user_dict.length;
      }
      renderDict();
      renderStatus();
      showToast(`「${reading} → ${surface}」を削除しました`);
    } catch (err) {
      showToast(`削除エラー: ${err}`, true);
    }
  }

  // Navigation tabs
  document.querySelectorAll(".nav-item").forEach((btn) => {
    btn.addEventListener("click", () => {
      const tab = btn.dataset.tab;
      document.querySelectorAll(".nav-item").forEach((b) => {
        const active = b.dataset.tab === tab;
        b.classList.toggle("is-active", active);
        b.setAttribute("aria-selected", String(active));
      });
      document.querySelectorAll(".panel").forEach((panel) => {
        const active = panel.id === `panel-${tab}`;
        panel.hidden = !active;
        panel.classList.toggle("is-active", active);
      });
    });
  });

  // Conversion & Learning controls
  $("opt-live-conversion").addEventListener("change", (e) => {
    state.config.live_conversion = e.target.checked;
    renderConfig();
    scheduleSave(true);
  });

  $("opt-live-ms-range").addEventListener("input", (e) => {
    const val = Number(e.target.value);
    state.config.live_conversion_ms = val;
    $("opt-live-ms").value = val;
    scheduleSave(false);
  });

  $("opt-live-ms").addEventListener("change", (e) => {
    const val = Math.min(5000, Math.max(50, Number(e.target.value) || 500));
    state.config.live_conversion_ms = val;
    renderConfig();
    scheduleSave(true);
  });

  $("opt-online-learning").addEventListener("change", (e) => {
    state.config.online_learning = e.target.checked;
    scheduleSave(true);
  });

  $("opt-auto-user-dict").addEventListener("change", (e) => {
    state.config.auto_user_dict = e.target.checked;
    scheduleSave(true);
  });

  $("opt-english-conversion").addEventListener("change", (e) => {
    state.config.english_conversion = e.target.checked;
    scheduleSave(true);
  });

  $("opt-surface-refiner").addEventListener("change", (e) => {
    state.config.surface_refiner = e.target.checked;
    scheduleSave(true);
  });

  $("opt-ambiguous-focus").addEventListener("change", (e) => {
    state.config.ambiguous_focus = e.target.checked;
    scheduleSave(true);
  });

  $("opt-live-ambiguous-candidates").addEventListener("change", (e) => {
    state.config.live_ambiguous_candidates = e.target.checked;
    scheduleSave(true);
  });

  $("opt-auto-update-check").addEventListener("change", (e) => {
    state.config.auto_update_check = e.target.checked;
    scheduleSave(true);
  });

  $("opt-include-prereleases").addEventListener("change", (e) => {
    state.config.include_prereleases = e.target.checked;
    scheduleSave(true);
  });

  function installKindLabel(kind) {
    switch (kind && kind.kind) {
      case "linux_user_tarball":
        return `ユーザー導入 (${kind.prefix})`;
      case "linux_deb":
        return ".deb パッケージ";
      case "linux_system_tarball":
        return `システム導入 (${kind.prefix})`;
      case "windows_inno_setup":
        return "Windows インストーラ";
      case "windows_portable":
        return "Windows ポータブル";
      case "development":
        return "開発ビルド";
      default:
        return "未判定";
    }
  }

  function renderUpdateState() {
    const check = state.latest_check;
    const banner = $("update-banner");
    const statusEl = $("update-status-text");
    const checkBtn = $("btn-check-updates");
    const nowBtn = $("btn-update-now");
    const restartBtn = $("btn-update-restart");
    const openBtn = $("btn-update-open");

    checkBtn.disabled = state.update_busy;
    nowBtn.disabled = state.update_busy || !check || !check.recommended_asset;
    restartBtn.disabled = state.update_busy;

    if (!check) {
      banner.classList.remove("is-applied");
      restartBtn.hidden = true;
      banner.hidden = true;
      return;
    }

    const appliedSameVersion =
      state.update_applied &&
      check.latest &&
      check.latest.tag_name === state.update_applied.version;

    if (appliedSameVersion) {
      banner.classList.add("is-applied");
      if (!state.update_busy) {
        statusEl.textContent = `${state.update_applied.version} へ更新済み（設定アプリの再起動待ち）`;
      }
      $("update-banner-title").textContent = `${state.update_applied.version} へ更新しました`;
      $("update-banner-sub").textContent = state.update_applied.message;
      $("update-banner-notes").hidden = true;
      $("update-command-box").hidden = true;
      nowBtn.hidden = true;
      openBtn.hidden = true;
      restartBtn.hidden = false;
      banner.hidden = false;
      return;
    }

    banner.classList.remove("is-applied");
    restartBtn.hidden = true;

    if (check.update_available && check.latest) {
      if (!state.update_busy) {
        statusEl.textContent = `新しいバージョン ${check.latest.tag_name} があります（現在 v${check.current_version} / ${installKindLabel(check.install_kind)}）`;
      }
      $("update-banner-title").textContent = `新しいバージョン ${check.latest.tag_name} が利用可能です`;
      if (!state.update_busy && $("update-command-box").hidden) {
        $("update-banner-sub").textContent = `現在: v${check.current_version} ・ 導入形式: ${installKindLabel(check.install_kind)}`;
      }
      const notes = (check.latest.body || "").trim();
      $("update-banner-notes").textContent = notes;
      $("update-banner-notes").hidden = notes.length === 0;
      openBtn.hidden = !check.latest.html_url;
      nowBtn.hidden = !check.recommended_asset;
      banner.hidden = false;
    } else if (check.latest) {
      if (!state.update_busy) {
        statusEl.textContent = `最新です（現在 v${check.current_version} / 最新 ${check.latest.tag_name} / ${installKindLabel(check.install_kind)}）`;
      }
      banner.hidden = true;
    } else {
      if (!state.update_busy) {
        statusEl.textContent = `リリースが見つかりませんでした（現在 v${check.current_version}）`;
      }
      banner.hidden = true;
    }
  }

  async function runUpdateCheck({ silent = false } = {}) {
    if (!invoke || state.update_busy) return;
    state.update_busy = true;
    $("update-status-text").textContent = "アップデートを確認中...";
    $("update-command-box").hidden = true;
    renderUpdateState();
    try {
      const res = await invoke("check_updates", {
        includePrereleases: state.config.include_prereleases !== false,
      });
      state.latest_check = res;
      renderUpdateState();
      if (!silent) {
        if (res.update_available && res.latest) {
          showToast(`新しいバージョン ${res.latest.tag_name} が見つかりました`);
        } else {
          showToast("現在のバージョンは最新です");
        }
      }
    } catch (err) {
      $("update-status-text").textContent = `確認に失敗しました: ${err}`;
      if (!silent) {
        showToast(`更新確認エラー: ${err}`, true);
      }
    } finally {
      state.update_busy = false;
      renderUpdateState();
    }
  }

  async function runApplyUpdate() {
    if (!invoke || state.update_busy || !state.latest_check) return;
    state.update_busy = true;
    $("btn-update-now").textContent = "ダウンロード・適用中...";
    $("update-command-box").hidden = true;
    renderUpdateState();
    try {
      const outcome = await invoke("apply_update", { check: state.latest_check });
      $("update-banner-sub").textContent = outcome.message;
      if (outcome.command_hint && outcome.status === "manual_command_required") {
        $("update-command-text").textContent = outcome.command_hint;
        $("update-command-box").hidden = false;
      }
      showToast(outcome.message);
      if (outcome.status === "installer_launched") {
        setTimeout(() => invoke("exit_app"), 800);
      } else if (outcome.status === "updated_restart_required") {
        state.update_applied = {
          version: outcome.version,
          message: outcome.message,
        };
        await loadState(true);
      }
    } catch (err) {
      showToast(`更新エラー: ${err}`, true);
    } finally {
      state.update_busy = false;
      $("btn-update-now").textContent = "今すぐ更新";
      renderUpdateState();
    }
  }

  $("btn-check-updates").addEventListener("click", () => runUpdateCheck({ silent: false }));
  $("btn-update-now").addEventListener("click", runApplyUpdate);
  $("btn-update-restart").addEventListener("click", async () => {
    try {
      await invoke("restart_app");
    } catch (err) {
      showToast(`再起動エラー: ${err}`, true);
    }
  });
  $("btn-update-dismiss").addEventListener("click", () => {
    $("update-banner").hidden = true;
  });
  $("btn-update-open").addEventListener("click", async () => {
    const url = state.latest_check?.latest?.html_url;
    if (!url) return;
    try {
      await invoke("open_release_page", { url });
    } catch (err) {
      showToast(`ブラウザを開けません: ${err}`, true);
    }
  });
  $("btn-update-copy-cmd").addEventListener("click", async () => {
    const text = $("update-command-text").textContent;
    if (!text) return;
    try {
      await navigator.clipboard.writeText(text);
      showToast("コマンドをコピーしました");
    } catch {
      showToast("コピーに失敗しました", true);
    }
  });

  $("opt-intra-threads").addEventListener("change", (e) => {
    const val = Math.min(32, Math.max(1, Math.round(Number(e.target.value) || 2)));
    state.config.intra_threads = val;
    renderConfig();
    scheduleSave(true);
  });

  // Two-step online learning reset
  function setResetConfirmVisible(visible) {
    $("btn-reset-learning").hidden = visible;
    $("btn-reset-learning-confirm").hidden = !visible;
    $("btn-reset-learning-cancel").hidden = !visible;
  }

  $("btn-reset-learning").addEventListener("click", () => setResetConfirmVisible(true));
  $("btn-reset-learning-cancel").addEventListener("click", () => setResetConfirmVisible(false));
  $("btn-reset-learning-confirm").addEventListener("click", async () => {
    setResetConfirmVisible(false);
    try {
      await invoke("reset_learning");
      showToast("ローカル学習データを初期化しました");
      await loadState(true);
    } catch (err) {
      showToast(`初期化エラー: ${err}`, true);
    }
  });

  $("btn-export-learning").addEventListener("click", async () => {
    try {
      const path = await invoke("learning_export");
      showToast(`学習データを書き出しました: ${path}`);
    } catch (err) {
      if (String(err) !== "キャンセルしました") {
        showToast(`エクスポートエラー: ${err}`, true);
      }
    }
  });

  $("btn-import-learning").addEventListener("click", () => {
    $("file-import-learning").click();
  });

  $("file-import-learning").addEventListener("change", async (e) => {
    const file = e.target.files?.[0];
    e.target.value = "";
    if (!file) return;
    try {
      const json = await file.text();
      const updates = await invoke("learning_import", { json });
      showToast(`学習データを読み込みました（学習回数: ${updates} 回）`);
      await loadState(true);
    } catch (err) {
      showToast(`インポートエラー: ${err}`, true);
    }
  });

  $("btn-clear-scratch").addEventListener("click", () => {
    $("scratchpad").value = "";
    $("scratchpad").focus();
  });

  // English input controls
  $("opt-shift-latin").addEventListener("change", (e) => {
    state.config.shift_latin = e.target.checked;
    scheduleSave(true);
  });

  document.querySelectorAll('input[name="auto_english"]').forEach((radio) => {
    radio.addEventListener("change", (e) => {
      if (e.target.checked) {
        state.config.auto_english = e.target.value;
        renderConfig();
        scheduleSave(true);
      }
    });
  });

  $("opt-auto-return").addEventListener("change", (e) => {
    state.config.auto_return_to_japanese = e.target.checked;
    scheduleSave(true);
  });

  // Keymap controls
  $("btn-keymap-capture").addEventListener("click", openCapture);
  $("btn-keymap-capture-cancel").addEventListener("click", closeCapture);
  $("btn-keymap-capture-save").addEventListener("click", addCapturedChord);

  $("btn-keymap-reset").addEventListener("click", async () => {
    try {
      state.config.keymap = await invoke("default_keymap");
      renderKeymap();
      scheduleSave(true);
      showToast("モード切替キーを既定に戻しました");
    } catch (err) {
      showToast(`既定の取得に失敗しました: ${err}`, true);
    }
  });

  // Excluded applications
  $("apps-form").addEventListener("submit", (event) => {
    event.preventDefault();
    const input = $("apps-input");
    const pattern = input.value;
    input.value = "";
    addExclusion(pattern);
    input.focus();
  });

  // Capture: the chord box listens on the document so a key pressed while it is open never
  // reaches the webview's own controls.
  document.addEventListener(
    "keydown",
    (event) => {
      if ($("keymap-capture").hidden) return;
      // Escape cancels; Enter/Tab alone are legitimate bindings, so they are captured too.
      if (event.key === "Escape") {
        event.preventDefault();
        closeCapture();
        return;
      }
      const chord = chordFromEvent(event);
      event.preventDefault();
      event.stopPropagation();
      if (!chord) {
        $("keymap-capture-chord").textContent = "修飾キーを1つ以上付けてください";
        capturedChord = null;
        $("btn-keymap-capture-save").disabled = true;
        return;
      }
      capturedChord = chord;
      $("keymap-capture-chord").textContent = chordText(chord);
      $("btn-keymap-capture-save").disabled = false;
    },
    true
  );

  $("btn-save-en-words").addEventListener("click", async () => {
    try {
      const content = $("english-words-editor").value;
      await invoke("save_english_words", { content });
      showToast("カスタム英単語リストを反映しました");
    } catch (err) {
      showToast(`保存エラー: ${err}`, true);
    }
  });

  // User dictionary controls
  $("dict-add-form").addEventListener("submit", async (e) => {
    e.preventDefault();
    const reading = $("dict-reading").value.trim();
    const surface = $("dict-surface").value.trim();
    if (!reading || !surface) return;
    try {
      state.user_dict = await invoke("user_dict_add", { reading, surface });
      if (state.status) {
        state.status.user_dict_entries = state.user_dict.length;
      }
      $("dict-reading").value = "";
      $("dict-surface").value = "";
      $("dict-reading").focus();
      renderDict();
      renderStatus();
      showToast(`「${reading} → ${surface}」を登録しました`);
    } catch (err) {
      showToast(`登録エラー: ${err}`, true);
    }
  });

  $("dict-search").addEventListener("input", renderDict);

  function setDictClearConfirmVisible(visible) {
    $("btn-clear-dict").hidden = visible;
    $("btn-clear-dict-confirm").hidden = !visible;
    $("btn-clear-dict-cancel").hidden = !visible;
  }

  $("btn-clear-dict").addEventListener("click", () => setDictClearConfirmVisible(true));
  $("btn-clear-dict-cancel").addEventListener("click", () => setDictClearConfirmVisible(false));
  $("btn-clear-dict-confirm").addEventListener("click", async () => {
    setDictClearConfirmVisible(false);
    try {
      state.user_dict = await invoke("user_dict_clear");
      if (state.status) {
        state.status.user_dict_entries = 0;
      }
      renderDict();
      renderStatus();
      showToast("ユーザー辞書をすべて削除しました");
    } catch (err) {
      showToast(`全削除エラー: ${err}`, true);
    }
  });

  $("btn-export-dict").addEventListener("click", async () => {
    try {
      const path = await invoke("user_dict_export");
      showToast(`ユーザー辞書を書き出しました: ${path}`);
    } catch (err) {
      if (String(err) !== "キャンセルしました") {
        showToast(`エクスポートエラー: ${err}`, true);
      }
    }
  });

  $("btn-import-dict").addEventListener("click", () => {
    $("file-import-dict").click();
  });

  $("file-import-dict").addEventListener("change", async (e) => {
    const file = e.target.files?.[0];
    e.target.value = "";
    if (!file) return;
    try {
      const tsv = await file.text();
      const [added, list] = await invoke("user_dict_import", { tsv });
      state.user_dict = list;
      if (state.status) {
        state.status.user_dict_entries = list.length;
      }
      renderDict();
      renderStatus();
      showToast(`${added} 件の単語をインポートしました`);
    } catch (err) {
      showToast(`インポートエラー: ${err}`, true);
    }
  });

  // Daemon refresh / restart
  async function handleRestart() {
    showToast("デーモンを再起動しています...");
    try {
      await invoke("restart_daemon");
      // Poll briefly until engine finishes loading.
      for (let i = 0; i < 10; i++) {
        await new Promise((r) => setTimeout(r, 300));
        await loadState(true);
        if (state.status && state.status.engine_status !== "loading") {
          break;
        }
      }
      showToast("デーモンを再起動しました");
    } catch (err) {
      showToast(`再起動エラー: ${err}`, true);
    }
  }

  $("btn-refresh").addEventListener("click", () => loadState(false));
  $("btn-restart-daemon").addEventListener("click", handleRestart);
  $("btn-restart-for-threads").addEventListener("click", handleRestart);

  // Initial load
  loadState(true);
})();
