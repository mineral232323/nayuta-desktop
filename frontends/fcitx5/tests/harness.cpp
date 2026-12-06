// Headless end-to-end harness for the Nayuta fcitx5 addon.
//
// It creates a real `fcitx::Instance` in-process, loads the testfrontend module and the addon
// built from this directory, sends key events, and observes the fcitx5 input panel and the commit
// events. `nayuta-daemon` runs in the background on a temporary socket (started by
// scripts/test_e2e.sh), so the addon talks to the real conversion engine.
//
// Output is one line per assertion; the last line is "E2E RESULT: PASS|FAIL checks=N failures=M".

#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <string>
#include <thread>
#include <vector>

#include <fcitx-utils/event.h>
#include <fcitx-utils/key.h>
#include <fcitx-utils/keysym.h>
#include <fcitx-utils/log.h>

#include <fcitx/addoninstance.h>
#include <fcitx/addonmanager.h>
#include <fcitx/candidatelist.h>
#include <fcitx/event.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputcontextmanager.h>
#include <fcitx/inputmethodentry.h>
#include <fcitx/inputpanel.h>
#include <fcitx/instance.h>
#include <fcitx/text.h>

#include <fcitx-module/testfrontend/testfrontend_public.h>

namespace {

int g_checks = 0;
int g_failures = 0;

void check(bool ok, const std::string &name, const std::string &detail = {}) {
  ++g_checks;
  if (ok) {
    std::printf("PASS  %s", name.c_str());
  } else {
    ++g_failures;
    std::printf("FAIL  %s", name.c_str());
  }
  if (!detail.empty()) {
    std::printf("  [%s]", detail.c_str());
  }
  std::printf("\n");
  std::fflush(stdout);
}

void info(const std::string &message) {
  std::printf("INFO  %s\n", message.c_str());
  std::fflush(stdout);
}

void sleepMs(int ms) {
  if (ms > 0) {
    std::this_thread::sleep_for(std::chrono::milliseconds(ms));
  }
}

std::string quote(const std::string &input) {
  std::string out = "\"";
  for (unsigned char c : input) {
    if (c == '"' || c == '\\') {
      out.push_back('\\');
      out.push_back(static_cast<char>(c));
    } else if (c < 0x20) {
      char buffer[8];
      std::snprintf(buffer, sizeof(buffer), "\\x%02x", c);
      out += buffer;
    } else {
      out.push_back(static_cast<char>(c));
    }
  }
  out.push_back('"');
  return out;
}

std::string join(const std::vector<std::string> &list) {
  std::string out;
  for (const std::string &item : list) {
    if (!out.empty()) {
      out += ",";
    }
    out += item;
  }
  return out;
}

struct Harness {
  fcitx::Instance &instance;
  fcitx::AddonInstance *testfrontend = nullptr;
  fcitx::ICUUID uuid{};
  fcitx::InputContext *ic = nullptr;
  std::string lastCommit;
  int commitCount = 0;
  std::unique_ptr<fcitx::HandlerTableEntry<fcitx::EventHandler>> commitWatcher;

  explicit Harness(fcitx::Instance &instance_) : instance(instance_) {}

  void sendKey(fcitx::KeySym sym) {
    if (testfrontend == nullptr) {
      return;
    }
    testfrontend->call<fcitx::ITestFrontend::sendKeyEvent>(uuid, fcitx::Key(sym),
                                                           false);
    // Key events are processed synchronously; give the addon a moment anyway.
    sleepMs(2);
  }

  void typeAscii(const std::string &text) {
    for (char c : text) {
      sendKey(static_cast<fcitx::KeySym>(c));
    }
  }

  void clearCommits() {
    lastCommit.clear();
    commitCount = 0;
  }

  void resetInput() {
    sendKey(FcitxKey_Escape);
    sendKey(FcitxKey_Escape);
    sleepMs(2);
    clearCommits();
  }

  std::string clientPreedit() const {
    return ic != nullptr ? ic->inputPanel().clientPreedit().toString() : "";
  }

  std::vector<std::string> candidates() const {
    std::vector<std::string> result;
    if (ic == nullptr) {
      return result;
    }
    const std::shared_ptr<fcitx::CandidateList> list =
        ic->inputPanel().candidateList();
    if (!list) {
      return result;
    }
    for (int i = 0; i < list->size(); ++i) {
      result.push_back(list->candidate(i).text().toString());
    }
    return result;
  }

