#include <Windows.h>
#include <OleAuto.h>
#include <msctf.h>

#include <algorithm>
#include <array>
#include <chrono>
#include <condition_variable>
#include <cstdint>
#include <exception>
#include <filesystem>
#include <iostream>
#include <mutex>
#include <stdexcept>
#include <string>
#include <thread>
#include <vector>

#include "llm_ime/backend_worker.h"
#include "llm_ime/candidate_wait.h"
#include "llm_ime/globals.h"
#include "llm_ime/input_state.h"
#include "llm_ime/launch_decision.h"
#include "llm_ime/language_bar.h"
#include "llm_ime/pipe_client.h"
#include "llm_ime/protocol.h"
#include "llm_ime/registration.h"
#include "llm_ime/shift_tracker.h"
#include "llm_ime/special_input.h"
#include "llm_ime/symbol_table.h"

namespace {

using llm_ime::Candidate;
using llm_ime::InputPhase;
using llm_ime::InputStateMachine;
using llm_ime::KeyAction;
using llm_ime::KeyDecision;
using llm_ime::KeyModifiers;

void Require(bool condition, const char* message) {
  if (!condition) throw std::runtime_error(message);
}

KeyDecision Apply(InputStateMachine& input, WPARAM key,
                  const KeyModifiers& modifiers = {}) {
  const KeyDecision decision = input.PreviewKey(key, modifiers);
  input.Apply(decision);
  return decision;
}

bool HasCandidate(const std::vector<Candidate>& candidates, std::wstring_view word,
                  std::size_t consumed_keys) {
  return std::any_of(candidates.begin(), candidates.end(), [&](const Candidate& candidate) {
    return candidate.word == word && candidate.consumed_keys == consumed_keys;
  });
}

class MockCompartment final : public ITfCompartment {
 public:
  DWORD flags = TF_CONVERSIONMODE_NATIVE | TF_CONVERSIONMODE_FULLSHAPE;
  VARTYPE set_type = VT_EMPTY;
  int set_count = 0;

  STDMETHOD(QueryInterface)(REFIID riid, void** object) override {
    if (object == nullptr) return E_POINTER;
    *object = nullptr;
    if (IsEqualIID(riid, IID_IUnknown) || IsEqualIID(riid, IID_ITfCompartment)) {
      *object = static_cast<ITfCompartment*>(this);
      AddRef();
      return S_OK;
    }
    return E_NOINTERFACE;
  }
  STDMETHOD_(ULONG, AddRef)() override { return ++ref_count_; }
  STDMETHOD_(ULONG, Release)() override { return --ref_count_; }
  STDMETHOD(GetValue)(VARIANT* value) override {
    if (value == nullptr) return E_POINTER;
    VariantInit(value);
    value->vt = VT_I4;
    value->lVal = flags;
    return S_OK;
  }
  STDMETHOD(SetValue)(TfClientId, const VARIANT* value) override {
    if (value == nullptr) return E_POINTER;
    set_type = value->vt;
    if (value->vt == VT_I4) flags = value->lVal;
    ++set_count;
    return S_OK;
  }

