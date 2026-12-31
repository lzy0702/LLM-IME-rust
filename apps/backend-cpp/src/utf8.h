#pragma once

#include <cstddef>
#include <string>
#include <vector>

namespace llm_ime {

// Split a UTF-8 string into its codepoints, each returned as a UTF-8 substring.
std::vector<std::string> Utf8Chars(const std::string& s);
std::size_t Utf8Length(const std::string& s);

std::u32string Utf8ToUtf32(const std::string& s);
std::string Utf32ToUtf8(const std::u32string& s);

std::string Utf8FromWide(const std::wstring& w);
std::wstring WideFromUtf8(const std::string& s);

// Replaces invalid UTF-8 sequences with U+FFFD so JSON output stays valid.
std::string Utf8Sanitize(const std::string& s);

}  // namespace llm_ime
