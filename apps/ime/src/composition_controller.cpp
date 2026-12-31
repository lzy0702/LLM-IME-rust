#include "llm_ime/composition_controller.h"

#include <new>
#include <utility>

#include "llm_ime/globals.h"

namespace llm_ime {
namespace {

using Microsoft::WRL::ComPtr;

void SetCaret(ITfContext* context, TfEditCookie cookie, ITfRange* range) {
  range->Collapse(cookie, TF_ANCHOR_END);
  TF_SELECTION selection = {};
  selection.range = range;
  selection.style.ase = TF_AE_NONE;
  selection.style.fInterimChar = FALSE;
  context->SetSelection(cookie, 1, &selection);
}

void SetDisplayAttribute(ITfContext* context, TfEditCookie cookie,
                         ITfRange* range, TfGuidAtom atom) {
  if (atom == 0) return;
  ComPtr<ITfProperty> property;
  if (FAILED(context->GetProperty(GUID_PROP_ATTRIBUTE, &property))) return;
  VARIANT value = {};
  value.vt = VT_I4;
  value.lVal = static_cast<LONG>(atom);
  property->SetValue(cookie, range, &value);
}

void ClearDisplayAttribute(ITfContext* context, TfEditCookie cookie,
                           ITfRange* range) {
  ComPtr<ITfProperty> property;
  if (SUCCEEDED(context->GetProperty(GUID_PROP_ATTRIBUTE, &property))) {
    property->Clear(cookie, range);
  }
}

HRESULT SetPreedit(ITfContext* context, ITfComposition* composition,
                   TfEditCookie cookie, const std::wstring& text,
                   TfGuidAtom attribute_atom) {
  ComPtr<ITfRange> range;
  HRESULT hr = composition->GetRange(&range);
  if (FAILED(hr)) return hr;
  hr = range->SetText(cookie, 0, text.c_str(), static_cast<LONG>(text.size()));
  if (FAILED(hr)) return hr;
  SetDisplayAttribute(context, cookie, range.Get(), attribute_atom);
  SetCaret(context, cookie, range.Get());
  return S_OK;
}

}  // namespace

class CompositionEditSession final : public ITfEditSession {
 public:
  CompositionEditSession(CompositionController& controller, ITfContext* context,
                         CompositionController::EditOperation operation,
                         std::wstring text, TfGuidAtom attribute_atom,
                         std::wstring remaining)
      : controller_(controller),
        context_(context),
        operation_(operation),
        text_(std::move(text)),
        remaining_(std::move(remaining)),
        attribute_atom_(attribute_atom) {
    ModuleAddRef();
  }

  ~CompositionEditSession() { ModuleRelease(); }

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
    try {
      const HRESULT residual_hr = controller_.ClearResidual(context_.Get(), cookie);
      if (FAILED(residual_hr)) return residual_hr;
      switch (operation_) {
        case CompositionController::EditOperation::StartOrUpdate:
          return StartOrUpdate(cookie);
        case CompositionController::EditOperation::Commit:
          return Commit(cookie);
        case CompositionController::EditOperation::CommitPartial: {
          const HRESULT prefix_hr = Commit(cookie);
          if (FAILED(prefix_hr)) return prefix_hr;
          const HRESULT prefix_error = result_.error_hr;
          text_ = std::move(remaining_);
          const HRESULT start_hr = StartOrUpdate(cookie);
          if (FAILED(start_hr)) {
            result_.state = CompositionWriteState::TextWritten;
            result_.error_hr = FAILED(prefix_error) ? prefix_error : start_hr;
            return S_FALSE;
          }
          result_.state = CompositionWriteState::Complete;
          result_.error_hr = prefix_error;
          return prefix_hr == S_FALSE ? S_FALSE : start_hr;
        }
        case CompositionController::EditOperation::Cancel:
          return Cancel(cookie);
        case CompositionController::EditOperation::CleanupResidual:
          return S_OK;
      }
      return E_UNEXPECTED;
    } catch (const std::bad_alloc&) {
      return E_OUTOFMEMORY;
    } catch (...) {
      return E_FAIL;
    }
  }

  CompositionOperationResult result() const { return result_; }

 private:
  HRESULT StartOrUpdate(TfEditCookie cookie) {
    if (controller_.composition_ == nullptr) {
      ComPtr<ITfInsertAtSelection> insert;
      HRESULT hr = context_->QueryInterface(IID_PPV_ARGS(&insert));
      if (FAILED(hr)) return hr;
      ComPtr<ITfRange> range;
      hr = insert->InsertTextAtSelection(cookie, TF_IAS_QUERYONLY, nullptr, 0,
                                         &range);
      if (FAILED(hr)) return hr;
      ComPtr<ITfContextComposition> context_composition;
      hr = context_->QueryInterface(IID_PPV_ARGS(&context_composition));
      if (FAILED(hr)) return hr;
      hr = context_composition->StartComposition(
          cookie, range.Get(), controller_.sink_, &controller_.composition_);
      if (FAILED(hr)) return hr;
      if (controller_.composition_ == nullptr) return E_FAIL;
      controller_.context_ = context_;
      controller_.attribute_atom_ = attribute_atom_;
    }

    return SetPreedit(context_.Get(), controller_.composition_.Get(), cookie,
                      text_, attribute_atom_);
  }

