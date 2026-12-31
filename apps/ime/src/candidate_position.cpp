#include "llm_ime/candidate_position.h"

#include <wrl/client.h>

#include <new>

#include "llm_ime/globals.h"

namespace llm_ime {
namespace {

class CandidateCaretEditSession final : public ITfEditSession {
 public:
  CandidateCaretEditSession(ITfContext* context, ITfComposition* composition,
                            ITfContextView* view)
      : context_(context), composition_(composition), view_(view) {
    ModuleAddRef();
  }
  ~CandidateCaretEditSession() { ModuleRelease(); }

  STDMETHOD(QueryInterface)(REFIID riid, void** object) override {
    if (object == nullptr) return E_POINTER;
    *object = nullptr;
    if (IsEqualIID(riid, IID_IUnknown) || IsEqualIID(riid, IID_ITfEditSession)) {
      *object = static_cast<ITfEditSession*>(this);
      AddRef();
      return S_OK;
    }
    return E_NOINTERFACE;
  }
  STDMETHOD_(ULONG, AddRef)() override {
    return static_cast<ULONG>(InterlockedIncrement(&ref_count_));
  }
  STDMETHOD_(ULONG, Release)() override {
    const LONG count = InterlockedDecrement(&ref_count_);
    if (count == 0) delete this;
    return static_cast<ULONG>(count);
  }

  STDMETHOD(DoEditSession)(TfEditCookie cookie) override {
    Microsoft::WRL::ComPtr<ITfRange> range;
    if (composition_ != nullptr) {
      const HRESULT hr = composition_->GetRange(&range);
      if (FAILED(hr)) return hr;
    } else {
      TF_SELECTION selection = {};
      ULONG fetched = 0;
      const HRESULT hr = context_->GetSelection(cookie, TF_DEFAULT_SELECTION, 1,
                                                &selection, &fetched);
      if (FAILED(hr)) return hr;
      if (fetched != 1 || selection.range == nullptr) return E_FAIL;
      range.Attach(selection.range);
    }
    BOOL clipped = FALSE;
    const HRESULT hr = view_->GetTextExt(cookie, range.Get(), &caret_rect_,
                                         &clipped);
    if (SUCCEEDED(hr)) {
      // The host reports success even when the rectangle does not describe the
      // range: clipped, collapsed, or both. Record that here because the
      // caller cannot tell from the HRESULT alone.
      usable_ = clipped == FALSE && caret_rect_.right > caret_rect_.left &&
                caret_rect_.bottom > caret_rect_.top;
    }
    return hr;
  }

  RECT caret_rect() const { return caret_rect_; }
  bool usable() const { return usable_; }

 private:
  Microsoft::WRL::ComPtr<ITfContext> context_;
  Microsoft::WRL::ComPtr<ITfComposition> composition_;
  Microsoft::WRL::ComPtr<ITfContextView> view_;
  RECT caret_rect_ = {};
  bool usable_ = false;
  LONG ref_count_ = 1;
};

}  // namespace

HRESULT GetCandidateCaretRect(ITfContext* context, ITfComposition* composition,
                              ITfContextView* view, TfClientId client_id,
                              RECT* caret_rect, bool* usable) {
  if (context == nullptr || view == nullptr || caret_rect == nullptr) {
    return E_POINTER;
  }
  if (usable != nullptr) *usable = false;
  auto* session = new (std::nothrow)
      CandidateCaretEditSession(context, composition, view);
  if (session == nullptr) return E_OUTOFMEMORY;
  HRESULT session_hr = E_FAIL;
  const HRESULT hr = context->RequestEditSession(client_id, session,
                                                 TF_ES_READ | TF_ES_SYNC,
                                                 &session_hr);
  if (SUCCEEDED(hr) && SUCCEEDED(session_hr)) {
    *caret_rect = session->caret_rect();
    if (usable != nullptr) *usable = session->usable();
  }
  session->Release();
  return FAILED(hr) ? hr : session_hr;
}

}  // namespace llm_ime
