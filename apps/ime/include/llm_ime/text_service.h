#pragma once

#include <Windows.h>
#include <ctffunc.h>
#include <ctfutb.h>
#include <msctf.h>
#include <wrl/client.h>

#include <condition_variable>
#include <cstdint>
#include <deque>
#include <memory>
#include <mutex>
#include <optional>
#include <string>
#include <vector>

#include "llm_ime/backend_worker.h"
#include "llm_ime/candidate_ui_element.h"
#include "llm_ime/candidate_window.h"
#include "llm_ime/composition_controller.h"
#include "llm_ime/input_state.h"
#include "llm_ime/language_bar.h"
#include "llm_ime/settings_watcher.h"

namespace llm_ime {

constexpr UINT kCandidateLayoutMessage = WM_APP + 42;

class TextService final : public ITfTextInputProcessorEx,
                          public ITfThreadMgrEventSink,
                          public ITfThreadFocusSink,
                          public ITfKeyEventSink,
                          public ITfTextLayoutSink,
                          public ITfCompositionSink,
                          public ITfCompartmentEventSink,
                          public ITfDisplayAttributeProvider,
                          public ITfFunctionProvider,
                          public ITfFnConfigure,
                          public ITfFnGetPreferredTouchKeyboardLayout,
                          public ITfLangBarItemButton,
                          public ITfSource,
                          public ITfLangBarItemSink {
 public:
  TextService();
  explicit TextService(std::wstring pipe_path);
  ~TextService();

  TextService(const TextService&) = delete;
  TextService& operator=(const TextService&) = delete;

  STDMETHOD(QueryInterface)(REFIID riid, void** object) override;
  STDMETHOD_(ULONG, AddRef)() override;
  STDMETHOD_(ULONG, Release)() override;

  STDMETHOD(Activate)(ITfThreadMgr* thread_mgr, TfClientId client_id) override;
  STDMETHOD(Deactivate)() override;
  STDMETHOD(ActivateEx)(ITfThreadMgr* thread_mgr, TfClientId client_id,
                        DWORD flags) override;

  STDMETHOD(OnInitDocumentMgr)(ITfDocumentMgr* document_mgr) override;
  STDMETHOD(OnUninitDocumentMgr)(ITfDocumentMgr* document_mgr) override;
  STDMETHOD(OnSetFocus)(ITfDocumentMgr* focus,
                        ITfDocumentMgr* previous_focus) override;
  STDMETHOD(OnPushContext)(ITfContext* context) override;
  STDMETHOD(OnPopContext)(ITfContext* context) override;

  STDMETHOD(OnSetThreadFocus)() override;
  STDMETHOD(OnKillThreadFocus)() override;

  STDMETHOD(OnSetFocus)(BOOL foreground) override;
  STDMETHOD(OnTestKeyDown)(ITfContext* context, WPARAM wparam, LPARAM lparam,
                           BOOL* eaten) override;
  STDMETHOD(OnKeyDown)(ITfContext* context, WPARAM wparam, LPARAM lparam,
                       BOOL* eaten) override;
  STDMETHOD(OnTestKeyUp)(ITfContext* context, WPARAM wparam, LPARAM lparam,
                         BOOL* eaten) override;
  STDMETHOD(OnKeyUp)(ITfContext* context, WPARAM wparam, LPARAM lparam,
                     BOOL* eaten) override;
  STDMETHOD(OnPreservedKey)(ITfContext* context, REFGUID guid,
                            BOOL* eaten) override;

  STDMETHOD(OnCompositionTerminated)(TfEditCookie write_cookie,
                                     ITfComposition* composition) override;
  STDMETHOD(OnLayoutChange)(ITfContext* context, TfLayoutCode code,
                            ITfContextView* view) override;
  STDMETHOD(OnChange)(REFGUID compartment) override;

  STDMETHOD(EnumDisplayAttributeInfo)(
      IEnumTfDisplayAttributeInfo** enumerator) override;
  STDMETHOD(GetDisplayAttributeInfo)(REFGUID guid,
                                     ITfDisplayAttributeInfo** info) override;

  STDMETHOD(GetType)(GUID* guid) override;
  STDMETHOD(GetDescription)(BSTR* description) override;
  STDMETHOD(GetFunction)(REFGUID guid, REFIID riid,
                         IUnknown** function) override;

  STDMETHOD(GetDisplayName)(BSTR* name) override;
  STDMETHOD(Show)(HWND parent, LANGID langid, REFGUID profile) override;
  STDMETHOD(GetLayout)(TKBLayoutType* layout, WORD* preferred_layout_id) override;

  STDMETHOD(GetInfo)(TF_LANGBARITEMINFO* info) override;
  STDMETHOD(GetStatus)(DWORD* status) override;
  STDMETHOD(Show)(BOOL show) override;
  STDMETHOD(GetTooltipString)(BSTR* tooltip) override;
  STDMETHOD(OnClick)(TfLBIClick click, POINT point,
                     const RECT* area) override;
  STDMETHOD(InitMenu)(ITfMenu* menu) override;
  STDMETHOD(OnMenuSelect)(UINT id) override;
  STDMETHOD(GetIcon)(HICON* icon) override;
  STDMETHOD(GetText)(BSTR* text) override;

  STDMETHOD(AdviseSink)(REFIID riid, IUnknown* sink,
                        DWORD* cookie) override;
  STDMETHOD(UnadviseSink)(DWORD cookie) override;
  STDMETHOD(OnUpdate)(DWORD flags) override;

 private:
  HRESULT HandleKeyDown(ITfContext* context, WPARAM wparam, LPARAM lparam,
                        bool test_only, BOOL* eaten);
  HRESULT ProcessDecision(ITfContext* context, const KeyDecision& decision);
  void TryApplyDeferredSelection();
  HRESULT ToggleAsciiMode(ITfContext* context);
  HRESULT CancelInput();
  HRESULT PreserveInputAcrossContextChange();
  HRESULT GetCurrentInputContext(ITfContext** context) const;
  bool IsKeyboardDisabled(ITfContext* context) const;
  bool IsKeyboardOpen() const;
  KeyModifiers CurrentModifiers(WPARAM wparam, LPARAM lparam) const;
  HRESULT CreateBackendWindow();
  void HandleBackendResults();
  void EnqueueBackendResult(BackendResult&& result);
  void UpdateCandidateContext(ITfContext* context);
  void RequestSpecialCandidates();
  void UpdateCandidateUI(bool refresh_context = true);
  HRESULT PositionCandidateWindow();
  void AdviseLayoutSink();
  void UnadviseLayoutSink();
  void SelectCandidate(std::size_t candidate_index);
  void FinalizeRawInput();
  bool BeginCandidateUIElement();
  void EndCandidateUIElement();
  void UpdateLanguageBar();
  void InitializeConversionModeCompartment();
  void RestoreConversionModeCompartment();
  HRESULT HandleLanguageBarMenu(UINT id);

  struct LanguageBarMenuEntry {
    UINT id = 0;
    const wchar_t* text = nullptr;
    bool checked = false;
    bool separator = false;
  };
  std::vector<LanguageBarMenuEntry> BuildLanguageBarMenuEntries() const;
  HRESULT ShowLanguageBarMenu(POINT point);

  static LRESULT CALLBACK BackendWindowProc(HWND hwnd, UINT message,
                                            WPARAM wparam, LPARAM lparam);

  LONG ref_count_;
  TfClientId client_id_ = TF_CLIENTID_NULL;
  DWORD activate_flags_ = 0;
  bool key_sink_advised_ = false;
  bool function_sink_advised_ = false;
  bool thread_sink_advised_ = false;
  bool thread_focus_sink_advised_ = false;
  bool compartment_sink_advised_ = false;
  bool shift_preserved_ = false;
  bool shift_combo_used_ = false;
  DWORD thread_sink_cookie_ = 0;
  DWORD thread_focus_sink_cookie_ = 0;
  DWORD compartment_sink_cookie_ = 0;
  TfGuidAtom display_attribute_atom_ = 0;
  Microsoft::WRL::ComPtr<ITfThreadMgr> thread_mgr_;
  Microsoft::WRL::ComPtr<ITfCompartment> keyboard_open_compartment_;
  Microsoft::WRL::ComPtr<ITfCompartment> conversion_compartment_;
  DWORD previous_conversion_mode_ = 0;
  DWORD active_conversion_mode_ = 0;
  bool conversion_mode_saved_ = false;

  std::wstring pipe_path_;
  std::string session_id_;
  std::unique_ptr<BackendWorker> backend_;
  std::unique_ptr<SettingsWatcher> settings_watcher_;
  HWND backend_window_ = nullptr;
  std::mutex backend_results_mutex_;
  std::deque<BackendResult> backend_results_;
  std::mutex backend_wait_mutex_;
  std::condition_variable backend_wait_cv_;
  std::uint64_t backend_result_seq_ = 0;

  InputStateMachine input_;
  CompositionController composition_;
  CandidateWindow candidate_window_;
  Microsoft::WRL::ComPtr<CandidateUIElement> candidate_ui_element_;
  Microsoft::WRL::ComPtr<ITfUIElementMgr> ui_element_mgr_;
  DWORD candidate_ui_element_id_ = 0;
  bool uiless_active_ = false;
  Microsoft::WRL::ComPtr<ITfContext> candidate_context_;
  std::optional<RECT> last_caret_rect_;
  HWND last_caret_owner_ = nullptr;
  DWORD layout_sink_cookie_ = 0;
  bool layout_sink_advised_ = false;
  float candidate_font_size_ = 14.0f;
  CandidateLayoutMode candidate_layout_mode_ = CandidateLayoutMode::Horizontal;
  CharsetMode charset_ = CharsetMode::Off;
  BackendUiState backend_state_ = BackendUiState::Unknown;
  DWORD langbar_status_ = 0;
  bool langbar_item_added_ = false;
  Microsoft::WRL::ComPtr<ITfLangBarItemSink> langbar_sink_;
  bool pending_test_valid_ = false;
  WPARAM pending_test_key_ = 0;
  LPARAM pending_test_lparam_ = 0;
  std::uint64_t pending_test_generation_ = 0;
  KeyDecision pending_test_decision_;
  // Selection key (space/digit/punctuation) pressed while the backend was
  // still loading: applied when the matching candidates arrive.
  bool pending_select_valid_ = false;
  WPARAM pending_select_key_ = 0;
  KeyModifiers pending_select_modifiers_ = {};
  std::uint64_t pending_select_generation_ = 0;

  friend class TextServiceTestPeer;
};

}  // namespace llm_ime