 private:
  ULONG ref_count_ = 1;
};

void TestConversionModeCompartment() {
  MockCompartment compartment;
  Require(SUCCEEDED(llm_ime::SetConversionModeCompartment(&compartment, 42, true)) &&
              (compartment.flags & TF_CONVERSIONMODE_NATIVE) == 0 &&
              (compartment.flags & TF_CONVERSIONMODE_FULLSHAPE) != 0 &&
              compartment.set_type == VT_I4 && compartment.set_count == 1,
          "ASCII mode did not clear only NATIVE");
  Require(SUCCEEDED(llm_ime::SetConversionModeCompartment(&compartment, 42, false)) &&
              (compartment.flags & TF_CONVERSIONMODE_NATIVE) != 0 &&
              (compartment.flags & TF_CONVERSIONMODE_FULLSHAPE) != 0 &&
              compartment.set_count == 2,
          "Chinese mode did not restore NATIVE and preserve other flags");
  Require(llm_ime::ReadConversionMode(&compartment) == compartment.flags,
          "Compartment VT_I4 readback is incorrect");
}

void TestInputState() {
  InputStateMachine input;
  Require(input.phase() == InputPhase::Empty, "Initial phase is not Empty");
  const KeyDecision empty_digit = input.PreviewKey('1', {.character = L'1'});
  Require(empty_digit.action == KeyAction::CommitPunctuation &&
              empty_digit.commit_text == L"1",
          "Empty digit was not committed literally");
  Require(!input.PreviewKey('A', {.control = true}).eaten(),
          "Ctrl+A must pass through");
  Require(!input.PreviewKey('A', {.shift = true}).eaten(),
          "Shift+A must pass through");

  const KeyDecision first = input.PreviewKey('N', {});
  const KeyDecision repeated = input.PreviewKey('N', {});
  Require(first.action == KeyAction::Append && repeated.ascii == first.ascii,
          "Test-key preview is not idempotent");
  Require(input.raw_keys().empty(), "Preview mutated input state");
  input.Apply(first);
  Require(input.raw_keys() == "n" && input.generation() == 1,
          "First letter did not start composition");
  Require(input.phase() == InputPhase::Composing,
          "Letter did not enter Composing");

  Apply(input, 'I');
  Require(input.raw_keys() == "ni" && input.generation() == 2,
          "Second letter was not appended");
  Require(!input.ApplyCandidates(1, "n", {{L"陈旧", 1}}),
          "Stale generation was accepted");
  Require(!input.ApplyCandidates(2, "na", {{L"错误", 2}}),
          "Mismatched raw keys were accepted");
  Require(input.ApplyCandidates(
      2, "ni",
      {{L"部分", 1}, {L"你", 2}, {L"呢", 2}, {L"你", 2}, {L"", 2}}),
          "Current candidates were rejected");
  Require(input.phase() == InputPhase::Selecting,
          "Full candidates did not enter Selecting");
  Require(input.candidates().size() == 3 && input.candidates()[0].word == L"部分" &&
              input.candidates()[1].word == L"你",
          "Candidate filtering/deduplication failed");

  const KeyDecision selected = Apply(input, '2');
  Require(selected.action == KeyAction::CommitCandidate &&
              selected.commit_text == L"你",
          "Number selection failed");
  Require(input.phase() == InputPhase::Empty && input.raw_keys().empty(),
          "Selection did not return to Empty");
  Require(!input.ApplyCandidates(2, "ni", {{L"陈旧", 2}}),
          "Response arrived after commit and was accepted");

  Apply(input, 'N');
  Apply(input, 'I');
  Apply(input, VK_BACK);
  Require(input.raw_keys() == "n", "Backspace did not update raw keys");
  const KeyDecision cancel = Apply(input, VK_ESCAPE);
  Require(cancel.action == KeyAction::Cancel && input.raw_keys().empty(),
          "Escape did not cancel composition");

  Apply(input, 'A');
  Require(input.SetOffline(input.generation(), "a"), "Current offline result was rejected");
  Require(input.offline(), "Offline state was not retained");
  const KeyDecision enter = Apply(input, VK_RETURN);
  Require(enter.action == KeyAction::CommitRaw && enter.commit_text == L"a",
          "Enter did not commit raw preedit");

  Apply(input, 'B');
  const KeyDecision space = Apply(input, VK_SPACE);
  Require(space.commit_text == L"b ", "Offline Space fallback lost raw keys or space");
  Apply(input, 'C');
  const KeyDecision digit = Apply(input, '3');
  Require(digit.action == KeyAction::CommitRaw && digit.commit_text == L"c3",
          "Unavailable numeric candidate did not preserve literal input");

  input.set_ascii_mode(true);
  Require(!input.PreviewKey('A', {}).eaten(), "ASCII mode still eats letters");
  input.set_ascii_mode(false);
  input.set_enabled(false);
  Require(input.phase() == InputPhase::Disabled &&
              !input.PreviewKey('A', {}).eaten(),
          "Disabled state still eats keys");
  input.set_enabled(true);
  Require(input.phase() == InputPhase::Empty, "Re-enable did not restore Empty");
}

// M33: camelCaseEnglish arrives with the polled frontend settings and lives in
// the InputStateMachine. Off = main behaviour; on = Shift+letter keeps its case.
void TestCamelCaseEnglishGate() {
  // OFF (default): Shift+letter passes through; letters are lowercased.
  InputStateMachine input;
  Require(!input.PreviewKey('A', {.shift = true}).eaten(),
          "camel off: Shift+A must pass through");
  Apply(input, 'N');
  Require(input.raw_keys() == "n", "camel off: lowercase letter handling changed");

  // ON: Shift+letter appends the typed upper-case character, before and during
  // composition, and the case survives into raw_keys.
  InputStateMachine camel;
  camel.set_camel_case_english(true);
  const KeyDecision upper_start = camel.PreviewKey('G', {.shift = true});
  Require(upper_start.action == KeyAction::Append && upper_start.ascii == 'G',
          "camel on: Shift+G must append the upper-case character");
  camel.Apply(upper_start);
  Apply(camel, 'E');
  const KeyDecision upper_mid = camel.PreviewKey('T', {.shift = true});
  Require(upper_mid.action == KeyAction::Append && upper_mid.ascii == 'T',
          "camel on: composing Shift+T must append the upper-case character");
  camel.Apply(upper_mid);
  Apply(camel, 'Y');
  Require(camel.raw_keys() == "GeTy", "camel on: case must survive into raw keys");

  // Turning the in-memory toggle back off restores pass-through.
  camel.set_camel_case_english(false);
  Require(!camel.PreviewKey('U', {.shift = true}).eaten(),
          "camel off again: Shift+U must pass through");
  Require(camel.raw_keys() == "GeTy", "pass-through must not mutate raw keys");

  // Raw-full commit keeps the typed upper-case suffix when the toggle is on.
  InputStateMachine full;
  full.set_camel_case_english(true);
  for (int i = 0; i < 256; ++i) Apply(full, 'A');
  const KeyDecision overflow = full.PreviewKey('B', {.shift = true});
  Require(overflow.action == KeyAction::CommitRaw &&
              overflow.commit_text == std::wstring(256, L'a') + L"B",
          "camel on: raw-full commit must keep the upper-case suffix");
}

void TestShiftComboTracking() {
  Require(!llm_ime::TrackShiftCombo(VK_SHIFT, false, false, false),
          "Lone Shift press was flagged as a combo");
  Require(!llm_ime::TrackShiftCombo(VK_LSHIFT, true, false, true),
          "Lone Shift press did not reset the combo flag");
  Require(!llm_ime::TrackShiftCombo(VK_RSHIFT, true, false, false),
          "Lone right Shift press was flagged as a combo");
  Require(llm_ime::TrackShiftCombo('/', true, false, false),
          "Shift+key did not set the combo flag");
  Require(llm_ime::TrackShiftCombo(VK_SHIFT, true, true, false),
          "Shift press with another modifier was not flagged as a combo");
  Require(!llm_ime::TrackShiftCombo('A', false, false, false),
          "Unshifted key set the combo flag");
  Require(llm_ime::TrackShiftCombo('A', false, true, true),
          "Unrelated key cleared the combo flag");
}

void TestLaunchDecision() {
  {
    llm_ime::BackendLaunchFacts facts;
    Require(llm_ime::DecideLaunchAction(facts) == llm_ime::LaunchAction::Launch,
            "Missing discovery did not launch");
    facts.discovery_present = true;
    Require(llm_ime::DecideLaunchAction(facts) ==
                llm_ime::LaunchAction::CleanThenLaunch,
            "Dead discovery pid did not clean and launch");
    facts.pid_alive = true;
    Require(llm_ime::DecideLaunchAction(facts) == llm_ime::LaunchAction::Launch,
            "Foreign image at the discovery pid was not left alone");
    facts.image_matches = true;
    Require(llm_ime::DecideLaunchAction(facts) ==
                llm_ime::LaunchAction::KillThenLaunch,
            "Unhealthy backend was not stopped before relaunch");
    facts.healthy = true;
    Require(llm_ime::DecideLaunchAction(facts) == llm_ime::LaunchAction::Skip,
            "Healthy backend was relaunched");
  }

  const std::string discovery =
      "{\"url\":\"http://127.0.0.1:40001\",\"host\":\"127.0.0.1\","
      "\"port\":40001,\"pid\":19032,\"instanceId\":\"19032-1796018536528\","
      "\"startedAt\":1796018536531}";
  const llm_ime::BackendDiscovery parsed = llm_ime::ParseBackendDiscovery(discovery);
  Require(parsed.has_pid && parsed.pid == 19032, "Discovery pid was not parsed");
  Require(parsed.has_url && parsed.url == "http://127.0.0.1:40001",
          "Discovery url was not parsed");
  Require(parsed.has_instance_id &&
              parsed.instance_id == "19032-1796018536528",
          "Discovery instanceId was not parsed");
  const llm_ime::BackendDiscovery indented = llm_ime::ParseBackendDiscovery(
      "{\n  \"url\": \"http://127.0.0.1:40100\",\n  \"pid\": 42,\n"
      "  \"instanceId\": \"42-7\"\n}");
  Require(indented.pid == 42 && indented.url == "http://127.0.0.1:40100" &&
              indented.instance_id == "42-7",
          "Indented discovery JSON was not parsed");
  const llm_ime::BackendDiscovery broken =
      llm_ime::ParseBackendDiscovery("not json");
  Require(!broken.has_pid && !broken.has_url && !broken.has_instance_id &&
              broken.pid == 0,
          "Malformed discovery JSON produced fields");
  const llm_ime::BackendDiscovery partial =
      llm_ime::ParseBackendDiscovery("{\"url\":\"http://127.0.0.1:1\",\"pid\":0}");
  Require(partial.has_pid && partial.pid == 0 && partial.has_url,
          "Zero pid discovery was not parsed for the launcher guard");
  Require(!llm_ime::ParseBackendDiscovery("{\"pid\":\"12\"}").has_pid,
          "Quoted pid was accepted as a number");

  const std::string status =
      "{\"ok\":true,\"port\":40001,\"url\":\"http://127.0.0.1:40001\","
      "\"pid\":19032,\"instanceId\":\"19032-1796018536528\"}";
  Require(llm_ime::StatusMatchesDiscovery(status, 19032, "19032-1796018536528"),
          "Matching backend status was rejected");
  Require(!llm_ime::StatusMatchesDiscovery(status, 19033, "19032-1796018536528"),
          "Backend status matched a different pid");
  Require(!llm_ime::StatusMatchesDiscovery(status, 19032, "19032-1"),
          "Backend status matched a different instance id");
  Require(llm_ime::StatusMatchesDiscovery(status, 19032, ""),
          "Backend status pid match failed without an instance id");
  Require(!llm_ime::StatusMatchesDiscovery("{}", 19032, ""),
          "Empty status matched a pid");

  Require(llm_ime::IsBackendImageName(L"C:\\Users\\me\\llm-ime\\llm_ime_backend.exe"),
          "Backend image name was rejected");
  Require(llm_ime::IsBackendImageName(L"LLM_IME_BACKEND.EXE"),
          "Backend image name comparison was case-sensitive");
  Require(!llm_ime::IsBackendImageName(L"C:\\Windows\\System32\\wscript.exe"),
          "Foreign image name was accepted as the backend");
  Require(!llm_ime::IsBackendImageName(L"C:\\x\\llm_ime_backend.exe.old"),
          "Suffixed image name was accepted as the backend");
  Require(!llm_ime::IsBackendImageName(L""), "Empty image name was accepted");

  Require(llm_ime::BuildElevatedStopArguments(44596) ==
              L"-NoProfile -Command \"Stop-Process -Id 44596 -Force\"",
          "Elevated stop command line is incorrect");
}

void TestCandidateWait() {
  const auto fresh_candidates = [](InputStateMachine& input) {
    Require(input.ApplyCandidates(input.generation(), input.raw_keys(), {{L"你", 1}}),
            "Candidate refresh was rejected");
  };

  {
    InputStateMachine input;
    Apply(input, 'A');
    fresh_candidates(input);
    int waits = 0;
    Require(llm_ime::WaitForCandidateRefresh(
                input, [] {},
                [] { return std::uint64_t{0}; },
                [&](std::uint64_t, std::chrono::milliseconds) {
                  ++waits;
                  return true;
                },
                std::chrono::milliseconds(250)),
            "Fresh candidates did not return immediately");
    Require(waits == 0, "Fresh candidates still waited");
  }

  {
    InputStateMachine input;
    Apply(input, 'A');
    Require(input.loading() && input.composing(), "New key did not enter loading");
    int waits = 0;
    int drains = 0;
    Require(llm_ime::WaitForCandidateRefresh(
                input,
                [&] {
                  ++drains;
                  fresh_candidates(input);
                },
                [] { return std::uint64_t{0}; },
                [&](std::uint64_t, std::chrono::milliseconds remaining) {
                  ++waits;
                  Require(remaining <= std::chrono::milliseconds(250),
                          "Remaining wait exceeded the timeout");
                  return true;
                },
                std::chrono::milliseconds(250)),
            "Drained candidates were not observed");
    Require(waits == 0 && drains == 1,
            "The pre-wait drain did not run exactly once");
    const KeyDecision decision = input.PreviewKey(VK_SPACE, {});
    Require(decision.action == KeyAction::CommitCandidate &&
                decision.commit_text == L"你",
            "Space did not select the refreshed candidate");
  }

  {
    // Lost-wakeup regression: the result was enqueued before the wait began,
    // so the seq snapshot already reflects it and no further result will
    // arrive. The pre-wait drain must apply it instead of the wait
    // dead-waiting on the next result until the timeout expires.
    InputStateMachine input;
    Apply(input, 'A');
    const std::uint64_t enqueued_seq = 7;
    int waits = 0;
    int drains = 0;
    const bool refreshed = llm_ime::WaitForCandidateRefresh(
        input,
        [&] {
          ++drains;
          fresh_candidates(input);
        },
        [&] { return enqueued_seq; },
        [&](std::uint64_t observed, std::chrono::milliseconds) {
          ++waits;
          return observed != enqueued_seq;  // CV predicate: never wakes again
        },
        std::chrono::milliseconds(250));
    Require(refreshed,
            "Already-enqueued result dead-waited instead of draining first");
    Require(waits == 0 && drains == 1,
            "Lost-wakeup path did not drain exactly once without waiting");
  }

  {
    InputStateMachine input;
    Apply(input, 'A');
    int waits = 0;
    int drains = 0;
    const bool refreshed = llm_ime::WaitForCandidateRefresh(
        input, [&] { ++drains; },
        [] { return std::uint64_t{0}; },
        [&](std::uint64_t, std::chrono::milliseconds) {
          ++waits;
          return false;
        },
        std::chrono::milliseconds(250));
    Require(!refreshed, "Timed-out wait reported refreshed candidates");
    Require(waits == 1 && drains == 1, "Timed-out wait drained or retried");
    Require(input.PreviewKey(VK_SPACE, {}).action == KeyAction::CommitRaw,
            "Timed-out wait lost the raw commit fallback");
  }

  {
    InputStateMachine input;
    Apply(input, 'A');
    std::chrono::milliseconds waited{0};
    const bool refreshed = llm_ime::WaitForCandidateRefresh(
        input, [] {},
        [] { return std::uint64_t{0}; },
        [&](std::uint64_t, std::chrono::milliseconds remaining) {
          waited = remaining;
          std::this_thread::sleep_for(std::chrono::milliseconds(10));
          fresh_candidates(input);
          return true;
        },
        std::chrono::milliseconds(250));
    Require(refreshed, "Real wait did not observe the candidates it drained");
    Require(waited > std::chrono::milliseconds(0) &&
                waited <= std::chrono::milliseconds(250),
            "Remaining wait budget was out of range");
  }

  {
    InputStateMachine input;
    int waits = 0;
    Require(!llm_ime::WaitForCandidateRefresh(
                input, [] {},
                [] { return std::uint64_t{0}; },
                [&](std::uint64_t, std::chrono::milliseconds) {
                  ++waits;
                  return true;
                },
                std::chrono::milliseconds(250)),
            "Empty state waited for candidates");
    Apply(input, 'A');
    Require(input.SetOffline(input.generation(), input.raw_keys()),
            "Offline state was rejected");
    Require(input.composing() && !input.loading(), "Offline state kept loading");
    Require(!llm_ime::WaitForCandidateRefresh(
                input, [] {},
                [] { return std::uint64_t{0}; },
                [&](std::uint64_t, std::chrono::milliseconds) {
                  ++waits;
                  return true;
                },
                std::chrono::milliseconds(250)),
            "Offline state waited for candidates");
    Require(waits == 0, "Immediate states called the wait");
  }

  {
    InputStateMachine input;
    Apply(input, 'A');
    const auto start = std::chrono::steady_clock::now();
    const bool refreshed = llm_ime::WaitForCandidateRefresh(
        input, [] {},
        [] { return std::uint64_t{0}; },
        [](std::uint64_t, std::chrono::milliseconds remaining) {
          std::this_thread::sleep_for(remaining);
          return false;
        },
        std::chrono::milliseconds(40));
    const auto elapsed = std::chrono::duration_cast<std::chrono::milliseconds>(
        std::chrono::steady_clock::now() - start);
    Require(!refreshed, "Slow refresh reported fresh candidates");
    Require(elapsed >= std::chrono::milliseconds(35),
            "Timeout returned before the wait budget elapsed");
  }
}

void TestCandidatePaging() {
  InputStateMachine input;
  input.set_page_size(3);
  Apply(input, 'A');
  Require(input.loading(), "New key did not expose loading state");
  std::vector<Candidate> candidates;
  for (std::size_t index = 0; index < 8; ++index) {
    candidates.push_back({std::wstring(1, static_cast<wchar_t>(L'甲' + index)), 1});
  }
  Require(input.ApplyCandidates(1, "a", candidates), "Paging candidates were rejected");
  Require(!input.loading() && input.page_count() == 3 && input.page_start() == 0,
          "Initial page metadata is incorrect");
  Require(!input.PreviewCandidate(3).eaten(),
          "Mouse selection accepted an item outside the current page");

  const auto generation_before_paging = input.generation();
  const KeyDecision next = Apply(input, VK_NEXT);
  Require(next.action == KeyAction::PageNext && input.page_start() == 3 &&
              input.selected_index() == 3,
          "PageDown did not advance the absolute selection");
  Require(!input.loading() && input.generation() == generation_before_paging,
          "Paging changed loading state or model generation");
  const KeyDecision selected = Apply(input, '2');
  Require(selected.action == KeyAction::CommitCandidate &&
              selected.candidate_index == 4,
          "Numeric key did not map to the current page");

  Apply(input, 'A');
  input.ApplyCandidates(input.generation(), "a", candidates);
  Apply(input, VK_OEM_PLUS);
  Require(input.page_start() == 3, "Equals key did not page forward");
  Apply(input, VK_OEM_MINUS);
  Require(input.page_start() == 0, "Minus key did not page backward");
  const KeyDecision space = input.PreviewKey(VK_SPACE, {});
  Require(space.action == KeyAction::CommitCandidate && space.candidate_index == 0,
          "Space did not use the highlighted candidate");
  input.set_page_keys(false, false);
  Require(!input.PreviewKey(VK_NEXT, {}).eaten() &&
              !input.PreviewKey(VK_OEM_PLUS, {}).eaten(),
          "Disabled page-key groups still intercept keys");
}

void TestPartialAndPunctuation() {
  InputStateMachine partial;
  for (const char ch : std::string("QUANJIAO")) Apply(partial, ch);
  Require(partial.raw_keys() == "quanjiao", "Partial test raw keys mismatch");
  Require(partial.ApplyCandidates(partial.generation(), "quanjiao",
                                  {{L"拳脚", 4}, {L"全角", 8}}),
          "Partial candidates were not accepted");
  const KeyDecision prefix = Apply(partial, '1');
  Require(prefix.consumed_keys == 4 && prefix.learning_text == L"拳脚" &&
              partial.raw_keys() == "jiao" && partial.loading(),
          "Partial selection did not preserve remaining keys");
  Require(partial.ApplyCandidates(partial.generation(), "jiao", {{L"脚", 4}}),
          "Remaining-key candidates were rejected");
  const KeyDecision final = Apply(partial, '1');
  Require(final.consumed_keys == 4 && final.learning_text == L"脚" &&
              partial.phase() == InputPhase::Empty,
          "Final candidate after partial did not finish composition");

  InputStateMachine input;
  const auto direct = [&](wchar_t ch) {
    const KeyDecision decision = input.PreviewKey(ch, {.character = ch});
    input.Apply(decision);
    return decision;
  };
  Require(direct(L'3').commit_text == L"3" && input.last_commit_digit(),
          "Direct digit history was not recorded");
  Require(direct(L'.').commit_text == L".", "Digit-followed decimal point was not ASCII");
  direct(L'1');
  direct(L'4');
  Require(direct(L',').commit_text == L"，",
          "Digit-followed comma incorrectly became ASCII");
  Require(direct(L'\'').commit_text == L"‘" && direct(L'\'').commit_text == L"’",
          "Single quotes did not alternate");
  Require(direct(L'"').commit_text == L"“" && direct(L'"').commit_text == L"”",
          "Double quotes did not alternate");
  struct ExpectedPunctuation {
    wchar_t input;
    const wchar_t* output;
  };
  const ExpectedPunctuation expected[] = {
      {L'/', L"/"},       {L'|', L"|"},       {L'`', L"`"},
      {L'~', L"~"},       {L'@', L"@"},       {L'#', L"#"},
      {L'$', L"$"},       {L'%', L"%"},       {L'&', L"&"},
      {L'*', L"*"},       {L'-', L"-"},       {L'+', L"+"},
      {L'=', L"="},       {L'\\', L"、"},     {L'^', L"……"},
      {L'_', L"——"},     {L'(', L"（"},     {L')', L"）"},
      {L'[', L"【"},     {L']', L"】"},     {L'<', L"《"},
      {L'>', L"》"},
  };
  for (const auto& punctuation : expected) {
    Require(direct(punctuation.input).commit_text == punctuation.output,
            "Chinese/ASCII punctuation mapping is incorrect");
  }

  input.set_page_keys(false, false, false, false);
  Apply(input, 'N');
  Require(input.ApplyCandidates(input.generation(), "n", {{L"你", 1}}),
          "Punctuation candidate setup failed");
  KeyModifiers comma = {.character = L','};
  KeyDecision decision = input.PreviewKey(VK_OEM_COMMA, comma);
  Require(decision.action == KeyAction::CommitPunctuation &&
              decision.commit_text == L"你，" && decision.learning_text == L"你",
          "Full punctuation did not commit the first candidate and punctuation");
  input.Apply(decision);

  input.set_punct_style(llm_ime::PunctStyle::Half);
  Apply(input, 'N');
  input.ApplyCandidates(input.generation(), "n", {{L"你", 1}});
  decision = input.PreviewKey(VK_OEM_COMMA, comma);
  Require(decision.commit_text == L"你," && decision.learning_text == L"你",
          "Half punctuation did not preserve candidate learning text");
  input.Apply(decision);

  input.set_punct_style(llm_ime::PunctStyle::Auto);
  Require(direct(L',').commit_text == L"，", "Auto Chinese context was not full-width");
  direct(L'3');
  Require(input.last_commit_ascii() && direct(L',').commit_text == L",",
          "Auto ASCII context was not half-width");
}

void TestAllPageKeys() {
  InputStateMachine input;
  input.set_page_size(2);
  input.set_page_keys(true, true, true, true);
  Apply(input, 'A');
  std::vector<Candidate> candidates;
  for (std::size_t index = 0; index < 6; ++index) {
    candidates.push_back({std::wstring(1, static_cast<wchar_t>(L'甲' + index)), 1});
  }
  input.ApplyCandidates(1, "a", candidates);
  const WPARAM previous[] = {VK_PRIOR, VK_OEM_MINUS, VK_OEM_COMMA, VK_OEM_4};
  const WPARAM next[] = {VK_NEXT, VK_OEM_PLUS, VK_OEM_PERIOD, VK_OEM_6};
  for (int index = 0; index < 4; ++index) {
    const KeyDecision forward = Apply(input, next[index]);
    Require(forward.action == KeyAction::PageNext && input.page_start() == 2,
            "Page-next key group failed");
    const KeyDecision backward = Apply(input, previous[index]);
    Require(backward.action == KeyAction::PagePrevious && input.page_start() == 0,
            "Page-previous key group failed");
  }
  input.set_page_keys(false, false, false, false);
  for (const WPARAM key : next) {
    Require(!input.PreviewKey(key, {}).eaten(), "Disabled page key group still intercepts");
  }
}

void TestSymbolTable() {
  const auto alpha = llm_ime::QuerySymbolCandidates(
      llm_ime::SpecialInputMode::Symbols, "alpha", 6);
  Require(HasCandidate(alpha, L"α", 6) && HasCandidate(alpha, L"Α", 6),
          "Greek lower/upper variants are missing");
  const auto prefix = llm_ime::QuerySymbolCandidates(
      llm_ime::SpecialInputMode::Symbols, "alp", 4);
  Require(HasCandidate(prefix, L"α", 4), "Symbol prefix matching failed");
  const auto math = llm_ime::QuerySymbolCandidates(
      llm_ime::SpecialInputMode::Symbols, "cheng", 6);
  Require(HasCandidate(math, L"×", 6), "Math symbol lookup failed");
  const auto chinese = llm_ime::QuerySymbolCandidates(
      llm_ime::SpecialInputMode::Symbols, "yi", 2);
  Require(HasCandidate(chinese, L"一", 2), "Chinese number-name lookup failed");
  const auto defaults = llm_ime::QuerySymbolCandidates(
      llm_ime::SpecialInputMode::Numbers, "", 1);
  Require(!defaults.empty(), "Empty numeric mode did not provide candidates");

  const auto twelve = llm_ime::QuerySymbolCandidates(
      llm_ime::SpecialInputMode::Numbers, "12", 3);
  Require(HasCandidate(twelve, L"12", 3) && HasCandidate(twelve, L"⑫", 3) &&
              HasCandidate(twelve, L"Ⅻ", 3) && HasCandidate(twelve, L"十二", 3) &&
              HasCandidate(twelve, L"１２", 3),
          "Multi-digit number variants are incomplete");
  const auto three = llm_ime::QuerySymbolCandidates(
      llm_ime::SpecialInputMode::Numbers, "3", 2);
  Require(HasCandidate(three, L"③", 2) && HasCandidate(three, L"Ⅲ", 2) &&
              HasCandidate(three, L"三", 2) && HasCandidate(three, L"３", 2),
          "Single-digit number variants are incomplete");
  const auto zero = llm_ime::QuerySymbolCandidates(
      llm_ime::SpecialInputMode::Numbers, "0", 2);
  Require(HasCandidate(zero, L"⓪", 2) && HasCandidate(zero, L"零", 2) &&
              HasCandidate(zero, L"０", 2),
          "Zero variants are incomplete");
}

void TestSpecialInput() {
  llm_ime::InputStateMachine normal;
  Apply(normal, 'W');
  Apply(normal, 'U');
  Require(normal.raw_keys() == "wu" &&
              normal.special_mode() == llm_ime::SpecialInputMode::None,
          "Normal wu pinyin entered special mode");
  normal.Cancel();
  Apply(normal, 'L');
  Apply(normal, 'V');
  Require(normal.raw_keys() == "lv" &&
              normal.special_mode() == llm_ime::SpecialInputMode::None,
          "Normal lv pinyin entered special mode");

  llm_ime::InputStateMachine input;
  const auto start = input.PreviewKey('U', {});
  Require(start.action == KeyAction::StartSpecial &&
              start.special_mode == llm_ime::SpecialInputMode::Symbols,
          "U did not enter symbol mode");
  input.Apply(start);
  for (const char ch : std::string("ALPHA")) Apply(input, ch);
  Require(input.raw_keys() == "ualpha" &&
              input.special_mode() == llm_ime::SpecialInputMode::Symbols,
          "Symbol prefix/query composition is incorrect");
  const auto candidates = llm_ime::QuerySymbolCandidates(
      input.special_mode(), input.raw_keys().substr(1), input.raw_keys().size());
  Require(input.ApplyCandidates(input.generation(), input.raw_keys(), candidates),
          "Local symbol candidates were rejected");
  const auto selected = input.PreviewKey('1', {});
  Require(selected.action == KeyAction::CommitCandidate && selected.commit_text == L"α",
          "Numeric symbol selection failed");
  input.Apply(selected);
  Require(input.raw_keys().empty() &&
              input.special_mode() == llm_ime::SpecialInputMode::None,
          "Symbol selection did not reset special mode");

  Apply(input, 'U');
  Apply(input, 'A');
  Apply(input, VK_BACK);
  Require(input.raw_keys() == "u" &&
              input.special_mode() == llm_ime::SpecialInputMode::Symbols,
          "Backspace left symbol mode too early");
  Apply(input, VK_BACK);
  Require(input.raw_keys().empty() &&
              input.special_mode() == llm_ime::SpecialInputMode::None,
          "Backspace did not leave symbol mode");
  Apply(input, 'U');
  Apply(input, VK_ESCAPE);
  Require(input.raw_keys().empty() &&
              input.special_mode() == llm_ime::SpecialInputMode::None,
          "Escape did not cancel symbol mode");

  const auto number_start = input.PreviewKey('V', {});
  Require(number_start.action == KeyAction::StartSpecial &&
              number_start.special_mode == llm_ime::SpecialInputMode::Numbers,
          "V did not enter number mode");
  input.Apply(number_start);
  const auto first = Apply(input, '1');
  const auto second = Apply(input, '2');
  Require(first.action == KeyAction::Append && second.action == KeyAction::Append &&
              input.raw_keys() == "v12",
          "Numeric query keys incorrectly selected candidates");
  const auto numbers = llm_ime::QuerySymbolCandidates(
      input.special_mode(), input.raw_keys().substr(1), input.raw_keys().size());
  Require(input.ApplyCandidates(input.generation(), input.raw_keys(), numbers),
          "Local number candidates were rejected");
  const auto circled = input.PreviewCandidate(1);
  Require(circled.action == KeyAction::CommitCandidate && circled.commit_text == L"⑫",
          "Space/alternate number selection failed");
  input.Apply(circled);
  Require(input.raw_keys().empty() &&
              input.special_mode() == llm_ime::SpecialInputMode::None,
          "Number selection did not reset special mode");
}

void TestAdvancedSpecialInput() {
  const auto u = [](std::string_view query) {
    return llm_ime::QueryAdvancedSpecialCandidates(
        llm_ime::SpecialInputMode::Symbols, query, query.size() + 1);
  };
  const auto v = [](std::string_view query) {
    return llm_ime::QueryAdvancedSpecialCandidates(
        llm_ime::SpecialInputMode::Numbers, query, query.size() + 1);
  };
  const auto u_hints = u("");
  const auto v_hints = v("");
  const std::wstring expected_u_hint =
      L"U模式输入。支持笔画（h/横，s/竖，p/撇，n/捺，z/折）、拆分（水+水+水=>淼）、"
      L"笔画拆分混合输入，以及符号（uudw：单位，uuxh：序号，uuts：特殊，uubd：标点，"
      L"uusx：数学，uujh：几何，uuzm：字母）输入。";
  const std::wstring expected_uu_hint =
      L"U模式输入。支持符号（uudw：单位，uuxh：序号，uuts：特殊，uubd：标点，uusx：数学，"
      L"uujh：几何，uuzm：字母）输入。";
  const std::wstring expected_v_hint =
      L"V模式输入。支持多种格式的数字（v123：一百二十三）、日期（v2016.8.8：2016年8月8日）、"
      L"时间（v12:34：十二时三十四分）以及公式（v1+2：3）等的输入。";
  Require(u_hints.size() == 1 && u_hints[0].word == expected_u_hint &&
              u_hints[0].informational && v_hints.size() == 1 &&
              v_hints[0].word == expected_v_hint && v_hints[0].informational,
          "U/V single-line help text is incorrect");
  const auto uu_hints = u("u");
  Require(uu_hints.size() == 1 && uu_hints[0].word == expected_uu_hint &&
              uu_hints[0].informational,
          "UU narrowed help text is incorrect");

  Require(HasCandidate(u("hsh"), L"扌", 4) && HasCandidate(u("spnp"), L"少", 5),
          "Stroke input examples failed");
  Require(HasCandidate(u("yuxia"), L"雫", 6) &&
              HasCandidate(u("youyouyouyou"), L"叕", 13) &&
              HasCandidate(u("sen"), L"森", 4) &&
              HasCandidate(u("shuishuishui"), L"淼", 13) &&
              HasCandidate(u("shui'shui'shui"), L"淼", 15),
          "Split input examples failed");
  Require(HasCandidate(u("louphpn"), L"数", 8) &&
              HasCandidate(u("pnyun"), L"会", 6),
          "Mixed stroke/pinyin input failed");
  Require(HasCandidate(u("udw"), L"℃", 4) && HasCandidate(u("uxh"), L"①", 4) &&
              HasCandidate(u("ubd"), L"《", 4) && HasCandidate(u("usx"), L"×", 4) &&
              HasCandidate(u("ujh"), L"∠", 4) && HasCandidate(u("uzm"), L"α", 4) &&
              HasCandidate(u("uzm"), L"ㄅ", 4) &&
              !u("uts").empty(),
          "UU category input failed");

  const auto numbers = v("123");
  Require(HasCandidate(numbers, L"一二三", 4) &&
              HasCandidate(numbers, L"壹佰贰拾叁", 4) &&
              HasCandidate(numbers, L"一百二十三元", 4) &&
              HasCandidate(numbers, L"壹佰贰拾叁元", 4) &&
              HasCandidate(numbers, L"一百二十三", 4),
          "V number conversion sets are incomplete");
  Require(std::all_of(numbers.begin(), numbers.end(), [](const Candidate& candidate) {
            return candidate.local;
          }),
          "V conversion produced a non-local candidate");

  const auto month_day = v("1.2");
  Require(HasCandidate(month_day, L"1月2日", 4) &&
              HasCandidate(month_day, L"一元二角", 4) &&
              HasCandidate(month_day, L"壹元贰角", 4),
          "V one-dot date/amount conversion failed");
  const auto full_date = v("26.1.2");
  Require(HasCandidate(full_date, L"2026年1月2日", 7) &&
              HasCandidate(v("2016.8.8"), L"2016年8月8日", 9),
          "V two-dot short-year date conversion failed");
  Require(v("12345.1.2").empty(), "Five-digit year was accepted as a date");
  Require(HasCandidate(v("12:34"), L"十二时三十四分", 6) &&
              HasCandidate(v("12:30:05"), L"十二时三十分五秒", 9),
          "V time conversion failed");

  Require(HasCandidate(v("1+2"), L"3", 4) &&
              HasCandidate(v("1+2*3"), L"7", 6) &&
              HasCandidate(v("sqrt(16)"), L"4", 9) &&
              HasCandidate(v("5!"), L"120", 3) &&
              HasCandidate(v("2^3"), L"8", 4),
          "V safe expression evaluation failed");
  Require(HasCandidate(v("uc6d3e"), L"派", 7) &&
              HasCandidate(v("gbc5c9"), L"派", 7),
          "V Unicode/GB18030 decoding failed");

  llm_ime::InputStateMachine input;
  input.Apply(input.PreviewKey('U', {}));
  Require(input.ApplyCandidates(input.generation(), input.raw_keys(), u_hints),
          "Mode hints were not accepted for display");
  Require(input.PreviewCandidate(0).action == KeyAction::Pass,
          "Informational mode hint was selectable");
  Apply(input, VK_BACK);
  Require(input.special_mode() == llm_ime::SpecialInputMode::None,
          "Backspace did not leave advanced mode");
  Apply(input, 'V');
  Apply(input, VK_ESCAPE);
  Require(input.special_mode() == llm_ime::SpecialInputMode::None,
          "Escape did not cancel advanced mode");
}

void TestInlineSymbolCandidates() {
  const std::vector<Candidate> backend = {
      {L"以", 2}, {L"已", 2}, {L"乙", 2}, {L"易", 2}, {L"亿", 2}, {L"仪", 2}};
  const auto merged = llm_ime::MergeInlineSymbolCandidates("yi", backend);
  const std::wstring expected[] = {
      L"以", L"已", L"一", L"乙", L"①", L"Ⅰ", L"易", L"1", L"亿", L"１", L"仪"};
  Require(merged.size() == std::size(expected), "Inline yi candidate count is incorrect");
  for (std::size_t index = 0; index < merged.size(); ++index) {
    Require(merged[index].word == expected[index] && merged[index].consumed_keys == 2,
            "Inline yi ordering or consumed_keys is incorrect");
    if (index == 2 || index == 4 || index == 5 || index == 7 || index == 9) {
      Require(merged[index].local, "Injected candidate is not marked local");
    }
  }
  Require(!merged.front().local, "Backend candidate was incorrectly marked local");

  llm_ime::InputStateMachine input;
  input.set_page_size(4);
  Apply(input, 'Y');
  Apply(input, 'I');
  Require(input.ApplyCandidates(input.generation(), "yi", merged) &&
              input.page_count() == 3,
          "Inline candidates did not paginate correctly");
  const auto local_selection = input.PreviewCandidate(2);
  Require(local_selection.commit_text == L"一" && local_selection.learning_text.empty(),
          "Local selection produced a learning commit");
  const auto backend_selection = input.PreviewCandidate(0);
  Require(backend_selection.commit_text == L"以" &&
              backend_selection.learning_text == L"以",
          "Backend selection lost its learning text");
  Apply(input, VK_NEXT);
  Apply(input, VK_NEXT);
  Require(input.page_start() == 8, "Inline candidate page navigation is incorrect");

  const std::vector<Candidate> math_backend = {{L"乘", 5}, {L"×", 5}, {L"成", 5}};
  const auto math = llm_ime::MergeInlineSymbolCandidates("cheng", math_backend);
  Require(math.size() == 3 &&
              std::count_if(math.begin(), math.end(), [](const Candidate& candidate) {
                return candidate.word == L"×";
              }) == 1,
          "Inline math candidate was not deduplicated");
  const auto disabled = llm_ime::MergeInlineSymbolCandidates("yi", backend, false);
  Require(disabled.size() == backend.size(), "Inline variant switch did not disable merging");
}

void TestProtocol() {
  const std::vector<Candidate> candidates = llm_ime::ParseCandidatesResponse(
      "{\"punctStyle\":\"full\",\"candidates\":["
      "{\"word\":\"\\u4f60\\u597d\",\"consumedkeys\":2,\"score\":1.25},"
      "{\"word\":\"\xf0\x9f\x98\x80\",\"consumedkeys\":2},"
      "{\"word\":\"\\uD83D\\uDE00\",\"consumedkeys\":2}]}\n");
  Require(candidates.size() == 3 && candidates[0].word == L"你好" &&
              candidates[0].score == 1.25,
          "JSON Unicode escape/score parsing failed");
  Require(candidates[1].word == candidates[2].word && candidates[1].word.size() == 2,
          "JSON surrogate pair parsing failed");
  const std::string utf8 = llm_ime::Utf8FromWide(candidates[0].word);
  Require(utf8 == "\xe4\xbd\xa0\xe5\xa5\xbd" &&
              llm_ime::WideFromUtf8(utf8) == L"你好",
          "UTF-8/UTF-16 round trip failed");
  llm_ime::ValidateBackendResponse("{\"message\":\"ok\",\"value\":null}");
  const auto frontend_settings = llm_ime::ParseFrontendSettings(
      "{\"settings\":{\"pageSize\":4,\"fontSize\":18,\"camelCaseEnglish\":true,"
      "\"pageKeys\":{\"pageUpDown\":false,\"minusEqual\":true}}}");
  Require(frontend_settings.page_size == 4 && frontend_settings.font_size == 18 &&
              !frontend_settings.page_up_down && frontend_settings.minus_equal &&
              frontend_settings.camel_case_english,
          "Backend frontend-settings parsing failed");

  const char* invalid[] = {
      "{\"error\":\"offline\"}",
      "{}",
      "{\"candidates\":{}}",
      "{\"candidates\":[{\"word\":1,\"consumedkeys\":2}]}",
      "{\"candidates\":[{\"word\":\"x\",\"consumedkeys\":-1}]}",
      "{\"candidates\":[{\"word\":\"x\",\"consumedkeys\":1.5}]}",
      "{\"candidates\":[{\"word\":\"x\",\"consumedkeys\":1,\"score\":\"bad\"}]}",
      "{\"candidates\":[{\"word\":\"\\uD800\",\"consumedkeys\":1}]}",
      "{\"candidates\":[{\"word\":\"x\",\"consumedkeys\":1}],}",
  };
  for (const char* json : invalid) {
    bool rejected = false;
    try {
      (void)llm_ime::ParseCandidatesResponse(json);
    } catch (const std::exception&) {
      rejected = true;
    }
    Require(rejected, "Malformed backend JSON was accepted");
  }
}

std::wstring ReadRegistryString(HKEY key, const wchar_t* name) {
  wchar_t buffer[1024] = {};
  DWORD size = sizeof(buffer);
  DWORD type = 0;
  const LSTATUS status = RegGetValueW(key, nullptr, name, RRF_RT_REG_SZ, &type,
                                      buffer, &size);
  Require(status == ERROR_SUCCESS && type == REG_SZ,
          "Registry string is missing or has the wrong type");
  return buffer;
}

void TestIsolatedRegistration() {
  const GUID required_categories[] = {
      GUID_TFCAT_CATEGORY_OF_TIP,
      GUID_TFCAT_TIP_KEYBOARD,
      GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER,
      GUID_TFCAT_DISPLAYATTRIBUTEPROPERTY,
      GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT,
      GUID_TFCAT_TIPCAP_UIELEMENTENABLED,
      GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT,
      GUID_TFCAT_TIPCAP_COMLESS,
      GUID_TFCAT_TIPCAP_SECUREMODE,
      GUID_TFCAT_TIPCAP_INPUTMODECOMPARTMENT,
      GUID_TFCAT_PROPSTYLE_CUSTOM,
      GUID_TFCAT_PROPSTYLE_STATIC,
      GUID_TFCAT_PROPSTYLE_STATICCOMPACT,
  };
  const auto categories = llm_ime::TsfCategories();
  Require(categories.size() == std::size(required_categories),
          "TSF category count is incorrect");
  for (const GUID& required : required_categories) {
    const bool present = std::any_of(categories.begin(), categories.end(),
                                     [&](const GUID& category) {
                                       return IsEqualGUID(category, required);
                                     });
    Require(present, "Required TSF capability category is missing");
  }
  const GUID unsupported_categories[] = {
      GUID_TFCAT_TIPCAP_WOW16,
      GUID_TFCAT_PROP_AUDIODATA,
      GUID_TFCAT_PROP_INKDATA,
  };
  for (const GUID& unsupported : unsupported_categories) {
    const bool present = std::any_of(categories.begin(), categories.end(),
                                     [&](const GUID& category) {
                                       return IsEqualGUID(category, unsupported);
                                     });
    Require(!present, "Unsupported TSF capability category was declared");
  }

  const std::wstring root_path = L"Software\\llm-ime-tests\\registration-" +
                                 std::to_wstring(GetCurrentProcessId());
  HKEY root = nullptr;
  Require(RegCreateKeyExW(HKEY_CURRENT_USER, root_path.c_str(), 0, nullptr,
                          REG_OPTION_NON_VOLATILE, KEY_READ | KEY_WRITE, nullptr,
                          &root, nullptr) == ERROR_SUCCESS,
          "Could not create isolated registry root");
  try {
    const std::wstring clsid = llm_ime::ComClsidPath();
    const std::wstring module = L"C:\\isolated\\LlmIme.dll";
    Require(SUCCEEDED(llm_ime::WriteComRegistration(root, clsid, module)),
            "Isolated COM registration failed");
    HKEY server = nullptr;
    Require(RegOpenKeyExW(root, (clsid + L"\\InprocServer32").c_str(), 0,
                          KEY_READ, &server) == ERROR_SUCCESS,
            "InprocServer32 was not created");
    Require(ReadRegistryString(server, nullptr) == module,
            "COM server path is incorrect");
    Require(ReadRegistryString(server, L"ThreadingModel") == L"Apartment",
            "COM threading model is incorrect");
    RegCloseKey(server);
    Require(SUCCEEDED(llm_ime::RemoveComRegistration(root, clsid)),
            "Isolated COM cleanup failed");
    Require(RegOpenKeyExW(root, clsid.c_str(), 0, KEY_READ, &server) !=
            ERROR_SUCCESS,
            "COM subtree remains after cleanup");
    Require(SUCCEEDED(llm_ime::RemoveComRegistration(root, clsid)),
            "COM cleanup is not idempotent");
    RegCloseKey(root);
    root = nullptr;
    Require(RegDeleteTreeW(HKEY_CURRENT_USER, root_path.c_str()) == ERROR_SUCCESS,
            "Isolated registry tree could not be deleted");
    HKEY remaining = nullptr;
    Require(RegOpenKeyExW(HKEY_CURRENT_USER, root_path.c_str(), 0, KEY_READ,
                          &remaining) != ERROR_SUCCESS,
            "Isolated registry root remains");
    RegDeleteKeyW(HKEY_CURRENT_USER, L"Software\\llm-ime-tests");
    Require(std::wstring(llm_ime::kProfileTip) ==
                L"0804:{EDF887C0-5E00-44DE-842D-EEC05C523EFF}"
                L"{98E6B856-F293-4385-B119-276A03F48C07}",
            "zh-CN profile TIP changed unexpectedly");
  } catch (...) {
    if (root != nullptr) RegCloseKey(root);
    RegDeleteTreeW(HKEY_CURRENT_USER, root_path.c_str());
    RegDeleteKeyW(HKEY_CURRENT_USER, root_path.c_str());
    throw;
  }
}

std::string ReadRequest(HANDLE pipe) {
  std::string request;
  std::array<char, 1024> buffer = {};
  while (request.find('\n') == std::string::npos) {
    DWORD bytes = 0;
    Require(ReadFile(pipe, buffer.data(), static_cast<DWORD>(buffer.size()),
                     &bytes, nullptr),
            "Worker mock pipe ReadFile failed");
    Require(bytes > 0, "Worker mock pipe reached EOF");
    request.append(buffer.data(), bytes);
    Require(request.size() <= 64 * 1024, "Worker mock request is too large");
  }
  return request;
}

void WriteResponse(HANDLE pipe, const std::string& response) {
  DWORD written = 0;
  Require(WriteFile(pipe, response.data(), static_cast<DWORD>(response.size()),
                    &written, nullptr) && written == response.size(),
          "Worker mock pipe WriteFile failed");
  FlushFileBuffers(pipe);
}

void TestPipeProbe() {
  const std::wstring path = L"\\\\.\\pipe\\llm_ime_probe_" +
                            std::to_wstring(GetCurrentProcessId());
  HANDLE pipe = CreateNamedPipeW(
      path.c_str(), PIPE_ACCESS_DUPLEX,
      PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT |
          PIPE_REJECT_REMOTE_CLIENTS,
      1, 4096, 4096, 0, nullptr);
  Require(pipe != INVALID_HANDLE_VALUE, "Probe CreateNamedPipe failed");

  std::exception_ptr server_error;
  std::thread server([&]() {
    try {
      const BOOL connected = ConnectNamedPipe(pipe, nullptr);
      Require(connected || GetLastError() == ERROR_PIPE_CONNECTED,
              "Probe mock ConnectNamedPipe failed");
      const std::string request = ReadRequest(pipe);
      Require(request.find("\"type\":\"settings\"") != std::string::npos,
              "Pipe probe did not send a session-free settings request");
      WriteResponse(pipe, "{\"punctStyle\":\"full\",\"ok\":true}\n");
    } catch (...) {
      server_error = std::current_exception();
    }
  });

  std::string response;
  std::exception_ptr client_error;
  try {
    llm_ime::PipeClient client(path, false);
    response = client.Probe(2000);
  } catch (...) {
    client_error = std::current_exception();
  }
  server.join();
  DisconnectNamedPipe(pipe);
  CloseHandle(pipe);
  if (server_error) std::rethrow_exception(server_error);
  if (client_error) std::rethrow_exception(client_error);
  Require(response.find("\"ok\":true") != std::string::npos,
          "Pipe probe response mismatch");

  bool failed = false;
  try {
    llm_ime::PipeClient missing(
        L"\\\\.\\pipe\\llm_ime_probe_missing_" +
            std::to_wstring(GetCurrentProcessId()),
        false);
    missing.Probe(300);
  } catch (...) {
    failed = true;
  }
  Require(failed, "Pipe probe against a missing pipe did not fail");
}

void TestBackendWorker() {
  const std::wstring path = L"\\\\.\\pipe\\llm_ime_worker_" +
                            std::to_wstring(GetCurrentProcessId());
  HANDLE pipe = CreateNamedPipeW(
      path.c_str(), PIPE_ACCESS_DUPLEX,
      PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT |
          PIPE_REJECT_REMOTE_CLIENTS,
      1, 4096, 4096, 0, nullptr);
  Require(pipe != INVALID_HANDLE_VALUE, "Worker CreateNamedPipe failed");

  std::exception_ptr server_error;
  std::thread server([&]() {
    try {
      const BOOL connected = ConnectNamedPipe(pipe, nullptr);
      Require(connected || GetLastError() == ERROR_PIPE_CONNECTED,
              "Worker mock ConnectNamedPipe failed");
      for (int index = 0; index < 4; ++index) {
        const std::string request = ReadRequest(pipe);
        switch (index) {
          case 0:
            Require(request.find("\"type\":\"session\"") != std::string::npos,
                    "Worker did not create a session first");
            WriteResponse(pipe, "{\"sessionId\":\"worker\",\"created\":true}\n");
            break;
          case 1:
            Require(request.find("\"type\":\"warmup\"") != std::string::npos,
                    "Worker did not warm up the session");
            WriteResponse(pipe, "{\"sessionId\":\"worker\",\"activated\":false}\n");
            break;
          case 2:
            Require(request.find("\"type\":\"candidates\"") != std::string::npos &&
                        request.find("\"keys\":\"ni\"") != std::string::npos,
                    "Worker candidate request is incorrect");
            WriteResponse(
                pipe,
                "{\"candidates\":[{\"word\":\"\xe4\xbd\xa0\","
                "\"consumedkeys\":2},{\"word\":\"\xe5\xa5\xbd\","
                "\"consumedkeys\":1}]}\n");
            break;
          case 3:
            Require(request.find("\"type\":\"commit\"") != std::string::npos &&
                        request.find("\"text\":\"\xe4\xbd\xa0\"") !=
                            std::string::npos &&
                        request.find("\"new\":true") != std::string::npos &&
                        request.find("\"update\":true") != std::string::npos,
                    "Worker commit request is incorrect");
            WriteResponse(pipe, "{\"committedText\":\"\xe4\xbd\xa0\"}\n");
            break;
        }
      }
      DisconnectNamedPipe(pipe);
    } catch (...) {
      server_error = std::current_exception();
    }
  });

  std::mutex mutex;
  std::condition_variable condition;
  std::vector<llm_ime::BackendResult> results;
  llm_ime::BackendWorker worker(
      path, [&](llm_ime::BackendResult&& result) {
        {
          std::lock_guard lock(mutex);
          results.push_back(std::move(result));
        }
        condition.notify_all();
      }, false);
  worker.Start("worker");
  worker.Warmup("worker");
  worker.RequestCandidates("worker", "ni", 7);
  worker.Commit("worker", L"你");
  {
    std::unique_lock lock(mutex);
    Require(condition.wait_for(lock, std::chrono::seconds(10),
                               [&]() { return results.size() == 4; }),
            "Worker responses timed out");
  }
  worker.Stop();
  server.join();
  CloseHandle(pipe);
  if (server_error) std::rethrow_exception(server_error);
  Require(results.size() == 4, "Worker result count mismatch");
  for (const auto& result : results) {
    Require(result.error.empty(), "Worker returned an unexpected backend error");
  }
  Require(results[2].generation == 7 && results[2].candidates.size() == 2 &&
              results[2].candidates[0].word == L"你",
          "Worker candidate parsing/generation mismatch");
}

}  // namespace

