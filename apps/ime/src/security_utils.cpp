#include "llm_ime/security_utils.h"

#include <AccCtrl.h>
#include <aclapi.h>
#include <DbgHelp.h>
#include <sddl.h>

#include <mutex>

#include "llm_ime/runtime_paths.h"

namespace llm_ime {
namespace {

std::mutex g_crash_mutex;
ULONG g_crash_handler_count = 0;
PVOID g_crash_handler = nullptr;

HRESULT WriteMiniDump(EXCEPTION_POINTERS* exception,
                      const std::filesystem::path& output_path) {
  std::filesystem::create_directories(output_path.parent_path());
  HANDLE file = CreateFileW(output_path.c_str(), GENERIC_WRITE, 0, nullptr,
                            CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, nullptr);
  if (file == INVALID_HANDLE_VALUE) return HRESULT_FROM_WIN32(GetLastError());
  HMODULE dbghelp = LoadLibraryW(L"dbghelp.dll");
  if (dbghelp == nullptr) {
    CloseHandle(file);
    return HRESULT_FROM_WIN32(GetLastError());
  }
  const auto write_dump = reinterpret_cast<decltype(&MiniDumpWriteDump)>(
      GetProcAddress(dbghelp, "MiniDumpWriteDump"));
  HRESULT result = E_FAIL;
  if (write_dump != nullptr) {
    MINIDUMP_EXCEPTION_INFORMATION info = {};
    MINIDUMP_EXCEPTION_INFORMATION* info_pointer = nullptr;
    if (exception != nullptr) {
      info.ThreadId = GetCurrentThreadId();
      info.ExceptionPointers = exception;
      info.ClientPointers = FALSE;
      info_pointer = &info;
    }
    result = write_dump(GetCurrentProcess(), GetCurrentProcessId(), file,
                        MiniDumpNormal, info_pointer, nullptr, nullptr)
                 ? S_OK
                 : HRESULT_FROM_WIN32(GetLastError());
  }
  CloseHandle(file);
  return result;
}

LONG CALLBACK CrashFilter(EXCEPTION_POINTERS* exception) {
  try {
    const auto directory = GetDiagnosticsDirectory();
    const auto file = directory / (L"llm-ime-s" +
                                   std::to_wstring(GetRuntimeSessionId()) + L"-p" +
                                   std::to_wstring(GetCurrentProcessId()) + L"-" +
                                   std::to_wstring(GetTickCount64()) + L".dmp");
    WriteMiniDump(exception, file);
  } catch (...) {
  }
  return EXCEPTION_CONTINUE_SEARCH;
}

}  // namespace

std::wstring QueryPipeSddl(HANDLE pipe, SECURITY_INFORMATION information) {
  PSECURITY_DESCRIPTOR descriptor = nullptr;
  PWSTR text = nullptr;
  const DWORD status = GetSecurityInfo(pipe, SE_KERNEL_OBJECT, information,
                                       nullptr, nullptr, nullptr, nullptr, &descriptor);
  if (status != ERROR_SUCCESS) return {};
  std::wstring result;
  if (ConvertSecurityDescriptorToStringSecurityDescriptorW(
          descriptor, SDDL_REVISION_1, information, &text, nullptr)) {
    result = text;
  }
  if (text != nullptr) LocalFree(text);
  LocalFree(descriptor);
  return result;
}

std::wstring GetPipeSecuritySddl(HANDLE pipe) {
  if (pipe == nullptr || pipe == INVALID_HANDLE_VALUE) return {};
  std::wstring result = QueryPipeSddl(
      pipe, DACL_SECURITY_INFORMATION | SACL_SECURITY_INFORMATION |
                LABEL_SECURITY_INFORMATION);
  if (result.empty()) result = QueryPipeSddl(pipe, DACL_SECURITY_INFORMATION);
  return result;
}

HRESULT SetPipeSecuritySddl(HANDLE pipe, const std::wstring& sddl) {
  if (pipe == nullptr || pipe == INVALID_HANDLE_VALUE || sddl.empty()) {
    return E_INVALIDARG;
  }
  PSECURITY_DESCRIPTOR descriptor = nullptr;
  ULONG size = 0;
  if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(
          sddl.c_str(), SDDL_REVISION_1, &descriptor, &size)) {
    return HRESULT_FROM_WIN32(GetLastError());
  }
  PACL dacl = nullptr;
  PACL sacl = nullptr;
  BOOL dacl_present = FALSE;
  BOOL sacl_present = FALSE;
  BOOL dacl_defaulted = FALSE;
  BOOL sacl_defaulted = FALSE;
  GetSecurityDescriptorDacl(descriptor, &dacl_present, &dacl, &dacl_defaulted);
  GetSecurityDescriptorSacl(descriptor, &sacl_present, &sacl, &sacl_defaulted);
  SECURITY_INFORMATION information = DACL_SECURITY_INFORMATION;
  if (sddl.find(L"S:(") != std::wstring::npos) {
    information |= SACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;
  }
  const DWORD status = SetSecurityInfo(pipe, SE_KERNEL_OBJECT, information,
                                       nullptr, nullptr, dacl, sacl);
  LocalFree(descriptor);
  return HRESULT_FROM_WIN32(status);
}

HRESULT GrantLowPrivilegePipeAccess(HANDLE pipe) {
  return SetPipeSecuritySddl(pipe, kLowPrivilegePipeSddl);
}

void InstallCrashReporter() {
  wchar_t enabled[2] = {};
  if (GetEnvironmentVariableW(L"LLM_IME_CRASH_DUMP", enabled, 2) != 1 ||
      enabled[0] != L'1') {
    return;
  }
  std::lock_guard lock(g_crash_mutex);
  if (g_crash_handler_count == 0) {
    g_crash_handler = AddVectoredExceptionHandler(1, CrashFilter);
  }
  if (g_crash_handler != nullptr) ++g_crash_handler_count;
}

void RemoveCrashReporter() {
  std::lock_guard lock(g_crash_mutex);
  if (g_crash_handler_count == 0) return;
  if (--g_crash_handler_count == 0 && g_crash_handler != nullptr) {
    RemoveVectoredExceptionHandler(g_crash_handler);
    g_crash_handler = nullptr;
  }
}

HRESULT WriteMiniDumpForTest(const std::filesystem::path& output_path) {
  try {
    return WriteMiniDump(nullptr, output_path);
  } catch (...) {
    return E_FAIL;
  }
}

}  // namespace llm_ime
