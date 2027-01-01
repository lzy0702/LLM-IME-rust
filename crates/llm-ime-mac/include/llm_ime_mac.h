#ifndef LLM_IME_MAC_H
#define LLM_IME_MAC_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct LlmImeHandle LlmImeHandle;
typedef void (*LlmImeStateCallback)(void * _Nullable user_data);

typedef struct LlmImeCallbacks {
    void * _Nullable user_data;
    LlmImeStateCallback _Nullable on_state_changed;
} LlmImeCallbacks;

#define LLM_IME_ACT_NONE              ((uint8_t)0x00)
#define LLM_IME_ACT_HANDLED           ((uint8_t)0x01)
#define LLM_IME_ACT_COMMIT            ((uint8_t)0x02)
#define LLM_IME_ACT_UPDATE_PREEDIT    ((uint8_t)0x04)
#define LLM_IME_ACT_UPDATE_CANDIDATES ((uint8_t)0x08)
#define LLM_IME_ACT_MODE_CHANGED      ((uint8_t)0x10)

#define LLM_IME_MOD_CAPS_LOCK ((uint64_t)(1ULL << 16))
#define LLM_IME_MOD_SHIFT     ((uint64_t)(1ULL << 17))
#define LLM_IME_MOD_CONTROL   ((uint64_t)(1ULL << 18))
#define LLM_IME_MOD_OPTION    ((uint64_t)(1ULL << 19))
#define LLM_IME_MOD_COMMAND   ((uint64_t)(1ULL << 20))

LlmImeHandle * _Nullable llm_ime_create(LlmImeCallbacks callbacks);
void llm_ime_destroy(LlmImeHandle * _Nullable handle);

void llm_ime_activate_session(
    LlmImeHandle * _Nonnull handle,
    const char * _Nullable session_id_utf8,
    uint64_t current_modifier_flags);
void llm_ime_deactivate_session(
    LlmImeHandle * _Nonnull handle,
    const char * _Nullable session_id_utf8);
void llm_ime_reset_session(LlmImeHandle * _Nonnull handle);

uint8_t llm_ime_handle_key(
    LlmImeHandle * _Nonnull handle,
    uint16_t key_code,
    uint64_t modifier_flags,
    uint64_t mouse_buttons,
    const char * _Nullable chars_utf8,
    bool is_flags_changed);

char * _Nullable llm_ime_take_commit_text(LlmImeHandle * _Nonnull handle);
char * _Nullable llm_ime_flush_composition(LlmImeHandle * _Nonnull handle);
uint8_t llm_ime_commit_candidate(LlmImeHandle * _Nonnull handle, uintptr_t page_item_index);
uint8_t llm_ime_turn_page(LlmImeHandle * _Nonnull handle, int32_t delta);

char * _Nullable llm_ime_get_state_json(LlmImeHandle * _Nonnull handle);
char * _Nullable llm_ime_compute_layout_json(
    LlmImeHandle * _Nonnull handle,
    bool vertical,
    float status_width,
    float page_indicator_width,
    const float * _Nullable item_text_widths,
    uintptr_t item_count,
    float max_width);
int32_t llm_ime_hit_test(LlmImeHandle * _Nonnull handle, float x, float y);

uint8_t llm_ime_toggle_mode(LlmImeHandle * _Nonnull handle);
uint8_t llm_ime_toggle_punct(LlmImeHandle * _Nonnull handle);
void llm_ime_set_punct_style(LlmImeHandle * _Nonnull handle, uint8_t style);
void llm_ime_set_charset(LlmImeHandle * _Nonnull handle, uint8_t mode);
void llm_ime_toggle_layout(LlmImeHandle * _Nonnull handle);

char * _Nullable llm_ime_get_admin_url(LlmImeHandle * _Nonnull handle);
char * _Nullable llm_ime_get_models_dir(LlmImeHandle * _Nonnull handle);
void llm_ime_restart_backend(LlmImeHandle * _Nonnull handle);

void llm_ime_string_free(char * _Nullable ptr);

#ifdef __cplusplus
}
#endif

#endif
