#pragma once

#include <Windows.h>
#include <oaidl.h>
#include <UIAutomationClient.h>
#include <UIAutomationCore.h>
#include <UIAutomationCoreApi.h>
#include <wrl/client.h>

#include <vector>

#include "llm_ime/candidate_window.h"

namespace llm_ime {

class CandidateAccessibleItem;

class CandidateAccessibilityRoot final : public IRawElementProviderSimple,
                                         public IRawElementProviderFragment,
                                         public IRawElementProviderFragmentRoot,
                                         public ISelectionProvider {
 public:
  explicit CandidateAccessibilityRoot(HWND hwnd);
  virtual ~CandidateAccessibilityRoot();

  void SetContent(const CandidateWindowContent& content);
  void SetLayout(const CandidateLayout& layout, UINT dpi, float scroll_offset = 0.0f,
                 float viewport_height = 0.0f);
  void SetSelectionCallback(CandidateWindow::SelectionCallback callback);

  STDMETHOD(QueryInterface)(REFIID riid, void** object) override;
  STDMETHOD_(ULONG, AddRef)() override;
  STDMETHOD_(ULONG, Release)() override;
  STDMETHOD(get_ProviderOptions)(ProviderOptions* options) override;
  STDMETHOD(GetPatternProvider)(PATTERNID pattern, IUnknown** provider) override;
  STDMETHOD(GetPropertyValue)(PROPERTYID property, VARIANT* value) override;
  STDMETHOD(get_HostRawElementProvider)(
      IRawElementProviderSimple** provider) override;

  STDMETHOD(Navigate)(NavigateDirection direction,
                      IRawElementProviderFragment** fragment) override;
  STDMETHOD(GetRuntimeId)(SAFEARRAY** runtime_id) override;
  STDMETHOD(get_BoundingRectangle)(UiaRect* rectangle) override;
  STDMETHOD(GetEmbeddedFragmentRoots)(SAFEARRAY** roots) override;
  STDMETHOD(SetFocus)() override;
  STDMETHOD(get_FragmentRoot)(IRawElementProviderFragmentRoot** root) override;

  STDMETHOD(ElementProviderFromPoint)(double x, double y,
                                      IRawElementProviderFragment** fragment) override;
  STDMETHOD(GetFocus)(IRawElementProviderFragment** fragment) override;

  STDMETHOD(GetSelection)(SAFEARRAY** selection) override;
  STDMETHOD(get_CanSelectMultiple)(BOOL* value) override;
  STDMETHOD(get_IsSelectionRequired)(BOOL* value) override;

 private:
  friend class CandidateAccessibleItem;
  void SelectItem(std::size_t index);
  Microsoft::WRL::ComPtr<IRawElementProviderFragment> ItemAt(std::size_t index) const;

  HWND hwnd_;
  CandidateWindowContent content_;
  CandidateLayout layout_;
  UINT dpi_ = 96;
  float scroll_offset_ = 0.0f;
  float viewport_height_ = 0.0f;
  CandidateWindow::SelectionCallback selection_callback_;
  std::vector<Microsoft::WRL::ComPtr<CandidateAccessibleItem>> items_;
  LONG ref_count_ = 1;
};

}  // namespace llm_ime
