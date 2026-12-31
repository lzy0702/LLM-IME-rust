#pragma once

#include <Windows.h>

namespace llm_ime {

inline bool TrackShiftCombo(WPARAM key, bool shift_down, bool other_modifier_down,
                            bool combo_used) {
  if (key == VK_SHIFT || key == VK_LSHIFT || key == VK_RSHIFT) {
    return other_modifier_down;
  }
  return combo_used || shift_down;
}

}  // namespace llm_ime