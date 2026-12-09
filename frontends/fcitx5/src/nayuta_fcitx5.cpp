// Nayuta fcitx5 addon: a thin ("dumb") client of nayuta-daemon.
//
// The addon itself keeps no conversion state. It translates fcitx5 key events into
// `NayutaKeyEvent`, forwards them over `nayuta-client-ffi`, and renders the returned
// `NayutaUiUpdate` (commit text, preedit, candidate window, auxiliary text) as fcitx5 UI objects.
// Romaji handling, segment conversion, live conversion and learning all live in the daemon
// (`docs/ARCHITECTURE.md` §2).
//
// Failure policy: a missing or dying daemon never crashes or blocks fcitx5. The key is passed
// through to the application and the connection is retried at most every two seconds.

#include <algorithm>
#include <chrono>
#include <cstddef>
#include <cstdint>
#include <exception>
#include <memory>
#include <mutex>
#include <string>
#include <utility>
#include <vector>

#include <fcitx-utils/event.h>
#include <fcitx-utils/key.h>
#include <fcitx-utils/keysym.h>
#include <fcitx-utils/textformatflags.h>

#include <fcitx/addonfactory.h>
#include <fcitx/addoninstance.h>
#include <fcitx/addonmanager.h>
#include <fcitx/candidatelist.h>
#include <fcitx/event.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputcontextmanager.h>
#include <fcitx/inputcontextproperty.h>
#include <fcitx/inputmethodengine.h>
#include <fcitx/inputmethodentry.h>
#include <fcitx/inputpanel.h>
#include <fcitx/instance.h>
#include <fcitx/surroundingtext.h>
#include <fcitx/text.h>

#include "nayuta_client.h"

// Version gate for the fcitx5 API surface this addon uses. fcitx5 ships no public version header,
// so CMake derives these from `pkg-config --modversion Fcitx5Core`. Without them the oldest
// supported API is assumed, which compiles against every 5.1.x.
#ifndef FCITX5_VERSION_MAJOR
#define FCITX5_VERSION_MAJOR 5
#endif
#ifndef FCITX5_VERSION_MINOR
#define FCITX5_VERSION_MINOR 1
#endif
#ifndef FCITX5_VERSION_PATCH
#define FCITX5_VERSION_PATCH 0
#endif

#define FCITX5_AT_LEAST(major, minor, patch)                                   \
  (FCITX5_VERSION_MAJOR != (major)                                             \
       ? FCITX5_VERSION_MAJOR > (major)                                        \
       : FCITX5_VERSION_MINOR != (minor)                                       \
             ? FCITX5_VERSION_MINOR > (minor)                                  \
             : FCITX5_VERSION_PATCH >= (patch))

namespace {

/// Characters of already-confirmed text sent as surrounding context (`docs/PROTOCOL.md` §2).
constexpr std::size_t kMaxSurroundingChars = 64;
/// Characters of already-confirmed text after the cursor (stage-2 right context).
constexpr std::size_t kMaxRightContextChars = 32;
/// Never retry the daemon connection more often than this while it is unavailable.
constexpr std::uint64_t kReconnectDelayMs = 2000;
/// Candidates per page when the daemon does not say otherwise.
constexpr std::size_t kDefaultPageSize = 9;

using UiUpdatePtr = std::unique_ptr<NayutaUiUpdate, void (*)(NayutaUiUpdate *)>;
using KeymapPtr = std::unique_ptr<NayutaKeymap, void (*)(NayutaKeymap *)>;

UiUpdatePtr wrapUpdate(NayutaUiUpdate *update) {
  return UiUpdatePtr(update, &nayuta_ui_update_free);
}

KeymapPtr wrapKeymap(NayutaKeymap *keymap) {
  return KeymapPtr(keymap, &nayuta_keymap_free);
}

std::uint64_t monotonicMs() {
  return static_cast<std::uint64_t>(
      std::chrono::duration_cast<std::chrono::milliseconds>(
          std::chrono::steady_clock::now().time_since_epoch())
          .count());
}

/// Process-wide daemon connection.
///
/// Deliberately leaked (never destroyed) so input-context properties can destroy their sessions
/// during shutdown without depending on addon or static destruction order.
class Connection {
public:
  static Connection &instance() {
    static Connection *connection = new Connection();
    return *connection;
  }

