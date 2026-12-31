// Regression test for Engine::build_prompt chat-template sizing.
//
// MiniCPM5-1B embeds a 9062-byte tokenizer.chat_template; engine.cpp used to copy it
// into a fixed char[8192] and silently fall back to plain tokenization when the
// template did not fit, dropping the <|im_start|> framing. The test fetches the
// template with the two-pass sizing documented in llama.h (the return value is the
// string length; allocate length + 1 for the NUL), applies it to a system message,
// and asserts Engine::build_prompt produces the same tokens. A model whose template
// fits in 8192 bytes (e.g. MNN-Pocket-0.3B, 2630 bytes) verifies the incumbent
// behavior is unchanged.
//
// exit 0 = pass, 1 = mismatch, 2 = usage / fixture precondition.
// usage: ime_chat_template_test <model.gguf> [cpu|igpu|npu|dgpu]
#include <cstdio>
#include <cstdlib>
#include <string>
#include <vector>

#include "device.h"
#include "engine.h"

using namespace llm_ime;

namespace {

// Production-style system prompt (mirrors the backend's prompt).
const char* kSystemPrompt =
    "你是中英文输入法引擎。把上下文的最后一段文字当作用户正在写的半句话，直接续写最可能出现的下一两个字或词，"
    "不要回答、不要解释。英文单词、品牌名和技术术语（如 nvidia、gpu、powershell）是句子里的实体：先理解它们的含义，"
    "再选择合适的中文同音词，例如「极限不在nvidia」用「不在」（位置或存在），不用「不再」（动作停止或重复）。"
    "中文候选应当符合现代汉语习惯，英文部分原样保留。";

struct Expected {
  std::vector<llama_token> tokens;
  std::string formatted;  // template output; empty when the template did not apply
};

// Two-pass fetch of tokenizer.chat_template per the llama.h contract, independent of
// engine.cpp internals: probe for the length, then re-fetch into a length + 1 buffer.
bool FetchChatTemplate(const llama_model* model, std::string* out) {
  char probe = '\0';
  const int need =
      llama_model_meta_val_str(model, "tokenizer.chat_template", &probe, sizeof(probe));
  if (need < 0) return false;
  std::string tmpl(static_cast<std::size_t>(need) + 1, '\0');
  const int got =
      llama_model_meta_val_str(model, "tokenizer.chat_template", tmpl.data(), tmpl.size());
  if (got != need) return false;
  tmpl.resize(static_cast<std::size_t>(need));
  *out = std::move(tmpl);
  return true;
}

Expected ExpectedPromptTokens(const Engine& engine, const std::string& prompt,
                              const std::string& tmpl) {
  Expected exp;
  if (tmpl.empty()) {
    exp.tokens = engine.tokenize(prompt, true, false);
    return exp;
  }
  llama_chat_message msg{"system", prompt.c_str()};
  std::string buf(prompt.size() * 2 + 512, '\0');
  int n = llama_chat_apply_template(tmpl.c_str(), &msg, 1, true, buf.data(),
                                    static_cast<int>(buf.size()));
  if (n > 0 && n > static_cast<int>(buf.size())) {
    buf.resize(static_cast<std::size_t>(n));
    n = llama_chat_apply_template(tmpl.c_str(), &msg, 1, true, buf.data(),
                                  static_cast<int>(buf.size()));
  }
  if (n <= 0) {
    exp.tokens = engine.tokenize(prompt, true, false);
    return exp;
  }
  buf.resize(static_cast<std::size_t>(n));
  exp.formatted = buf;
  exp.tokens = engine.tokenize(buf, true, true);
  return exp;
}

void DumpTokens(const Engine& engine, const char* label,
                const std::vector<llama_token>& tokens, std::size_t max) {
  std::printf("%s (%zu tokens):\n", label, tokens.size());
  for (std::size_t i = 0; i < tokens.size() && i < max; ++i) {
    std::printf("  [%zu] %d '%s'\n", i, tokens[i], engine.token_piece(tokens[i]).c_str());
  }
}

}  // namespace

int main(int argc, char** argv) {
  if (argc < 2) {
    std::fprintf(stderr, "usage: ime_chat_template_test <model.gguf> [cpu|igpu|npu|dgpu]\n");
    return 2;
  }
  const std::string model_path = argv[1];
  DeviceKind kind = DeviceKind::Cpu;
  if (argc >= 3) {
    const std::string d = argv[2];
    if (d == "igpu") kind = DeviceKind::IGpu;
    else if (d == "npu") kind = DeviceKind::Npu;
    else if (d == "dgpu") kind = DeviceKind::DGpu;
    else if (d != "cpu") {
      std::fprintf(stderr, "chat_template_test: unknown device '%s'\n", d.c_str());
      return 2;
    }
  }

  llama_backend_init();

  // Second model handle used only as a metadata reference: Engine keeps llama_model*
  // private, and the expectation must not depend on engine.cpp internals.
  llama_model* ref_model =
      llama_model_load_from_file(model_path.c_str(), llama_model_default_params());
  if (!ref_model) {
    std::fprintf(stderr, "chat_template_test: reference model load failed: %s\n",
                 model_path.c_str());
    llama_backend_free();
    return 1;
  }

  std::string tmpl;
  const bool has_template = FetchChatTemplate(ref_model, &tmpl);

  EngineOptions opt;
  opt.model_path = model_path;
  opt.device = SelectDevice(kind);
  opt.context_size = 512;
  Engine engine;
  if (!engine.load(opt)) {
    std::fprintf(stderr, "chat_template_test: engine load failed\n");
    llama_model_free(ref_model);
    llama_backend_free();
    return 1;
  }

  const std::string prompt = kSystemPrompt;
  std::printf("model: %s\n", model_path.c_str());
  std::printf("device: %s\n", DeviceKindName(opt.device.kind));
  if (!has_template) {
    std::printf("tokenizer.chat_template: absent\n");
  } else {
    std::printf("tokenizer.chat_template: %zu bytes (%s)\n", tmpl.size(),
                tmpl.size() > 8192 ? "exceeds the legacy 8192-byte buffer"
                                   : "fits the legacy 8192-byte buffer");
  }

  const Expected exp = ExpectedPromptTokens(engine, prompt, has_template ? tmpl : std::string());
  const std::vector<llama_token> plain = engine.tokenize(prompt, true, false);
  const std::vector<llama_token> actual = engine.build_prompt(prompt);

  std::printf("build_prompt: %zu tokens; expected: %zu tokens (template applied: %s); "
              "plain fallback: %zu tokens\n",
              actual.size(), exp.tokens.size(), exp.formatted.empty() ? "no" : "yes",
              plain.size());

  int failures = 0;
  if (actual != exp.tokens) {
    ++failures;
    std::fprintf(stderr, "chat_template_test: build_prompt differs from the "
                         "template-applied expectation\n");
    DumpTokens(engine, "actual", actual, 10);
    DumpTokens(engine, "expected", exp.tokens, 10);
  }
  if (has_template && !exp.formatted.empty() && exp.tokens == plain) {
    ++failures;
    std::fprintf(stderr, "chat_template_test: template application is token-identical to the "
                         "plain fallback; the fixture does not discriminate\n");
  }
  if (has_template && exp.formatted.empty()) {
    std::printf("note: llama_chat_apply_template rejected the template; "
                "expected the plain fallback\n");
  }

  engine.unload();
  llama_model_free(ref_model);
  llama_backend_free();

  if (failures) return 1;
  std::printf("chat_template_test: OK\n");
  return 0;
}