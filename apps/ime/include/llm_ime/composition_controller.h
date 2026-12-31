#pragma once

#include <Windows.h>
#include <msctf.h>
#include <wrl/client.h>

#include <string>

namespace llm_ime {

class CompositionEditSession;

enum class CompositionWriteState { NotWritten, TextWritten, Complete };

struct CompositionOperationResult {
  CompositionWriteState state = CompositionWriteState::NotWritten;
  HRESULT error_hr = S_OK;
};

class CompositionController final {
 public:
  explicit CompositionController(ITfCompositionSink* sink) : sink_(sink) {}

  HRESULT StartOrUpdate(ITfContext* context, TfClientId client_id,
                        const std::wstring& preedit, TfGuidAtom attribute_atom);
  HRESULT Commit(ITfContext* context, TfClientId client_id,
                 const std::wstring& text,
                 CompositionOperationResult* result = nullptr);
  HRESULT CommitPartial(ITfContext* context, TfClientId client_id,
                        const std::wstring& prefix, const std::wstring& remaining,
                        TfGuidAtom attribute_atom,
                        CompositionOperationResult* result = nullptr);
  HRESULT Cancel(TfClientId client_id);
  void Reset();
  HRESULT OnCompositionTerminated(TfEditCookie write_cookie,
                                  ITfComposition* composition);

  bool composing() const { return composition_ != nullptr; }
  bool ending() const { return ending_; }
  ITfComposition* composition() const { return composition_.Get(); }
  ITfContext* context() const { return context_.Get(); }

 private:
  friend class CompositionEditSession;

  enum class EditOperation { StartOrUpdate, Commit, CommitPartial, Cancel, CleanupResidual };

  HRESULT Request(ITfContext* context, TfClientId client_id,
                  EditOperation operation, const std::wstring& text,
                  TfGuidAtom attribute_atom = 0,
                  const std::wstring& remaining = {},
                  CompositionOperationResult* result = nullptr);
  HRESULT PrepareForContext(ITfContext* context, TfClientId client_id);
  HRESULT ClearResidual(ITfContext* context, TfEditCookie write_cookie);
  void ClearResidualState();
  void ResetComposition();

  ITfCompositionSink* sink_;
  Microsoft::WRL::ComPtr<ITfContext> context_;
  Microsoft::WRL::ComPtr<ITfComposition> composition_;
  TfGuidAtom attribute_atom_ = 0;
  bool ending_ = false;
  Microsoft::WRL::ComPtr<ITfContext> residual_context_;
  Microsoft::WRL::ComPtr<ITfComposition> residual_composition_;
  Microsoft::WRL::ComPtr<ITfRange> residual_range_;
  HRESULT residual_error_ = S_OK;
  bool residual_cancelled_ = false;
};

}  // namespace llm_ime
