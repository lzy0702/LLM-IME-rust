#pragma once

#include <string>
#include <string_view>
#include <vector>

#include "llm_ime/input_state.h"

namespace llm_ime {

struct CandidatesResponse {
  std::vector<Candidate> candidates;
  PunctStyle punct_style = PunctStyle::Full;
  bool has_punct_style = false;
  std::size_t total_count = 0;
};

struct FrontendSettings {
  std::size_t page_size = 9;
  std::size_t font_size = 14;
  bool page_up_down = true;
  bool minus_equal = true;
  bool comma_period = true;
  bool brackets = false;
  bool camel_case_english = false;
  PunctStyle punct_style = PunctStyle::Full;
  CharsetMode charset = CharsetMode::Off;
};

std::string Utf8FromWide(std::wstring_view value);
std::wstring WideFromUtf8(std::string_view value);
std::vector<Candidate> ParseCandidatesResponse(std::string_view json);
CandidatesResponse ParseCandidatesResponseEx(std::string_view response);
FrontendSettings ParseFrontendSettings(std::string_view json);
void ValidateBackendResponse(std::string_view json);

}  // namespace llm_ime