  HRESULT Commit(TfEditCookie cookie) {
    if (controller_.composition_ == nullptr) {
      ComPtr<ITfInsertAtSelection> insert;
      HRESULT hr = context_->QueryInterface(IID_PPV_ARGS(&insert));
      if (FAILED(hr)) return hr;
      ComPtr<ITfRange> range;
      hr = insert->InsertTextAtSelection(cookie, 0, text_.c_str(),
                                         static_cast<LONG>(text_.size()), &range);
      if (FAILED(hr)) return hr;
      if (range != nullptr) SetCaret(context_.Get(), cookie, range.Get());
      result_.state = CompositionWriteState::Complete;
      return S_OK;
    }

    ComPtr<ITfRange> range;
    HRESULT hr = controller_.composition_->GetRange(&range);
    if (FAILED(hr)) return hr;
    ClearDisplayAttribute(context_.Get(), cookie, range.Get());
    hr = range->SetText(cookie, 0, text_.c_str(), static_cast<LONG>(text_.size()));
    if (FAILED(hr)) return hr;
    SetCaret(context_.Get(), cookie, range.Get());
    controller_.ending_ = true;
    hr = controller_.composition_->EndComposition(cookie);
    controller_.ending_ = false;
    controller_.ResetComposition();
    if (FAILED(hr)) {
      result_.state = CompositionWriteState::TextWritten;
      result_.error_hr = hr;
      return S_FALSE;
    }
    result_.state = CompositionWriteState::Complete;
    return hr;
  }

  HRESULT Cancel(TfEditCookie cookie) {
    if (controller_.composition_ == nullptr) {
      controller_.ResetComposition();
      return S_OK;
    }
    ComPtr<ITfRange> range;
    HRESULT hr = controller_.composition_->GetRange(&range);
    if (FAILED(hr)) return hr;
    ClearDisplayAttribute(context_.Get(), cookie, range.Get());
    hr = range->SetText(cookie, 0, L"", 0);
    if (FAILED(hr)) return hr;
    controller_.ending_ = true;
    hr = controller_.composition_->EndComposition(cookie);
    controller_.ending_ = false;
    controller_.ResetComposition();
    return hr;
  }

  CompositionController& controller_;
  ComPtr<ITfContext> context_;
  CompositionController::EditOperation operation_;
  std::wstring text_;
  std::wstring remaining_;
  TfGuidAtom attribute_atom_;
  CompositionOperationResult result_;
  LONG ref_count_ = 1;
};

HRESULT CompositionController::StartOrUpdate(ITfContext* context,
                                             TfClientId client_id,
                                             const std::wstring& preedit,
                                             TfGuidAtom attribute_atom) {
  if (context == nullptr || preedit.empty()) return E_INVALIDARG;
  const HRESULT context_hr = PrepareForContext(context, client_id);
  if (FAILED(context_hr)) return context_hr;
  return Request(context, client_id, EditOperation::StartOrUpdate, preedit,
                 attribute_atom);
}

HRESULT CompositionController::Commit(ITfContext* context, TfClientId client_id,
                                      const std::wstring& text,
                                      CompositionOperationResult* result) {
  if (result != nullptr) *result = {};
  if (context == nullptr || text.empty()) return E_INVALIDARG;
  const HRESULT context_hr = PrepareForContext(context, client_id);
  if (FAILED(context_hr)) return context_hr;
  return Request(context, client_id, EditOperation::Commit, text, 0, {}, result);
}

HRESULT CompositionController::CommitPartial(
    ITfContext* context, TfClientId client_id, const std::wstring& prefix,
    const std::wstring& remaining, TfGuidAtom attribute_atom,
    CompositionOperationResult* result) {
  if (result != nullptr) *result = {};
  if (context == nullptr || prefix.empty() || remaining.empty()) return E_INVALIDARG;
  const HRESULT context_hr = PrepareForContext(context, client_id);
  if (FAILED(context_hr)) return context_hr;
  return Request(context, client_id, EditOperation::CommitPartial, prefix,
                 attribute_atom, remaining, result);
}

