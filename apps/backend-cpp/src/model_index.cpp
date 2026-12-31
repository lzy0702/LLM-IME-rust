#include "model_index.h"

#include <algorithm>
#include <unordered_set>

#include "utf8.h"

namespace llm_ime {
namespace {

// Port of ziid_in_ziid: match the token's per-character readings against the input
// pinyin prefix, returning the matched input interpretations (or empty on mismatch).
std::vector<ZiIndAndKey> ZiidInZiid(const ZiIndL& input,
                                    const std::vector<std::vector<std::string>>& token_py) {
  std::vector<ZiIndAndKey> matched;
  if (input.size() < token_py.size()) return {};
  for (std::size_t i = 0; i < token_py.size(); ++i) {
    const auto& input_group = input[i];
    bool found = false;
    for (const auto& reading : token_py[i]) {
      for (const auto& x : input_group) {
        if (x.ind == reading || x.ind == "*") {
          matched.push_back(x);
          found = true;
          break;
        }
      }
      if (found) break;
    }
    if (!found) return {};
  }
  return matched;
}

}  // namespace

void ModelIndex::build(const Engine& engine, const CharIndex& ci, const Dict& dict) {
  token_pinyin_.clear();
  first_pinyin_token_.clear();
  token_text_.clear();
  token_prior_.clear();
  const int n = engine.n_vocab();
  for (int token = 0; token < n; ++token) {
    std::string piece = engine.token_piece(token);
    if (piece.empty()) continue;
    piece = Utf8Sanitize(piece);
    token_text_[token] = piece;
    auto chars = Utf8Chars(piece);
    token_prior_[token] = dict.char_frequency(chars.empty() ? "" : chars[0]);
    auto pinyins = ci.trans(piece);
    if (pinyins.empty()) continue;
    token_pinyin_[token] = pinyins;
    for (const auto& fp : pinyins[0]) {
      first_pinyin_token_[fp].push_back(token);
    }
  }
}

const std::string& ModelIndex::token_text(llama_token token) const {
  static const std::string kEmpty;
  auto it = token_text_.find(token);
  return it != token_text_.end() ? it->second : kEmpty;
}

double ModelIndex::pinyin_mass(const std::string& ind, const std::vector<float>& probs) const {
  auto it = first_pinyin_token_.find(ind);
  if (it == first_pinyin_token_.end()) return 0.0;
  double mass = 0.0;
  for (llama_token token : it->second) {
    if (token >= 0 && static_cast<std::size_t>(token) < probs.size()) {
      mass += probs[token];
    }
  }
  return mass;
}

std::vector<llama_token> ModelIndex::group_tokens_for(const std::vector<std::string>& inds,
                                                      std::size_t max_tokens) const {
  std::unordered_set<llama_token> seen;
  std::vector<llama_token> out;
  for (const auto& ind : inds) {
    auto it = first_pinyin_token_.find(ind);
    if (it == first_pinyin_token_.end()) continue;
    for (llama_token token : it->second) {
      if (seen.insert(token).second) out.push_back(token);
    }
  }
  if (out.size() <= max_tokens) return out;
  std::sort(out.begin(), out.end(), [&](llama_token a, llama_token b) {
    auto pa = token_prior_.find(a), pb = token_prior_.find(b);
    double va = pa != token_prior_.end() ? pa->second : 0;
    double vb = pb != token_prior_.end() ? pb->second : 0;
    return va > vb;
  });
  out.resize(max_tokens);
  return out;
}

std::vector<ModelIndex::Match> ModelIndex::filter_by_pinyin(
    const ZiIndL& input, const std::vector<float>& probs) const {
  std::vector<Match> result;
  if (input.empty() || probs.empty()) return result;

  std::unordered_set<llama_token> candidate_tokens;
  for (const auto& alt : input[0]) {
    auto it = first_pinyin_token_.find(alt.ind);
    if (it != first_pinyin_token_.end()) {
      candidate_tokens.insert(it->second.begin(), it->second.end());
    }
  }

  double score_sum = 0;
  for (llama_token token : candidate_tokens) {
    if (token < 0 || static_cast<std::size_t>(token) >= probs.size()) continue;
    double prob = probs[token];
    auto tit = token_text_.find(token);
    if (tit == token_text_.end() || tit->second.empty()) continue;
    const std::string& text = tit->second;
    char first = text[0];
    if (first == '\t' || first == '\n' || first == ' ') continue;
    auto pit = token_pinyin_.find(token);
    if (pit == token_pinyin_.end()) continue;
    auto matched = ZiidInZiid(input, pit->second);
    if (matched.empty()) continue;
    if (text == matched[0].ind) continue;  // exclude partial English literals
    Match m;
    m.token = token;
    m.py = std::move(matched);
    m.prob = prob;
    m.text = text;
    score_sum += prob;
    result.push_back(std::move(m));
  }
  if (score_sum > 0) {
    for (auto& m : result) m.prob /= score_sum;
  }
  std::sort(result.begin(), result.end(),
            [](const Match& a, const Match& b) { return a.prob > b.prob; });

  // Long-word-first: when the top token is not dominant, promote the longest match.
  if (!result.empty() && result[0].prob < 0.9) {
    std::size_t max_len = 0;
    std::size_t long_idx = 0;
    for (std::size_t i = 0; i < result.size(); ++i) {
      if (result[i].py.size() > max_len) {
        max_len = result[i].py.size();
        long_idx = i;
      }
    }
    if (max_len > 1 && long_idx != 0) {
      Match longest = std::move(result[long_idx]);
      result.erase(result.begin() + long_idx);
      result.insert(result.begin(), std::move(longest));
    }
  }
  return result;
}

}  // namespace llm_ime
