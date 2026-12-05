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
      online_learning: true,
      intra_threads: 2,
    },
    initial_intra_threads: 2,
    user_dict: [],
    english_words: "",
  };

  let saveTimer = null;
  let toastTimer = null;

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

    $("st-endpoint").textContent = state.endpoint || "-";
    $("st-config-path").textContent = state.config_path || "-";
  }

  function renderConfig() {
    const c = state.config;
    $("opt-live-conversion").checked = !!c.live_conversion;
    $("opt-live-ms").value = c.live_conversion_ms;
    $("opt-live-ms-range").value = Math.min(2000, Math.max(100, c.live_conversion_ms));
    $("row-live-ms").classList.toggle("is-disabled", !c.live_conversion);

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
      renderDict();
      if (!silent && !data.daemon_connected) {
        showToast("デーモン未接続のため config.toml を直接編集します", true);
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
      showToast("オンライン学習データを初期化しました");
      await loadState(true);
    } catch (err) {
      showToast(`初期化エラー: ${err}`, true);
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