  /// The connected client, or `nullptr` while the daemon is unavailable.
  NayutaClient *client() {
    std::lock_guard<std::mutex> lock(mutex_);
    if (client_ != nullptr) {
      return client_;
    }
    const std::uint64_t now = monotonicMs();
    if (attempted_ && now < retryAtMs_) {
      return nullptr;
    }
    attempted_ = true;
    retryAtMs_ = now + kReconnectDelayMs;
    client_ = nayuta_client_new("fcitx5-nayuta");
    return client_;
  }

  /// Drops the client after a failed request and schedules a retry.
  void invalidate() {
    std::lock_guard<std::mutex> lock(mutex_);
    if (client_ != nullptr) {
      nayuta_client_free(client_);
      client_ = nullptr;
    }
    attempted_ = true;
    retryAtMs_ = monotonicMs() + kReconnectDelayMs;
  }

  /// Destroys a daemon session (property destruction, reset).
  void destroySession(std::uint64_t session) {
    std::lock_guard<std::mutex> lock(mutex_);
    if (client_ != nullptr && session != 0) {
      nayuta_session_destroy(client_, session);
    }
  }

private:
  Connection() = default;
  ~Connection() = default;

  std::mutex mutex_;
  NayutaClient *client_ = nullptr;
  std::uint64_t retryAtMs_ = 0;
  bool attempted_ = false;
};

/// fcitx5 text flags for one daemon preedit style.
fcitx::TextFormatFlags formatFlags(NayutaPreeditStyle style) {
  switch (style) {
  case NAYUTA_PREEDIT_UNDERLINE:
    return fcitx::TextFormatFlag::Underline;
  case NAYUTA_PREEDIT_SELECTED:
    return fcitx::TextFormatFlags(fcitx::TextFormatFlag::HighLight) |
           fcitx::TextFormatFlag::Underline;
  case NAYUTA_PREEDIT_AMBIGUOUS:
    // A flagged segment is still an underline, but DontCommit keeps frontends with client-side
    // preedit from committing it verbatim.
    return fcitx::TextFormatFlags(fcitx::TextFormatFlag::Underline) |
           fcitx::TextFormatFlag::DontCommit;
  case NAYUTA_PREEDIT_PLAIN:
  default:
    return fcitx::TextFormatFlag::NoFlag;
  }
}

/// Per-input-context state: the daemon session and what is currently on screen.
///
/// The visibility flags live here rather than in the engine because every `InputContext` has its
/// own input panel: a shared flag would let one window skip clearing its preedit after another
/// window had already hidden its own.
struct NayutaState final : public fcitx::InputContextProperty {
  NayutaState() = default;
  NayutaState(const NayutaState &) = delete;
  NayutaState &operator=(const NayutaState &) = delete;

  ~NayutaState() override {
    if (session != 0) {
      Connection::instance().destroySession(session);
      session = 0;
    }
  }

