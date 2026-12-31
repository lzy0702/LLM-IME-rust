#include <Windows.h>
#include <OleAuto.h>
#include <ctffunc.h>
#include <ctfutb.h>
#include <msctf.h>
#include <shlwapi.h>

#include <algorithm>
#include <array>
#include <exception>
#include <iostream>
#include <stdexcept>
#include <string>
#include <thread>
#include <vector>

#include "llm_ime/globals.h"
#include "llm_ime/pipe_client.h"

namespace {

void Require(bool condition, const char* message) {
  if (!condition) throw std::runtime_error(message);
}

void CheckIconSize(HICON icon, LONG width, LONG height) {
  Require(icon != nullptr, "Mode icon is null");
  ICONINFO info = {};
  Require(GetIconInfo(icon, &info), "GetIconInfo failed");
  BITMAP bitmap = {};
  Require(GetObjectW(info.hbmColor, sizeof(bitmap), &bitmap) == sizeof(bitmap),
          "Could not read mode icon bitmap");
  Require(bitmap.bmWidth == width && bitmap.bmHeight == height,
          "Mode icon dimensions are incorrect");
  if (info.hbmColor != nullptr) DeleteObject(info.hbmColor);
  if (info.hbmMask != nullptr) DeleteObject(info.hbmMask);
}

class MenuCapture final : public ITfMenu {
 public:
  std::vector<UINT> ids;
  std::vector<DWORD> flags;

  STDMETHOD(QueryInterface)(REFIID riid, void** object) override {
    if (object == nullptr) return E_POINTER;
    *object = nullptr;
    if (IsEqualIID(riid, IID_IUnknown) || IsEqualIID(riid, IID_ITfMenu)) {
      *object = static_cast<ITfMenu*>(this);
      AddRef();
      return S_OK;
    }
    return E_NOINTERFACE;
  }
  STDMETHOD_(ULONG, AddRef)() override { return ++ref_count_; }
  STDMETHOD_(ULONG, Release)() override { return --ref_count_; }
  STDMETHOD(AddMenuItem)(UINT id, DWORD flag, HBITMAP, HBITMAP,
                         const WCHAR*, ULONG, ITfMenu**) override {
    ids.push_back(id);
    flags.push_back(flag);
    return S_OK;
  }

 private:
  ULONG ref_count_ = 1;
};

class LangBarSinkCapture final : public ITfLangBarItemSink {
 public:
  ULONG updates = 0;

  STDMETHOD(QueryInterface)(REFIID riid, void** object) override {
    if (object == nullptr) return E_POINTER;
    *object = nullptr;
    if (IsEqualIID(riid, IID_IUnknown) || IsEqualIID(riid, IID_ITfLangBarItemSink)) {
      *object = static_cast<ITfLangBarItemSink*>(this);
      AddRef();
      return S_OK;
    }
    return E_NOINTERFACE;
  }
  STDMETHOD_(ULONG, AddRef)() override { return ++ref_count_; }
  STDMETHOD_(ULONG, Release)() override { return --ref_count_; }
  STDMETHOD(OnUpdate)(DWORD) override {
    ++updates;
    return S_OK;
  }

