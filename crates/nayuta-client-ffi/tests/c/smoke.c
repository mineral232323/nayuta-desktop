/* Smoke test for the cbindgen-generated header.
 *
 * Compiled with `cc -fsyntax-only` from `tests/c_abi.rs`, so it pins both the header's C
 * validity and every field/function signature the frontends rely on.
 */
#include "nayuta_client.h"

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

/* Builds a zeroed key event: `{0}` aggregate initialisation is an extension in C and warns
 * under `-Wextra -Werror` in C++20. */
static NayutaKeyEvent make_key(NayutaKeyCode code, uint32_t unicode_char) {
    NayutaKeyEvent key;
    memset(&key, 0, sizeof key);
    key.code = code;
    key.unicode_char = unicode_char;
    return key;
}

static void consume_update(NayutaUiUpdate *update) {
    if (update == NULL) {
        return;
    }
    if (update->commit_text != NULL) {
        (void)strlen(update->commit_text);
    }
    if (update->aux_text != NULL) {
        (void)strlen(update->aux_text);
    }
    for (size_t i = 0; i < update->preedit_len; i++) {
        const NayutaPreeditSpan *span = &update->preedit[i];
        if (span->text != NULL) {
            (void)strlen(span->text);
        }
        (void)span->style;
    }
    if (update->candidates != NULL) {
        for (size_t i = 0; i < update->candidates_len; i++) {
            if (update->candidates[i].surface != NULL) {
                (void)strlen(update->candidates[i].surface);
            }
            if (update->candidates[i].annotation != NULL) {
                (void)strlen(update->candidates[i].annotation);
            }
        }
        (void)update->candidate_cursor;
        (void)update->candidate_page_size;
    }
    (void)update->has_live_timer;
    (void)update->live_convert_after_ms;
    nayuta_ui_update_free(update);
}

int main(void) {
    NayutaClient *client = nayuta_client_new("c-smoke");
    if (client == NULL) {
        return 0;
    }

    uint64_t session = nayuta_session_create(client);
    if (session == 0) {
        nayuta_client_free(client);
        return 0;
    }

    NayutaKeyEvent key = make_key(NAYUTA_KEY_CHAR, (uint32_t)'a');
    key.shift = true;
    key.ctrl = false;
    key.alt = false;
    key.super_key = false;
    consume_update(nayuta_session_process_key(client, session, key, "context", "です"));

    NayutaKeyEvent space = make_key(NAYUTA_KEY_SPACE, 0);
    consume_update(nayuta_session_process_key(client, session, space, NULL, NULL));

    NayutaKeyEvent enter = make_key(NAYUTA_KEY_ENTER, 0);
    consume_update(nayuta_session_process_key(client, session, enter, NULL, NULL));

    consume_update(nayuta_session_trigger_live_convert(client, session, NULL, NULL));
    consume_update(nayuta_session_select_candidate(client, session, 0, NULL, NULL));
    consume_update(nayuta_session_focus_out(client, session));
    consume_update(nayuta_session_reset(client, session));

    (void)nayuta_client_status_code(client);
    nayuta_session_destroy(client, session);
    nayuta_client_free(client);

    /* Every entry point must accept NULL. */
    nayuta_client_free(NULL);
    nayuta_session_destroy(NULL, 0);
    consume_update(nayuta_session_process_key(NULL, 0, key, NULL, NULL));
    consume_update(nayuta_session_trigger_live_convert(NULL, 0, NULL, NULL));
    consume_update(nayuta_session_select_candidate(NULL, 0, 0, NULL, NULL));
    consume_update(nayuta_session_focus_out(NULL, 0));
    consume_update(nayuta_session_reset(NULL, 0));
    nayuta_ui_update_free(NULL);
    return 0;
}
