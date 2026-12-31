#include <Windows.h>
#include <msctf.h>
#include <wrl/client.h>

#include <array>
#include <chrono>
#include <cstdint>
#include <exception>
#include <fstream>
#include <iostream>
#include <cstdio>
#include <cstring>
#include <iterator>
#include <string>
#include <thread>
#include <vector>

#include "llm_ime/diagnostics.h"
#include "llm_ime/protocol.h"
#include "llm_ime/runtime_paths.h"
#include "llm_ime/text_service.h"
#include "mock_tsf.h"

namespace llm_ime {

class TextServiceTestPeer final {
 public:
  static void Attach(TextService& service, ITfThreadMgr* thread_mgr) {
    service.thread_mgr_ = thread_mgr;
    service.client_id_ = 1;
  }
  static InputStateMachine& Input(TextService& service) { return service.input_; }
  static bool Composing(const TextService& service) { return service.input_.composing(); }
  static const std::string& RawKeys(const TextService& service) {
    return service.input_.raw_keys();
  }
  static void Select(TextService& service, std::size_t index) {
    service.SelectCandidate(index);
  }
  static HRESULT SelectResult(TextService& service, std::size_t index) {
    Microsoft::WRL::ComPtr<ITfContext> context;
    const HRESULT context_hr = service.GetCurrentInputContext(&context);
    if (FAILED(context_hr)) return context_hr;
    if (context == nullptr) return E_UNEXPECTED;
    const KeyDecision decision = service.input_.PreviewCandidate(index);
    return decision.eaten() ? service.ProcessDecision(context.Get(), decision) : S_OK;
  }
  static void FinalizeRaw(TextService& service) { service.FinalizeRawInput(); }
  // The fixtures skip ActivateEx, so backend_ is only attached here: an
  // unstarted worker keeps the wait/defer path in HandleKeyDown active
  // without spawning a pipe thread.
  static void AttachBackend(TextService& service) {
    service.backend_ = std::make_unique<BackendWorker>(
        L"\\\\.\\pipe\\llm_ime_text_service_tests_no_backend",
        [](BackendResult&&) {}, true);
  }
  static void DeliverCandidates(TextService& service,
                                const std::vector<Candidate>& candidates) {
    QueueCandidates(service, candidates);
    service.HandleBackendResults();
  }
  // Queues the batch without draining it: the next HandleKeyDown wait applies
  // it from inside WaitForCandidateRefresh, exactly like a result arriving
  // during the wait window.
  static void QueueCandidates(TextService& service,
                              const std::vector<Candidate>& candidates) {
    BackendResult result;
    result.operation = BackendOperation::Candidates;
    result.session_id = service.session_id_;
    result.generation = service.input_.generation();
    result.keys = service.input_.raw_keys();
    result.candidates = candidates;
    service.EnqueueBackendResult(std::move(result));
  }
  static void DeliverSettings(TextService& service) {
    BackendResult result;
    result.operation = BackendOperation::Settings;
    result.session_id = service.session_id_;
    service.EnqueueBackendResult(std::move(result));
    service.HandleBackendResults();
  }
};

}  // namespace llm_ime

namespace {

using llm_ime::Candidate;
using llm_ime::TextService;
using llm_ime::TextServiceTestPeer;
using llm_ime_test::Document;
using llm_ime_test::MockContext;
using llm_ime_test::MockDocumentMgr;
using llm_ime_test::MockRange;
using llm_ime_test::MockThreadMgr;
using llm_ime_test::Require;
using Microsoft::WRL::ComPtr;

struct ServiceFixture {
  ComPtr<MockThreadMgr> thread_mgr;
  Document old_document;
  Document current_document;
  ComPtr<MockContext> old_context;
  ComPtr<MockContext> current_context;
  ComPtr<MockDocumentMgr> old_document_mgr;
  ComPtr<MockDocumentMgr> current_document_mgr;
  TextService service;