 private:
  ULONG ref_count_ = 1;
};

void TestComExports(const wchar_t* dll_path) {
  HMODULE module = LoadLibraryW(dll_path);
  Require(module != nullptr, "LoadLibrary(LlmIme.dll) failed");

  using GetClassObject = HRESULT(STDAPICALLTYPE*)(REFCLSID, REFIID, void**);
  using CanUnload = HRESULT(STDAPICALLTYPE*)();
  const auto get_class_object = reinterpret_cast<GetClassObject>(
      GetProcAddress(module, "DllGetClassObject"));
  const auto can_unload =
      reinterpret_cast<CanUnload>(GetProcAddress(module, "DllCanUnloadNow"));
  Require(get_class_object != nullptr, "DllGetClassObject export missing");
  Require(can_unload != nullptr, "DllCanUnloadNow export missing");
  Require(GetProcAddress(module, "DllRegisterServer") != nullptr,
          "DllRegisterServer export missing");
  Require(GetProcAddress(module, "DllUnregisterServer") != nullptr,
          "DllUnregisterServer export missing");
  const std::wstring indirect_name =
      L"@" + std::wstring(dll_path) + L",-" +
      std::to_wstring(llm_ime::kProfileDisplayNameResourceId);
  wchar_t profile_display_name[64] = {};
  Require(SUCCEEDED(SHLoadIndirectString(
              indirect_name.c_str(), profile_display_name,
              static_cast<UINT>(std::size(profile_display_name)), nullptr)) &&
              wcscmp(profile_display_name, llm_ime::kTextServiceDescription) == 0,
          "SHLoadIndirectString could not resolve the profile display name");
  Require(llm_ime::kProfileIconIndex == 0 &&
              FindResourceW(module, MAKEINTRESOURCEW(1), RT_GROUP_ICON) != nullptr,
          "Profile icon index does not resolve to the first icon group");

  IClassFactory* factory = nullptr;
  Require(SUCCEEDED(get_class_object(llm_ime::kTextServiceClsid,
                                     IID_IClassFactory,
                                     reinterpret_cast<void**>(&factory))),
          "DllGetClassObject failed");
  Require(factory != nullptr, "Class factory is null");

  ITfFnConfigure* direct_configure = nullptr;
  Require(SUCCEEDED(factory->CreateInstance(
              nullptr, IID_ITfFnConfigure,
              reinterpret_cast<void**>(&direct_configure))) &&
              direct_configure != nullptr,
          "Direct COM creation of ITfFnConfigure failed");
  BSTR direct_name = nullptr;
  Require(SUCCEEDED(direct_configure->GetDisplayName(&direct_name)) &&
              direct_name != nullptr,
          "Direct ITfFnConfigure display name failed");
  SysFreeString(direct_name);
  direct_configure->Release();

  ITfTextInputProcessorEx* service = nullptr;
  Require(SUCCEEDED(factory->CreateInstance(
              nullptr, IID_ITfTextInputProcessorEx,
              reinterpret_cast<void**>(&service))),
          "CreateInstance(ITfTextInputProcessorEx) failed");

  ITfKeyEventSink* keys = nullptr;
  ITfCompositionSink* composition = nullptr;
  ITfFunctionProvider* provider = nullptr;
  ITfFnConfigure* configure = nullptr;
  Require(SUCCEEDED(service->QueryInterface(
              IID_ITfKeyEventSink, reinterpret_cast<void**>(&keys))),
          "ITfKeyEventSink query failed");
  Require(SUCCEEDED(service->QueryInterface(
              IID_ITfCompositionSink, reinterpret_cast<void**>(&composition))),
          "ITfCompositionSink query failed");
  Require(SUCCEEDED(service->QueryInterface(
              IID_ITfFunctionProvider, reinterpret_cast<void**>(&provider))),
          "ITfFunctionProvider query failed");
  Require(SUCCEEDED(service->QueryInterface(
              IID_ITfFnConfigure, reinterpret_cast<void**>(&configure))),
          "ITfFnConfigure query failed");

  const IID* sink_interfaces[] = {
      &IID_ITfThreadMgrEventSink, &IID_ITfThreadFocusSink,
      &IID_ITfCompartmentEventSink, &IID_ITfTextLayoutSink};
  for (const IID* iid : sink_interfaces) {
    IUnknown* sink = nullptr;
    Require(SUCCEEDED(service->QueryInterface(*iid, reinterpret_cast<void**>(&sink))) &&
                sink != nullptr,
            "M2 event sink query failed");
    sink->Release();
  }

  ITfDisplayAttributeProvider* display = nullptr;
  Require(SUCCEEDED(service->QueryInterface(
              IID_ITfDisplayAttributeProvider, reinterpret_cast<void**>(&display))),
          "ITfDisplayAttributeProvider query failed");
  IEnumTfDisplayAttributeInfo* attributes = nullptr;
  Require(SUCCEEDED(display->EnumDisplayAttributeInfo(&attributes)) &&
              attributes != nullptr,
          "Display attribute enumeration failed");
  ITfDisplayAttributeInfo* attribute = nullptr;
  ULONG fetched = 0;
  Require(attributes->Next(1, &attribute, &fetched) == S_OK && fetched == 1 &&
              attribute != nullptr,
          "Display attribute Next failed");
  GUID attribute_guid = GUID_NULL;
  TF_DISPLAYATTRIBUTE display_attribute = {};
  Require(SUCCEEDED(attribute->GetGUID(&attribute_guid)) &&
              IsEqualGUID(attribute_guid, llm_ime::kDisplayAttributeGuid) &&
              SUCCEEDED(attribute->GetAttributeInfo(&display_attribute)) &&
              display_attribute.bAttr == TF_ATTR_INPUT,
          "Inline preedit display attribute is incorrect");
  attribute->Release();
  attributes->Release();
  display->Release();

  ITfFnGetPreferredTouchKeyboardLayout* touch = nullptr;
  TKBLayoutType touch_type = TKBLT_UNDEFINED;
  WORD touch_langid = 0;
  Require(SUCCEEDED(service->QueryInterface(
              IID_ITfFnGetPreferredTouchKeyboardLayout,
              reinterpret_cast<void**>(&touch))) &&
              SUCCEEDED(touch->GetLayout(&touch_type, &touch_langid)) &&
              touch_type == TKBLT_OPTIMIZED && touch_langid == 0x0804,
          "Preferred touch keyboard layout failed");
  touch->Release();

  ITfLangBarItemButton* langbar = nullptr;
  ITfSource* langbar_source = nullptr;
  Require(SUCCEEDED(service->QueryInterface(
              IID_ITfLangBarItemButton, reinterpret_cast<void**>(&langbar))) &&
              SUCCEEDED(service->QueryInterface(
                  IID_ITfSource, reinterpret_cast<void**>(&langbar_source))),
          "Language bar interfaces are missing");
  TF_LANGBARITEMINFO langbar_info = {};
  BSTR langbar_text = nullptr;
  BSTR langbar_tooltip = nullptr;
  HICON langbar_icon = nullptr;
  Require(SUCCEEDED(langbar->GetInfo(&langbar_info)) &&
              IsEqualGUID(langbar_info.guidItem, GUID_LBI_INPUTMODE) &&
              langbar_info.dwStyle ==
                  (TF_LBI_STYLE_BTN_BUTTON | TF_LBI_STYLE_BTN_MENU) &&
              (langbar_info.dwStyle & TF_LBI_STYLE_SHOWNINTRAY) == 0 &&
              SUCCEEDED(langbar->GetText(&langbar_text)) &&
              langbar_text != nullptr && langbar_text[0] != L'\0' &&
              SUCCEEDED(langbar->GetTooltipString(&langbar_tooltip)) &&
              langbar_tooltip != nullptr && wcscmp(langbar_text, L"中") == 0 &&
              SUCCEEDED(langbar->GetIcon(&langbar_icon)) && langbar_icon != nullptr,
          "Language bar info/text/icon failed");
  SysFreeString(langbar_text);
  SysFreeString(langbar_tooltip);
  CheckIconSize(langbar_icon, GetSystemMetrics(SM_CXSMICON),
                GetSystemMetrics(SM_CYSMICON));

  MenuCapture menu;
  Require(SUCCEEDED(langbar->InitMenu(&menu)) && menu.ids.size() >= 9 &&
              std::find(menu.ids.begin(), menu.ids.end(), 1031u) != menu.ids.end(),
          "Language bar menu construction failed");
  Require(SUCCEEDED(langbar->OnMenuSelect(1011)) &&
              SUCCEEDED(langbar->OnMenuSelect(1021)) &&
              SUCCEEDED(langbar->OnClick(TF_LBI_CLK_LEFT, {}, nullptr)),
          "Language bar menu actions failed");
  langbar_text = nullptr;
  langbar_tooltip = nullptr;
  Require(SUCCEEDED(langbar->GetText(&langbar_text)) &&
              wcscmp(langbar_text, L"英") == 0 &&
              SUCCEEDED(langbar->GetTooltipString(&langbar_tooltip)) &&
              wcsstr(langbar_tooltip, L"简体") != nullptr,
          "Language bar state did not update after menu actions");
  SysFreeString(langbar_text);
  SysFreeString(langbar_tooltip);
  HICON english_icon = nullptr;
  Require(SUCCEEDED(langbar->GetIcon(&english_icon)) && english_icon != nullptr &&
              english_icon != langbar_icon,
          "Mode icon did not change with ASCII state");
  CheckIconSize(english_icon, GetSystemMetrics(SM_CXSMICON),
                GetSystemMetrics(SM_CYSMICON));
  DestroyIcon(langbar_icon);
  DestroyIcon(english_icon);
  Require(SUCCEEDED(langbar->OnMenuSelect(1040)) &&
              SUCCEEDED(langbar->GetTooltipString(&langbar_tooltip)) &&
              wcsstr(langbar_tooltip, L"竖排") != nullptr,
          "Language bar layout toggle failed");
  SysFreeString(langbar_tooltip);
  DWORD langbar_status = 0;
  Require(SUCCEEDED(langbar->Show(FALSE)) &&
              SUCCEEDED(langbar->GetStatus(&langbar_status)) &&
              (langbar_status & TF_LBI_STATUS_HIDDEN) != 0 &&
              SUCCEEDED(langbar->Show(TRUE)),
          "Language bar visibility status failed");
  LangBarSinkCapture item_sink;
  DWORD item_cookie = 0;
  Require(SUCCEEDED(langbar_source->AdviseSink(
              IID_ITfLangBarItemSink, &item_sink, &item_cookie)) &&
              SUCCEEDED(langbar->OnMenuSelect(1010)) && item_sink.updates > 0 &&
              SUCCEEDED(langbar_source->UnadviseSink(item_cookie)),
          "Language bar item sink refresh failed");
  langbar_source->Release();
  langbar->Release();

  BOOL eaten = TRUE;
  Require(SUCCEEDED(keys->OnKeyDown(nullptr, 'A', 0, &eaten)) && !eaten,
          "Key stub must pass input through");

  BSTR name = nullptr;
  Require(SUCCEEDED(configure->GetDisplayName(&name)) && name != nullptr,
          "Configuration display name failed");
  SysFreeString(name);

  IUnknown* function = nullptr;
  Require(SUCCEEDED(provider->GetFunction(
              GUID_NULL, IID_ITfFnConfigure,
              reinterpret_cast<IUnknown**>(&function))) &&
              function != nullptr,
          "FunctionProvider.GetFunction(ITfFnConfigure) failed");

  function->Release();
  configure->Release();
  provider->Release();
  composition->Release();
  keys->Release();
  service->Release();
  factory->Release();
  Require(can_unload() == S_OK, "COM objects still retain the DLL");
  FreeLibrary(module);
}

std::string ReadRequest(HANDLE pipe) {
  std::string request;
  std::array<char, 1024> buffer = {};
  while (request.find('\n') == std::string::npos) {
    DWORD bytes = 0;
    Require(ReadFile(pipe, buffer.data(), static_cast<DWORD>(buffer.size()),
                     &bytes, nullptr),
            "Mock pipe ReadFile failed");
    Require(bytes > 0, "Mock pipe reached EOF");
    request.append(buffer.data(), bytes);
    Require(request.size() <= 64 * 1024, "Mock pipe request too large");
  }
  return request;
}

void WriteResponse(HANDLE pipe, const std::string& response) {
  DWORD written = 0;
  Require(WriteFile(pipe, response.data(),
                    static_cast<DWORD>(response.size()), &written, nullptr) &&
              written == response.size(),
          "Mock pipe WriteFile failed");
  FlushFileBuffers(pipe);
}

void TestPipeClient() {
  const std::wstring path = L"\\\\.\\pipe\\llm_ime_smoke_" +
                            std::to_wstring(GetCurrentProcessId());
  HANDLE pipe = CreateNamedPipeW(
      path.c_str(), PIPE_ACCESS_DUPLEX,
      PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT |
          PIPE_REJECT_REMOTE_CLIENTS,
      1, 4096, 4096, 0, nullptr);
  Require(pipe != INVALID_HANDLE_VALUE, "CreateNamedPipe failed");

  std::exception_ptr server_error;
  std::thread server([&]() {
    try {
      const BOOL connected = ConnectNamedPipe(pipe, nullptr);
      Require(connected || GetLastError() == ERROR_PIPE_CONNECTED,
              "Mock pipe ConnectNamedPipe failed");
      for (int index = 0; index < 2; ++index) {
        const std::string request = ReadRequest(pipe);
        if (index == 0) {
          Require(request.find("\"type\":\"session\"") != std::string::npos,
                  "Session request type mismatch");
          Require(request.find("\"sessionId\":\"smoke-session\"") !=
                      std::string::npos,
                  "Session id mismatch");
          WriteResponse(
              pipe,
              "{\"sessionId\":\"smoke-session\",\"created\":true,"
              "\"expiresAt\":null}\n");
        } else {
          Require(request.find("\"type\":\"candidates\"") != std::string::npos,
                  "Candidates request type mismatch");
          Require(request.find("\"keys\":\"nihao\"") != std::string::npos,
                  "Candidate keys mismatch");
          WriteResponse(
              pipe,
              "{\"candidates\":[{\"word\":\"\xe5\x80\x99\xe9\x80\x89\","
              "\"consumedkeys\":5}]}\n");
        }
      }
      DisconnectNamedPipe(pipe);
    } catch (...) {
      server_error = std::current_exception();
    }
  });

  std::exception_ptr client_error;
  try {
    llm_ime::PipeClient client(path, false);
    const std::string session = client.CreateSession("smoke-session");
    Require(session.find("\"created\":true") != std::string::npos,
            "Session response mismatch");
    const std::string candidates =
        client.RequestCandidates("smoke-session", "nihao");
    Require(candidates.find("\"consumedkeys\":5") != std::string::npos,
            "Candidates response mismatch");
  } catch (...) {
    client_error = std::current_exception();
  }

  if (client_error) {
    CancelIoEx(pipe, nullptr);
    DisconnectNamedPipe(pipe);
  }
  server.join();
  CloseHandle(pipe);
  if (client_error) std::rethrow_exception(client_error);
  if (server_error) std::rethrow_exception(server_error);
}

}  // namespace

int wmain(int argc, wchar_t** argv) {
  try {
    Require(argc == 2, "Usage: LlmImeSmoke <path-to-LlmIme.dll>");
    TestComExports(argv[1]);
    TestPipeClient();
    std::cout << "LLM IME foundation smoke tests passed\n";
    return 0;
  } catch (const std::exception& error) {
    std::cerr << "Smoke test failed: " << error.what() << '\n';
    return 1;
  }
}
