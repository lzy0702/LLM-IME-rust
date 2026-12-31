#pragma once

#include <Windows.h>

#include <cstddef>
#include <cstdint>
#include <string>
#include <string_view>
#include <vector>

namespace llm_ime {

struct Candidate {
  std::wstring word;
  std::size_t consumed_keys = 0;
  double score = 0.0;
  bool local = false;
  bool informational = false;
};

enum class PunctStyle { Full, Half, Auto };
enum class CharsetMode { Off, Simplified, Traditional };
enum class InputPhase { Disabled, Empty, Composing, Selecting, Committing };
enum class SpecialInputMode { None, Symbols, Numbers };
enum class KeyAction {
  Pass,
  StartSpecial,
  Append,
  Backspace,
  CommitCandidate,
  CommitRaw,
  CommitPunctuation,
  Cancel,
  PagePrevious,
  PageNext,
};

struct KeyModifiers {
  bool control = false;
  bool alt = false;
  bool win = false;
  bool shift = false;
  wchar_t character = 0;
};

struct KeyDecision {
  KeyAction action = KeyAction::Pass;
  SpecialInputMode special_mode = SpecialInputMode::None;
  char ascii = 0;
  std::size_t candidate_index = 0;
  std::size_t consumed_keys = 0;
  std::wstring commit_text;
  std::wstring learning_text;
  std::wstring punctuation;

  bool eaten() const { return action != KeyAction::Pass; }
  bool requests_candidates() const {
    return action == KeyAction::Append || action == KeyAction::Backspace;
  }
};

class InputStateMachine final {
 public:
  KeyDecision PreviewKey(WPARAM key, const KeyModifiers& modifiers) const;
  KeyDecision PreviewCandidate(std::size_t candidate_index) const;
  void Apply(const KeyDecision& decision);
  bool ApplyCandidates(std::uint64_t generation, std::string_view keys,
                       const std::vector<Candidate>& candidates);
  bool SetOffline(std::uint64_t generation, std::string_view keys);
  void Cancel();
  void ClearCandidates();

  void set_enabled(bool enabled);
  void set_ascii_mode(bool ascii_mode) { ascii_mode_ = ascii_mode; }
  void set_page_size(std::size_t page_size);
  void set_page_keys(bool page_up_down, bool minus_equal,
                     bool comma_period = true, bool brackets = false);
  void set_punct_style(PunctStyle style) { punct_style_ = style; }
  // M33 camelCaseEnglish arrives with the polled backend settings; the key
  // preview only reads this in-memory flag.
  void set_camel_case_english(bool enabled) { camel_case_english_ = enabled; }
  bool SelectCandidateForDisplay(std::size_t candidate_index);
  bool SetPageStartForDisplay(std::size_t page_start);

  InputPhase phase() const { return phase_; }
  bool enabled() const { return enabled_; }
  bool ascii_mode() const { return ascii_mode_; }
  bool offline() const { return offline_; }
  bool loading() const { return loading_; }
  PunctStyle punct_style() const { return punct_style_; }
  SpecialInputMode special_mode() const { return special_mode_; }
  bool last_commit_ascii() const { return last_commit_ascii_; }
  bool last_commit_digit() const { return last_commit_digit_; }
  bool composing() const {
    return phase_ == InputPhase::Composing || phase_ == InputPhase::Selecting;
  }
  bool has_fresh_candidates() const { return HasFreshCandidates(); }
  const std::string& raw_keys() const { return raw_keys_; }
  const std::vector<Candidate>& candidates() const { return candidates_; }
  std::size_t page_size() const { return page_size_; }
  std::size_t page_start() const { return page_start_; }
  std::size_t selected_index() const { return selected_index_; }
  std::size_t page_count() const;
  std::uint64_t generation() const { return generation_; }

 private:
  bool HasFreshCandidates() const;
  KeyDecision CommitRaw(WPARAM suffix = 0) const;
  KeyDecision PreviewPunctuation(wchar_t character) const;
  void ResetAfterCommit();
  void UpdateCommitHistory(std::wstring_view text);

  bool enabled_ = true;
  bool ascii_mode_ = false;
  bool offline_ = false;
  bool loading_ = false;
  bool page_up_down_enabled_ = true;
  bool minus_equal_enabled_ = true;
  bool comma_period_enabled_ = true;
  bool brackets_enabled_ = false;
  bool camel_case_english_ = false;
  PunctStyle punct_style_ = PunctStyle::Full;
  bool last_commit_ascii_ = false;
  bool last_commit_digit_ = false;
  bool single_quote_open_ = false;
  bool double_quote_open_ = false;
  InputPhase phase_ = InputPhase::Empty;
  SpecialInputMode special_mode_ = SpecialInputMode::None;
  std::string raw_keys_;
  std::vector<Candidate> candidates_;
  std::size_t page_size_ = 9;
  std::size_t page_start_ = 0;
  std::size_t selected_index_ = 0;
  std::uint64_t generation_ = 0;
  std::uint64_t candidates_generation_ = 0;
};

}  // namespace llm_ime
