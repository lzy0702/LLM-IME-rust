#pragma once

#include <ctfutb.h>
#include <msctf.h>

#include <string>

#include "llm_ime/input_state.h"

namespace llm_ime {

enum class BackendUiState { Unknown, Online, Offline, Starting };

struct LanguageBarState {
  bool ascii_mode = false;
  PunctStyle punct_style = PunctStyle::Full;
  CharsetMode charset = CharsetMode::Off;
  BackendUiState backend = BackendUiState::Unknown;
  bool vertical = false;
};

enum class LanguageBarClickAction { None, ToggleAsciiMode, ShowMenu };

LanguageBarClickAction LanguageBarActionForClick(TfLBIClick click);
DWORD ConversionModeForAscii(bool ascii_mode, DWORD current);
DWORD ReadConversionMode(ITfCompartment* compartment);
HRESULT SetConversionModeCompartment(ITfCompartment* compartment,
                                     TfClientId client_id, bool ascii_mode);
std::wstring BuildLanguageBarText(const LanguageBarState& state);
std::wstring BuildLanguageBarTooltip(const LanguageBarState& state);

}  // namespace llm_ime
