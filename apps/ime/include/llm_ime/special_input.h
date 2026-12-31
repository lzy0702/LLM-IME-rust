#pragma once

#include "llm_ime/input_state.h"

namespace llm_ime {

std::vector<Candidate> QueryAdvancedSpecialCandidates(SpecialInputMode mode,
                                                      std::string_view query,
                                                      std::size_t consumed_keys);

}  // namespace llm_ime