int wmain() {
  try {
    // Pin the suite to a scratch data directory: without it, a directly run exe
    // writes diagnostics into the real %LOCALAPPDATA%\llm-ime tree. ctest also
    // injects LLM_IME_DATA_DIR, so its isolation is unaffected either way.
    wchar_t suite_temp[MAX_PATH] = {};
    Require(GetTempPathW(MAX_PATH, suite_temp) > 0, "GetTempPathW failed");
    const std::filesystem::path suite_dir =
        std::filesystem::path(suite_temp) / L"llm-ime-core-tests-suite";
    std::error_code ec;
    std::filesystem::remove_all(suite_dir, ec);
    std::filesystem::create_directories(suite_dir, ec);
    Require(SetEnvironmentVariableW(L"LLM_IME_DATA_DIR", suite_dir.c_str()) != FALSE,
            "SetEnvironmentVariableW failed");
    TestConversionModeCompartment();
    TestInputState();
    TestCamelCaseEnglishGate();
    TestShiftComboTracking();
    TestLaunchDecision();
    TestCandidateWait();
    TestCandidatePaging();
    TestPartialAndPunctuation();
    TestAllPageKeys();
    TestSymbolTable();
    TestSpecialInput();
    TestAdvancedSpecialInput();
    TestInlineSymbolCandidates();
    TestProtocol();
    TestIsolatedRegistration();
    TestPipeProbe();
    TestBackendWorker();
    std::cout << "LLM IME core/state/registration/worker tests passed\n";
    return 0;
  } catch (const std::exception& error) {
    std::cerr << "Core test failed: " << error.what() << '\n';
    return 1;
  }
}