  ServiceFixture() : service(L"\\\\.\\pipe\\llm_ime_text_service_tests_no_start") {
    thread_mgr.Attach(new MockThreadMgr());
    old_context.Attach(new MockContext(old_document));
    current_context.Attach(new MockContext(current_document));
    old_document_mgr.Attach(new MockDocumentMgr(old_context.Get()));
    current_document_mgr.Attach(new MockDocumentMgr(current_context.Get()));
    old_document.document_mgr = old_document_mgr;
    current_document.document_mgr = current_document_mgr;
    thread_mgr->SetFocus(old_document_mgr.Get());
    TextServiceTestPeer::Attach(service, thread_mgr.Get());
  }

  void Key(ITfContext* context, WPARAM key) {
    BOOL eaten = FALSE;
    Require(SUCCEEDED(service.OnKeyDown(context, key, 0, &eaten)) && eaten,
            "TextService key event was not handled");
  }

  void StartOld(const wchar_t* keys) {
    for (const wchar_t* key = keys; *key != L'\0'; ++key) {
      Key(old_context.Get(), *key == L'n' ? 'N' : 'I');
    }
  }

  void Focus(ITfDocumentMgr* document_mgr) {
    Require(SUCCEEDED(thread_mgr->SetFocus(document_mgr)),
            "Mock thread focus change failed");
  }

  void Candidates(std::vector<Candidate> candidates) {
    auto& input = TextServiceTestPeer::Input(service);
    Require(input.ApplyCandidates(input.generation(), input.raw_keys(), candidates),
            "TextService test candidates were rejected");
  }