  std::vector<std::string> labels() const {
    std::vector<std::string> result;
    if (ic == nullptr) {
      return result;
    }
    const std::shared_ptr<fcitx::CandidateList> list =
        ic->inputPanel().candidateList();
    if (!list) {
      return result;
    }
    for (int i = 0; i < list->size(); ++i) {
      result.push_back(list->label(i).toString());
    }
    return result;
  }
};

bool contains(const std::vector<std::string> &list, const std::string &value) {
  for (const std::string &item : list) {
    if (item == value) {
      return true;
    }
  }
  return false;
}

// Space starts a conversion. While the daemon is still loading it answers with the reading only,
// so re-try until a real conversion appears or the deadline expires.
std::vector<std::string> convertWithRetry(Harness &harness, int timeoutMs) {
  const auto deadline =
      std::chrono::steady_clock::now() + std::chrono::milliseconds(timeoutMs);
  std::vector<std::string> list;
  int attempts = 0;
  while (true) {
    ++attempts;
    harness.sendKey(FcitxKey_space);
    list = harness.candidates();
    if (!list.empty() && !(list.size() == 1 && list[0] == "きょう")) {
      break;
    }
    if (std::chrono::steady_clock::now() >= deadline) {
      break;
    }
    harness.sendKey(FcitxKey_Escape); // back to the reading, keep it
    sleepMs(200);
  }
  info("convert attempts=" + std::to_string(attempts) + " candidates=[" +
       join(list) + "]");
  return list;
}

// Runs the fcitx event loop for `ms`, so the addon's live-conversion timer can fire. The loop
// implementation cannot be restarted after `exit()`, so this is called exactly once.
void runEventLoopFor(fcitx::Instance &instance, int ms) {
  auto exitEvent = instance.eventLoop().addTimeEvent(
      CLOCK_MONOTONIC,
      fcitx::now(CLOCK_MONOTONIC) + static_cast<std::uint64_t>(ms) * 1000, 0,
      [&instance](fcitx::EventSourceTime *, std::uint64_t) {
        instance.eventLoop().exit();
        return false;
      });
  instance.eventLoop().exec();
}

int summary() {
  std::printf("E2E RESULT: %s checks=%d failures=%d\n",
              g_failures == 0 ? "PASS" : "FAIL", g_checks, g_failures);
  std::fflush(stdout);
  return g_failures == 0 ? 0 : 1;
}

} // namespace

