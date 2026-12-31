#include "charset.h"

#include <cstdio>
#include <fstream>
#include <sstream>
#include <unordered_set>

#include "utf8.h"

namespace llm_ime {
namespace {

bool LoadTable(const std::string& path, std::unordered_map<std::string, std::string>& out) {
  std::ifstream in(path, std::ios::binary);
  if (!in) return false;
  std::string line;
  while (std::getline(in, line)) {
    if (!line.empty() && line.back() == '\r') line.pop_back();
    if (line.empty() || line[0] == '#') continue;
    const std::size_t tab = line.find('\t');
    if (tab == std::string::npos || tab == 0) continue;
    out[line.substr(0, tab)] = line.substr(tab + 1);
  }
  return true;
}

}  // namespace

bool CharsetConverter::load(const std::string& assets_dir) {
  const std::string dir = assets_dir + "/charset/";
  const bool t2s = LoadTable(dir + "t2s.tsv", t2s_);
  const bool s2t = LoadTable(dir + "s2t.tsv", s2t_);
  if (!t2s || !s2t) {
    std::fprintf(stderr, "charset: conversion tables missing under %s\n", dir.c_str());
    loaded_ = false;
    return false;
  }
  loaded_ = true;
  return true;
}

const std::unordered_map<std::string, std::string>* CharsetConverter::table_for(
    const std::string& mode) const {
  if (mode == "simplified") return &t2s_;
  if (mode == "traditional") return &s2t_;
  return nullptr;
}

std::string CharsetConverter::convert_with(
    const std::unordered_map<std::string, std::string>& table, const std::string& word) const {
  auto exact = table.find(word);
  if (exact != table.end()) return exact->second;
  std::string out;
  out.reserve(word.size());
  for (const auto& ch : Utf8Chars(word)) {
    auto it = table.find(ch);
    out += it != table.end() ? it->second : ch;
  }
  return out;
}

std::string CharsetConverter::convert(const std::string& mode, const std::string& word) const {
  if (!loaded_ || word.empty()) return word;
  const auto* table = table_for(mode);
  if (table == nullptr) return word;
  auto& cache = mode == "simplified" ? cache_t2s_ : cache_s2t_;
  auto it = cache.find(word);
  if (it != cache.end()) return it->second;
  std::string converted = convert_with(*table, word);
  cache.emplace(word, converted);
  return converted;
}

void CharsetConverter::convert_candidates(const std::string& mode,
                                          std::vector<Candidate>& candidates) const {
  if (!loaded_ || mode == "off" || table_for(mode) == nullptr) return;
  std::unordered_set<std::string> seen;
  std::vector<Candidate> out;
  out.reserve(candidates.size());
  for (auto& candidate : candidates) {
    std::string word = convert(mode, candidate.word);
    if (!seen.insert(word).second) continue;
    if (word != candidate.word) candidate.word = std::move(word);
    out.push_back(std::move(candidate));
  }
  candidates = std::move(out);
}

}  // namespace llm_ime