  std::uint64_t session = 0;
  /// Whether Japanese input is on. This is the fcitx-side truth; it is pushed to the daemon with
  /// `SetInputMode` so the daemon stops composing in direct input.
  bool open = true;
  bool preeditVisible = false;
  bool candidateVisible = false;
  bool auxVisible = false;
};

/// Byte offset of codepoint `index` in `text`.
///
/// `fcitx::SurroundingText::cursor()` is a Unicode codepoint index. Treating it as a byte offset
/// truncates the context on any non-ASCII text: one Japanese character is three bytes, so a
/// 64-codepoint context would be cut to a third of its length.
std::size_t byteOffsetForCodepoint(const std::string &text, std::size_t index) {
  std::size_t bytes = 0;
  for (std::size_t codepoints = 0;
       codepoints < index && bytes < text.size(); ++codepoints) {
    ++bytes;
    while (bytes < text.size() &&
           (static_cast<unsigned char>(text[bytes]) & 0xC0) == 0x80) {
      ++bytes;
    }
  }
  return bytes;
}

/// Confirmed text before the cursor, cut to 64 codepoints on a UTF-8 boundary.
std::string surroundingContext(const fcitx::SurroundingText &surrounding) {
  if (!surrounding.isValid()) {
    return {};
  }
  const std::string &full = surrounding.text();
  const std::size_t cursor =
      std::min(byteOffsetForCodepoint(full, surrounding.cursor()), full.size());
  std::size_t begin = cursor;
  std::size_t chars = 0;
  while (begin > 0 && chars < kMaxSurroundingChars) {
    --begin;
    while (begin > 0 &&
           (static_cast<unsigned char>(full[begin]) & 0xC0) == 0x80) {
      --begin;
    }
    ++chars;
  }
  return full.substr(begin, cursor - begin);
}

/// Confirmed text after the cursor, cut to 32 codepoints and stopped at the line break.
std::string rightContext(const fcitx::SurroundingText &surrounding) {
  if (!surrounding.isValid()) {
    return {};
  }
  const std::string &full = surrounding.text();
  const std::size_t cursor =
      std::min(byteOffsetForCodepoint(full, surrounding.cursor()), full.size());
  std::string out;
  std::size_t bytes = cursor;
  std::size_t chars = 0;
  while (bytes < full.size() && chars < kMaxRightContextChars) {
    const unsigned char lead = static_cast<unsigned char>(full[bytes]);
    if (lead == '\n' || lead == '\r') {
      break;
    }
    std::size_t next = bytes + 1;
    while (next < full.size() &&
           (static_cast<unsigned char>(full[next]) & 0xC0) == 0x80) {
      ++next;
    }
    out.append(full, bytes, next - bytes);
    bytes = next;
    ++chars;
  }
  return out;
}

/// Translates one fcitx5 key event; `false` means "key is not for the IME".
bool translateKey(const fcitx::Key &key, const fcitx::Key &rawKey,
                  NayutaKeyEvent *out) {
  *out = NayutaKeyEvent{};
  out->shift = key.states().test(fcitx::KeyState::Shift);
  out->ctrl = key.states().test(fcitx::KeyState::Ctrl);
  out->alt = key.states().test(fcitx::KeyState::Alt);
  out->super_key = key.states().test(fcitx::KeyState::Super);

  switch (key.sym()) {
  case FcitxKey_space:
  case FcitxKey_KP_Space:
    out->code = NAYUTA_KEY_SPACE;
    return true;
  case FcitxKey_Return:
  case FcitxKey_KP_Enter:
    out->code = NAYUTA_KEY_ENTER;
    return true;
  case FcitxKey_BackSpace:
    out->code = NAYUTA_KEY_BACKSPACE;
    return true;
  case FcitxKey_Delete:
    out->code = NAYUTA_KEY_DELETE;
    return true;
  case FcitxKey_Escape:
    out->code = NAYUTA_KEY_ESCAPE;
    return true;
  case FcitxKey_Tab:
    out->code = NAYUTA_KEY_TAB;
    return true;
  case FcitxKey_ISO_Left_Tab:
    // `ISO_Left_Tab` *is* Shift+Tab, but the normalized key may carry no Shift state; the daemon
    // needs the modifier to run the reverse ambiguity jump.
    out->code = NAYUTA_KEY_TAB;
    out->shift = true;
    return true;
  case FcitxKey_Left:
    out->code = NAYUTA_KEY_LEFT;
    return true;
  case FcitxKey_Right:
    out->code = NAYUTA_KEY_RIGHT;
    return true;
  case FcitxKey_Up:
    out->code = NAYUTA_KEY_UP;
    return true;
  case FcitxKey_Down:
    out->code = NAYUTA_KEY_DOWN;
    return true;
  case FcitxKey_Page_Up:
    out->code = NAYUTA_KEY_PAGE_UP;
    return true;
  case FcitxKey_Page_Down:
    out->code = NAYUTA_KEY_PAGE_DOWN;
    return true;
  case FcitxKey_Home:
    out->code = NAYUTA_KEY_HOME;
    return true;
  case FcitxKey_End:
    out->code = NAYUTA_KEY_END;
    return true;
  case FcitxKey_F6:
    out->code = NAYUTA_KEY_F6;
    return true;
  case FcitxKey_F7:
    out->code = NAYUTA_KEY_F7;
    return true;
  case FcitxKey_F8:
    out->code = NAYUTA_KEY_F8;
    return true;
  case FcitxKey_F9:
    out->code = NAYUTA_KEY_F9;
    return true;
  case FcitxKey_F10:
    out->code = NAYUTA_KEY_F10;
    return true;
  case FcitxKey_Muhenkan:
    out->code = NAYUTA_KEY_MUHENKAN;
    return true;
  case FcitxKey_Henkan:
    out->code = NAYUTA_KEY_HENKAN;
    return true;
  case FcitxKey_Hiragana_Katakana:
    out->code = NAYUTA_KEY_HIRAGANA_KATAKANA;
    return true;
  case FcitxKey_Eisu_toggle:
    out->code = NAYUTA_KEY_EISU;
    return true;
  default:
    break;
  }

  // Printable characters. `key.sym()` already carries the Shift/CapsLock result, `rawKey.sym()`
  // is the unshifted key, so both are consulted before giving up.
  std::uint32_t codePoint = fcitx::Key::keySymToUnicode(key.sym());
  if (codePoint == 0) {
    codePoint = fcitx::Key::keySymToUnicode(rawKey.sym());
  }
  if (codePoint == 0) {
    return false;
  }
  if (out->shift && codePoint >= 'a' && codePoint <= 'z') {
    codePoint = codePoint - 'a' + 'A';
  }
  if (codePoint < 0x20) {
    return false;
  }
  out->code = NAYUTA_KEY_CHAR;
  out->unicode_char = codePoint;
  return true;
}

class NayutaEngine;

/// Candidate the user can click; selecting it goes back to the daemon by index.
class NayutaCandidateWord final : public fcitx::CandidateWord {
public:
  NayutaCandidateWord(fcitx::Text text, std::string annotation,
                      std::uint32_t index, NayutaEngine *engine)
      : fcitx::CandidateWord(std::move(text)), index_(index), engine_(engine) {
    if (!annotation.empty()) {
      setAnnotation(fcitx::Text(std::move(annotation)));
    }
  }

private:
  // CandidateWord only grew a comment/annotation slot in fcitx5 5.1.9. On older 5.1.x the
  // annotation is dropped rather than failing to compile: the candidate itself, which is what the
  // user selects, is unaffected.
  void setAnnotation(fcitx::Text text);

