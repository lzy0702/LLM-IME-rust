#include <Windows.h>
#include <msctf.h>
#include <wrl/client.h>

#include <array>
#include <iterator>
#include <new>
#include <string>

#include "llm_ime/diagnostics.h"
#include "llm_ime/globals.h"
#include "llm_ime/registration.h"

namespace llm_ime {

std::span<const GUID> TsfCategories() {
  static const GUID categories[] = {
      GUID_TFCAT_CATEGORY_OF_TIP,
      GUID_TFCAT_TIP_KEYBOARD,
      GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER,
      GUID_TFCAT_DISPLAYATTRIBUTEPROPERTY,
      GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT,
      GUID_TFCAT_TIPCAP_UIELEMENTENABLED,
      GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT,
      GUID_TFCAT_TIPCAP_COMLESS,
      GUID_TFCAT_TIPCAP_SECUREMODE,
      GUID_TFCAT_TIPCAP_INPUTMODECOMPARTMENT,
      GUID_TFCAT_PROPSTYLE_CUSTOM,
      GUID_TFCAT_PROPSTYLE_STATIC,
      GUID_TFCAT_PROPSTYLE_STATICCOMPACT,
  };
  return categories;
}

namespace {

using Microsoft::WRL::ComPtr;

class ComApartment final {
 public:
  ComApartment() {
    hr_ = CoInitializeEx(nullptr,
                         COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    if (hr_ == RPC_E_CHANGED_MODE) {
      hr_ = S_OK;
      return;
    }
    initialized_ = SUCCEEDED(hr_);
  }

  ~ComApartment() {
    if (initialized_) CoUninitialize();
  }

  HRESULT hr() const { return hr_; }

 private:
  HRESULT hr_ = E_FAIL;
  bool initialized_ = false;
};

HRESULT SetRegistryString(HKEY key, const wchar_t* name,
                          const std::wstring& value) {
  const LSTATUS status = RegSetValueExW(
      key, name, 0, REG_SZ, reinterpret_cast<const BYTE*>(value.c_str()),
      static_cast<DWORD>((value.size() + 1) * sizeof(wchar_t)));
  return HRESULT_FROM_WIN32(status);
}

HRESULT GetModulePath(std::wstring* path) {
  if (path == nullptr) return E_POINTER;
  std::array<wchar_t, 32768> buffer = {};
  const DWORD length =
      GetModuleFileNameW(g_module, buffer.data(), static_cast<DWORD>(buffer.size()));
  if (length == 0) return HRESULT_FROM_WIN32(GetLastError());
  if (length >= buffer.size()) return HRESULT_FROM_WIN32(ERROR_INSUFFICIENT_BUFFER);
  path->assign(buffer.data(), length);
  return S_OK;
}

HRESULT RemoveLegacyTsfRootEnable() {
  wchar_t clsid[39] = {};
  if (StringFromGUID2(kTextServiceClsid, clsid, ARRAYSIZE(clsid)) == 0) {
    return E_FAIL;
  }
  const std::wstring path = L"SOFTWARE\\Microsoft\\CTF\\TIP\\" + std::wstring(clsid);
  const LSTATUS status = RegDeleteKeyValueW(HKEY_LOCAL_MACHINE, path.c_str(), L"Enable");
  if (status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND) return S_OK;
  return HRESULT_FROM_WIN32(status);
}

HRESULT RegisterTsf() {
  ComPtr<ITfCategoryMgr> category_mgr;
  HRESULT hr = CoCreateInstance(CLSID_TF_CategoryMgr, nullptr,
                                CLSCTX_INPROC_SERVER,
                                IID_PPV_ARGS(&category_mgr));
  if (FAILED(hr)) return hr;

  for (const GUID& category : TsfCategories()) {
    hr = category_mgr->RegisterCategory(kTextServiceClsid, category,
                                        kTextServiceClsid);
    if (FAILED(hr)) return hr;
  }

  std::wstring module_path;
  hr = GetModulePath(&module_path);
  if (FAILED(hr)) return hr;

  ComPtr<ITfInputProcessorProfileMgr> profile_mgr;
  hr = CoCreateInstance(CLSID_TF_InputProcessorProfiles, nullptr,
                        CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&profile_mgr));
  if (FAILED(hr)) return hr;

  const LANGID langid = MAKELANGID(LANG_CHINESE, SUBLANG_CHINESE_SIMPLIFIED);
  hr = profile_mgr->RegisterProfile(
      kTextServiceClsid, langid, kProfileGuid, kTextServiceDescription,
      static_cast<ULONG>(std::size(kTextServiceDescription) - 1),
      module_path.c_str(), static_cast<ULONG>(module_path.size()),
      kProfileIconIndex, nullptr, 0, FALSE, 0);
  WriteDiagnostic(L"registration modernProfile hr=" + FormatDiagnosticHresult(hr));
  if (FAILED(hr)) return hr;

