#pragma once

#include "llm_ime/input_state.h"

namespace llm_ime {

std::vector<Candidate> QuerySymbolCandidates(SpecialInputMode mode,
                                             std::string_view query,
                                             std::size_t consumed_keys);
std::vector<Candidate> QuerySymbolCategoryCandidates(std::string_view category,
                                                      std::size_t consumed_keys);
std::vector<Candidate> MergeInlineSymbolCandidates(
    std::string_view raw_keys, std::vector<Candidate> backend_candidates,
    bool enabled = true);

}  // namespace llm_ime