  bool Composing() const { return TextServiceTestPeer::Composing(service); }
  const std::string& RawKeys() const { return TextServiceTestPeer::RawKeys(service); }
};

std::string ReadDiagnostics() {
  const auto path = llm_ime::GetDiagnosticsDirectory() / llm_ime::kDiagnosticLogFileName;
  std::ifstream input(path, std::ios::binary);
  Require(static_cast<bool>(input), "Could not read TextService diagnostics");
  return std::string(std::istreambuf_iterator<char>(input),
                     std::istreambuf_iterator<char>());
}

void TestUnexpectedTerminationThenContinue() {
  ServiceFixture fixture;
  fixture.StartOld(L"n");
  Require(SUCCEEDED(fixture.old_document.last_composition->EndComposition(42)),
          "External composition termination failed");
  Require(fixture.Composing(), "Unexpected termination discarded logical input");
  fixture.Key(fixture.old_context.Get(), 'I');
  Require(fixture.old_document.text == L"ni",
          "Continuing after external termination duplicated residual preedit");
}

void TestUnexpectedTerminationThenMouseCommit() {
  ServiceFixture fixture;
  fixture.StartOld(L"ni");
  fixture.Candidates({{L"\u4f60", 2}});
  Require(SUCCEEDED(fixture.old_document.last_composition->EndComposition(42)),
          "External composition termination before mouse commit failed");
  TextServiceTestPeer::Select(fixture.service, 0);
  Require(fixture.old_document.text == L"\u4f60",
          "Mouse commit appended the candidate to residual preedit");
  Require(!fixture.Composing(), "Mouse commit did not finish logical input");
}

enum class ResidualFailure { GetRange, SetText };

void InjectResidualFailure(Document& document, ResidualFailure failure) {
  if (failure == ResidualFailure::GetRange) {
    document.get_range_hr = TF_E_NOLOCK;
  } else {
    document.set_text_hr = TF_E_NOLOCK;
  }
}

void ClearResidualFailure(Document& document) {
  document.get_range_hr = S_OK;
  document.set_text_hr = S_OK;
}

void ExerciseResidualFailureThenContinue(ResidualFailure failure) {
  ServiceFixture fixture;
  fixture.StartOld(L"n");
  InjectResidualFailure(fixture.old_document, failure);
  Require(SUCCEEDED(fixture.old_document.last_composition->EndComposition(42)),
          "Residual failure injection termination failed");
  ClearResidualFailure(fixture.old_document);
  fixture.Key(fixture.old_context.Get(), 'I');
  Require(fixture.old_document.text == L"ni" && fixture.RawKeys() == "ni",
          "Residual retry before continuing input was incorrect");
  Require(ReadDiagnostics().find("residualHr=0x80040201") != std::string::npos,
          "Original residual cleanup HRESULT was not recorded");
}

void ExerciseResidualFailureThenSelect(ResidualFailure failure) {
  ServiceFixture fixture;
  fixture.StartOld(L"ni");
  fixture.Candidates({{L"\u4f60", 2}});
  InjectResidualFailure(fixture.old_document, failure);
  Require(SUCCEEDED(fixture.old_document.last_composition->EndComposition(42)),
          "Residual failure injection before selection failed");
  ClearResidualFailure(fixture.old_document);
  TextServiceTestPeer::Select(fixture.service, 0);
  Require(fixture.old_document.text == L"\u4f60" && !fixture.Composing(),
          "Residual retry before immediate selection was incorrect");
}

void TestResidualGetRangeFailureThenContinue() {
  ExerciseResidualFailureThenContinue(ResidualFailure::GetRange);
}

void TestResidualGetRangeFailureThenSelect() {
  ExerciseResidualFailureThenSelect(ResidualFailure::GetRange);
}

void TestResidualSetTextFailureThenContinue() {
  ExerciseResidualFailureThenContinue(ResidualFailure::SetText);
}

void TestResidualSetTextFailureThenSelect() {
  ExerciseResidualFailureThenSelect(ResidualFailure::SetText);
}

void TestResidualRetryFailurePreservesInputAndBlocksWrites() {
  ServiceFixture fixture;
  fixture.StartOld(L"n");
  fixture.old_document.set_text_hr = TF_E_NOLOCK;
  Require(SUCCEEDED(fixture.old_document.last_composition->EndComposition(42)),
          "Persistent residual failure injection termination failed");
  BOOL eaten = FALSE;
  Require(fixture.service.OnKeyDown(fixture.old_context.Get(), 'I', 0, &eaten) ==
              TF_E_NOLOCK &&
              eaten && fixture.old_document.text == L"n" && fixture.RawKeys() == "ni",
          "Failed residual retry modified the document or discarded raw keys");
  ClearResidualFailure(fixture.old_document);
  fixture.Candidates({{L"\u4f60", 2}});
  TextServiceTestPeer::Select(fixture.service, 0);
  Require(fixture.old_document.text == L"\u4f60",
          "Successful residual retry still duplicated old preedit");
}

void TestDisconnectedResidualDoesNotBlockNewContext() {
  ServiceFixture fixture;
  fixture.StartOld(L"n");
  fixture.old_document.get_range_hr = TF_E_NOLOCK;
  Require(SUCCEEDED(fixture.old_document.last_composition->EndComposition(42)),
          "Disconnected residual injection termination failed");
  fixture.old_document.edit_hr = TF_E_DISCONNECTED;
  fixture.Focus(fixture.current_document_mgr.Get());
  fixture.Key(fixture.current_context.Get(), 'I');
  Require(fixture.current_document.text == L"ni" && fixture.RawKeys() == "ni",
          "Disconnected old residual blocked composition in the new document");
}

void ExerciseResidualInvalidRangeReacquiresReplacement(HRESULT error) {
  ServiceFixture fixture;
  fixture.StartOld(L"n");
  ComPtr<ITfRange> original_range;
  Require(SUCCEEDED(fixture.old_document.last_composition->GetRange(&original_range)),
          "Could not capture original residual range");
  static_cast<MockRange*>(original_range.Get())->range_set_text_hr = error;
  Require(SUCCEEDED(fixture.old_document.last_composition->EndComposition(42)),
          "Invalid-range residual injection termination failed");
  fixture.old_document.return_replacement_range = true;
  BOOL eaten = FALSE;
  Require(SUCCEEDED(fixture.service.OnKeyDown(fixture.old_context.Get(), 'I', 0, &eaten)) &&
              eaten && fixture.old_document.text == L"ni" && fixture.RawKeys() == "ni",
          "Invalid residual range was not replaced with the new valid range");
}

void TestResidualInvalidRangeReacquiresReplacement() {
  ExerciseResidualInvalidRangeReacquiresReplacement(TF_E_NOOBJECT);
}

void TestResidualInvalidViewReacquiresReplacement() {
  ExerciseResidualInvalidRangeReacquiresReplacement(TF_E_INVALIDVIEW);
}

void TestComposingResidualNoLockStillBlocksNewContext() {
  ServiceFixture fixture;
  fixture.StartOld(L"n");
  fixture.old_document.set_text_hr = TF_E_NOLOCK;
  Require(SUCCEEDED(fixture.old_document.last_composition->EndComposition(42)),
          "Composing residual injection termination failed");
  fixture.Focus(fixture.current_document_mgr.Get());
  BOOL eaten = FALSE;
  Require(fixture.service.OnKeyDown(fixture.current_context.Get(), 'I', 0, &eaten) ==
              TF_E_NOLOCK &&
              fixture.current_document.text.empty() && fixture.RawKeys() == "ni",
          "Composing residual NOLOCK protection was incorrectly bypassed");
}

void TestCancelledResidualDoesNotBlockNewDocument() {
  ServiceFixture fixture;
  fixture.StartOld(L"n");
  fixture.old_document.set_text_hr = TF_E_NOLOCK;
  Require(SUCCEEDED(fixture.old_document.last_composition->EndComposition(42)),
          "Cancelled residual injection termination failed");
  fixture.Focus(fixture.current_document_mgr.Get());
  Require(fixture.service.OnSetFocus(fixture.current_document_mgr.Get(),
                                     fixture.old_document_mgr.Get()) == TF_E_NOLOCK,
          "Best-effort residual cancellation did not report the original lock failure");
  Require(!fixture.Composing(), "Real document switch preserved logical input unexpectedly");
  BOOL eaten = FALSE;
  Require(SUCCEEDED(fixture.service.OnKeyDown(fixture.current_context.Get(), 'N', 0, &eaten)) &&
              eaten && fixture.current_document.text == L"n" && fixture.RawKeys() == "n" &&
              fixture.old_document.text == L"n",
          "Cancelled residual blocked or contaminated the new document");
}

void TestCancelledResidualSameContextRetriesCleanup() {
  ServiceFixture fixture;
  fixture.StartOld(L"n");
  fixture.old_document.set_text_hr = TF_E_NOLOCK;
  Require(SUCCEEDED(fixture.old_document.last_composition->EndComposition(42)),
          "Cancelled same-context residual injection termination failed");
  Require(fixture.service.OnKillThreadFocus() == TF_E_NOLOCK,
          "Thread focus cancellation did not report residual lock failure");
  Require(!fixture.Composing(), "Thread focus loss retained cancelled logical input");
  fixture.old_document.set_text_hr = S_OK;
  fixture.Key(fixture.old_context.Get(), 'N');
  Require(fixture.old_document.text == L"n" && fixture.RawKeys() == "n",
          "Cancelled residual same-context return did not clean before new input");
}

void TestPartialPrefixFailureRestoresInputForRetry() {
  ServiceFixture fixture;
  fixture.StartOld(L"ni");
  fixture.Candidates({{L"\u4f60", 1}});
  fixture.old_document.get_range_hr = TF_E_NOLOCK;
  Require(TextServiceTestPeer::SelectResult(fixture.service, 0) == TF_E_NOLOCK,
          "Injected prefix GetRange failure was not returned");
  Require(fixture.old_document.text == L"ni" && fixture.RawKeys() == "ni",
          "Prefix-before-write failure consumed the prefix from logical input");
  fixture.old_document.get_range_hr = S_OK;
  Require(TextServiceTestPeer::SelectResult(fixture.service, 0) == S_OK,
          "Retry after prefix-before-write failure failed");
  Require(fixture.old_document.text == L"\u4f60i" && fixture.RawKeys() == "i",
          "Retry after prefix-before-write failure lost or duplicated text");
}

void TestPartialRemainingFailureKeepsRemainingWithoutDuplicate() {
  ServiceFixture fixture;
  fixture.StartOld(L"ni");
  fixture.Candidates({{L"\u4f60", 1}});
  fixture.old_document.start_composition_hr = TF_E_NOLOCK;
  Require(TextServiceTestPeer::SelectResult(fixture.service, 0) == S_OK,
          "Prefix-written remaining rebuild failure was reported as unwritten");
  Require(fixture.old_document.text == L"\u4f60" && fixture.RawKeys() == "i" &&
              fixture.Composing(),
          "Remaining rebuild failure lost prefix or remaining input");
  Require(ReadDiagnostics().find("partialHr=0x80040201") != std::string::npos,
          "Remaining rebuild failure lost its original HRESULT");
  fixture.old_document.start_composition_hr = S_OK;
  fixture.Candidates({{L"\u7231", 1}});
  Require(TextServiceTestPeer::SelectResult(fixture.service, 0) == S_OK,
          "Remaining candidate commit after rebuild failure failed");
  Require(fixture.old_document.text == L"\u4f60\u7231" && !fixture.Composing(),
          "Remaining candidate retry duplicated the committed prefix");
}

void TestEndFailurePreservesOriginalHresult() {
  ServiceFixture fixture;
  fixture.StartOld(L"ni");
  fixture.Candidates({{L"\u4f60", 2}});
  fixture.old_document.end_hr = TF_E_NOLOCK;
  Require(TextServiceTestPeer::SelectResult(fixture.service, 0) == S_OK,
          "Text-written EndComposition failure was not treated as committed");
  Require(ReadDiagnostics().find("endHr=0x80040201") != std::string::npos,
          "EndComposition diagnostic lost the original HRESULT");
}

void TestLateTerminationDoesNotClearCurrentDocument() {
  ServiceFixture fixture;
  fixture.StartOld(L"n");
  ComPtr<ITfComposition> old_composition = fixture.old_document.last_composition;
  fixture.Focus(fixture.current_document_mgr.Get());
  fixture.Key(fixture.current_context.Get(), 'I');
  Require(fixture.current_document.text == L"ni",
          "Current composition was not started before late termination");
  Require(SUCCEEDED(fixture.service.OnCompositionTerminated(42, old_composition.Get())),
          "Late composition termination event failed");
  Require(fixture.current_document.text == L"ni" && fixture.Composing(),
          "Late old termination cleared the current document or input");
}

void TestEndFailureDoesNotDuplicateOnRetry() {
  ServiceFixture fixture;
  fixture.StartOld(L"ni");
  fixture.Candidates({{L"\u4f60", 2}});
  fixture.old_document.end_hr = E_FAIL;
  TextServiceTestPeer::Select(fixture.service, 0);
  Require(fixture.old_document.text == L"\u4f60",
          "Commit text was not written before injected EndComposition failure");
  fixture.old_document.end_hr = S_OK;
  TextServiceTestPeer::Select(fixture.service, 0);
  Require(fixture.old_document.text == L"\u4f60" && !fixture.Composing(),
          "Retry after EndComposition failure duplicated committed text");
}

void TestMouseCommitUsesCurrentContext() {
  ServiceFixture fixture;
  fixture.StartOld(L"ni");
  fixture.Candidates({{L"\u4f60", 2}});
  fixture.Focus(fixture.current_document_mgr.Get());
  TextServiceTestPeer::Select(fixture.service, 0);
  Require(fixture.old_document.text.empty() && fixture.current_document.text == L"\u4f60",
          "Mouse candidate commit did not exclusively target the current document");
}

void TestUiLessCommitUsesCurrentContext() {
  ServiceFixture fixture;
  fixture.StartOld(L"ni");
  fixture.Focus(fixture.current_document_mgr.Get());
  TextServiceTestPeer::FinalizeRaw(fixture.service);
  Require(fixture.old_document.text.empty() && fixture.current_document.text == L"ni",
          "UIless raw commit did not exclusively target the current document");
}

void TestPartialAndFullCommitUseCurrentContext() {
  ServiceFixture fixture;
  fixture.StartOld(L"ni");
  fixture.Candidates({{L"\u4f60", 1}});
  fixture.Focus(fixture.current_document_mgr.Get());
  TextServiceTestPeer::Select(fixture.service, 0);
  Require(fixture.old_document.text.empty() && fixture.current_document.text == L"\u4f60i",
          "Partial commit did not preserve prefix and remaining input in the current document");
  fixture.Candidates({{L"\u7231", 1}});
  TextServiceTestPeer::Select(fixture.service, 0);
  Require(fixture.current_document.text == L"\u4f60\u7231" && !fixture.Composing(),
          "Full commit after a partial context switch was incorrect");
}

void TestNoCurrentTargetDoesNotCommit() {
  ServiceFixture fixture;
  fixture.StartOld(L"ni");
  fixture.Candidates({{L"\u4f60", 2}});
  fixture.Focus(nullptr);
  TextServiceTestPeer::Select(fixture.service, 0);
  TextServiceTestPeer::FinalizeRaw(fixture.service);
  Require(fixture.old_document.text == L"ni" && fixture.current_document.text.empty() &&
              fixture.Composing(),
          "A commit without a current target changed a document or discarded input");
}

void TestDocumentAndThreadFocusLossCancelInput() {
  ServiceFixture fixture;
  fixture.StartOld(L"n");
  Require(SUCCEEDED(fixture.service.OnSetFocus(fixture.current_document_mgr.Get(),
                                               fixture.old_document_mgr.Get())),
          "Document focus change event failed");
  Require(!fixture.Composing() && fixture.old_document.text.empty(),
          "Real document focus loss did not cancel input");

  fixture.Focus(fixture.old_document_mgr.Get());
  fixture.Key(fixture.old_context.Get(), 'N');
  Require(SUCCEEDED(fixture.service.OnKillThreadFocus()),
          "Thread focus loss event failed");
  Require(!fixture.Composing() && fixture.old_document.text.empty(),
          "Thread focus loss did not cancel input");
}

void TestCandidateArrivalBetweenTestAndKeyDownSpace() {
  ServiceFixture fixture;
  fixture.StartOld(L"ni");
  BOOL eaten = FALSE;
  Require(SUCCEEDED(fixture.service.OnTestKeyDown(fixture.old_context.Get(), VK_SPACE,
                                                  0, &eaten)) &&
              eaten,
          "Space test-key-down did not consume the loading key");
  fixture.Candidates({{L"你", 2}});
  Require(SUCCEEDED(fixture.service.OnKeyDown(fixture.old_context.Get(), VK_SPACE,
                                              0, &eaten)) &&
              eaten,
          "Space key-down after candidate arrival was not handled");
  Require(fixture.old_document.text == L"你" && !fixture.Composing(),
          ("Candidate arriving between test-key-down and key-down committed raw "
           "pinyin: \"" +
           llm_ime::Utf8FromWide(fixture.old_document.text) + "\"")
              .c_str());
}

void TestCandidateArrivalBetweenTestAndKeyDownDigit() {
  ServiceFixture fixture;
  fixture.StartOld(L"ni");
  BOOL eaten = FALSE;
  Require(SUCCEEDED(fixture.service.OnTestKeyDown(fixture.old_context.Get(), '1',
                                                  0, &eaten)) &&
              eaten,
          "Digit test-key-down did not consume the loading key");
  fixture.Candidates({{L"你", 2}});
  Require(SUCCEEDED(fixture.service.OnKeyDown(fixture.old_context.Get(), '1',
                                              0, &eaten)) &&
              eaten,
          "Digit key-down after candidate arrival was not handled");
  Require(fixture.old_document.text == L"你" && !fixture.Composing(),
          ("Candidate arriving between test-key-down and key-down committed raw "
           "pinyin: \"" +
           llm_ime::Utf8FromWide(fixture.old_document.text) + "\"")
              .c_str());
}

void TestLoadingSelectionKeyDefersUntilCandidatesArrive() {
  ServiceFixture fixture;
  TextServiceTestPeer::AttachBackend(fixture.service);
  fixture.StartOld(L"ni");
  BOOL eaten = FALSE;
  Require(SUCCEEDED(fixture.service.OnKeyDown(fixture.old_context.Get(), VK_SPACE,
                                              0, &eaten)) &&
              eaten,
          "Loading space key-down was not consumed");
  Require(fixture.old_document.text == L"ni" && fixture.Composing() &&
              fixture.RawKeys() == "ni",
          "Loading timeout committed raw pinyin instead of deferring selection");
  TextServiceTestPeer::DeliverCandidates(fixture.service, {{L"你", 2}});
  Require(fixture.old_document.text == L"你" && !fixture.Composing(),
          "Deferred selection was not applied when candidates arrived");
}

void TestLoadingPunctuationWaitsForRefresh() {
  ServiceFixture fixture;
  TextServiceTestPeer::AttachBackend(fixture.service);
  fixture.StartOld(L"ni");
  BOOL eaten = FALSE;
  Require(SUCCEEDED(fixture.service.OnKeyDown(fixture.old_context.Get(),
                                              VK_OEM_PERIOD, 0, &eaten)) &&
              eaten,
          "Loading punctuation key-down was not consumed");
  Require(fixture.old_document.text == L"ni" && fixture.Composing(),
          "Punctuation committed raw pinyin while candidates were loading");
  // Two pages of candidates: the deferred period re-previews against the
  // fresh candidates and pages forward instead of committing raw pinyin.
  const std::vector<Candidate> candidates = {
      {L"你", 2}, {L"好", 1},  {L"是", 1},   {L"否", 1},
      {L"不", 1}, {L"了", 1},  {L"在", 1},   {L"有", 1},
      {L"和", 1}, {L"人", 1},  {L"大", 1},   {L"中", 1}};
  TextServiceTestPeer::DeliverCandidates(fixture.service, candidates);
  Require(fixture.old_document.text == L"ni" && fixture.Composing(),
          "Deferred punctuation committed after candidate arrival");
  Require(TextServiceTestPeer::Input(fixture.service).page_start() == 9,
          "Deferred punctuation was never applied after candidate arrival");
}

void TestDeferredSelectionSurvivesUnrelatedResultBatch() {
  ServiceFixture fixture;
  TextServiceTestPeer::AttachBackend(fixture.service);
  fixture.StartOld(L"ni");
  BOOL eaten = FALSE;
  Require(SUCCEEDED(fixture.service.OnKeyDown(fixture.old_context.Get(), VK_SPACE,
                                              0, &eaten)) &&
              eaten,
          "Loading space key-down was not consumed");
  Require(fixture.old_document.text == L"ni" && fixture.Composing(),
          "Loading timeout committed raw pinyin instead of deferring selection");
  // An unrelated settings batch must not consume the deferred key: it leaves
  // the generation untouched while the input is still loading.
  TextServiceTestPeer::DeliverSettings(fixture.service);
  Require(fixture.old_document.text == L"ni" && fixture.Composing() &&
              TextServiceTestPeer::Input(fixture.service).loading(),
          "Unrelated result batch consumed the deferred selection");
  TextServiceTestPeer::DeliverCandidates(fixture.service, {{L"你", 2}});
  Require(fixture.old_document.text == L"你" && !fixture.Composing(),
          "Deferred selection was not applied after the unrelated batch");
}

void TestDeferredSelectionDrainDoesNotReplayStalePunctuation() {
  ServiceFixture fixture;
  TextServiceTestPeer::AttachBackend(fixture.service);
  fixture.StartOld(L"ni");
  BOOL eaten = FALSE;
  Require(SUCCEEDED(fixture.service.OnKeyDown(fixture.old_context.Get(), VK_SPACE,
                                              0, &eaten)) &&
              eaten,
          "Loading space key-down was not consumed");
  Require(fixture.old_document.text == L"ni" && fixture.Composing(),
          "Loading space committed raw pinyin instead of deferring selection");
  // The batch is queued before the punctuation key: the next wait drains it,
  // the deferred space commits the candidate, and the punctuation must be
  // re-previewed against the reset state instead of replaying its pre-wait
  // raw-pinyin decision.
  TextServiceTestPeer::QueueCandidates(fixture.service, {{L"你", 2}});
  Require(SUCCEEDED(fixture.service.OnKeyDown(fixture.old_context.Get(),
                                              VK_OEM_PERIOD, 0, &eaten)) &&
              eaten,
          "Punctuation after a deferred selection was not handled");
  Require(fixture.old_document.text == L"你。",
          ("Drain of the deferred selection replayed the stale punctuation decision: \"" +
           llm_ime::Utf8FromWide(fixture.old_document.text) + "\"")
              .c_str());
  Require(!fixture.Composing(),
          "Punctuation after the drained deferred selection kept composing");
}

void TestDeferredSelectionDrainDoesNotReplayStaleSpace() {
  ServiceFixture fixture;
  TextServiceTestPeer::AttachBackend(fixture.service);
  fixture.StartOld(L"ni");
  BOOL eaten = FALSE;
  Require(SUCCEEDED(fixture.service.OnKeyDown(fixture.old_context.Get(), VK_SPACE,
                                              0, &eaten)) &&
              eaten,
          "Loading space key-down was not consumed");
  Require(fixture.old_document.text == L"ni" && fixture.Composing(),
          "Loading space committed raw pinyin instead of deferring selection");
  TextServiceTestPeer::QueueCandidates(fixture.service, {{L"你", 2}});
  Require(SUCCEEDED(fixture.service.OnKeyDown(fixture.old_context.Get(), VK_SPACE,
                                              0, &eaten)),
          "Second space after a deferred selection failed");
  Require(fixture.old_document.text == L"你",
          ("Drain of the deferred selection replayed the stale space decision: \"" +
           llm_ime::Utf8FromWide(fixture.old_document.text) + "\"")
              .c_str());
  Require(!eaten,
          "Second space was consumed after the deferred selection completed");
}

}  // namespace