  void select(fcitx::InputContext *inputContext) const override;

private:
  std::uint32_t index_;
  NayutaEngine *engine_;
};

/// The fcitx5 addon instance.
class NayutaEngine final : public fcitx::InputMethodEngineV2 {
public:
  explicit NayutaEngine(fcitx::Instance *instance)
      : instance_(instance),
        factory_([](fcitx::InputContext &) { return new NayutaState(); }) {
    instance_->inputContextManager().registerProperty("nayuta-state",
                                                      &factory_);
    refreshKeymap();
  }

  ~NayutaEngine() override { disarmLiveTimer(); }

  void keyEvent(const fcitx::InputMethodEntry &entry,
                fcitx::KeyEvent &event) override;
  void activate(const fcitx::InputMethodEntry &entry,
                fcitx::InputContextEvent &event) override;
  void deactivate(const fcitx::InputMethodEntry &entry,
                  fcitx::InputContextEvent &event) override;
  void reset(const fcitx::InputMethodEntry &entry,
             fcitx::InputContextEvent &event) override;

  /// Sends a direct candidate selection (mouse click) to the daemon.
  void selectCandidate(fcitx::InputContext *inputContext, std::uint32_t index);

private:
  /// (Re)loads the mode-key map from the daemon; keeps the current one when it is unreachable.
  void refreshKeymap();
  /// what `key` means as a mode key for `state`, resolved by the shared keymap in nayuta-proto.
  NayutaModeAction resolveModeKey(const NayutaKeyEvent &key, const NayutaState &state) const;
  /// Switches the input mode (commit-then-switch, like MS-IME) and repaints.
  void applyModeAction(fcitx::InputContext *inputContext, NayutaState *state,
                       NayutaModeAction action);
  /// Whether the user asked Nayuta to leave the focused application alone.
  bool excludedApp(fcitx::InputContext *inputContext) const;
  NayutaState *stateFor(fcitx::InputContext *inputContext);
  void render(fcitx::InputContext *inputContext, const NayutaUiUpdate *update);
  void clearUi(fcitx::InputContext *inputContext);
  void armLiveTimer(fcitx::InputContext *inputContext, std::uint32_t afterMs);
  void disarmLiveTimer();
  void onLiveTimer();
  void resetSession(NayutaState *state);

