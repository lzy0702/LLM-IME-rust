#pragma once

#include <Windows.h>

#include <span>
#include <string>

namespace llm_ime {

std::span<const GUID> TsfCategories();
std::wstring ComClsidPath();
HRESULT WriteComRegistration(HKEY classes_root,
                             const std::wstring& clsid_path,
                             const std::wstring& module_path);
HRESULT RemoveComRegistration(HKEY classes_root,
                              const std::wstring& clsid_path);

}  // namespace llm_ime
