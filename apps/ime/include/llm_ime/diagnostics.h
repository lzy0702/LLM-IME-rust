#pragma once

#include <Windows.h>

#include <string>
#include <string_view>

namespace llm_ime {

inline constexpr wchar_t kDiagnosticLogFileName[] = L"frontend.log";
inline constexpr wchar_t kDiagnosticPreviousLogFileName[] = L"frontend.log.1";

void WriteDiagnostic(std::wstring_view message) noexcept;
std::wstring FormatDiagnosticHresult(HRESULT hr);

}  // namespace llm_ime