  ComPtr<ITfInputProcessorProfiles> legacy_profiles;
  hr = profile_mgr.As(&legacy_profiles);
  if (FAILED(hr)) {
    WriteDiagnostic(L"registration legacyProfiles hr=" +
                    FormatDiagnosticHresult(hr));
  } else {
    const HRESULT add_hr = legacy_profiles->AddLanguageProfile(
        kTextServiceClsid, langid, kProfileGuid, kTextServiceDescription,
        static_cast<ULONG>(std::size(kTextServiceDescription) - 1),
        module_path.c_str(), static_cast<ULONG>(module_path.size()),
        kProfileIconIndex);
    WriteDiagnostic(L"registration legacyProfile hr=" +
                    FormatDiagnosticHresult(add_hr));
  }

  ComPtr<ITfInputProcessorProfilesEx> profiles_ex;
  hr = profile_mgr.As(&profiles_ex);
  if (FAILED(hr)) {
    WriteDiagnostic(L"registration profileDisplayName hr=" +
                    FormatDiagnosticHresult(hr));
  } else {
    hr = profiles_ex->SetLanguageProfileDisplayName(
        kTextServiceClsid, langid, kProfileGuid, module_path.c_str(),
        static_cast<ULONG>(module_path.size()), kProfileDisplayNameResourceId);
    WriteDiagnostic(L"registration profileDisplayName hr=" +
                    FormatDiagnosticHresult(hr));
  }
  const HRESULT cleanup_hr = RemoveLegacyTsfRootEnable();
  WriteDiagnostic(L"registration legacyRootEnable hr=" +
                  FormatDiagnosticHresult(cleanup_hr));
  return S_OK;
}

HRESULT UnregisterTsf() {
  HRESULT result = S_OK;
  ComPtr<ITfInputProcessorProfileMgr> profile_mgr;
  HRESULT hr = CoCreateInstance(CLSID_TF_InputProcessorProfiles, nullptr,
                                CLSCTX_INPROC_SERVER,
                                IID_PPV_ARGS(&profile_mgr));
  if (FAILED(hr)) {
    result = hr;
  } else {
    hr = profile_mgr->UnregisterProfile(
        kTextServiceClsid,
        MAKELANGID(LANG_CHINESE, SUBLANG_CHINESE_SIMPLIFIED), kProfileGuid, 0);
    if (FAILED(hr)) result = hr;
    ComPtr<ITfInputProcessorProfiles> legacy_profiles;
    const HRESULT query_hr = profile_mgr.As(&legacy_profiles);
    if (SUCCEEDED(query_hr)) {
      hr = legacy_profiles->Unregister(kTextServiceClsid);
      WriteDiagnostic(L"registration legacyUnregister hr=" +
                      FormatDiagnosticHresult(hr));
      if (FAILED(hr) && SUCCEEDED(result)) result = hr;
    }
  }
  const HRESULT cleanup_hr = RemoveLegacyTsfRootEnable();
  WriteDiagnostic(L"registration legacyRootEnable hr=" +
                  FormatDiagnosticHresult(cleanup_hr));
  if (FAILED(cleanup_hr) && SUCCEEDED(result)) result = cleanup_hr;

  ComPtr<ITfCategoryMgr> category_mgr;
  hr = CoCreateInstance(CLSID_TF_CategoryMgr, nullptr, CLSCTX_INPROC_SERVER,
                        IID_PPV_ARGS(&category_mgr));
  if (FAILED(hr)) {
    if (SUCCEEDED(result)) result = hr;
    return result;
  }
  for (const GUID& category : TsfCategories()) {
    hr = category_mgr->UnregisterCategory(kTextServiceClsid, category,
                                          kTextServiceClsid);
    if (FAILED(hr) && SUCCEEDED(result)) result = hr;
  }
  return result;
}

HRESULT RegisterComServer() {
  std::wstring module_path;
  HRESULT hr = GetModulePath(&module_path);
  if (FAILED(hr)) return hr;

  const std::wstring clsid_path = ComClsidPath();
  hr = WriteComRegistration(HKEY_CLASSES_ROOT, clsid_path, module_path);
  if (SUCCEEDED(hr)) return hr;

  // HKCR is a merged view of HKLM\Software\Classes and HKCU\Software\Classes. An
  // unelevated regsvr32 cannot write an existing HKLM-side CLSID, which used to abort
  // DllRegisterServer before RegisterTsf() ran when a CurrentUser install overwrote
  // an old AllUsers registration. Fall back to the per-user hive (it wins the merge
  // for this user) so the caller still performs the complete TSF category/profile
  // registration. If the fallback also fails, report the original HKCR error.
  const std::wstring user_classes_path = L"Software\\Classes\\" + clsid_path;
  const HRESULT fallback =
      WriteComRegistration(HKEY_CURRENT_USER, user_classes_path, module_path);
  if (FAILED(fallback)) {
    WriteDiagnostic(L"registration HKCU CLSID fallback hr=" +
                    FormatDiagnosticHresult(fallback));
    return hr;
  }
  WriteDiagnostic(L"registration HKCU CLSID fallback succeeded after " +
                  FormatDiagnosticHresult(hr));
  return S_OK;
}

HRESULT UnregisterComServer() {
  const std::wstring clsid_path = ComClsidPath();
  const std::wstring user_path = L"Software\\Classes\\" + clsid_path;
  // RemoveComRegistration treats a missing key as success, so existence must be
  // checked separately: only a shadow that was really there and is now gone may
  // short-circuit the HKCR result. Otherwise a failed HKCR removal is swallowed.
  HKEY user_key = nullptr;
  const bool user_existed =
      RegOpenKeyExW(HKEY_CURRENT_USER, user_path.c_str(), 0, KEY_READ,
                    &user_key) == ERROR_SUCCESS;
  if (user_key != nullptr) RegCloseKey(user_key);
  const HRESULT user_hr = RemoveComRegistration(HKEY_CURRENT_USER, user_path);
  const HRESULT classes_hr = RemoveComRegistration(HKEY_CLASSES_ROOT, clsid_path);
  // Remove the per-user shadow first: HKCR's HKLM-backed view may be read-only for
  // an unelevated caller, but that must not mask a successful per-user removal.
  if (user_existed && SUCCEEDED(user_hr)) return S_OK;
  if (FAILED(classes_hr)) return classes_hr;
  return user_hr;
}

}  // namespace

std::wstring ComClsidPath() {
  wchar_t value[39] = {};
  if (StringFromGUID2(kTextServiceClsid, value, ARRAYSIZE(value)) == 0) {
    return {};
  }
  return L"CLSID\\" + std::wstring(value);
}

HRESULT WriteComRegistration(HKEY classes_root,
                             const std::wstring& clsid_path,
                             const std::wstring& module_path) {
  if (classes_root == nullptr || clsid_path.empty() || module_path.empty()) {
    return E_INVALIDARG;
  }

  HKEY clsid_key = nullptr;
  LSTATUS status = RegCreateKeyExW(
      classes_root, clsid_path.c_str(), 0, nullptr, REG_OPTION_NON_VOLATILE,
      KEY_WRITE, nullptr, &clsid_key, nullptr);
  if (status != ERROR_SUCCESS) return HRESULT_FROM_WIN32(status);

  HRESULT hr = SetRegistryString(clsid_key, nullptr,
                                 L"LLM IME Text Service");
  HKEY server_key = nullptr;
  if (SUCCEEDED(hr)) {
    status = RegCreateKeyExW(classes_root,
                             (clsid_path + L"\\InprocServer32").c_str(), 0,
                             nullptr, REG_OPTION_NON_VOLATILE, KEY_WRITE,
                             nullptr, &server_key, nullptr);
    hr = HRESULT_FROM_WIN32(status);
  }
  if (SUCCEEDED(hr)) {
    hr = SetRegistryString(server_key, nullptr, module_path);
  }
  if (SUCCEEDED(hr)) {
    hr = SetRegistryString(server_key, L"ThreadingModel", L"Apartment");
  }

  if (server_key != nullptr) RegCloseKey(server_key);
  RegCloseKey(clsid_key);
  return hr;
}

HRESULT RemoveComRegistration(HKEY classes_root,
                              const std::wstring& clsid_path) {
  if (classes_root == nullptr || clsid_path.empty()) return E_INVALIDARG;
  const LSTATUS status = RegDeleteTreeW(classes_root, clsid_path.c_str());
  if (status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND) {
    return S_OK;
  }
  return HRESULT_FROM_WIN32(status);
}

}  // namespace llm_ime

STDAPI DllRegisterServer() {
  try {
    llm_ime::ComApartment apartment;
    if (FAILED(apartment.hr())) return apartment.hr();

    HRESULT hr = llm_ime::RegisterComServer();
    if (SUCCEEDED(hr)) hr = llm_ime::RegisterTsf();
    if (FAILED(hr)) {
      llm_ime::UnregisterTsf();
      llm_ime::UnregisterComServer();
    }
    return hr;
  } catch (const std::bad_alloc&) {
    return E_OUTOFMEMORY;
  } catch (...) {
    return E_FAIL;
  }
}

STDAPI DllUnregisterServer() {
  try {
    llm_ime::ComApartment apartment;
    if (FAILED(apartment.hr())) return apartment.hr();
    const HRESULT tsf_hr = llm_ime::UnregisterTsf();
    const HRESULT com_hr = llm_ime::UnregisterComServer();
    return FAILED(tsf_hr) ? tsf_hr : com_hr;
  } catch (const std::bad_alloc&) {
    return E_OUTOFMEMORY;
  } catch (...) {
    return E_FAIL;
  }
}