int main(int argc, char *argv[]) {
  int waitEngineMs = 2000;
  int engineTimeoutMs = 30000;
  int liveMs = 500;
  for (int i = 1; i < argc; ++i) {
    const std::string arg = argv[i];
    if (arg == "--wait-engine-ms" && i + 1 < argc) {
      waitEngineMs = std::atoi(argv[++i]);
    } else if (arg == "--engine-timeout-ms" && i + 1 < argc) {
      engineTimeoutMs = std::atoi(argv[++i]);
    } else if (arg == "--live-ms" && i + 1 < argc) {
      liveMs = std::atoi(argv[++i]);
    } else if (arg == "--help" || arg == "-h") {
      std::printf("usage: %s [--wait-engine-ms N] [--engine-timeout-ms N] "
                  "[--live-ms N]\n",
                  argv[0]);
      return 0;
    } else {
      std::fprintf(stderr, "unknown argument: %s\n", arg.c_str());
      return 2;
    }
  }

  // Build the fcitx5 argument list ourselves: harness options must not reach fcitx.
  std::string programName = "nayuta-fcitx5-e2e";
  std::vector<std::string> fcitxArgs = {
      programName, "--disable", "all", "--enable", "nayuta,testfrontend",
      "--verbose", "default=5"};
  std::vector<char *> fcitxArgv;
  fcitxArgv.reserve(fcitxArgs.size() + 1);
  for (std::string &arg : fcitxArgs) {
    fcitxArgv.push_back(arg.data());
  }
  fcitxArgv.push_back(nullptr);

  fcitx::Log::setLogRule("default=5");
  fcitx::Instance instance(static_cast<int>(fcitxArgv.size()) - 1,
                           fcitxArgv.data());
  check(instance.initialized(), "instance_initialized");
  if (!instance.initialized()) {
    return summary();
  }

  fcitx::StaticAddonRegistry staticAddonRegistry;
  instance.addonManager().registerDefaultLoader(&staticAddonRegistry);
  instance.initialize();

  fcitx::AddonManager &addonManager = instance.addonManager();
  fcitx::AddonInstance *nayutaAddon = addonManager.addon("nayuta", true);
  check(nayutaAddon != nullptr, "addon_nayuta_loaded");
  fcitx::AddonInstance *testfrontend = addonManager.addon("testfrontend", true);
  check(testfrontend != nullptr, "addon_testfrontend_loaded");
  if (nayutaAddon == nullptr || testfrontend == nullptr) {
    return summary();
  }

  Harness harness(instance);
  harness.testfrontend = testfrontend;
  harness.uuid = testfrontend->call<fcitx::ITestFrontend::createInputContext>(
      std::string("nayuta-fcitx5-e2e"));
  harness.ic = instance.inputContextManager().findByUUID(harness.uuid);
  check(harness.ic != nullptr, "input_context_created");
  if (harness.ic == nullptr) {
    return summary();
  }
  harness.ic->setCapabilityFlags(fcitx::CapabilityFlag::Preedit);

  harness.commitWatcher = instance.watchEvent(
      fcitx::EventType::InputContextCommitString,
      fcitx::EventWatcherPhase::PreInputMethod,
      [&harness](fcitx::Event &event) {
        auto &commitEvent = static_cast<fcitx::CommitStringEvent &>(event);
        if (commitEvent.inputContext() == harness.ic) {
          harness.lastCommit = commitEvent.text();
          ++harness.commitCount;
        }
      });

  instance.setCurrentInputMethod(harness.ic, "nayuta", false);
  check(instance.inputMethod(harness.ic) == "nayuta", "input_method_is_nayuta");
  info("waiting " + std::to_string(waitEngineMs) + "ms for the daemon engine");
  sleepMs(waitEngineMs);

  // --- 1. 'a' -> あ, Escape clears the preedit ------------------------------
  harness.resetInput();
  harness.sendKey(FcitxKey_a);
  check(harness.clientPreedit() == "あ", "preedit_a",
        "actual=" + quote(harness.clientPreedit()));
  check(harness.ic->inputPanel().clientPreedit().cursor() == 3,
        "preedit_cursor_is_utf8_byte_end",
        "actual=" +
            std::to_string(harness.ic->inputPanel().clientPreedit().cursor()));
  harness.sendKey(FcitxKey_Escape);
  check(harness.clientPreedit().empty(), "escape_clears_preedit",
        "actual=" + quote(harness.clientPreedit()));

  // --- 2. "kyou" -> きょう ------------------------------------------------
  harness.resetInput();
  harness.typeAscii("kyou");
  check(harness.clientPreedit() == "きょう", "preedit_kyou",
        "actual=" + quote(harness.clientPreedit()));

  // --- 3. Space -> candidate window ---------------------------------------
  const std::vector<std::string> list =
      convertWithRetry(harness, engineTimeoutMs);
  check(!list.empty(), "space_shows_candidates",
        "candidates=[" + join(list) + "]");
  check(!(list.size() == 1 && list[0] == "きょう"),
        "space_starts_a_real_conversion", "candidates=[" + join(list) + "]");
  check(list.size() <= 9, "candidate_count_at_most_9",
        "size=" + std::to_string(list.size()));
  const std::vector<std::string> labels = harness.labels();
  bool labelsOk = labels.size() == list.size();
  for (std::size_t i = 0; labelsOk && i < labels.size(); ++i) {
    labelsOk = labels[i] == std::to_string(i + 1);
  }
  check(labelsOk, "candidate_labels_are_1_to_9", "labels=[" + join(labels) + "]");
  info(std::string("has_今日=") + (contains(list, "今日") ? "true" : "false"));

  // --- 4. Enter commits the selected candidate ----------------------------
  harness.clearCommits();
  const std::string expected = list.empty() ? "きょう" : list.front();
  harness.sendKey(FcitxKey_Return);
  check(harness.commitCount == 1, "enter_commits_once",
        "commitCount=" + std::to_string(harness.commitCount));
  check(harness.lastCommit == expected, "enter_commit_text",
        "expected=" + quote(expected) + " actual=" + quote(harness.lastCommit));
  check(harness.clientPreedit().empty(), "preedit_cleared_after_commit",
        "actual=" + quote(harness.clientPreedit()));
  check(harness.candidates().empty(), "candidate_window_hidden_after_commit");
  info("Commit: " + harness.lastCommit);

  // --- 5. Enter without converting commits the reading --------------------
  harness.resetInput();
  harness.typeAscii("kyou");
  harness.clearCommits();
  harness.sendKey(FcitxKey_Return);
  check(harness.lastCommit == "きょう", "enter_without_convert_commits_reading",
        "expected=\"きょう\" actual=" + quote(harness.lastCommit));
  info("Commit: " + harness.lastCommit);

  // --- 6. Backspace deletes one character ---------------------------------
  harness.resetInput();
  harness.typeAscii("kyo");
  check(harness.clientPreedit() == "きょ", "preedit_kyo",
        "actual=" + quote(harness.clientPreedit()));
  harness.sendKey(FcitxKey_BackSpace);
  check(harness.clientPreedit() == "き", "backspace_deletes_one_char",
        "actual=" + quote(harness.clientPreedit()));
  harness.sendKey(FcitxKey_BackSpace);
  check(harness.clientPreedit().empty(), "backspace_to_empty",
        "actual=" + quote(harness.clientPreedit()));
  harness.sendKey(FcitxKey_BackSpace); // must not crash on an empty preedit
  check(harness.clientPreedit().empty(), "backspace_on_empty_is_safe");

  // --- 7. Live conversion via the addon's EventSourceTime -----------------
  harness.resetInput();
  harness.typeAscii("kyou");
  info("running the event loop for " + std::to_string(liveMs + 900) +
       "ms to fire the live-conversion timer");
  runEventLoopFor(instance, liveMs + 900);
  const std::string livePreedit = harness.clientPreedit();
  check(!livePreedit.empty() && livePreedit != "きょう", "live_converted",
        "preedit=" + quote(livePreedit) +
            " candidates=[" + join(harness.candidates()) + "]");
  harness.clearCommits();
  harness.sendKey(FcitxKey_Return);
  check(harness.commitCount == 1 && harness.lastCommit == livePreedit,
        "live_enter_commits_converted_text",
        "expected=" + quote(livePreedit) + " actual=" +
            quote(harness.lastCommit) +
            " commitCount=" + std::to_string(harness.commitCount));
  info("Commit: " + harness.lastCommit);

  // --- 8. Mode keys: 半角/全角 commits, then typing goes to the app -------
  // The addon resolves these through the shared keymap in nayuta-proto, so this also proves the
  // C ABI round trip (`nayuta_client_keymap` / `nayuta_keymap_resolve`).
  harness.resetInput();
  harness.typeAscii("kyou");
  check(harness.clientPreedit() == "きょう", "mode_setup_preedit",
        "actual=" + quote(harness.clientPreedit()));
  harness.clearCommits();
  harness.sendKey(FcitxKey_Hiragana_Katakana);
  check(harness.commitCount == 1 && harness.lastCommit == "きょう",
        "half_width_full_width_commits_the_reading",
        "commitCount=" + std::to_string(harness.commitCount) +
            " actual=" + quote(harness.lastCommit));
  check(harness.clientPreedit().empty(), "half_width_full_width_clears_preedit",
        "actual=" + quote(harness.clientPreedit()));

  // Direct input: the daemon passes every key through, so no preedit appears.
  harness.clearCommits();
  harness.typeAscii("ka");
  check(harness.clientPreedit().empty(), "direct_input_does_not_compose",
        "actual=" + quote(harness.clientPreedit()));
  check(harness.commitCount == 0, "direct_input_commits_nothing",
        "commitCount=" + std::to_string(harness.commitCount));
  harness.sendKey(FcitxKey_space);
  check(harness.clientPreedit().empty() && harness.candidates().empty(),
        "direct_input_space_is_not_conversion");

  // 英数 while already in direct input keeps it direct.
  harness.sendKey(FcitxKey_Eisu_toggle);
  harness.typeAscii("a");
  check(harness.clientPreedit().empty(), "eisu_keeps_direct_input",
        "actual=" + quote(harness.clientPreedit()));

  // 半角/全角 again brings Japanese input back.
  harness.sendKey(FcitxKey_Hiragana_Katakana);
  harness.sendKey(FcitxKey_a);
  check(harness.clientPreedit() == "あ", "toggle_back_to_japanese_composes",
        "actual=" + quote(harness.clientPreedit()));
  harness.sendKey(FcitxKey_Escape);

  // --- Cleanup ------------------------------------------------------------
  if (harness.ic != nullptr) {
    testfrontend->call<fcitx::ITestFrontend::destroyInputContext>(harness.uuid);
    harness.ic = nullptr;
  }
  harness.commitWatcher.reset();

  return summary();
}
