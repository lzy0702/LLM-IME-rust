#include "llm_ime/language_bar.h"

#include <OleAuto.h>

namespace llm_ime {
namespace {

const wchar_t* BackendText(BackendUiState state) {
  switch (state) {
    case BackendUiState::Unknown: return L"未知";
    case BackendUiState::Online: return L"在线";
    case BackendUiState::Offline: return L"离线";
    case BackendUiState::Starting: return L"启动中";
  }
  return L"未知";
}

}  // namespace

DWORD ConversionModeForAscii(bool ascii_mode, DWORD current) {
  if (ascii_mode) return current & ~TF_CONVERSIONMODE_NATIVE;
  return current | TF_CONVERSIONMODE_NATIVE;
}

DWORD ReadConversionMode(ITfCompartment* compartment) {
  if (compartment == nullptr) return 0;
  VARIANT value;
  VariantInit(&value);
  const HRESULT hr = compartment->GetValue(&value);
  const DWORD result = SUCCEEDED(hr) && value.vt == VT_I4
                           ? static_cast<DWORD>(value.lVal)
                           : 0;
  VariantClear(&value);
  return result;
}

HRESULT SetConversionModeCompartment(ITfCompartment* compartment,
                                     TfClientId client_id, bool ascii_mode) {
  if (compartment == nullptr) return E_POINTER;
  VARIANT value;
  VariantInit(&value);
  value.vt = VT_I4;
  value.lVal = ConversionModeForAscii(ascii_mode, ReadConversionMode(compartment));
  return compartment->SetValue(client_id, &value);
}

LanguageBarClickAction LanguageBarActionForClick(TfLBIClick click) {
  switch (click) {
    case TF_LBI_CLK_LEFT: return LanguageBarClickAction::ToggleAsciiMode;
    case TF_LBI_CLK_RIGHT: return LanguageBarClickAction::ShowMenu;
    default: return LanguageBarClickAction::None;
  }
}

std::wstring BuildLanguageBarText(const LanguageBarState& state) {
  return state.ascii_mode ? L"英" : L"中";
}

std::wstring BuildLanguageBarTooltip(const LanguageBarState& state) {
  std::wstring tooltip = L"LLM IME：";
  tooltip += state.ascii_mode ? L"英文输入" : L"中文输入";
  tooltip += L"\n标点：";
  switch (state.punct_style) {
    case PunctStyle::Full: tooltip += L"全角"; break;
    case PunctStyle::Half: tooltip += L"半角"; break;
    case PunctStyle::Auto: tooltip += L"跟随上文"; break;
  }
  tooltip += L"\n字符集：";
  switch (state.charset) {
    case CharsetMode::Off: tooltip += L"原样"; break;
    case CharsetMode::Simplified: tooltip += L"简体"; break;
    case CharsetMode::Traditional: tooltip += L"繁体"; break;
  }
  tooltip += L"\n后端：";
  tooltip += BackendText(state.backend);
  tooltip += L"\n布局：";
  tooltip += state.vertical ? L"竖排" : L"横排";
  tooltip += L"\n左键切换中英，右键打开设置";
  return tooltip;
}

}  // namespace llm_ime
