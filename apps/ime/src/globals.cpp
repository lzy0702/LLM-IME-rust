#include "llm_ime/globals.h"

namespace llm_ime {

HMODULE g_module = nullptr;
LONG g_module_refs = 0;

void ModuleAddRef() {
  InterlockedIncrement(&g_module_refs);
}

void ModuleRelease() {
  InterlockedDecrement(&g_module_refs);
}

}  // namespace llm_ime