HRESULT CompositionController::Cancel(TfClientId client_id) {
  if (residual_context_ != nullptr) {
    residual_cancelled_ = true;
    const HRESULT cleanup_hr = Request(residual_context_.Get(), client_id,
                                       EditOperation::CleanupResidual, {});
    if (FAILED(cleanup_hr)) {
      if (cleanup_hr != TF_E_DISCONNECTED && cleanup_hr != TF_E_NOOBJECT) {
        return cleanup_hr;
      }
      ClearResidualState();
    }
  }
  if (context_ == nullptr) {
    ResetComposition();
    return S_OK;
  }
  return Request(context_.Get(), client_id, EditOperation::Cancel, {});
}

HRESULT CompositionController::PrepareForContext(ITfContext* context,
                                                 TfClientId client_id) {
  if (residual_context_ != nullptr) {
    if (residual_context_.Get() == context) return S_OK;
    if (residual_cancelled_) {
      ClearResidualState();
    } else {
      const HRESULT cleanup_hr = Request(residual_context_.Get(), client_id,
                                         EditOperation::CleanupResidual, {});
      if (FAILED(cleanup_hr)) {
        if (cleanup_hr != TF_E_DISCONNECTED && cleanup_hr != TF_E_NOOBJECT) {
          return cleanup_hr;
        }
        ClearResidualState();
      }
    }
  }
  if (composition_ == nullptr || context_.Get() == context) return S_OK;
  const HRESULT cancel_hr = Cancel(client_id);
  if (SUCCEEDED(cancel_hr)) return S_OK;
  if (cancel_hr != TF_E_NOLOCK && cancel_hr != TF_E_DISCONNECTED &&
      cancel_hr != TF_E_INVALIDVIEW && cancel_hr != TF_E_NOOBJECT &&
      cancel_hr != TF_E_NOLAYOUT) {
    return cancel_hr;
  }
  ResetComposition();
  return S_OK;
}

HRESULT CompositionController::Request(ITfContext* context,
                                       TfClientId client_id,
                                       EditOperation operation,
                                       const std::wstring& text,
                                       TfGuidAtom attribute_atom,
                                       const std::wstring& remaining,
                                       CompositionOperationResult* result) {
  if (result != nullptr) *result = {};
  auto* session = new (std::nothrow) CompositionEditSession(
      *this, context, operation, text, attribute_atom, remaining);
  if (session == nullptr) return E_OUTOFMEMORY;
  HRESULT session_hr = E_FAIL;
  const HRESULT hr = context->RequestEditSession(
      client_id, session, TF_ES_READWRITE | TF_ES_SYNC, &session_hr);
  if (result != nullptr) *result = session->result();
  session->Release();
  if (FAILED(hr)) return hr;
  return session_hr;
}

void CompositionController::ResetComposition() {
  composition_.Reset();
  context_.Reset();
  attribute_atom_ = 0;
  ending_ = false;
}

void CompositionController::ClearResidualState() {
  residual_context_.Reset();
  residual_composition_.Reset();
  residual_range_.Reset();
  residual_error_ = S_OK;
  residual_cancelled_ = false;
}

void CompositionController::Reset() {
  ResetComposition();
  ClearResidualState();
}

HRESULT CompositionController::ClearResidual(ITfContext* context,
                                             TfEditCookie write_cookie) {
  if (residual_context_ == nullptr) return S_OK;
  if (residual_context_.Get() != context) return E_UNEXPECTED;
  for (int attempt = 0; attempt < 2; ++attempt) {
    ComPtr<ITfRange> range = residual_range_;
    HRESULT hr = S_OK;
    if (range == nullptr) {
      if (residual_composition_ == nullptr) return E_UNEXPECTED;
      hr = residual_composition_->GetRange(&range);
      if (FAILED(hr)) {
        if (SUCCEEDED(residual_error_)) residual_error_ = hr;
        return hr;
      }
      residual_range_ = range;
    }
    ClearDisplayAttribute(context, write_cookie, range.Get());
    hr = range->SetText(write_cookie, 0, L"", 0);
    if (SUCCEEDED(hr)) {
      ClearResidualState();
      return S_OK;
    }
    if (SUCCEEDED(residual_error_)) residual_error_ = hr;
    if (hr == TF_E_NOOBJECT || hr == TF_E_INVALIDVIEW) {
      residual_range_.Reset();
      if (attempt == 0) continue;
    }
    return hr;
  }
  return E_UNEXPECTED;
}

HRESULT CompositionController::OnCompositionTerminated(TfEditCookie write_cookie,
                                                       ITfComposition* composition) {
  if (ending_ || (composition != nullptr && composition != composition_.Get())) {
    return S_OK;
  }
  if (composition == nullptr || context_ == nullptr) {
    ResetComposition();
    return S_OK;
  }
  residual_context_ = context_;
  residual_composition_ = composition;
  residual_range_.Reset();
  residual_error_ = S_OK;
  residual_cancelled_ = false;
  ResetComposition();
  return ClearResidual(residual_context_.Get(), write_cookie);
}

}  // namespace llm_ime
