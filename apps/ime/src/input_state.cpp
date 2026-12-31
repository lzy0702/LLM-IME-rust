#include "llm_ime/input_state.h"

#include <algorithm>
#include <cstdint>
#include <unordered_set>

namespace llm_ime {
namespace {

constexpr std::size_t kMaxRawKeys = 256;
constexpr std::size_t kMaxCandidates = 512;

KeyDecision AppendDecision(char ascii) {
  KeyDecision decision;
  decision.action = KeyAction::Append;
  decision.ascii = ascii;
  return decision;
}

std::wstring WideFromAscii(std::string_view value) {
  return std::wstring(value.begin(), value.end());
}

bool IsAsciiDigit(wchar_t ch) {
  return ch >= L'0' && ch <= L'9';
}

bool IsAsciiLetter(wchar_t ch) {
  return (ch >= L'a' && ch <= L'z') || (ch >= L'A' && ch <= L'Z');
}

bool IsAsciiPunctuation(wchar_t ch) {
  return ch >= 0x21 && ch <= 0x7e && !IsAsciiDigit(ch) && !IsAsciiLetter(ch);
}

std::wstring FullPunctuation(wchar_t ch, bool single_open, bool double_open) {
  switch (ch) {
    case L',': return L"，";
    case L'.': return L"。";
    case L'?': return L"？";
    case L'!': return L"！";
    case L';': return L"；";
    case L':': return L"：";
    case L'\'': return single_open ? L"’" : L"‘";
    case L'"': return double_open ? L"”" : L"“";
    case L'(': return L"（";
    case L')': return L"）";
    case L'[': return L"【";
    case L']': return L"】";
    case L'{': return L"『";
    case L'}': return L"』";
    case L'<': return L"《";
    case L'>': return L"》";
    case L'\\': return L"、";
    case L'^': return L"……";
    case L'_': return L"——";
    case L'/':
    case L'|':
    case L'`':
    case L'~':
    case L'@':
    case L'#':
    case L'$':
    case L'%':
    case L'&':
    case L'*':
    case L'-':
    case L'+':
    case L'=':
      return std::wstring(1, ch);
    default: return {};
  }
}

}  // namespace

KeyDecision InputStateMachine::PreviewKey(
    WPARAM key, const KeyModifiers& modifiers) const {
  if (!enabled_ || ascii_mode_ || modifiers.control || modifiers.alt ||
      modifiers.win) {
    return {};
  }

  const bool letter = key >= 'A' && key <= 'Z';
  if (!composing()) {
    if (letter && !modifiers.shift && (key == 'U' || key == 'V')) {
      KeyDecision decision;
      decision.action = KeyAction::StartSpecial;
      decision.special_mode = key == 'U' ? SpecialInputMode::Symbols
                                         : SpecialInputMode::Numbers;
      decision.ascii = static_cast<char>(key + 32);
      return decision;
    }
    if (letter && !modifiers.shift) return AppendDecision(static_cast<char>(key + 32));
    // M33: with the toggle on, Shift+letter joins the composition with the typed
    // upper case instead of passing through (camelCase English input).
    if (camel_case_english_ && letter && modifiers.shift) {
      return AppendDecision(static_cast<char>(key));
    }
    if (IsAsciiDigit(modifiers.character)) return PreviewPunctuation(modifiers.character);
    if (IsAsciiPunctuation(modifiers.character)) {
      return PreviewPunctuation(modifiers.character);
    }
    return {};
  }

  if (special_mode_ == SpecialInputMode::Numbers && key >= '0' && key <= '9' &&
      !modifiers.shift) {
    return AppendDecision(static_cast<char>(key));
  }
  if ((letter || key == VK_OEM_7) && !modifiers.shift) {
    if (raw_keys_.size() >= kMaxRawKeys) return CommitRaw(key);
    return AppendDecision(letter ? static_cast<char>(key + 32) : '\'');
  }
  // M33: composing + Shift+letter appends the typed upper case when the toggle is on.
  if (camel_case_english_ && letter && modifiers.shift) {
    if (raw_keys_.size() >= kMaxRawKeys) return CommitRaw(key);
    return AppendDecision(static_cast<char>(key));
  }
  if (key == VK_BACK) {
    KeyDecision decision;
    decision.action = KeyAction::Backspace;
    return decision;
  }
  if (key == VK_ESCAPE) {
    KeyDecision decision;
    decision.action = KeyAction::Cancel;
    return decision;
  }
  if (HasFreshCandidates()) {
    const bool previous =
        (page_up_down_enabled_ && key == VK_PRIOR) ||
        (minus_equal_enabled_ && key == VK_OEM_MINUS) ||
        (comma_period_enabled_ && key == VK_OEM_COMMA) ||
        (brackets_enabled_ && key == VK_OEM_4);
    const bool next =
        (page_up_down_enabled_ && key == VK_NEXT) ||
        (minus_equal_enabled_ && key == VK_OEM_PLUS) ||
        (comma_period_enabled_ && key == VK_OEM_PERIOD) ||
        (brackets_enabled_ && key == VK_OEM_6);
    if (previous || next) {
      KeyDecision decision;
      decision.action = previous ? KeyAction::PagePrevious : KeyAction::PageNext;
      return decision;
    }
  }
  if (key == VK_RETURN) return CommitRaw();
  if (key == VK_SPACE) {
    if (HasFreshCandidates()) return PreviewCandidate(selected_index_);
    return CommitRaw(VK_SPACE);
  }
  if (key >= '1' && key <= '9') {
    const std::size_t index = page_start_ + static_cast<std::size_t>(key - '1');
    if (HasFreshCandidates() && index < candidates_.size() &&
        index < page_start_ + page_size_) {
      return PreviewCandidate(index);
    }
    return CommitRaw(key);
  }
  if (IsAsciiPunctuation(modifiers.character)) {
    return PreviewPunctuation(modifiers.character);
  }
  return {};
}

KeyDecision InputStateMachine::PreviewCandidate(std::size_t candidate_index) const {
  if (!HasFreshCandidates() || candidate_index < page_start_ ||
      candidate_index >= candidates_.size() ||
      candidate_index >= page_start_ + page_size_ ||
      candidates_[candidate_index].informational) {
    return {};
  }
  KeyDecision decision;
  decision.action = KeyAction::CommitCandidate;
  decision.candidate_index = candidate_index;
  decision.consumed_keys = candidates_[candidate_index].consumed_keys;
  decision.commit_text = candidates_[candidate_index].word;
  decision.learning_text = candidates_[candidate_index].local
                               ? std::wstring()
                               : candidates_[candidate_index].word;
  return decision;
}

void InputStateMachine::Apply(const KeyDecision& decision) {
  switch (decision.action) {
    case KeyAction::Pass:
      return;
    case KeyAction::StartSpecial:
      special_mode_ = decision.special_mode;
      raw_keys_.push_back(decision.ascii);
      ++generation_;
      ClearCandidates();
      loading_ = true;
      phase_ = InputPhase::Composing;
      return;
    case KeyAction::Append:
      raw_keys_.push_back(decision.ascii);
      ++generation_;
      ClearCandidates();
      loading_ = true;
      phase_ = InputPhase::Composing;
      return;
    case KeyAction::Backspace:
      if (!raw_keys_.empty()) raw_keys_.pop_back();
      ++generation_;
      ClearCandidates();
      loading_ = !raw_keys_.empty();
      if (raw_keys_.empty()) special_mode_ = SpecialInputMode::None;
      phase_ = raw_keys_.empty() ? InputPhase::Empty : InputPhase::Composing;
      return;
    case KeyAction::CommitCandidate:
      if (decision.consumed_keys > 0 && decision.consumed_keys < raw_keys_.size()) {
        raw_keys_.erase(0, decision.consumed_keys);
        ++generation_;
        ClearCandidates();
        loading_ = true;
        phase_ = InputPhase::Composing;
        UpdateCommitHistory(decision.commit_text);
      } else {
        phase_ = InputPhase::Committing;
        UpdateCommitHistory(decision.commit_text);
        ResetAfterCommit();
      }
      return;
    case KeyAction::CommitRaw:
      phase_ = InputPhase::Committing;
      UpdateCommitHistory(decision.commit_text);
      ResetAfterCommit();
      return;
    case KeyAction::CommitPunctuation:
      phase_ = InputPhase::Committing;
      UpdateCommitHistory(decision.punctuation.empty() ? decision.commit_text
                                                       : decision.punctuation);
      if (decision.punctuation == L"‘" || decision.punctuation == L"’") {
        single_quote_open_ = !single_quote_open_;
      } else if (decision.punctuation == L"“" || decision.punctuation == L"”") {
        double_quote_open_ = !double_quote_open_;
      }
      ResetAfterCommit();
      return;
    case KeyAction::Cancel:
      ResetAfterCommit();
      return;
    case KeyAction::PagePrevious:
      if (page_start_ >= page_size_) page_start_ -= page_size_;
      selected_index_ = page_start_;
      return;
    case KeyAction::PageNext:
      if (page_start_ + page_size_ < candidates_.size()) {
        page_start_ += page_size_;
      }
      selected_index_ = std::min(page_start_, candidates_.empty() ? std::size_t{0}
                                                                : candidates_.size() - 1);
      return;
  }
}

bool InputStateMachine::ApplyCandidates(
    std::uint64_t generation, std::string_view keys,
    const std::vector<Candidate>& candidates) {
  if (!composing() || generation != generation_ || keys != raw_keys_) {
    return false;
  }

  candidates_.clear();
  std::unordered_set<std::wstring> seen;
  for (const Candidate& candidate : candidates) {
    if (candidate.consumed_keys == 0 ||
        candidate.consumed_keys > raw_keys_.size() || candidate.word.empty()) {
      continue;
    }
    const std::wstring identity =
        std::to_wstring(candidate.consumed_keys) + L"\x1f" + candidate.word;
    if (seen.insert(identity).second) {
      candidates_.push_back(candidate);
      if (candidates_.size() == kMaxCandidates) break;
    }
  }
  // Advancing the generation retires cached key previews (TextService keeps a
  // pending OnTestKeyDown decision tagged with it) that predate these results.
  ++generation_;
  candidates_generation_ = generation_;
  offline_ = false;
  loading_ = false;
  page_start_ = 0;
  selected_index_ = 0;
  phase_ = candidates_.empty() ? InputPhase::Composing : InputPhase::Selecting;
  return true;
}

bool InputStateMachine::SetOffline(std::uint64_t generation,
                                   std::string_view keys) {
  if (!composing() || generation != generation_ || keys != raw_keys_) {
    return false;
  }
  ClearCandidates();
  candidates_generation_ = generation;
  offline_ = true;
  phase_ = InputPhase::Composing;
  return true;
}

void InputStateMachine::Cancel() {
  if (composing() || phase_ == InputPhase::Committing) ResetAfterCommit();
}

void InputStateMachine::ClearCandidates() {
  candidates_.clear();
  candidates_generation_ = 0;
  page_start_ = 0;
  selected_index_ = 0;
  offline_ = false;
  loading_ = false;
  if (phase_ == InputPhase::Selecting) phase_ = InputPhase::Composing;
}

void InputStateMachine::set_enabled(bool enabled) {
  enabled_ = enabled;
  if (!enabled_) {
    Cancel();
    phase_ = InputPhase::Disabled;
  } else if (phase_ == InputPhase::Disabled) {
    phase_ = InputPhase::Empty;
  }
}

void InputStateMachine::set_page_size(std::size_t page_size) {
  page_size_ = std::clamp<std::size_t>(page_size, 1, 9);
  page_start_ = 0;
  selected_index_ = 0;
}

void InputStateMachine::set_page_keys(bool page_up_down, bool minus_equal,
                                      bool comma_period, bool brackets) {
  page_up_down_enabled_ = page_up_down;
  minus_equal_enabled_ = minus_equal;
  comma_period_enabled_ = comma_period;
  brackets_enabled_ = brackets;
}

bool InputStateMachine::SelectCandidateForDisplay(std::size_t candidate_index) {
  if (!HasFreshCandidates() || candidate_index >= candidates_.size()) return false;
  selected_index_ = candidate_index;
  page_start_ = (candidate_index / page_size_) * page_size_;
  return true;
}

bool InputStateMachine::SetPageStartForDisplay(std::size_t page_start) {
  if (!HasFreshCandidates() || page_start >= candidates_.size() ||
      page_start % page_size_ != 0) {
    return false;
  }
  page_start_ = page_start;
  selected_index_ = page_start;
  return true;
}

std::size_t InputStateMachine::page_count() const {
  return candidates_.empty() ? 0 : (candidates_.size() + page_size_ - 1) / page_size_;
}

bool InputStateMachine::HasFreshCandidates() const {
  return !candidates_.empty() && candidates_generation_ == generation_;
}

KeyDecision InputStateMachine::PreviewPunctuation(wchar_t character) const {
  const bool digit = IsAsciiDigit(character);
  const bool ascii = digit || punct_style_ == PunctStyle::Half ||
                     (punct_style_ == PunctStyle::Auto && last_commit_ascii_) ||
                     (character == L'.' && !composing() && last_commit_digit_);
  std::wstring punctuation = ascii ? std::wstring(1, character)
                                   : FullPunctuation(character, single_quote_open_,
                                                     double_quote_open_);
  if (punctuation.empty()) return {};

  KeyDecision decision;
  decision.action = KeyAction::CommitPunctuation;
  decision.punctuation = punctuation;
  decision.commit_text = WideFromAscii(raw_keys_);
  if (!digit && HasFreshCandidates()) {
    const Candidate& selected = candidates_[selected_index_];
    if (selected.consumed_keys == raw_keys_.size()) {
      decision.consumed_keys = selected.consumed_keys;
      decision.learning_text = selected.word;
      decision.commit_text = selected.word;
    }
  }
  decision.commit_text += punctuation;
  return decision;
}

KeyDecision InputStateMachine::CommitRaw(WPARAM suffix) const {
  KeyDecision decision;
  decision.action = KeyAction::CommitRaw;
  decision.commit_text = WideFromAscii(raw_keys_);
  if (suffix == VK_SPACE) {
    decision.commit_text.push_back(L' ');
  } else if (suffix >= '1' && suffix <= '9') {
    decision.commit_text.push_back(static_cast<wchar_t>(suffix));
  } else if (suffix >= 'A' && suffix <= 'Z') {
    // M33: the camelCase toggle keeps the typed upper-case suffix (main lowercases).
    decision.commit_text.push_back(
        static_cast<wchar_t>(camel_case_english_ ? suffix : suffix + 32));
  } else if (suffix == VK_OEM_7) {
    decision.commit_text.push_back(L'\'');
  }
  return decision;
}

void InputStateMachine::UpdateCommitHistory(std::wstring_view text) {
  while (!text.empty() && (text.back() == L' ' || text.back() == L'\t' ||
                           text.back() == L'\r' || text.back() == L'\n')) {
    text.remove_suffix(1);
  }
  if (text.empty()) {
    last_commit_ascii_ = false;
    last_commit_digit_ = false;
    return;
  }
  const wchar_t last = text.back();
  last_commit_digit_ = IsAsciiDigit(last);
  last_commit_ascii_ = last_commit_digit_ || IsAsciiLetter(last);
}

void InputStateMachine::ResetAfterCommit() {
  ++generation_;
  special_mode_ = SpecialInputMode::None;
  raw_keys_.clear();
  ClearCandidates();
  phase_ = enabled_ ? InputPhase::Empty : InputPhase::Disabled;
}

}  // namespace llm_ime