  fcitx::Instance *instance_;
  fcitx::FactoryFor<NayutaState> factory_;
  /// Mode keys (`半角/全角`, `英数`, `かな`, `Ctrl+Space`, ...). Owned here so every input context
  /// shares one snapshot; `nullptr` means "daemon unreachable, use the defaults baked into the
  /// daemon-side keymap" -- a mode key simply does nothing until the next successful fetch.
  KeymapPtr keymap_{nullptr, &nayuta_keymap_free};
  std::unique_ptr<fcitx::EventSourceTime> liveTimer_;
  fcitx::ICUUID liveUuid_{};
  std::uint64_t liveGeneration_ = 0;
};

void NayutaCandidateWord::setAnnotation(fcitx::Text text) {
#if FCITX5_AT_LEAST(5, 1, 9)
  setComment(std::move(text));
#else
  (void)text;
#endif
}

void NayutaCandidateWord::select(fcitx::InputContext *inputContext) const {
  if (engine_ != nullptr) {
    engine_->selectCandidate(inputContext, index_);
  }
}

bool NayutaEngine::excludedApp(fcitx::InputContext *inputContext) const {
  if (keymap_ == nullptr || inputContext == nullptr) {
    return false;
  }
  // fcitx exposes the program name and, where available, the full path; both are matched against
  // the same rules the settings app shows, so `game.exe` and `C:\Games\game.exe` both work.
  std::string name = inputContext->program();
  std::string path;
  const std::string *pathPtr = nullptr;
#if defined(FCITX_HAS_PROGRAM_PATH)
  path = inputContext->programPath().native();
  if (!path.empty()) {
    pathPtr = &path;
  }
#endif
  return nayuta_keymap_excludes_app(keymap_.get(), name.c_str(),
                                    pathPtr != nullptr ? pathPtr->c_str()
                                                       : nullptr);
}

NayutaState *NayutaEngine::stateFor(fcitx::InputContext *inputContext) {
  return inputContext != nullptr ? inputContext->propertyFor(&factory_) : nullptr;
}

void NayutaEngine::resetSession(NayutaState *state) {
  if (state != nullptr && state->session != 0) {
    Connection::instance().destroySession(state->session);
    state->session = 0;
  }
}

void NayutaEngine::refreshKeymap() {
  NayutaClient *client = Connection::instance().client();
  if (client == nullptr) {
    return;
  }
  KeymapPtr keymap = wrapKeymap(nayuta_client_keymap(client));
  if (keymap != nullptr) {
    keymap_ = std::move(keymap);
  }
}

NayutaModeAction NayutaEngine::resolveModeKey(const NayutaKeyEvent &key,
                                              const NayutaState &state) const {
  if (keymap_ == nullptr) {
    return NAYUTA_MODE_NONE;
  }
  return nayuta_keymap_resolve(keymap_.get(), &key, state.open,
                               state.preeditVisible);
}

void NayutaEngine::applyModeAction(fcitx::InputContext *inputContext,
                                   NayutaState *state,
                                   NayutaModeAction action) {
  if (inputContext == nullptr || state == nullptr ||
      action == NAYUTA_MODE_NONE) {
    return;
  }
  const bool target = action == NAYUTA_MODE_TOGGLE
                          ? !state->open
                          : action == NAYUTA_MODE_HIRAGANA;
  if (target == state->open) {
    return;
  }
  state->open = target;

  NayutaClient *client = Connection::instance().client();
  if (state->session == 0) {
    return;
  }
  if (client == nullptr) {
    return;
  }
  // The daemon commits a pending composition and stops composing in direct input, so the mode on
  // both sides changes together and no preedit is silently dropped.
  UiUpdatePtr update = wrapUpdate(nayuta_session_set_input_mode(
      client, state->session,
      target ? NAYUTA_INPUT_HIRAGANA
             : NAYUTA_INPUT_ALPHANUMERIC));
  if (!update || !update->ok) {
    Connection::instance().invalidate();
    resetSession(state);
    return;
  }
  render(inputContext, update.get());
}

void NayutaEngine::keyEvent(const fcitx::InputMethodEntry & /*entry*/,
                            fcitx::KeyEvent &event) {
  if (event.isRelease()) {
    return;
  }
  fcitx::InputContext *inputContext = event.inputContext();
  if (inputContext == nullptr) {
    return;
  }
  // An excluded program keeps every key, including the mode keys: the user asked us to stay out
  // of the way here, and a keystroke we claimed silently is worse than one we never saw.
  if (excludedApp(inputContext)) {
    return;
  }
  NayutaKeyEvent key{};
  if (!translateKey(event.key(), event.rawKey(), &key)) {
    return;
  }
  NayutaState *state = stateFor(inputContext);
  if (state == nullptr) {
    return;
  }
  // Mode keys are resolved against the shared keymap before anything else: `Ctrl+Space` must be
  // claimable even though the daemon would ignore a ctrl-modified key as typing.
  const NayutaModeAction mode = resolveModeKey(key, *state);
  if (mode != NAYUTA_MODE_NONE) {
    applyModeAction(inputContext, state, mode);
    event.filterAndAccept();
    return;
  }
  NayutaClient *client = Connection::instance().client();
  if (client == nullptr) {
    return;
  }
  if (state->session == 0) {
    state->session = nayuta_session_create(client);
    if (state->session == 0) {
      Connection::instance().invalidate();
      return;
    }
    if (!state->open) {
      // The user switched to direct input before this session existed; tell the new session.
      UiUpdatePtr update = wrapUpdate(nayuta_session_set_input_mode(
          client, state->session, NAYUTA_INPUT_ALPHANUMERIC));
      if (!update || !update->ok) {
        Connection::instance().invalidate();
        resetSession(state);
        return;
      }
      render(inputContext, update.get());
    }
  }
  const std::string context = surroundingContext(inputContext->surroundingText());
  const std::string contextAfter = rightContext(inputContext->surroundingText());
  UiUpdatePtr update = wrapUpdate(nayuta_session_process_key(
      client, state->session, key, context.empty() ? nullptr : context.c_str(),
      contextAfter.empty() ? nullptr : contextAfter.c_str()));
  if (!update || !update->ok) {
    Connection::instance().invalidate();
    resetSession(state);
    return;
  }
  render(inputContext, update.get());
  if (update->handled) {
    event.filterAndAccept();
  }
}

void NayutaEngine::selectCandidate(fcitx::InputContext *inputContext,
                                   std::uint32_t index) {
  if (inputContext == nullptr) {
    return;
  }
  NayutaState *state = stateFor(inputContext);
  NayutaClient *client = Connection::instance().client();
  if (state == nullptr || client == nullptr || state->session == 0) {
    return;
  }
  const std::string context = surroundingContext(inputContext->surroundingText());
  const std::string contextAfter = rightContext(inputContext->surroundingText());
  UiUpdatePtr update = wrapUpdate(nayuta_session_select_candidate(
      client, state->session, index,
      context.empty() ? nullptr : context.c_str(),
      contextAfter.empty() ? nullptr : contextAfter.c_str()));
  if (!update || !update->ok) {
    Connection::instance().invalidate();
    resetSession(state);
    return;
  }
  render(inputContext, update.get());
}

void NayutaEngine::render(fcitx::InputContext *inputContext,
                          const NayutaUiUpdate *update) {
  if (inputContext == nullptr || update == nullptr || !update->ok) {
    return;
  }
  if (update->commit_text != nullptr && update->commit_text[0] != '\0') {
    inputContext->commitString(update->commit_text);
  }

  NayutaState *state = stateFor(inputContext);
  if (state == nullptr) {
    return;
  }
  if (update->has_mode) {
    state->open = update->mode != NAYUTA_INPUT_ALPHANUMERIC;
  }
  fcitx::InputPanel &panel = inputContext->inputPanel();

  if (update->preedit_len == 0 || update->preedit == nullptr) {
    if (state->preeditVisible) {
      panel.setPreedit(fcitx::Text());
      panel.setClientPreedit(fcitx::Text());
      state->preeditVisible = false;
      // Without this the application keeps showing the inline preedit it was last sent.
      inputContext->updatePreedit();
    }
  } else {
    fcitx::Text preedit;
    std::string fullText;
    int cursorPos = -1;
    int byteOffset = 0;
    for (std::size_t i = 0; i < update->preedit_len; ++i) {
      const NayutaPreeditSpan &span = update->preedit[i];
      const std::string text = span.text != nullptr ? span.text : "";
      preedit.append(text, formatFlags(span.style));
      fullText.append(text);
      byteOffset += static_cast<int>(text.size());
      if (span.style == NAYUTA_PREEDIT_SELECTED) {
        cursorPos = byteOffset;
      }
    }
    if (update->preedit_cursor >= 0) {
      cursorPos = static_cast<int>(byteOffsetForCodepoint(
          fullText, static_cast<std::size_t>(update->preedit_cursor)));
    } else if (cursorPos < 0) {
      cursorPos = byteOffset;
    }
    // GTK3 / WebKitGTK (fcitx5-gtk) requires a valid non-negative UTF-8 byte cursor and
    // formatting attributes on clientPreedit to display inline composition properly.
    preedit.setCursor(cursorPos);

    if (inputContext->capabilityFlags().test(fcitx::CapabilityFlag::Preedit)) {
      panel.setClientPreedit(preedit);
      panel.setPreedit(fcitx::Text());
    } else {
      panel.setPreedit(preedit);
      panel.setClientPreedit(fcitx::Text());
    }
    state->preeditVisible = true;
    inputContext->updatePreedit();
  }

  if (update->aux_text != nullptr && update->aux_text[0] != '\0') {
    panel.setAuxDown(fcitx::Text(update->aux_text));
    state->auxVisible = true;
  } else if (state->auxVisible) {
    panel.setAuxDown(fcitx::Text());
    state->auxVisible = false;
  }

  if (update->candidates != nullptr && update->candidates_len > 0) {
    auto list = std::make_unique<fcitx::CommonCandidateList>();
    list->setLayoutHint(fcitx::CandidateLayoutHint::Vertical);
    std::size_t pageSize = update->candidate_page_size > 0
                               ? update->candidate_page_size
                               : kDefaultPageSize;
    pageSize = std::min(pageSize, update->candidates_len);
    list->setPageSize(static_cast<int>(pageSize));
    // One label per candidate on the page: printing a label for every candidate would number
    // entries past the page size with keys that cannot select them.
    std::vector<std::string> labels;
    labels.reserve(pageSize);
    for (std::size_t i = 0; i < pageSize; ++i) {
      labels.push_back(std::to_string(i + 1));
    }
    list->setLabels(labels);
    for (std::size_t i = 0; i < update->candidates_len; ++i) {
      const NayutaCandidateItem &item = update->candidates[i];
      fcitx::Text text(item.surface != nullptr ? item.surface : "");
      const std::string annotation =
          item.annotation != nullptr ? item.annotation : "";
      list->append(std::make_unique<NayutaCandidateWord>(
          text, annotation, static_cast<std::uint32_t>(i), this));
    }
    const std::size_t lastIndex = update->candidates_len - 1;
    list->setGlobalCursorIndex(static_cast<int>(
        std::min<std::size_t>(update->candidate_cursor, lastIndex)));
    panel.setCandidateList(std::move(list));
    state->candidateVisible = true;
  } else if (state->candidateVisible) {
    panel.setCandidateList(nullptr);
    state->candidateVisible = false;
  }

  if (update->has_live_timer) {
    armLiveTimer(inputContext, update->live_convert_after_ms);
  } else {
    disarmLiveTimer();
  }
  inputContext->updateUserInterface(fcitx::UserInterfaceComponent::InputPanel);
}

void NayutaEngine::clearUi(fcitx::InputContext *inputContext) {
  if (inputContext == nullptr) {
    return;
  }
  NayutaState *state = stateFor(inputContext);
  if (state == nullptr) {
    return;
  }
  fcitx::InputPanel &panel = inputContext->inputPanel();
  if (state->preeditVisible) {
    panel.setPreedit(fcitx::Text());
    panel.setClientPreedit(fcitx::Text());
    state->preeditVisible = false;
    inputContext->updatePreedit();
  }
  if (state->candidateVisible) {
    panel.setCandidateList(nullptr);
    state->candidateVisible = false;
  }
  if (state->auxVisible) {
    panel.setAuxDown(fcitx::Text());
    state->auxVisible = false;
  }
  inputContext->updateUserInterface(fcitx::UserInterfaceComponent::InputPanel);
}

void NayutaEngine::armLiveTimer(fcitx::InputContext *inputContext,
                                std::uint32_t afterMs) {
  disarmLiveTimer();
  if (inputContext == nullptr || afterMs == 0) {
    return;
  }
  // Once the instance is shutting down the event loop may already be gone, and asking it for a new
  // timer throws EventLoopException (seen as "Stale file handle"). An addon must never take its
  // host down: the timer only shortens the wait for live conversion, so skipping it is safe.
  if (instance_ == nullptr || instance_->exiting()) {
    return;
  }
  liveUuid_ = inputContext->uuid();
  const std::uint64_t generation = ++liveGeneration_;
  try {
    liveTimer_ = instance_->eventLoop().addTimeEvent(
        CLOCK_MONOTONIC,
        fcitx::now(CLOCK_MONOTONIC) + static_cast<std::uint64_t>(afterMs) * 1000,
        0, [this, generation](fcitx::EventSourceTime *, std::uint64_t) {
          if (generation != liveGeneration_) {
            return false;
          }
          // Keep the event source alive until the callback returns: `onLiveTimer` re-arms or
          // disarms the timer.
          std::unique_ptr<fcitx::EventSourceTime> timer = std::move(liveTimer_);
          onLiveTimer();
          return false;
        });
  } catch (const std::exception &) {
    liveTimer_.reset();
  }
}

void NayutaEngine::disarmLiveTimer() {
  ++liveGeneration_;
  liveTimer_.reset();
}

void NayutaEngine::onLiveTimer() {
  fcitx::InputContext *inputContext =
      instance_->inputContextManager().findByUUID(liveUuid_);
  if (inputContext == nullptr) {
    return;
  }
  NayutaState *state = stateFor(inputContext);
  NayutaClient *client = Connection::instance().client();
  if (state == nullptr || client == nullptr || state->session == 0) {
    return;
  }
  const std::string context = surroundingContext(inputContext->surroundingText());
  const std::string contextAfter = rightContext(inputContext->surroundingText());
  UiUpdatePtr update = wrapUpdate(nayuta_session_trigger_live_convert(
      client, state->session, context.empty() ? nullptr : context.c_str(),
      contextAfter.empty() ? nullptr : contextAfter.c_str()));
  if (!update || !update->ok) {
    Connection::instance().invalidate();
    resetSession(state);
    return;
  }
  render(inputContext, update.get());
}

void NayutaEngine::activate(const fcitx::InputMethodEntry & /*entry*/,
                            fcitx::InputContextEvent &event) {
  disarmLiveTimer();
  // Picks up key-bindings saved in the settings app without restarting fcitx. Refreshing on every
  // activate costs one `GetConfig` round trip per focus change, which is where bindings are most
  // likely to have just changed.
  refreshKeymap();
  if (fcitx::InputContext *inputContext = event.inputContext()) {
    clearUi(inputContext);
  }
}

void NayutaEngine::deactivate(const fcitx::InputMethodEntry & /*entry*/,
                              fcitx::InputContextEvent &event) {
  disarmLiveTimer();
  fcitx::InputContext *inputContext = event.inputContext();
  if (inputContext == nullptr) {
    return;
  }
  NayutaState *state = stateFor(inputContext);
  NayutaClient *client = Connection::instance().client();
  if (state != nullptr && client != nullptr && state->session != 0) {
    UiUpdatePtr update = wrapUpdate(
        nayuta_session_focus_out(client, state->session));
    if (update && update->ok) {
      render(inputContext, update.get());
    }
  }
  clearUi(inputContext);
}

void NayutaEngine::reset(const fcitx::InputMethodEntry & /*entry*/,
                         fcitx::InputContextEvent &event) {
  disarmLiveTimer();
  fcitx::InputContext *inputContext = event.inputContext();
  if (inputContext == nullptr) {
    return;
  }
  NayutaState *state = stateFor(inputContext);
  NayutaClient *client = Connection::instance().client();
  if (state != nullptr && client != nullptr && state->session != 0) {
    UiUpdatePtr update =
        wrapUpdate(nayuta_session_reset(client, state->session));
    if (update && update->ok) {
      render(inputContext, update.get());
    }
  }
  clearUi(inputContext);
}

class NayutaEngineFactory final : public fcitx::AddonFactory {
public:
  fcitx::AddonInstance *create(fcitx::AddonManager *manager) override {
    return new NayutaEngine(manager->instance());
  }
};

} // namespace

// fcitx5 5.1.12 introduced the per-addon export name (fcitx_addon_factory_instance_<addon>) and
// still falls back to the plain entry point; older 5.1.x only resolve the plain one, so export
// both where the macro exists. That keeps one binary loadable by 5.1.7 through current fcitx5.
#if FCITX5_AT_LEAST(5, 1, 12)
FCITX_ADDON_FACTORY_V2_BACKWARDS(nayuta, NayutaEngineFactory)
#else
FCITX_ADDON_FACTORY(NayutaEngineFactory)
#endif