int wmain() {
  const std::vector<std::pair<const char*, void (*)()>> tests = {
      {"unexpected termination then continue", TestUnexpectedTerminationThenContinue},
      {"unexpected termination then mouse commit", TestUnexpectedTerminationThenMouseCommit},
      {"residual GetRange then continue", TestResidualGetRangeFailureThenContinue},
      {"residual GetRange then select", TestResidualGetRangeFailureThenSelect},
      {"residual SetText then continue", TestResidualSetTextFailureThenContinue},
      {"residual SetText then select", TestResidualSetTextFailureThenSelect},
      {"persistent residual failure", TestResidualRetryFailurePreservesInputAndBlocksWrites},
      {"disconnected residual new context", TestDisconnectedResidualDoesNotBlockNewContext},
      {"invalid residual range replacement", TestResidualInvalidRangeReacquiresReplacement},
      {"invalid residual view replacement", TestResidualInvalidViewReacquiresReplacement},
      {"composing residual NOLOCK new context", TestComposingResidualNoLockStillBlocksNewContext},
      {"cancelled residual new document", TestCancelledResidualDoesNotBlockNewDocument},
      {"cancelled residual same context", TestCancelledResidualSameContextRetriesCleanup},
      {"partial prefix failure", TestPartialPrefixFailureRestoresInputForRetry},
      {"partial remaining failure", TestPartialRemainingFailureKeepsRemainingWithoutDuplicate},
      {"EndComposition original HRESULT", TestEndFailurePreservesOriginalHresult},
      {"late old termination", TestLateTerminationDoesNotClearCurrentDocument},
      {"EndComposition failure retry", TestEndFailureDoesNotDuplicateOnRetry},
      {"mouse current context", TestMouseCommitUsesCurrentContext},
      {"UIless current context", TestUiLessCommitUsesCurrentContext},
      {"partial/full current context", TestPartialAndFullCommitUseCurrentContext},
      {"no current target", TestNoCurrentTargetDoesNotCommit},
      {"document/thread focus loss", TestDocumentAndThreadFocusLossCancelInput},
      {"candidate arrival between test and key down (space)",
       TestCandidateArrivalBetweenTestAndKeyDownSpace},
      {"candidate arrival between test and key down (digit)",
       TestCandidateArrivalBetweenTestAndKeyDownDigit},
      {"loading selection key defers until candidates arrive",
       TestLoadingSelectionKeyDefersUntilCandidatesArrive},
      {"loading punctuation waits for refresh",
       TestLoadingPunctuationWaitsForRefresh},
      {"deferred selection survives unrelated result batch",
       TestDeferredSelectionSurvivesUnrelatedResultBatch},
      {"deferred selection drain does not replay stale punctuation",
       TestDeferredSelectionDrainDoesNotReplayStalePunctuation},
      {"deferred selection drain does not replay stale space",
       TestDeferredSelectionDrainDoesNotReplayStaleSpace},
  };
  int failures = 0;
  for (const auto& [name, test] : tests) {
    std::cout << "[text_service] " << name << std::endl;
    try {
      test();
    } catch (const std::exception& error) {
      ++failures;
      std::cerr << "TextService test '" << name << "' failed: " << error.what() << '\n';
    } catch (...) {
      ++failures;
      std::cerr << "TextService test '" << name
                << "' failed: non-std exception\n";
    }
  }
  if (failures != 0) return 1;
  std::cout << "LLM IME TextService lifecycle tests passed\n";
  return 0;
}
