#include "llm_ime/text_service.h"

#include <OleAuto.h>
#include <olectl.h>

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cstdio>
#include <cstring>
#include <iterator>
#include <new>
#include <utility>

#include "llm_ime/candidate_position.h"
#include "llm_ime/candidate_wait.h"
#include "llm_ime/diagnostics.h"
#include "llm_ime/display_attribute.h"
#include "llm_ime/globals.h"
#include "llm_ime/pipe_client.h"
#include "llm_ime/runtime_paths.h"
#include "llm_ime/security_utils.h"
#include "llm_ime/settings.h"
#include "llm_ime/shift_tracker.h"
#include "llm_ime/special_input.h"
#include "llm_ime/symbol_table.h"

namespace llm_ime {
namespace {

constexpr wchar_t kBackendWindowClass[] = L"LlmImeBackendWindow";
constexpr UINT kBackendMessage = WM_APP + 41;
std::atomic<ULONG> g_session_counter = 0;

constexpr UINT kMenuToggleMode = 1001;
constexpr UINT kMenuPunctFull = 1010;
constexpr UINT kMenuPunctHalf = 1011;
constexpr UINT kMenuPunctAuto = 1012;
constexpr UINT kMenuCharsetOff = 1020;
constexpr UINT kMenuCharsetSimplified = 1021;
constexpr UINT kMenuCharsetTraditional = 1022;
constexpr UINT kMenuStartBackend = 1030;
constexpr UINT kMenuOpenSettings = 1031;
constexpr UINT kMenuToggleLayout = 1040;
constexpr DWORD kLangBarSinkCookie = 0x60606;

HICON CreateInputModeIcon(bool ascii_mode, int width, int height) {
  if (width <= 0 || height <= 0) return nullptr;
  HDC screen = GetDC(nullptr);
  if (screen == nullptr) return nullptr;
  HDC color_dc = CreateCompatibleDC(screen);
  HDC mask_dc = CreateCompatibleDC(screen);
  ReleaseDC(nullptr, screen);
  if (color_dc == nullptr || mask_dc == nullptr) {
    if (color_dc != nullptr) DeleteDC(color_dc);
    if (mask_dc != nullptr) DeleteDC(mask_dc);
    return nullptr;
  }

  BITMAPINFO info = {};
  info.bmiHeader.biSize = sizeof(info.bmiHeader);
  info.bmiHeader.biWidth = width;
  info.bmiHeader.biHeight = -height;
  info.bmiHeader.biPlanes = 1;
  info.bmiHeader.biBitCount = 32;
  info.bmiHeader.biCompression = BI_RGB;
  void* pixels = nullptr;
  HBITMAP color = CreateDIBSection(color_dc, &info, DIB_RGB_COLORS, &pixels,
                                   nullptr, 0);
  std::vector<BYTE> mask_bits(static_cast<std::size_t>((width + 7) / 8 * height), 0);
  HBITMAP mask = CreateBitmap(width, height, 1, 1, mask_bits.data());
  if (color == nullptr || mask == nullptr || pixels == nullptr) {
    if (color != nullptr) DeleteObject(color);
    if (mask != nullptr) DeleteObject(mask);
    DeleteDC(color_dc);
    DeleteDC(mask_dc);
    return nullptr;
  }

  HGDIOBJ old_color = SelectObject(color_dc, color);
  HGDIOBJ old_mask = SelectObject(mask_dc, mask);
  const wchar_t* font_name = L"Microsoft YaHei UI";
  HFONT font = CreateFontW(-std::max(8, height * 3 / 4), 0, 0, 0, FW_BOLD, FALSE,
                           FALSE, FALSE, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS,
                           CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, DEFAULT_PITCH,
                           font_name);
  HGDIOBJ old_font = font != nullptr ? SelectObject(color_dc, font) : nullptr;
  std::memset(pixels, 0xff, static_cast<std::size_t>(width * height * 4));
  SetBkMode(color_dc, TRANSPARENT);
  SetTextColor(color_dc, ascii_mode ? RGB(180, 60, 40) : RGB(20, 90, 180));
  RECT bounds = {0, 0, width, height};
  DrawTextW(color_dc, ascii_mode ? L"英" : L"中", 1, &bounds,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
  auto* bytes = static_cast<BYTE*>(pixels);
  for (int index = 0; index < width * height; ++index) bytes[index * 4 + 3] = 0xff;
  ICONINFO icon_info = {};
  icon_info.fIcon = TRUE;
  icon_info.hbmColor = color;
  icon_info.hbmMask = mask;
  HICON icon = CreateIconIndirect(&icon_info);

  if (old_font != nullptr) SelectObject(color_dc, old_font);
  if (font != nullptr) DeleteObject(font);
  SelectObject(color_dc, old_color);
  SelectObject(mask_dc, old_mask);
  DeleteObject(color);
  DeleteObject(mask);
  DeleteDC(color_dc);
  DeleteDC(mask_dc);
  return icon;
}

HRESULT AllocateString(BSTR* target, const wchar_t* value) {
  if (target == nullptr) return E_POINTER;
  *target = SysAllocString(value);
  return *target == nullptr ? E_OUTOFMEMORY : S_OK;
}

bool ReadCompartmentBool(ITfCompartment* compartment, bool default_value) {
  if (compartment == nullptr) return default_value;
  VARIANT value;
  VariantInit(&value);
  const HRESULT hr = compartment->GetValue(&value);
  const bool result = SUCCEEDED(hr) && value.vt == VT_I4
                          ? value.lVal != 0
                          : default_value;
  VariantClear(&value);
  return result;
}

}  // namespace

TextService::TextService() : TextService(GetDefaultPipeName()) {}

TextService::TextService(std::wstring pipe_path)
    : ref_count_(1), pipe_path_(std::move(pipe_path)), composition_(this) {
  wchar_t layout[16] = {};
  if (GetEnvironmentVariableW(L"LLM_IME_CANDIDATE_LAYOUT", layout,
                              static_cast<DWORD>(std::size(layout))) > 0 &&
      wcscmp(layout, L"vertical") == 0) {
    candidate_layout_mode_ = CandidateLayoutMode::Vertical;
  }
  ModuleAddRef();
}

TextService::~TextService() {
  Deactivate();
  ModuleRelease();
}

STDMETHODIMP TextService::QueryInterface(REFIID riid, void** object) {
  if (object == nullptr) return E_POINTER;
  *object = nullptr;

  if (IsEqualIID(riid, IID_IUnknown) ||
      IsEqualIID(riid, IID_ITfTextInputProcessor)) {
    *object = static_cast<ITfTextInputProcessor*>(
        static_cast<ITfTextInputProcessorEx*>(this));
  } else if (IsEqualIID(riid, IID_ITfTextInputProcessorEx)) {
    *object = static_cast<ITfTextInputProcessorEx*>(this);
  } else if (IsEqualIID(riid, IID_ITfThreadMgrEventSink)) {
    *object = static_cast<ITfThreadMgrEventSink*>(this);
  } else if (IsEqualIID(riid, IID_ITfThreadFocusSink)) {
    *object = static_cast<ITfThreadFocusSink*>(this);
  } else if (IsEqualIID(riid, IID_ITfKeyEventSink)) {
    *object = static_cast<ITfKeyEventSink*>(this);
  } else if (IsEqualIID(riid, IID_ITfTextLayoutSink)) {
    *object = static_cast<ITfTextLayoutSink*>(this);
  } else if (IsEqualIID(riid, IID_ITfCompositionSink)) {
    *object = static_cast<ITfCompositionSink*>(this);
  } else if (IsEqualIID(riid, IID_ITfCompartmentEventSink)) {
    *object = static_cast<ITfCompartmentEventSink*>(this);
  } else if (IsEqualIID(riid, IID_ITfDisplayAttributeProvider)) {
    *object = static_cast<ITfDisplayAttributeProvider*>(this);
  } else if (IsEqualIID(riid, IID_ITfFunctionProvider)) {
    *object = static_cast<ITfFunctionProvider*>(this);
  } else if (IsEqualIID(riid, IID_ITfLangBarItem) ||
             IsEqualIID(riid, IID_ITfLangBarItemButton)) {
    *object = static_cast<ITfLangBarItemButton*>(this);
  } else if (IsEqualIID(riid, IID_ITfSource)) {
    *object = static_cast<ITfSource*>(this);
  } else if (IsEqualIID(riid, IID_ITfLangBarItemSink)) {
    *object = static_cast<ITfLangBarItemSink*>(this);
  } else if (IsEqualIID(riid, IID_ITfFnGetPreferredTouchKeyboardLayout)) {
    *object = static_cast<ITfFnGetPreferredTouchKeyboardLayout*>(this);
  } else if (IsEqualIID(riid, IID_ITfFunction) ||
             IsEqualIID(riid, IID_ITfFnConfigure)) {
    *object = static_cast<ITfFnConfigure*>(this);
  } else {
    return E_NOINTERFACE;
  }

  AddRef();
  return S_OK;
}

STDMETHODIMP_(ULONG) TextService::AddRef() {
  return static_cast<ULONG>(InterlockedIncrement(&ref_count_));
}

STDMETHODIMP_(ULONG) TextService::Release() {
  const LONG count = InterlockedDecrement(&ref_count_);
  if (count == 0) delete this;
  return static_cast<ULONG>(count);
}

STDMETHODIMP TextService::Activate(ITfThreadMgr* thread_mgr,
                                   TfClientId client_id) {
  return ActivateEx(thread_mgr, client_id, 0);
}

STDMETHODIMP TextService::ActivateEx(ITfThreadMgr* thread_mgr,
                                     TfClientId client_id, DWORD flags) {
  if (thread_mgr == nullptr || client_id == TF_CLIENTID_NULL) {
    return E_INVALIDARG;
  }
  if (thread_mgr_ != nullptr) return E_UNEXPECTED;

  thread_mgr_ = thread_mgr;
  client_id_ = client_id;
  activate_flags_ = flags;

  try {
    Microsoft::WRL::ComPtr<ITfKeystrokeMgr> keystroke_mgr;
    HRESULT hr = thread_mgr_->QueryInterface(IID_PPV_ARGS(&keystroke_mgr));
    if (SUCCEEDED(hr)) {
      hr = keystroke_mgr->AdviseKeyEventSink(
          client_id_, static_cast<ITfKeyEventSink*>(this), TRUE);
    }
    if (FAILED(hr)) {
      Deactivate();
      return hr;
    }
    key_sink_advised_ = true;

    TF_PRESERVEDKEY preserved = {VK_SHIFT, TF_MOD_ON_KEYUP};
    constexpr wchar_t description[] = L"LLM IME Chinese/English mode";
    hr = keystroke_mgr->PreserveKey(
        client_id_, kImeModePreservedKeyGuid, &preserved, description,
        static_cast<ULONG>(std::size(description) - 1));
    shift_preserved_ = SUCCEEDED(hr);

    Microsoft::WRL::ComPtr<ITfSource> source;
    hr = thread_mgr_->QueryInterface(IID_PPV_ARGS(&source));
    if (FAILED(hr)) {
      Deactivate();
      return hr;
    }
    hr = source->AdviseSink(IID_ITfThreadMgrEventSink,
                            static_cast<ITfThreadMgrEventSink*>(this),
                            &thread_sink_cookie_);
    if (FAILED(hr)) {
      Deactivate();
      return hr;
    }
    thread_sink_advised_ = true;
    hr = source->AdviseSink(IID_ITfThreadFocusSink,
                            static_cast<ITfThreadFocusSink*>(this),
                            &thread_focus_sink_cookie_);
    if (FAILED(hr)) {
      Deactivate();
      return hr;
    }
    thread_focus_sink_advised_ = true;

    Microsoft::WRL::ComPtr<ITfCompartmentMgr> compartment_mgr;
    hr = thread_mgr_->QueryInterface(IID_PPV_ARGS(&compartment_mgr));
    if (SUCCEEDED(hr)) {
      hr = compartment_mgr->GetCompartment(GUID_COMPARTMENT_KEYBOARD_OPENCLOSE,
                                           &keyboard_open_compartment_);
    }
    if (SUCCEEDED(hr)) {
      Microsoft::WRL::ComPtr<ITfSource> compartment_source;
      hr = keyboard_open_compartment_->QueryInterface(
          IID_PPV_ARGS(&compartment_source));
      if (SUCCEEDED(hr)) {
        hr = compartment_source->AdviseSink(
            IID_ITfCompartmentEventSink,
            static_cast<ITfCompartmentEventSink*>(this),
            &compartment_sink_cookie_);
      }
    }
    if (FAILED(hr)) {
      Deactivate();
      return hr;
    }
    compartment_sink_advised_ = true;
    InitializeConversionModeCompartment();

    Microsoft::WRL::ComPtr<ITfCategoryMgr> category_mgr;
    hr = CoCreateInstance(CLSID_TF_CategoryMgr, nullptr, CLSCTX_INPROC_SERVER,
                          IID_PPV_ARGS(&category_mgr));
    if (SUCCEEDED(hr)) {
      hr = category_mgr->RegisterGUID(kDisplayAttributeGuid,
                                      &display_attribute_atom_);
    }
    if (FAILED(hr)) {
      Deactivate();
      return hr;
    }

    Microsoft::WRL::ComPtr<ITfSourceSingle> source_single;
    hr = thread_mgr_->QueryInterface(IID_PPV_ARGS(&source_single));
    if (SUCCEEDED(hr)) {
      hr = source_single->AdviseSingleSink(
          client_id_, IID_ITfFunctionProvider,
          static_cast<ITfFunctionProvider*>(this));
    }
    if (FAILED(hr)) {
      Deactivate();
      return hr;
    }
    function_sink_advised_ = true;

    Microsoft::WRL::ComPtr<ITfLangBarItemMgr> langbar_mgr;
    if (SUCCEEDED(thread_mgr_->QueryInterface(IID_PPV_ARGS(&langbar_mgr)))) {
      langbar_item_added_ =
          SUCCEEDED(langbar_mgr->AddItem(static_cast<ITfLangBarItemButton*>(this)));
    }

    thread_mgr_->QueryInterface(IID_PPV_ARGS(&ui_element_mgr_));
    CandidateUIElementCallbacks callbacks;
    callbacks.select = [this](std::size_t index) { SelectCandidate(index); };
    callbacks.highlight = [this](std::size_t index) {
      if (input_.SelectCandidateForDisplay(index)) UpdateCandidateUI();
    };
    callbacks.set_page_start = [this](std::size_t start) {
      if (input_.SetPageStartForDisplay(start)) UpdateCandidateUI();
    };
    callbacks.finalize_raw = [this]() { FinalizeRawInput(); };
    callbacks.abort = [this]() { CancelInput(); };
    callbacks.document_mgr = [this]() -> ITfDocumentMgr* {
      ITfDocumentMgr* document = nullptr;
      if (thread_mgr_ != nullptr) thread_mgr_->GetFocus(&document);
      return document;
    };
    candidate_ui_element_.Attach(new CandidateUIElement(std::move(callbacks)));

    hr = CreateBackendWindow();
    if (FAILED(hr)) {
      Deactivate();
      return hr;
    }
    session_id_ = "tsf-" + std::to_string(GetCurrentProcessId()) + "-" +
                  std::to_string(reinterpret_cast<std::uintptr_t>(this)) + "-" +
                  std::to_string(g_session_counter.fetch_add(1));
    backend_ = std::make_unique<BackendWorker>(
        pipe_path_, [this](BackendResult&& result) {
          EnqueueBackendResult(std::move(result));
        },
        true);
    candidate_window_.SetSelectionCallback([this](std::size_t candidate_index) {
      SelectCandidate(candidate_index);
    });
    candidate_window_.SetPageCallback([this](bool next) {
      try {
        KeyDecision decision;
        decision.action = next ? KeyAction::PageNext : KeyAction::PagePrevious;
        ProcessDecision(nullptr, decision);
      } catch (...) {
      }
    });
    backend_->Start(session_id_);
    backend_->RequestSettings(session_id_);
    settings_watcher_ = std::make_unique<SettingsWatcher>(
        GetSettingsFilePath(), [this]() {
          if (backend_ != nullptr) backend_->RequestSettings(session_id_);
        });
    settings_watcher_->Start();
    input_.set_enabled(IsKeyboardOpen());
    UpdateLanguageBar();
    InstallCrashReporter();
    return S_OK;
  } catch (const std::bad_alloc&) {
    Deactivate();
    return E_OUTOFMEMORY;
  } catch (...) {
    Deactivate();
    return E_FAIL;
  }
}

STDMETHODIMP TextService::Deactivate() {
  if (thread_mgr_ == nullptr) {
    client_id_ = TF_CLIENTID_NULL;
    return S_OK;
  }

  RemoveCrashReporter();
  CancelInput();
  if (settings_watcher_ != nullptr) {
    settings_watcher_->Stop();
    settings_watcher_.reset();
  }
  if (backend_ != nullptr) {
    backend_->Stop();
    backend_.reset();
  }
  if (backend_window_ != nullptr) {
    DestroyWindow(backend_window_);
    backend_window_ = nullptr;
  }
  {
    std::lock_guard lock(backend_results_mutex_);
    backend_results_.clear();
  }
  RestoreConversionModeCompartment();

  if (compartment_sink_advised_ && keyboard_open_compartment_ != nullptr) {
    Microsoft::WRL::ComPtr<ITfSource> source;
    if (SUCCEEDED(keyboard_open_compartment_->QueryInterface(IID_PPV_ARGS(&source)))) {
      source->UnadviseSink(compartment_sink_cookie_);
    }
  }
  compartment_sink_advised_ = false;
  keyboard_open_compartment_.Reset();

  Microsoft::WRL::ComPtr<ITfKeystrokeMgr> keystroke_mgr;
  if (SUCCEEDED(thread_mgr_->QueryInterface(IID_PPV_ARGS(&keystroke_mgr)))) {
    if (shift_preserved_) {
      TF_PRESERVEDKEY preserved = {VK_SHIFT, TF_MOD_ON_KEYUP};
      keystroke_mgr->UnpreserveKey(kImeModePreservedKeyGuid, &preserved);
    }
    if (key_sink_advised_) keystroke_mgr->UnadviseKeyEventSink(client_id_);
  }
  shift_preserved_ = false;
  key_sink_advised_ = false;

  Microsoft::WRL::ComPtr<ITfSource> source;
  if (SUCCEEDED(thread_mgr_->QueryInterface(IID_PPV_ARGS(&source)))) {
    if (thread_focus_sink_advised_) {
      source->UnadviseSink(thread_focus_sink_cookie_);
    }
    if (thread_sink_advised_) source->UnadviseSink(thread_sink_cookie_);
  }
  thread_focus_sink_advised_ = false;
  thread_sink_advised_ = false;

  if (function_sink_advised_) {
    Microsoft::WRL::ComPtr<ITfSourceSingle> source_single;
    if (SUCCEEDED(thread_mgr_->QueryInterface(IID_PPV_ARGS(&source_single)))) {
      source_single->UnadviseSingleSink(client_id_, IID_ITfFunctionProvider);
    }
  }
  function_sink_advised_ = false;

  if (langbar_item_added_) {
    Microsoft::WRL::ComPtr<ITfLangBarItemMgr> langbar_mgr;
    if (SUCCEEDED(thread_mgr_->QueryInterface(IID_PPV_ARGS(&langbar_mgr)))) {
      langbar_mgr->RemoveItem(static_cast<ITfLangBarItemButton*>(this));
    }
  }
  langbar_item_added_ = false;
  langbar_sink_.Reset();

  EndCandidateUIElement();
  candidate_ui_element_.Reset();
  ui_element_mgr_.Reset();
  UnadviseLayoutSink();
  candidate_window_.Destroy();
  candidate_context_.Reset();
  composition_.Reset();
  display_attribute_atom_ = 0;
  session_id_.clear();
  thread_mgr_.Reset();
  client_id_ = TF_CLIENTID_NULL;
  activate_flags_ = 0;
  return S_OK;
}

STDMETHODIMP TextService::OnInitDocumentMgr(ITfDocumentMgr*) { return S_OK; }

STDMETHODIMP TextService::OnUninitDocumentMgr(ITfDocumentMgr*) {
  return CancelInput();
}

STDMETHODIMP TextService::OnSetFocus(ITfDocumentMgr* focus,
                                     ITfDocumentMgr* previous) {
  if (focus != nullptr && previous != nullptr && focus != previous) {
    WriteDiagnostic(L"context document focus changed; input cancelled");
    return CancelInput();
  }
  return PreserveInputAcrossContextChange();
}

STDMETHODIMP TextService::OnPushContext(ITfContext*) {
  return PreserveInputAcrossContextChange();
}
STDMETHODIMP TextService::OnPopContext(ITfContext*) {
  return PreserveInputAcrossContextChange();
}
STDMETHODIMP TextService::OnSetThreadFocus() {
  if (backend_ != nullptr) backend_->RequestSettings(session_id_);
  return S_OK;
}
STDMETHODIMP TextService::OnKillThreadFocus() { return CancelInput(); }

STDMETHODIMP TextService::OnSetFocus(BOOL foreground) {
  return foreground ? S_OK : CancelInput();
}

STDMETHODIMP TextService::HandleKeyDown(ITfContext* context, WPARAM wparam,
                                        LPARAM lparam, bool test_only,
                                        BOOL* eaten) {
  if (eaten == nullptr) return E_POINTER;
  *eaten = FALSE;
  if (context == nullptr || thread_mgr_ == nullptr) return S_OK;
  shift_combo_used_ = TrackShiftCombo(
      wparam, (GetKeyState(VK_SHIFT) & 0x8000) != 0,
      (GetKeyState(VK_CONTROL) & 0x8000) != 0 ||
          (GetKeyState(VK_MENU) & 0x8000) != 0 ||
          (GetKeyState(VK_LWIN) & 0x8000) != 0 ||
          (GetKeyState(VK_RWIN) & 0x8000) != 0,
      shift_combo_used_);
  if (IsKeyboardDisabled(context)) {
    pending_test_valid_ = false;
    if (!test_only && composition_.composing()) CancelInput();
    return S_OK;
  }

  if (test_only) {
    if (pending_test_valid_ && pending_test_key_ == wparam &&
        pending_test_lparam_ == lparam &&
        pending_test_generation_ == input_.generation()) {
      *eaten = pending_test_decision_.eaten() ? TRUE : FALSE;
      return S_OK;
    }
    pending_test_decision_ = input_.PreviewKey(wparam, CurrentModifiers(wparam, lparam));
    pending_test_key_ = wparam;
    pending_test_lparam_ = lparam;
    pending_test_generation_ = input_.generation();
    pending_test_valid_ = true;
    *eaten = pending_test_decision_.eaten() ? TRUE : FALSE;
    return S_OK;
  }

  KeyDecision decision;
  if (pending_test_valid_ && pending_test_key_ == wparam &&
      pending_test_lparam_ == lparam &&
      pending_test_generation_ == input_.generation()) {
    decision = pending_test_decision_;
  } else {
    decision = input_.PreviewKey(wparam, CurrentModifiers(wparam, lparam));
  }
  pending_test_valid_ = false;
  const bool waitable_commit =
      ((wparam == VK_SPACE || (wparam >= '1' && wparam <= '9')) &&
       decision.action == KeyAction::CommitRaw) ||
      decision.action == KeyAction::CommitPunctuation;
  // The wait block can drain backend results (and thereby commit through
  // ProcessDecision), so it shares the COM-boundary catch semantics below.
  try {
    if (waitable_commit && input_.loading() && backend_ != nullptr) {
      const std::uint64_t before_gen = input_.generation();
      const bool refreshed = WaitForCandidateRefresh(
          input_, [this] { HandleBackendResults(); },
          [this]() {
            std::lock_guard lock(backend_wait_mutex_);
            return backend_result_seq_;
          },
          [this](std::uint64_t seq, std::chrono::milliseconds remaining) {
            std::unique_lock lock(backend_wait_mutex_);
            return backend_wait_cv_.wait_until(
                lock, std::chrono::steady_clock::now() + remaining,
                [this, seq] { return backend_result_seq_ != seq; });
          },
          kCandidateRefreshWait);
      // The wait's drain can apply candidates and the deferred selection key,
      // which commits (fully or partially) and advances the state machine. The
      // decision previewed above then describes a state that no longer exists:
      // replaying it would commit the old raw pinyin after the candidate.
      const bool advanced =
          refreshed || input_.generation() != before_gen || !input_.composing();
      if (advanced) {
        decision = input_.PreviewKey(wparam, CurrentModifiers(wparam, lparam));
        WriteDiagnostic(refreshed ? L"key commit wait=fresh"
                                  : L"key commit wait=advanced");
      }
      if (input_.loading() && !input_.offline()) {
        // The backend is still working: keep the composition and re-apply the
        // selection key when candidates arrive instead of committing raw
        // pinyin. A partial commit during the drain stays in this path.
        pending_select_valid_ = true;
        pending_select_key_ = wparam;
        pending_select_modifiers_ = CurrentModifiers(wparam, lparam);
        pending_select_generation_ = input_.generation();
        WriteDiagnostic(L"key commit wait=deferred");
        *eaten = TRUE;
        return S_OK;
      }
      if (!advanced) {
        WriteDiagnostic(L"key commit wait=timeout loading=" +
                        std::to_wstring(input_.loading()) + L" composing=" +
                        std::to_wstring(input_.composing()) + L" offline=" +
                        std::to_wstring(input_.offline()));
      }
    }
  } catch (const std::bad_alloc&) {
    return E_OUTOFMEMORY;
  } catch (...) {
    return E_FAIL;
  }
  *eaten = decision.eaten() ? TRUE : FALSE;
  if (!decision.eaten()) return S_OK;
  try {
    return ProcessDecision(context, decision);
  } catch (const std::bad_alloc&) {
    return E_OUTOFMEMORY;
  } catch (...) {
    return E_FAIL;
  }
}

void TextService::RequestSpecialCandidates() {
  const std::string query = input_.raw_keys().size() > 1
                                ? input_.raw_keys().substr(1)
                                : std::string();
  const auto candidates = QueryAdvancedSpecialCandidates(input_.special_mode(), query,
                                                         input_.raw_keys().size());
  input_.ApplyCandidates(input_.generation(), input_.raw_keys(), candidates);
}

STDMETHODIMP TextService::ProcessDecision(ITfContext* context,
                                          const KeyDecision& decision) {
  switch (decision.action) {
    case KeyAction::Pass:
      return S_OK;
    case KeyAction::StartSpecial:
    case KeyAction::Append:
    case KeyAction::Backspace: {
      input_.Apply(decision);
      if (input_.raw_keys().empty()) {
        const HRESULT hr = composition_.Cancel(client_id_);
        UpdateCandidateUI();
        return hr;
      }
      const HRESULT hr = composition_.StartOrUpdate(
          context, client_id_,
          std::wstring(input_.raw_keys().begin(), input_.raw_keys().end()),
          display_attribute_atom_);
      if (FAILED(hr)) return hr;
      UpdateCandidateContext(context);
      if (input_.special_mode() != SpecialInputMode::None) {
        RequestSpecialCandidates();
      } else if (backend_ != nullptr) {
        backend_->RequestCandidates(session_id_, input_.raw_keys(),
                                    input_.generation());
      }
      UpdateCandidateUI(false);
      return S_OK;
    }
    case KeyAction::CommitCandidate:
    case KeyAction::CommitRaw:
    case KeyAction::CommitPunctuation: {
      const bool special_input = input_.special_mode() != SpecialInputMode::None;
      const std::size_t previous_raw_size = input_.raw_keys().size();
      const bool partial = decision.action == KeyAction::CommitCandidate &&
                           decision.consumed_keys > 0 &&
                           decision.consumed_keys < previous_raw_size;
      const InputStateMachine previous_input = input_;
      input_.Apply(decision);
      if (partial) {
        const std::wstring remaining(input_.raw_keys().begin(), input_.raw_keys().end());
        CompositionOperationResult write_result;
        const HRESULT hr = composition_.CommitPartial(
            context, client_id_, decision.commit_text, remaining,
            display_attribute_atom_, &write_result);
        if (FAILED(hr)) {
          if (write_result.state == CompositionWriteState::NotWritten) {
            input_ = previous_input;
          }
          UpdateCandidateUI(false);
          return hr;
        }
        if (hr == S_FALSE) {
          WriteDiagnostic(L"composition partial commit written partialHr=" +
                          FormatDiagnosticHresult(write_result.error_hr));
        }
        UpdateCandidateContext(context);
        if (backend_ != nullptr) {
          if (!decision.learning_text.empty()) {
            backend_->Commit(session_id_, decision.learning_text, false);
          }
          backend_->RequestCandidates(session_id_, input_.raw_keys(),
                                      input_.generation());
        }
        UpdateCandidateUI(false);
        return hr == S_FALSE ? S_OK : hr;
      }

      CompositionOperationResult write_result;
      const HRESULT hr = composition_.Commit(context, client_id_,
                                             decision.commit_text, &write_result);
      if (FAILED(hr) && write_result.state == CompositionWriteState::NotWritten) {
        input_ = previous_input;
      }
      if (hr == S_FALSE) {
        WriteDiagnostic(L"composition commit written endHr=" +
                        FormatDiagnosticHresult(write_result.error_hr));
      }
      UpdateCandidateUI();
      if (SUCCEEDED(hr) && !special_input && backend_ != nullptr &&
          !decision.learning_text.empty()) {
        backend_->Commit(session_id_, decision.learning_text, true);
      }
      return hr == S_FALSE ? S_OK : hr;
    }
    case KeyAction::Cancel:
      input_.Apply(decision);
      {
        const HRESULT hr = composition_.Cancel(client_id_);
        UpdateCandidateUI();
        return hr;
      }
    case KeyAction::PagePrevious:
    case KeyAction::PageNext:
      input_.Apply(decision);
      UpdateCandidateUI();
      return S_OK;
  }
  return E_UNEXPECTED;
}

STDMETHODIMP TextService::OnTestKeyDown(ITfContext* context, WPARAM wparam,
                                        LPARAM lparam, BOOL* eaten) {
  return HandleKeyDown(context, wparam, lparam, true, eaten);
}

STDMETHODIMP TextService::OnKeyDown(ITfContext* context, WPARAM wparam,
                                    LPARAM lparam, BOOL* eaten) {
  return HandleKeyDown(context, wparam, lparam, false, eaten);
}

STDMETHODIMP TextService::OnTestKeyUp(ITfContext*, WPARAM, LPARAM,
                                      BOOL* eaten) {
  if (eaten == nullptr) return E_POINTER;
  *eaten = FALSE;
  pending_test_valid_ = false;
  return S_OK;
}

STDMETHODIMP TextService::OnKeyUp(ITfContext*, WPARAM, LPARAM, BOOL* eaten) {
  if (eaten == nullptr) return E_POINTER;
  *eaten = FALSE;
  pending_test_valid_ = false;
  return S_OK;
}

STDMETHODIMP TextService::OnPreservedKey(ITfContext* context, REFGUID guid,
                                         BOOL* eaten) {
  if (eaten == nullptr) return E_POINTER;
  *eaten = FALSE;
  if (!IsEqualGUID(guid, kImeModePreservedKeyGuid)) return S_OK;
  if (shift_combo_used_) {
    shift_combo_used_ = false;
    return S_OK;
  }
  *eaten = TRUE;
  return ToggleAsciiMode(context);
}

STDMETHODIMP TextService::ToggleAsciiMode(ITfContext*) {
  if (input_.composing()) {
    Microsoft::WRL::ComPtr<ITfContext> current_context;
    const HRESULT context_hr = GetCurrentInputContext(&current_context);
    if (FAILED(context_hr)) return context_hr;
    if (current_context == nullptr) return E_UNEXPECTED;
    const KeyDecision decision = input_.PreviewKey(VK_RETURN, {});
    const HRESULT hr = ProcessDecision(current_context.Get(), decision);
    if (FAILED(hr)) return hr;
  } else if (composition_.composing()) {
    const HRESULT hr = composition_.Cancel(client_id_);
    if (FAILED(hr)) return hr;
  }
  input_.set_ascii_mode(!input_.ascii_mode());
  pending_test_valid_ = false;
  UpdateLanguageBar();
  return S_OK;
}

STDMETHODIMP TextService::OnCompositionTerminated(TfEditCookie write_cookie,
                                                  ITfComposition* composition) {
  const bool current = composition == nullptr || composition == composition_.composition();
  const bool unexpected = current && !composition_.ending();
  const HRESULT cleanup_hr =
      composition_.OnCompositionTerminated(write_cookie, composition);
  if (unexpected) {
    pending_test_valid_ = false;
    if (FAILED(cleanup_hr)) {
      WriteDiagnostic(L"composition residual cleanup residualHr=" +
                      FormatDiagnosticHresult(cleanup_hr));
    }
    WriteDiagnostic(L"composition terminated unexpectedly; input preserved rawKeys=" +
                    std::to_wstring(input_.raw_keys().size()));
    UpdateCandidateUI();
  }
  return S_OK;
}

STDMETHODIMP TextService::OnLayoutChange(ITfContext* context, TfLayoutCode code,
                                         ITfContextView*) {
  if (code == TF_LC_CHANGE && candidate_window_.visible() &&
      context == candidate_context_.Get() && backend_window_ != nullptr) {
    PostMessageW(backend_window_, kCandidateLayoutMessage, 0, 0);
  }
  return S_OK;
}

STDMETHODIMP TextService::OnChange(REFGUID compartment) {
  if (!IsEqualGUID(compartment, GUID_COMPARTMENT_KEYBOARD_OPENCLOSE)) {
    return S_OK;
  }
  const bool open = IsKeyboardOpen();
  input_.set_enabled(open);
  if (!open) return CancelInput();
  return S_OK;
}

STDMETHODIMP TextService::CancelInput() {
  pending_test_valid_ = false;
  last_caret_rect_.reset();
  last_caret_owner_ = nullptr;
  input_.Cancel();
  HRESULT hr = S_OK;
  if (client_id_ == TF_CLIENTID_NULL) {
    composition_.Reset();
  } else {
    hr = composition_.Cancel(client_id_);
  }
  UpdateCandidateUI();
  return hr;
}

HRESULT TextService::PreserveInputAcrossContextChange() {
  pending_test_valid_ = false;
  if (!input_.composing()) return CancelInput();
  WriteDiagnostic(L"context change preserved input=1 composition=" +
                  std::to_wstring(composition_.composing()) + L" rawKeys=" +
                  std::to_wstring(input_.raw_keys().size()));
  return S_OK;
}

HRESULT TextService::GetCurrentInputContext(ITfContext** context) const {
  if (context == nullptr) return E_POINTER;
  *context = nullptr;
  if (thread_mgr_ == nullptr) return E_UNEXPECTED;
  Microsoft::WRL::ComPtr<ITfDocumentMgr> document;
  const HRESULT focus_hr = thread_mgr_->GetFocus(&document);
  if (FAILED(focus_hr) || document == nullptr) return focus_hr;
  return document->GetTop(context);
}

bool TextService::IsKeyboardDisabled(ITfContext* context) const {
  if (!IsKeyboardOpen()) return true;
  Microsoft::WRL::ComPtr<ITfCompartmentMgr> compartments;
  if (FAILED(context->QueryInterface(IID_PPV_ARGS(&compartments)))) return false;
  Microsoft::WRL::ComPtr<ITfCompartment> compartment;
  if (SUCCEEDED(compartments->GetCompartment(GUID_COMPARTMENT_KEYBOARD_DISABLED,
                                             &compartment)) &&
      ReadCompartmentBool(compartment.Get(), false)) {
    return true;
  }
  compartment.Reset();
  return SUCCEEDED(compartments->GetCompartment(GUID_COMPARTMENT_EMPTYCONTEXT,
                                                &compartment)) &&
         ReadCompartmentBool(compartment.Get(), false);
}

bool TextService::IsKeyboardOpen() const {
  return ReadCompartmentBool(keyboard_open_compartment_.Get(), true);
}

KeyModifiers TextService::CurrentModifiers(WPARAM wparam, LPARAM lparam) const {
  KeyModifiers modifiers = {
      (GetKeyState(VK_CONTROL) & 0x8000) != 0,
      (GetKeyState(VK_MENU) & 0x8000) != 0,
      (GetKeyState(VK_LWIN) & 0x8000) != 0 ||
          (GetKeyState(VK_RWIN) & 0x8000) != 0,
      (GetKeyState(VK_SHIFT) & 0x8000) != 0,
  };
  BYTE keyboard_state[256] = {};
  wchar_t text[4] = {};
  if (GetKeyboardState(keyboard_state)) {
    const UINT scan_code = static_cast<UINT>((lparam >> 16) & 0xff);
    const int count = ToUnicode(static_cast<UINT>(wparam), scan_code,
                                keyboard_state, text, 4, 0);
    if (count > 0) modifiers.character = text[0];
  }
  return modifiers;
}

HRESULT TextService::CreateBackendWindow() {
  if (backend_window_ != nullptr) return S_OK;
  WNDCLASSEXW window_class = {sizeof(window_class)};
  window_class.lpfnWndProc = &BackendWindowProc;
  window_class.hInstance = g_module;
  window_class.lpszClassName = kBackendWindowClass;
  if (RegisterClassExW(&window_class) == 0 &&
      GetLastError() != ERROR_CLASS_ALREADY_EXISTS) {
    return HRESULT_FROM_WIN32(GetLastError());
  }
  backend_window_ = CreateWindowExW(
      0, kBackendWindowClass, L"LLM IME backend", 0, 0, 0, 0, 0, HWND_MESSAGE,
      nullptr, g_module, this);
  if (backend_window_ == nullptr) return HRESULT_FROM_WIN32(GetLastError());
  return S_OK;
}

LRESULT CALLBACK TextService::BackendWindowProc(HWND hwnd, UINT message,
                                                WPARAM wparam, LPARAM lparam) {
  if (message == WM_NCCREATE) {
    const auto* create = reinterpret_cast<const CREATESTRUCTW*>(lparam);
    SetWindowLongPtrW(hwnd, GWLP_USERDATA,
                      reinterpret_cast<LONG_PTR>(create->lpCreateParams));
  }
  auto* service = reinterpret_cast<TextService*>(
      GetWindowLongPtrW(hwnd, GWLP_USERDATA));
  if ((message == kBackendMessage || message == kCandidateLayoutMessage) &&
      service != nullptr) {
    try {
      if (message == kBackendMessage) {
        service->HandleBackendResults();
      } else if (message == kCandidateLayoutMessage) {
        if (service->candidate_window_.visible()) {
          service->PositionCandidateWindow();
        }
      }
    } catch (...) {
    }
    return 0;
  }
  if (message == WM_NCDESTROY) {
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
  }
  return DefWindowProcW(hwnd, message, wparam, lparam);
}

void TextService::EnqueueBackendResult(BackendResult&& result) {
  {
    std::lock_guard lock(backend_results_mutex_);
    backend_results_.push_back(std::move(result));
  }
  if (backend_window_ != nullptr) {
    PostMessageW(backend_window_, kBackendMessage, 0, 0);
  }
  {
    std::lock_guard lock(backend_wait_mutex_);
    ++backend_result_seq_;
  }
  backend_wait_cv_.notify_all();
}

void TextService::HandleBackendResults() {
  std::deque<BackendResult> results;
  {
    std::lock_guard lock(backend_results_mutex_);
    results.swap(backend_results_);
  }
  bool update_langbar = false;
  for (const BackendResult& result : results) {
    if (result.session_id != session_id_) continue;
    if (!result.cancelled) {
      const BackendUiState state = result.error.empty() ? BackendUiState::Online
                                                        : BackendUiState::Offline;
      if (state != backend_state_) {
        backend_state_ = state;
        update_langbar = true;
      }
    }
    bool current = false;
    if ((result.operation == BackendOperation::Settings ||
         result.operation == BackendOperation::UpdateSettings) &&
        result.error.empty()) {
      input_.set_page_size(result.page_size);
      input_.set_page_keys(result.page_up_down, result.minus_equal,
                           result.comma_period, result.brackets);
      input_.set_camel_case_english(result.camel_case_english);
      input_.set_punct_style(result.punct_style);
      charset_ = result.charset;
      candidate_font_size_ = static_cast<float>(result.font_size);
      current = true;
      update_langbar = true;
    } else if (result.operation == BackendOperation::Candidates &&
               !result.cancelled) {
      current = result.error.empty()
                    ? input_.ApplyCandidates(result.generation, result.keys,
                                             result.candidates)
                    : input_.SetOffline(result.generation, result.keys);
      if (current && result.has_punct_style) {
        input_.set_punct_style(result.punct_style);
      }
    }
    if (current) UpdateCandidateUI(true);
    if (current || !result.error.empty()) {
      const std::wstring message = BuildBackendLogMessage(result);
      OutputDebugStringW(message.c_str());
      WriteDiagnostic(message);
    }
  }
  if (update_langbar) UpdateLanguageBar();
  TryApplyDeferredSelection();
}

void TextService::TryApplyDeferredSelection() {
  if (!pending_select_valid_) return;
  // Keep the key pending while its composition generation can still receive
  // the candidate batch: unrelated result batches (e.g. settings) leave the
  // generation and the loading flag untouched. A generation beyond
  // snapshot+1 (more typing advanced it), a cancelled input, or an offline
  // state can never match the deferred key again and drops it.
  if (!input_.composing() || input_.offline() ||
      input_.generation() > pending_select_generation_ + 1) {
    pending_select_valid_ = false;
    return;
  }
  if (input_.loading() || !input_.has_fresh_candidates()) return;
  const WPARAM key = pending_select_key_;
  const KeyModifiers modifiers = pending_select_modifiers_;
  pending_select_valid_ = false;
  const KeyDecision decision = input_.PreviewKey(key, modifiers);
  if (!decision.eaten()) return;
  Microsoft::WRL::ComPtr<ITfContext> context;
  if (FAILED(GetCurrentInputContext(&context)) || context == nullptr) return;
  WriteDiagnostic(L"key commit deferred apply");
  ProcessDecision(context.Get(), decision);
}

void TextService::UpdateCandidateContext(ITfContext* context) {
  if (candidate_context_.Get() == context) return;
  UnadviseLayoutSink();
  candidate_context_ = context;
}

void TextService::AdviseLayoutSink() {
  if (layout_sink_advised_ || candidate_context_ == nullptr) return;
  Microsoft::WRL::ComPtr<ITfSource> source;
  if (SUCCEEDED(candidate_context_->QueryInterface(IID_PPV_ARGS(&source)))) {
    const HRESULT hr = source->AdviseSink(
        IID_ITfTextLayoutSink, static_cast<ITfTextLayoutSink*>(this),
        &layout_sink_cookie_);
    layout_sink_advised_ = SUCCEEDED(hr);
  }
}

void TextService::UnadviseLayoutSink() {
  if (layout_sink_advised_ && candidate_context_ != nullptr) {
    Microsoft::WRL::ComPtr<ITfSource> source;
    if (SUCCEEDED(candidate_context_->QueryInterface(IID_PPV_ARGS(&source)))) {
      source->UnadviseSink(layout_sink_cookie_);
    }
  }
  layout_sink_advised_ = false;
  layout_sink_cookie_ = 0;
}

bool TextService::BeginCandidateUIElement() {
  if (candidate_ui_element_ == nullptr || ui_element_mgr_ == nullptr) {
    WriteDiagnostic(L"candidate uiless result=unavailable");
    return false;
  }
  if (uiless_active_) {
    const HRESULT hr = ui_element_mgr_->UpdateUIElement(candidate_ui_element_id_);
    WriteDiagnostic(L"candidate uiless update hr=" + FormatDiagnosticHresult(hr));
    if (SUCCEEDED(hr)) return true;
    EndCandidateUIElement();
    return false;
  }

  BOOL host_draws = TRUE;
  DWORD id = 0;
  const HRESULT hr = ui_element_mgr_->BeginUIElement(
      candidate_ui_element_.Get(), &host_draws, &id);
  WriteDiagnostic(L"candidate uiless begin hr=" + FormatDiagnosticHresult(hr) +
                  L" hostDraws=" + std::to_wstring(host_draws != FALSE));
  if (FAILED(hr)) return false;
  if (host_draws) {
    candidate_ui_element_id_ = id;
    uiless_active_ = true;
    candidate_ui_element_->Show(TRUE);
    return true;
  }
  ui_element_mgr_->EndUIElement(id);
  return false;
}

void TextService::EndCandidateUIElement() {
  if (uiless_active_ && ui_element_mgr_ != nullptr) {
    ui_element_mgr_->EndUIElement(candidate_ui_element_id_);
  }
  uiless_active_ = false;
  candidate_ui_element_id_ = 0;
  if (candidate_ui_element_ != nullptr) candidate_ui_element_->Show(FALSE);
}

void TextService::UpdateCandidateUI(bool refresh_context) {
  if (ShouldPreserveCandidateWindow(input_.loading(), input_.has_fresh_candidates(),
                                    candidate_window_.visible())) {
    WriteDiagnostic(L"candidate ui preserve=loading");
    return;
  }
  if (refresh_context && input_.composing()) {
    Microsoft::WRL::ComPtr<ITfContext> current_context;
    if (SUCCEEDED(GetCurrentInputContext(&current_context)) &&
        current_context != nullptr) {
      UpdateCandidateContext(current_context.Get());
    }
  }
  const bool show = input_.composing() && candidate_context_ != nullptr &&
                    (input_.has_fresh_candidates() || input_.loading() ||
                     input_.offline());
  if (!show) {
    WriteDiagnostic(L"candidate ui show=0 composing=" +
                    std::to_wstring(input_.composing()) + L" context=" +
                    std::to_wstring(candidate_context_ != nullptr) + L" fresh=" +
                    std::to_wstring(input_.has_fresh_candidates()) + L" loading=" +
                    std::to_wstring(input_.loading()) + L" offline=" +
                    std::to_wstring(input_.offline()));
    EndCandidateUIElement();
    candidate_window_.Hide();
    UnadviseLayoutSink();
    candidate_context_.Reset();
    return;
  }

  CandidateWindowContent content;
  content.preedit.assign(input_.raw_keys().begin(), input_.raw_keys().end());
  content.selected_index = input_.selected_index();
  content.page_index = input_.page_start() / input_.page_size();
  content.page_count = input_.page_count();
  content.page_size = input_.page_size();
  content.total_count = input_.candidates().size();
  content.font_size = candidate_font_size_;
  content.layout_mode = candidate_layout_mode_;
  content.status = input_.offline() ? CandidateWindowStatus::Offline
                                    : input_.loading()
                                          ? CandidateWindowStatus::Loading
                                          : CandidateWindowStatus::Ready;
  const std::size_t end = std::min(input_.candidates().size(),
                                   input_.page_start() + input_.page_size());
  content.items.reserve(end - input_.page_start());
  for (std::size_t index = input_.page_start(); index < end; ++index) {
    content.items.push_back(
        {index, static_cast<unsigned>(index - input_.page_start() + 1),
         input_.candidates()[index].word});
  }
  if (candidate_ui_element_ != nullptr) candidate_ui_element_->SetContent(content);
  candidate_window_.SetContent(content);
  WriteDiagnostic(L"candidate ui show=1 mode=self-drawn uiless=0 candidates=" +
                  std::to_wstring(content.total_count) + L" pageItems=" +
                  std::to_wstring(content.items.size()));
  EndCandidateUIElement();
  AdviseLayoutSink();
  if (FAILED(PositionCandidateWindow())) candidate_window_.Hide();
}

namespace {

std::wstring FormatHwnd(HWND window) {
  if (window == nullptr) return L"0";
  wchar_t buffer[24] = {};
  swprintf(buffer, 24, L"0x%llx",
           static_cast<unsigned long long>(
               reinterpret_cast<uintptr_t>(window)));
  return buffer;
}

RECT OwnerScreenRect(HWND owner) {
  RECT result = {};
  if (owner == nullptr || !IsWindow(owner)) return result;
  RECT client = {};
  if (!GetClientRect(owner, &client)) return result;
  POINT origin = {client.left, client.top};
  if (!ClientToScreen(owner, &origin)) return result;
  result = {origin.x, origin.y, origin.x + client.right,
            origin.y + client.bottom};
  return result;
}

RECT WindowScreenRect(HWND window) {
  RECT result = {};
  if (window == nullptr || !IsWindow(window)) return result;
  GetWindowRect(window, &result);
  return result;
}

std::wstring FormatRect(const RECT& rect) {
  return std::to_wstring(rect.left) + L"," + std::to_wstring(rect.top) + L"," +
         std::to_wstring(rect.right) + L"," + std::to_wstring(rect.bottom);
}

std::wstring WindowClass(HWND window) {
  if (window == nullptr || !IsWindow(window)) return L"";
  wchar_t name[256] = {};
  const int length = GetClassNameW(window, name, static_cast<int>(std::size(name)));
  return length > 0 ? std::wstring(name, static_cast<std::size_t>(length)) : L"";
}

bool IsCandidateWindow(HWND window) {
  return window != nullptr && WindowClass(window) == L"LlmImeCandidateWindow";
}

bool CaretRectInsideOwner(HWND owner, const RECT& rect) {
  if (owner == nullptr || !IsWindow(owner)) return false;
  const RECT screen = OwnerScreenRect(owner);
  return rect.left < screen.right && rect.right > screen.left &&
         rect.top < screen.bottom && rect.bottom > screen.top;
}

RECT FallbackCaretRect(HWND owner) {
  GUITHREADINFO thread_info = {sizeof(thread_info)};
  if (GetGUIThreadInfo(GetCurrentThreadId(), &thread_info) &&
      thread_info.hwndCaret != nullptr && IsWindow(thread_info.hwndCaret)) {
    POINT start = {thread_info.rcCaret.left, thread_info.rcCaret.top};
    POINT end = {thread_info.rcCaret.right, thread_info.rcCaret.bottom};
    if (ClientToScreen(thread_info.hwndCaret, &start) &&
        ClientToScreen(thread_info.hwndCaret, &end)) {
      return {start.x, start.y, std::max<LONG>(end.x, start.x + 1),
              std::max<LONG>(end.y, start.y + 1)};
    }
  }

  const RECT bounds = WindowScreenRect(owner);
  if (bounds.right > bounds.left && bounds.bottom > bounds.top) {
    const LONG x = bounds.left + (bounds.right - bounds.left) / 2;
    const LONG y = bounds.top + (bounds.bottom - bounds.top) / 2;
    return {x, y, x + 1, y + 1};
  }

  MONITORINFO monitor_info = {sizeof(monitor_info)};
  HMONITOR monitor = MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST);
  RECT work_area = {};
  if (monitor != nullptr && GetMonitorInfoW(monitor, &monitor_info)) {
    work_area = monitor_info.rcWork;
  } else {
    SystemParametersInfoW(SPI_GETWORKAREA, 0, &work_area, 0);
  }
  const LONG x = work_area.left + (work_area.right - work_area.left) / 2;
  const LONG y = work_area.top + (work_area.bottom - work_area.top) / 2;
  return {x, y, x + 1, y + 1};
}

}  // namespace

HRESULT TextService::PositionCandidateWindow() {
  if (candidate_context_ == nullptr) {
    WriteDiagnostic(L"candidate position hr=" + FormatDiagnosticHresult(E_UNEXPECTED));
    return E_UNEXPECTED;
  }
  const HWND observed_focus = GetFocus();
  const HWND observed_foreground = GetForegroundWindow();
  const HWND observed_root = observed_foreground != nullptr
                                 ? GetAncestor(observed_foreground, GA_ROOTOWNER)
                                 : nullptr;
  HWND focus = observed_focus;
  if (focus != nullptr && (!IsWindow(focus) || IsCandidateWindow(focus))) {
    focus = nullptr;
  }
  HWND root = observed_root;
  if (root != nullptr && (!IsWindow(root) || IsCandidateWindow(root))) root = nullptr;

  HWND owner = focus;
  const wchar_t* owner_source = L"focus";
  RECT caret_rect = {};
  HRESULT caret_hr = E_FAIL;
  bool caret_usable = false;
  HWND view_owner = nullptr;
  Microsoft::WRL::ComPtr<ITfContextView> view;
  const HRESULT view_hr = candidate_context_->GetActiveView(&view);
  if (SUCCEEDED(view_hr) && view != nullptr) {
    view->GetWnd(&view_owner);
    if (view_owner != nullptr && !IsWindow(view_owner)) view_owner = nullptr;
    if (owner == nullptr && view_owner != nullptr && !IsCandidateWindow(view_owner)) {
      owner = view_owner;
      owner_source = L"view";
    }
    ITfComposition* composition = composition_.context() == candidate_context_.Get()
                                      ? composition_.composition()
                                      : nullptr;
    caret_hr = GetCandidateCaretRect(candidate_context_.Get(), composition, view.Get(),
                                     client_id_, &caret_rect, &caret_usable);
  } else if (FAILED(view_hr)) {
    caret_hr = view_hr;
  }
  if (owner == nullptr && root != nullptr) {
    owner = root;
    owner_source = L"foreground";
  }

  const wchar_t* reject = nullptr;
  if (SUCCEEDED(caret_hr) && !caret_usable) {
    reject = L"unusable-rect";
  } else if (SUCCEEDED(caret_hr) && IsCandidateWindow(view_owner)) {
    reject = L"candidate-view";
  } else if (SUCCEEDED(caret_hr) &&
             !CaretRectInsideOwner(owner, caret_rect)) {
    reject = L"outside-owner";
  }
  const bool positioned = SUCCEEDED(caret_hr) && reject == nullptr;
  const wchar_t* source = L"caret";
  const RECT caret_observed = caret_rect;
  if (positioned) {
    last_caret_rect_ = caret_rect;
    last_caret_owner_ = owner;
  } else if (last_caret_rect_.has_value()) {
    caret_rect = *last_caret_rect_;
    source = L"last-caret";
    if (owner == nullptr && last_caret_owner_ != nullptr &&
        IsWindow(last_caret_owner_) && !IsCandidateWindow(last_caret_owner_)) {
      owner = last_caret_owner_;
      owner_source = L"last-caret";
    }
  } else {
    caret_rect = FallbackCaretRect(owner);
    source = L"focus-center";
  }
  WriteDiagnostic(
      L"candidate position source=" + std::wstring(source) +
      L" viewHr=" + FormatDiagnosticHresult(view_hr) +
      L" caretHr=" + FormatDiagnosticHresult(caret_hr) +
      L" usable=" + (caret_usable ? L"1" : L"0") +
      (reject != nullptr ? std::wstring(L" reject=") + reject : std::wstring()) +
      L" focus=" + FormatHwnd(observed_focus) +
      L" focusClass=" + WindowClass(observed_focus) +
      L" focusRect=" + FormatRect(WindowScreenRect(observed_focus)) +
      L" foreground=" + FormatHwnd(observed_foreground) +
      L" foregroundClass=" + WindowClass(observed_foreground) +
      L" foregroundRect=" + FormatRect(WindowScreenRect(observed_foreground)) +
      L" root=" + FormatHwnd(observed_root) +
      L" rootClass=" + WindowClass(observed_root) +
      L" rootRect=" + FormatRect(WindowScreenRect(observed_root)) +
      L" viewWnd=" + FormatHwnd(view_owner) + L" viewClass=" + WindowClass(view_owner) +
      L" viewRect=" + FormatRect(WindowScreenRect(view_owner)) +
      L" owner=" + FormatHwnd(owner) + L" ownerFrom=" + owner_source +
      L" ownerRect=" + FormatRect(OwnerScreenRect(owner)) +
      L" caretRect=" + FormatRect(caret_observed) +
      L" placedRect=" + FormatRect(caret_rect));
  const HRESULT create_hr = candidate_window_.Create(owner);
  if (FAILED(create_hr)) {
    WriteDiagnostic(L"candidate window createHr=" +
                    FormatDiagnosticHresult(create_hr));
    return create_hr;
  }
  const HRESULT show_hr = candidate_window_.ShowAt(caret_rect);
  WriteDiagnostic(L"candidate window createHr=" +
                  FormatDiagnosticHresult(create_hr) + L" showHr=" +
                  FormatDiagnosticHresult(show_hr));
  return show_hr;
}

void TextService::FinalizeRawInput() {
  Microsoft::WRL::ComPtr<ITfContext> context;
  if (input_.composing() && SUCCEEDED(GetCurrentInputContext(&context)) &&
      context != nullptr) {
    ProcessDecision(context.Get(), input_.PreviewKey(VK_RETURN, {}));
  }
}

void TextService::SelectCandidate(std::size_t candidate_index) {
  try {
    Microsoft::WRL::ComPtr<ITfContext> context;
    if (FAILED(GetCurrentInputContext(&context)) || context == nullptr) {
      WriteDiagnostic(L"candidate select result=no-current-context");
      return;
    }
    const KeyDecision decision = input_.PreviewCandidate(candidate_index);
    if (decision.eaten()) ProcessDecision(context.Get(), decision);
  } catch (...) {
  }
}

STDMETHODIMP TextService::EnumDisplayAttributeInfo(
    IEnumTfDisplayAttributeInfo** enumerator) {
  return CreateDisplayAttributeEnum(enumerator);
}

STDMETHODIMP TextService::GetDisplayAttributeInfo(
    REFGUID guid, ITfDisplayAttributeInfo** info) {
  return llm_ime::CreateDisplayAttributeInfo(guid, info);
}

void TextService::InitializeConversionModeCompartment() {
  if (conversion_mode_saved_) return;
  Microsoft::WRL::ComPtr<ITfCompartmentMgr> compartment_mgr;
  HRESULT hr = thread_mgr_->GetGlobalCompartment(&compartment_mgr);
  if (FAILED(hr)) {
    WriteDiagnostic(L"compartment global hr=" + FormatDiagnosticHresult(hr));
    return;
  }
  hr = compartment_mgr->GetCompartment(GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION,
                                       &conversion_compartment_);
  if (FAILED(hr)) {
    WriteDiagnostic(L"compartment conversion hr=" + FormatDiagnosticHresult(hr));
    return;
  }
  previous_conversion_mode_ = ReadConversionMode(conversion_compartment_.Get());
  conversion_mode_saved_ = true;
  hr = SetConversionModeCompartment(conversion_compartment_.Get(), client_id_,
                                 input_.ascii_mode());
  active_conversion_mode_ =
      ConversionModeForAscii(input_.ascii_mode(), ReadConversionMode(conversion_compartment_.Get()));
  if (FAILED(hr)) WriteDiagnostic(L"compartment set hr=" + FormatDiagnosticHresult(hr));
}

void TextService::RestoreConversionModeCompartment() {
  if (conversion_mode_saved_ && conversion_compartment_ != nullptr &&
      ReadConversionMode(conversion_compartment_.Get()) == active_conversion_mode_) {
    VARIANT value;
    VariantInit(&value);
    value.vt = VT_I4;
    value.lVal = previous_conversion_mode_;
    conversion_compartment_->SetValue(client_id_, &value);
    VariantClear(&value);
  }
  conversion_compartment_.Reset();
  conversion_mode_saved_ = false;
}

void TextService::UpdateLanguageBar() {
  if (conversion_compartment_ != nullptr) {
    active_conversion_mode_ = ConversionModeForAscii(
        input_.ascii_mode(), ReadConversionMode(conversion_compartment_.Get()));
    const HRESULT hr =
        SetConversionModeCompartment(conversion_compartment_.Get(), client_id_,
                                 input_.ascii_mode());
    if (FAILED(hr)) WriteDiagnostic(L"compartment set hr=" + FormatDiagnosticHresult(hr));
  }
  if (langbar_sink_ != nullptr) {
    langbar_sink_->OnUpdate(TF_LBI_STATUS | TF_LBI_BTNALL | TF_LBI_ICON);
  }
}

STDMETHODIMP TextService::GetInfo(TF_LANGBARITEMINFO* info) {
  if (info == nullptr) return E_POINTER;
  info->clsidService = kTextServiceClsid;
  info->guidItem = GUID_LBI_INPUTMODE;
  info->dwStyle = TF_LBI_STYLE_BTN_BUTTON | TF_LBI_STYLE_BTN_MENU;
  info->ulSort = 1;
  wcscpy_s(info->szDescription, L"LLM IME");
  return S_OK;
}

STDMETHODIMP TextService::GetStatus(DWORD* status) {
  if (status == nullptr) return E_POINTER;
  *status = langbar_status_;
  return S_OK;
}

STDMETHODIMP TextService::Show(BOOL show) {
  if (show) {
    langbar_status_ &= ~TF_LBI_STATUS_HIDDEN;
  } else {
    langbar_status_ |= TF_LBI_STATUS_HIDDEN;
  }
  UpdateLanguageBar();
  return S_OK;
}

STDMETHODIMP TextService::GetTooltipString(BSTR* tooltip) {
  try {
    return AllocateString(tooltip,
                          BuildLanguageBarTooltip(
                              {input_.ascii_mode(), input_.punct_style(), charset_,
                               backend_state_,
                               candidate_layout_mode_ == CandidateLayoutMode::Vertical})
                              .c_str());
  } catch (const std::bad_alloc&) {
    return E_OUTOFMEMORY;
  } catch (...) {
    return E_FAIL;
  }
}

STDMETHODIMP TextService::OnClick(TfLBIClick click, POINT point, const RECT*) {
  const LanguageBarClickAction action = LanguageBarActionForClick(click);
  if (action == LanguageBarClickAction::ShowMenu) return ShowLanguageBarMenu(point);
  if (action != LanguageBarClickAction::ToggleAsciiMode) return S_OK;
  ITfContext* context = composition_.context() != nullptr
                            ? composition_.context()
                            : candidate_context_.Get();
  return ToggleAsciiMode(context);
}

std::vector<TextService::LanguageBarMenuEntry>
TextService::BuildLanguageBarMenuEntries() const {
  return {
      {kMenuToggleMode, input_.ascii_mode() ? L"切到中文" : L"切到英文"},
      {.separator = true},
      {kMenuPunctFull, L"全角标点", input_.punct_style() == PunctStyle::Full},
      {kMenuPunctHalf, L"半角标点", input_.punct_style() == PunctStyle::Half},
      {kMenuPunctAuto, L"标点跟随上文", input_.punct_style() == PunctStyle::Auto},
      {kMenuCharsetOff, L"字符集：原样", charset_ == CharsetMode::Off},
      {kMenuCharsetSimplified, L"字符集：简体", charset_ == CharsetMode::Simplified},
      {kMenuCharsetTraditional, L"字符集：繁体", charset_ == CharsetMode::Traditional},
      {kMenuStartBackend, L"启动 / 重连后端"},
      {kMenuToggleLayout,
       candidate_layout_mode_ == CandidateLayoutMode::Vertical ? L"切到横排候选"
                                                                : L"切到竖排候选"},
      {kMenuOpenSettings, L"打开 LLM IME 设置"},
  };
}

STDMETHODIMP TextService::InitMenu(ITfMenu* menu) {
  if (menu == nullptr) return E_POINTER;
  for (const LanguageBarMenuEntry& entry : BuildLanguageBarMenuEntries()) {
    if (entry.separator) {
      menu->AddMenuItem(0, TF_LBMENUF_SEPARATOR, nullptr, nullptr, nullptr, 0, nullptr);
      continue;
    }
    menu->AddMenuItem(entry.id, entry.checked ? TF_LBMENUF_CHECKED : 0, nullptr,
                      nullptr, entry.text,
                      static_cast<ULONG>(wcslen(entry.text) + 1), nullptr);
  }
  return S_OK;
}

HRESULT TextService::ShowLanguageBarMenu(POINT point) {
  HMENU menu = CreatePopupMenu();
  if (menu == nullptr) return HRESULT_FROM_WIN32(GetLastError());
  for (const LanguageBarMenuEntry& entry : BuildLanguageBarMenuEntries()) {
    UINT flags = entry.separator ? MF_SEPARATOR : MF_STRING;
    if (entry.checked) flags |= MF_CHECKED;
    if (!AppendMenuW(menu, flags, entry.id, entry.text)) {
      const DWORD error = GetLastError();
      DestroyMenu(menu);
      return HRESULT_FROM_WIN32(error);
    }
  }
  HWND owner = GetFocus();
  if (owner == nullptr) owner = GetForegroundWindow();
  const UINT selected = TrackPopupMenuEx(
      menu, TPM_NONOTIFY | TPM_RETURNCMD | TPM_HORPOSANIMATION, point.x, point.y,
      owner, nullptr);
  DestroyMenu(menu);
  return selected == 0 ? S_OK : OnMenuSelect(selected);
}

STDMETHODIMP TextService::OnMenuSelect(UINT id) {
  try {
    return HandleLanguageBarMenu(id);
  } catch (const std::bad_alloc&) {
    return E_OUTOFMEMORY;
  } catch (...) {
    return E_FAIL;
  }
}

HRESULT TextService::HandleLanguageBarMenu(UINT id) {
  switch (id) {
    case kMenuToggleMode:
      return OnClick(TF_LBI_CLK_LEFT, {}, nullptr);
    case kMenuPunctFull:
    case kMenuPunctHalf:
    case kMenuPunctAuto: {
      const PunctStyle style = id == kMenuPunctFull
                                   ? PunctStyle::Full
                                   : id == kMenuPunctHalf ? PunctStyle::Half
                                                          : PunctStyle::Auto;
      input_.set_punct_style(style);
      if (backend_ != nullptr) {
        const char* value = style == PunctStyle::Full
                                ? "full"
                                : style == PunctStyle::Half ? "half" : "auto";
        backend_->UpdateSettings(session_id_,
                                 std::string("{\"punctStyle\":\"") + value + "\"}");
      }
      UpdateLanguageBar();
      return S_OK;
    }
    case kMenuCharsetOff:
    case kMenuCharsetSimplified:
    case kMenuCharsetTraditional: {
      charset_ = id == kMenuCharsetOff
                     ? CharsetMode::Off
                     : id == kMenuCharsetSimplified ? CharsetMode::Simplified
                                                    : CharsetMode::Traditional;
      if (backend_ != nullptr) {
        const char* value = charset_ == CharsetMode::Off
                                ? "off"
                                : charset_ == CharsetMode::Simplified
                                      ? "simplified"
                                      : "traditional";
        backend_->UpdateSettings(session_id_,
                                 std::string("{\"charset\":\"") + value + "\"}");
      }
      UpdateLanguageBar();
      return S_OK;
    }
    case kMenuToggleLayout:
      candidate_layout_mode_ =
          candidate_layout_mode_ == CandidateLayoutMode::Vertical
              ? CandidateLayoutMode::Horizontal
              : CandidateLayoutMode::Vertical;
      UpdateCandidateUI();
      UpdateLanguageBar();
      return S_OK;
    case kMenuStartBackend:
      if (backend_ == nullptr) return E_UNEXPECTED;
      backend_state_ = BackendUiState::Starting;
      backend_->StartBackend(session_id_);
      UpdateLanguageBar();
      return S_OK;
    case kMenuOpenSettings:
      return OpenAdminPage(nullptr);
    default:
      return S_OK;
  }
}

STDMETHODIMP TextService::GetIcon(HICON* icon) {
  if (icon == nullptr) return E_POINTER;
  *icon = CreateInputModeIcon(input_.ascii_mode(), GetSystemMetrics(SM_CXSMICON),
                              GetSystemMetrics(SM_CYSMICON));
  return *icon == nullptr ? E_FAIL : S_OK;
}

STDMETHODIMP TextService::GetText(BSTR* text) {
  try {
    return AllocateString(text,
                          BuildLanguageBarText(
                              {input_.ascii_mode(), input_.punct_style(), charset_,
                               backend_state_,
                               candidate_layout_mode_ == CandidateLayoutMode::Vertical})
                              .c_str());
  } catch (const std::bad_alloc&) {
    return E_OUTOFMEMORY;
  } catch (...) {
    return E_FAIL;
  }
}

STDMETHODIMP TextService::AdviseSink(REFIID riid, IUnknown* sink,
                                     DWORD* cookie) {
  if (sink == nullptr || cookie == nullptr) return E_POINTER;
  if (!IsEqualIID(riid, IID_ITfLangBarItemSink)) return CONNECT_E_CANNOTCONNECT;
  if (langbar_sink_ != nullptr) return CONNECT_E_ADVISELIMIT;
  const HRESULT hr = sink->QueryInterface(IID_PPV_ARGS(&langbar_sink_));
  if (FAILED(hr)) return hr;
  *cookie = kLangBarSinkCookie;
  return S_OK;
}

STDMETHODIMP TextService::UnadviseSink(DWORD cookie) {
  if (cookie != kLangBarSinkCookie || langbar_sink_ == nullptr) {
    return CONNECT_E_NOCONNECTION;
  }
  langbar_sink_.Reset();
  return S_OK;
}

STDMETHODIMP TextService::OnUpdate(DWORD) {
  return S_OK;
}

STDMETHODIMP TextService::GetType(GUID* guid) {
  if (guid == nullptr) return E_POINTER;
  *guid = kFunctionProviderGuid;
  return S_OK;
}

STDMETHODIMP TextService::GetDescription(BSTR* description) {
  return AllocateString(description, L"LLM IME configuration provider");
}

STDMETHODIMP TextService::GetFunction(REFGUID guid, REFIID riid,
                                      IUnknown** function) {
  if (function == nullptr) return E_POINTER;
  *function = nullptr;
  if (!IsEqualGUID(guid, GUID_NULL) && !IsEqualGUID(guid, kFunctionProviderGuid)) {
    return E_NOINTERFACE;
  }
  if (!IsEqualIID(riid, IID_ITfFnConfigure) && !IsEqualIID(riid, IID_ITfFunction) &&
      !IsEqualIID(riid, IID_ITfFnGetPreferredTouchKeyboardLayout)) {
    return E_NOINTERFACE;
  }
  const HRESULT hr = QueryInterface(riid, reinterpret_cast<void**>(function));
  WriteDiagnostic(L"config getFunction hr=" + FormatDiagnosticHresult(hr) +
                  L" nullGroup=" + std::to_wstring(IsEqualGUID(guid, GUID_NULL)));
  return hr;
}

STDMETHODIMP TextService::GetDisplayName(BSTR* name) {
  const HRESULT hr = AllocateString(name, L"LLM IME Settings");
  WriteDiagnostic(L"config getDisplayName hr=" + FormatDiagnosticHresult(hr));
  return hr;
}

STDMETHODIMP TextService::Show(HWND parent, LANGID langid, REFGUID profile) {
  if (langid != MAKELANGID(LANG_CHINESE, SUBLANG_CHINESE_SIMPLIFIED) ||
      !IsEqualGUID(profile, kProfileGuid)) {
    WriteDiagnostic(L"config show hr=" + FormatDiagnosticHresult(E_INVALIDARG));
    return E_INVALIDARG;
  }
  const HRESULT hr = OpenAdminPage(parent);
  WriteDiagnostic(L"config show hr=" + FormatDiagnosticHresult(hr));
  return hr;
}

STDMETHODIMP TextService::GetLayout(TKBLayoutType* layout,
                                    WORD* preferred_layout_id) {
  if (layout == nullptr || preferred_layout_id == nullptr) return E_POINTER;
  *layout = TKBLT_OPTIMIZED;
  *preferred_layout_id = MAKELANGID(LANG_CHINESE, SUBLANG_CHINESE_SIMPLIFIED);
  return S_OK;
}

}  // namespace llm_ime
