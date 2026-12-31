#include <Windows.h>
#include <OleAuto.h>

#include <cstdio>
#include <exception>
#include <filesystem>
#include <iostream>
#include <stdexcept>
#include <string>
#include <vector>

#include "llm_ime/backend_worker.h"
#include "llm_ime/candidate_accessibility.h"
#include "llm_ime/candidate_layout.h"
#include "llm_ime/candidate_ui_element.h"
#include "llm_ime/security_utils.h"

namespace {

void Require(bool condition, const char* message) {
  if (!condition) throw std::runtime_error(message);
}

llm_ime::CandidateWindowContent MakeContent() {
  llm_ime::CandidateWindowContent content;
  content.preedit = L"nihao";
  content.page_index = 1;
  content.page_count = 4;
  content.page_size = 3;
  content.total_count = 12;
  content.selected_index = 4;
  content.items = {{3, 1, L"你"}, {4, 2, L"好"}, {5, 3, L"吗"}};
  return content;
}

void TestCandidateUIElement() {
  std::size_t selected = 99;
  std::size_t highlighted = 99;
  std::size_t page_start = 99;
  bool aborted = false;
  bool finalized_raw = false;
  llm_ime::CandidateUIElementCallbacks callbacks;
  callbacks.select = [&](std::size_t index) { selected = index; };
  callbacks.highlight = [&](std::size_t index) { highlighted = index; };
  callbacks.set_page_start = [&](std::size_t start) { page_start = start; };
  callbacks.abort = [&]() { aborted = true; };
  callbacks.finalize_raw = [&]() { finalized_raw = true; };
  Microsoft::WRL::ComPtr<llm_ime::CandidateUIElement> element;
  element.Attach(new llm_ime::CandidateUIElement(std::move(callbacks)));
  element->SetContent(MakeContent());

  UINT count = 0;
  UINT selection = 0;
  UINT current_page = 0;
  UINT page_count = 0;
  UINT pages[4] = {};
  DWORD flags = 0;
  Require(SUCCEEDED(element->GetCount(&count)) && count == 12 &&
              SUCCEEDED(element->GetSelection(&selection)) && selection == 4 &&
              SUCCEEDED(element->GetCurrentPage(&current_page)) && current_page == 1 &&
              SUCCEEDED(element->GetPageIndex(pages, 4, &page_count)) &&
              page_count == 4 && pages[0] == 0 && pages[1] == 3 && pages[3] == 9 &&
              SUCCEEDED(element->GetUpdatedFlags(&flags)) &&
              (flags & TF_CLUIE_PAGEINDEX) != 0,
          "UILess count/selection/page metadata failed");
  BSTR text = nullptr;
  Require(SUCCEEDED(element->GetString(4, &text)) && std::wstring(text) == L"好",
          "UILess candidate string failed");
  SysFreeString(text);
  Require(SUCCEEDED(element->SetSelection(5)) && highlighted == 5,
          "UILess SetSelection callback failed");
  Require(SUCCEEDED(element->Finalize()) && selected == 5,
          "UILess Finalize callback failed");
  Require(SUCCEEDED(element->SetPageIndex(pages, 4)) && page_start == 3,
          "UILess SetPageIndex callback failed");
  BOOL eaten = FALSE;
  Require(SUCCEEDED(element->OnKeyDown('2', 0, &eaten)) && eaten && selected == 4,
          "Integratable numeric selection failed");
  Require(SUCCEEDED(element->OnKeyDown(VK_ESCAPE, 0, &eaten)) && aborted &&
              SUCCEEDED(element->FinalizeExactCompositionString()) && finalized_raw,
          "Integratable Abort/raw finalization failed");
  TfIntegratableCandidateListSelectionStyle style;
  BOOL numbers = FALSE;
  Require(SUCCEEDED(element->GetSelectionStyle(&style)) &&
              style == STYLE_ACTIVE_SELECTION &&
              SUCCEEDED(element->ShowCandidateNumbers(&numbers)) && numbers,
          "Integratable selection style/numbers failed");
}

void TestAccessibility() {
  Microsoft::WRL::ComPtr<llm_ime::CandidateAccessibilityRoot> root;
  root.Attach(new llm_ime::CandidateAccessibilityRoot(nullptr));
  std::size_t selected = 99;
  root->SetSelectionCallback([&](std::size_t index) { selected = index; });
  root->SetContent(MakeContent());
  VARIANT value;
  VariantInit(&value);
  Require(SUCCEEDED(root->GetPropertyValue(UIA_AutomationIdPropertyId, &value)) &&
              value.vt == VT_BSTR && std::wstring(value.bstrVal) == L"IME_Candidate_Window",
          "UIA root AutomationId failed");
  VariantClear(&value);

  Microsoft::WRL::ComPtr<IRawElementProviderFragment> first;
  Require(SUCCEEDED(root->Navigate(NavigateDirection_FirstChild, &first)) && first != nullptr,
          "UIA FirstChild navigation failed");
  Microsoft::WRL::ComPtr<IRawElementProviderFragment> second;
  Require(SUCCEEDED(first->Navigate(NavigateDirection_NextSibling, &second)) && second != nullptr,
          "UIA sibling navigation failed");
  Microsoft::WRL::ComPtr<ISelectionItemProvider> second_item;
  Require(SUCCEEDED(second->QueryInterface(IID_PPV_ARGS(&second_item))),
          "UIA SelectionItem QI failed");
  Microsoft::WRL::ComPtr<IRawElementProviderSimple> second_simple;
  Require(SUCCEEDED(second->QueryInterface(IID_PPV_ARGS(&second_simple))),
          "UIA raw provider QI failed");
  VariantInit(&value);
  BOOL is_selected = TRUE;
  Require(SUCCEEDED(second_item->get_IsSelected(&is_selected)) && is_selected &&
              SUCCEEDED(second_simple->GetPropertyValue(UIA_AutomationIdPropertyId, &value)) &&
              value.vt == VT_BSTR &&
              std::wstring(value.bstrVal).starts_with(L"IME_Candidate_Item_"),
          "UIA candidate item properties failed");
  VariantClear(&value);
  const std::vector<llm_ime::CandidateMeasure> measures = {{0, 82.0f}, {1, 82.0f}};
  const auto geometry = llm_ime::BuildCandidateLayout(0.0f, measures, 16.0f, false);
  root->SetLayout(geometry, 96, 5.0f, 20.0f);
  UiaRect bounds = {};
  Require(SUCCEEDED(first->get_BoundingRectangle(&bounds)) &&
              bounds.top == geometry.items.front().bounds.top - 5.0f &&
              bounds.height == geometry.items.front().bounds.bottom -
                                   geometry.items.front().bounds.top,
          "UIA candidate rectangle does not match wrapped layout geometry");
  Require(SUCCEEDED(second_item->Select()) && selected == 4,
          "UIA selection callback failed");
  SAFEARRAY* selection = nullptr;
  Require(SUCCEEDED(root->GetSelection(&selection)) && selection != nullptr,
          "UIA SelectionPattern GetSelection failed");
  LONG lower = 0;
  LONG upper = 0;
  SafeArrayGetLBound(selection, 1, &lower);
  SafeArrayGetUBound(selection, 1, &upper);
  Require(lower == 0 && upper == 0, "UIA selection array size mismatch");
  SafeArrayDestroy(selection);
  SAFEARRAY* runtime_id = nullptr;
  Require(SUCCEEDED(second->GetRuntimeId(&runtime_id)) && runtime_id != nullptr,
          "UIA runtime ID missing");
  SafeArrayDestroy(runtime_id);
}

void TestInputPaneAndSecurity() {
  const RECT work = {0, 0, 1000, 800};
  const RECT pane = {0, 500, 1000, 800};
  const RECT limited = llm_ime::LimitWorkAreaForInputPane(work, pane);
  Require(limited.bottom == 500 && limited.top == 0,
          "InputPane did not reduce the candidate work area");
  const RECT outside = {-2000, -500, -1000, -100};
  const RECT unchanged = llm_ime::LimitWorkAreaForInputPane(work, outside);
  Require(unchanged.bottom == work.bottom,
          "Offscreen InputPane incorrectly changed work area");

  const std::wstring path = L"\\\\.\\pipe\\llm_ime_acl_test_" +
                            std::to_wstring(GetCurrentProcessId());
  HANDLE pipe = CreateNamedPipeW(
      path.c_str(), PIPE_ACCESS_DUPLEX,
      PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT |
          PIPE_REJECT_REMOTE_CLIENTS,
      1, 256, 256, 0, nullptr);
  Require(pipe != INVALID_HANDLE_VALUE, "ACL test pipe creation failed");
  const std::wstring original = llm_ime::GetPipeSecuritySddl(pipe);
  Require(!original.empty(), "ACL backup was empty");
  HANDLE security_handle = CreateFileW(path.c_str(), WRITE_DAC | WRITE_OWNER |
                                       READ_CONTROL, 0, nullptr, OPEN_EXISTING,
                                       FILE_ATTRIBUTE_NORMAL, nullptr);
  Require(security_handle != INVALID_HANDLE_VALUE,
          "Could not open ACL test security handle");
  const HRESULT grant = llm_ime::GrantLowPrivilegePipeAccess(security_handle);
  Require(SUCCEEDED(grant) || grant == HRESULT_FROM_WIN32(ERROR_ACCESS_DENIED),
          "ACL grant returned an unexpected error");
  if (SUCCEEDED(grant)) {
    const std::wstring low = llm_ime::GetPipeSecuritySddl(pipe);
    Require(low.find(L"ML") != std::wstring::npos &&
                low.find(L"WD") != std::wstring::npos,
            "Low-integrity pipe SDDL was not applied");
  }
  const HRESULT restore = llm_ime::SetPipeSecuritySddl(security_handle, original);
  Require(SUCCEEDED(restore), "ACL backup restore failed");
  CloseHandle(security_handle);
  CloseHandle(pipe);
}

void TestMiniDumpAndLogPrivacy() {
  const auto path = std::filesystem::current_path() /
                    ("compat-dump-" + std::to_string(GetCurrentProcessId()) + ".dmp");
  Require(SUCCEEDED(llm_ime::WriteMiniDumpForTest(path)) &&
              std::filesystem::file_size(path) > 0,
          "MiniDumpWriteDump did not produce a dump");
  std::filesystem::remove(path);

  llm_ime::BackendResult result;
  result.operation = llm_ime::BackendOperation::Candidates;
  result.session_id = "private-session";
  result.keys = "secretpinyin";
  result.generation = 7;
  result.candidates = {{L"秘密", 1}};
  result.error = "sensitive backend details";
  result.queue_us = 12;
  result.round_trip_us = 34;
  const std::wstring message = llm_ime::BuildBackendLogMessage(result);
  Require(message.find(L"private-session") == std::wstring::npos &&
              message.find(L"secretpinyin") == std::wstring::npos &&
              message.find(L"秘密") == std::wstring::npos &&
              message.find(L"sensitive") == std::wstring::npos &&
              message.find(L"generation=7") != std::wstring::npos,
          "Backend log contains user input or sensitive details");
}

}  // namespace

int wmain() {
  try {
    TestCandidateUIElement();
    TestAccessibility();
    TestInputPaneAndSecurity();
    TestMiniDumpAndLogPrivacy();
    std::cout << "LLM IME UILess/UIA/InputPane/ACL/dump/privacy tests passed\n";
    return 0;
  } catch (const std::exception& error) {
    std::cerr << "Compatibility test failed: " << error.what() << '\n';
    return 1;
  }
}
