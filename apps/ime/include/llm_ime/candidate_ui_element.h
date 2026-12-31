#pragma once

#include <Windows.h>
#include <ctffunc.h>
#include <msctf.h>
#include <wrl/client.h>

#include <functional>

#include "llm_ime/candidate_window.h"
#include "llm_ime/globals.h"

namespace llm_ime {

struct CandidateUIElementCallbacks {
  std::function<void(std::size_t)> select;
  std::function<void(std::size_t)> highlight;
  std::function<void(std::size_t)> set_page_start;
  std::function<void()> finalize_raw;
  std::function<void()> abort;
  std::function<ITfDocumentMgr*()> document_mgr;
};

class CandidateUIElement final : public ITfCandidateListUIElementBehavior,
                                 public ITfIntegratableCandidateListUIElement {
 public:
  explicit CandidateUIElement(CandidateUIElementCallbacks callbacks);
  ~CandidateUIElement();

  CandidateUIElement(const CandidateUIElement&) = delete;
  CandidateUIElement& operator=(const CandidateUIElement&) = delete;

  void SetContent(const CandidateWindowContent& content);
  void SetShown(bool shown) { shown_ = shown; }

  STDMETHOD(QueryInterface)(REFIID riid, void** object) override;
  STDMETHOD_(ULONG, AddRef)() override;
  STDMETHOD_(ULONG, Release)() override;

  STDMETHOD(GetDescription)(BSTR* description) override;
  STDMETHOD(GetGUID)(GUID* guid) override;
  STDMETHOD(Show)(BOOL show) override;
  STDMETHOD(IsShown)(BOOL* shown) override;

  STDMETHOD(GetUpdatedFlags)(DWORD* flags) override;
  STDMETHOD(GetDocumentMgr)(ITfDocumentMgr** document_mgr) override;
  STDMETHOD(GetCount)(UINT* count) override;
  STDMETHOD(GetSelection)(UINT* index) override;
  STDMETHOD(GetString)(UINT index, BSTR* text) override;
  STDMETHOD(GetPageIndex)(UINT* indices, UINT size, UINT* page_count) override;
  STDMETHOD(SetPageIndex)(UINT* indices, UINT page_count) override;
  STDMETHOD(GetCurrentPage)(UINT* page) override;

  STDMETHOD(SetSelection)(UINT index) override;
  STDMETHOD(Finalize)() override;
  STDMETHOD(Abort)() override;

  STDMETHOD(SetIntegrationStyle)(GUID style) override;
  STDMETHOD(GetSelectionStyle)(
      TfIntegratableCandidateListSelectionStyle* style) override;
  STDMETHOD(OnKeyDown)(WPARAM wparam, LPARAM lparam, BOOL* eaten) override;
  STDMETHOD(ShowCandidateNumbers)(BOOL* show) override;
  STDMETHOD(FinalizeExactCompositionString)() override;

 private:
  CandidateUIElementCallbacks callbacks_;
  CandidateWindowContent content_;
  GUID integration_style_ = GUID_NULL;
  bool shown_ = true;
  LONG ref_count_ = 1;
};

}  // namespace llm_ime
