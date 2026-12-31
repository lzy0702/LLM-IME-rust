// M33 mixed-input camelCase regression tests: the SplitMixedInput camelCase literal
// rule (explicit ON/OFF), OFF equivalence with the main lowercase pipeline, and the
// in-memory settings value that the production 3-argument call site reads.
//
// ASCII only: the test exe compiles without /utf-8, so every literal stays ASCII.
// exit 0 = pass, 1 = failure.
#include <windows.h>

#include <cstdio>
#include <optional>
#include <string>

#include "english.h"
#include "mixed_input.h"
#include "settings.h"

using namespace llm_ime;

namespace {

int g_failures = 0;

void Check(bool ok, const char* what) {
  if (!ok) {
    ++g_failures;
    std::printf("FAIL: %s\n", what);
  }
}

void CheckEqStr(const std::string& got, const std::string& want, const char* what) {
  if (got != want) {
    ++g_failures;
    std::printf("FAIL: %s (got '%s', want '%s')\n", what, got.c_str(), want.c_str());
  }
}

// The camelCase rule and the OFF-equivalence checks need no word list: an empty
// EnglishLexicon keeps the expectations independent of the packaged dictionary.
const EnglishLexicon& Lexicon() {
  static const EnglishLexicon lex;
  return lex;
}

bool IsWholeLiteral(const MixedSplit& split, const std::string& want) {
  return split.kind == MixedSplit::Kind::Literal && split.keys == want &&
         split.segments.size() == 1 &&
         split.segments[0].kind == MixedSegment::Kind::Literal &&
         split.segments[0].text == want && split.segments[0].start == 0 &&
         split.segments[0].end == want.size();
}

bool SameSplit(const std::optional<MixedSplit>& a, const std::optional<MixedSplit>& b) {
  if (!a.has_value() != !b.has_value()) return false;
  if (!a.has_value()) return true;
  if (a->kind != b->kind || a->keys != b->keys || a->segments.size() != b->segments.size()) {
    return false;
  }
  for (std::size_t i = 0; i < a->segments.size(); ++i) {
    const MixedSegment& x = a->segments[i];
    const MixedSegment& y = b->segments[i];
    if (x.kind != y.kind || x.text != y.text || x.start != y.start || x.end != y.end ||
        x.partial != y.partial || x.syllables != y.syllables) {
      return false;
    }
  }
  return true;
}

// Explicit ON: a mixed-case [A-Za-z0-9] run stays one literal with the exact typed
// characters (leading lower and leading upper alike).
void CamelOnExplicit() {
  const char* const mixed[] = {"getUserName", "GetUserName", "XMLHttpRequest", "myVar2", "aB1"};
  for (const char* keys : mixed) {
    const auto split = SplitMixedInput(keys, Lexicon(), false, true);
    Check(split && IsWholeLiteral(*split, keys), "camel ON keeps the exact literal");
    if (split) CheckEqStr(split->segments[0].text, keys, "camel ON literal text");
  }
  // An all-upper run is not camelCase, and non-alphanumeric keys leave the camel path.
  Check(!SplitMixedInput("XML", Lexicon(), false, true), "camel ON all-upper falls through");
  Check(!SplitMixedInput("XML2", Lexicon(), false, true), "camel ON upper+digits falls through");
  Check(!SplitMixedInput("get'User", Lexicon(), false, true),
        "camel ON apostrophe in a mixed run falls through");
  // Lowercase input keeps the normal pinyin pipeline even with the toggle on.
  Check(!SplitMixedInput("nihao", Lexicon(), false, true),
        "camel ON lowercase full pinyin unchanged");
}

// Explicit OFF: upper-case keys hit the lowercase-only gate, exactly as on main.
void CamelOffExplicit() {
  const char* const upper[] = {"getUserName", "GetUserName", "XMLHttpRequest", "myVar2"};
  for (const char* keys : upper) {
    Check(!SplitMixedInput(keys, Lexicon(), false, false), "camel OFF rejects upper keys");
  }
}

// OFF must not perturb the lowercase pipeline: ON and OFF agree on every-lowercase
// input (the toggle only arms on an upper-case character).
void CamelOffEquivalence() {
  const char* const lower[] = {"hello", "nihao", "powershel", "my", "get", "username", "ni"};
  for (const char* keys : lower) {
    Check(SameSplit(SplitMixedInput(keys, Lexicon(), false, false),
                    SplitMixedInput(keys, Lexicon(), false, true)),
          "camel OFF equals ON on lowercase input");
  }
}

// Production path: the 3-argument call resolves the toggle through
// CamelCaseEnglishEnabled(), which SettingsStore keeps in memory.
void CamelSettingsDriven() {
  SetCamelCaseEnglishEnabled(false);
  Check(!SplitMixedInput("getUserName", Lexicon(), false),
        "camel default off rejects upper keys");
  SetCamelCaseEnglishEnabled(true);
  const auto split = SplitMixedInput("getUserName", Lexicon(), false);
  Check(split && IsWholeLiteral(*split, "getUserName"),
        "camel in-memory ON keeps the literal");
  SetCamelCaseEnglishEnabled(false);
  Check(!SplitMixedInput("GetUserName", Lexicon(), false),
        "camel in-memory OFF rejects upper keys");
  SetCamelCaseEnglishEnabled(true);
  Check(SplitMixedInput("XMLHttpRequest", Lexicon(), false).has_value(),
        "camel in-memory ON enables the literal");
  SetCamelCaseEnglishEnabled(false);
}

}  // namespace

int main() {
  CamelOnExplicit();
  CamelOffExplicit();
  CamelOffEquivalence();
  CamelSettingsDriven();

  if (g_failures) {
    std::printf("mixed_input_test: %d failure(s)\n", g_failures);
    return 1;
  }
  std::printf("mixed_input_test: all checks passed\n");
  return 0;
}