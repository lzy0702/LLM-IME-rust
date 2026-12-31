#include <WinSock2.h>
#include <WS2tcpip.h>
#include <Windows.h>
#include <oaidl.h>
#include <UIAutomationClient.h>
#include <UIAutomationCore.h>
#include <UIAutomationCoreApi.h>

#include <algorithm>
#include <array>
#include <cmath>
#include <exception>
#include <iostream>
#include <stdexcept>
#include <string>
#include <thread>
#include <vector>

#include "llm_ime/candidate_layout.h"
#include "llm_ime/candidate_window.h"
#include "llm_ime/input_state.h"
#include "llm_ime/protocol.h"
#include "llm_ime/settings_client.h"

namespace {

void Require(bool condition, const char* message) {
  if (!condition) throw std::runtime_error(message);
}

void TestLayoutAndPlacement() {
  std::vector<llm_ime::CandidateMeasure> measures;
  for (std::size_t index = 0; index < 12; ++index) {
    measures.push_back({index, 82.0f + static_cast<float>(index % 4) * 24.0f});
  }
  const auto layout = llm_ime::BuildCandidateLayout(90.0f, measures, 16.0f, true);
  const auto& first_bounds = layout.items.front().bounds;
  Require(layout.items.size() == measures.size() && layout.width <= 720.0f &&
              layout.height > 70.0f && layout.footer_height == 0.0f &&
              first_bounds.bottom - first_bounds.top == 20.0f,
          "Wrapped horizontal layout or 1.25 line height is incorrect");
  bool wrapped = false;
  for (const auto& item : layout.items) {
    wrapped |= item.bounds.top > first_bounds.top;
  }
  Require(wrapped, "Long candidates did not wrap to another row");
  const auto wide = llm_ime::BuildCandidateLayout(
      90.0f, measures, 16.0f, true, llm_ime::CandidateLayoutMode::Horizontal, 2400.0f);
  bool wide_complete = wide.width > 720.0f && wide.width <= 2400.0f;
  for (const auto& item : wide.items) {
    wide_complete &= item.bounds.top == wide.items.front().bounds.top;
  }
  Require(wide_complete, "Wide limit did not preserve a complete single row");
  const std::vector<llm_ime::CandidateMeasure> single_long = {{0, 2000.0f}};
  const auto single_wrapped = llm_ime::BuildCandidateLayout(
      0.0f, single_long, 16.0f, false, llm_ime::CandidateLayoutMode::Horizontal,
      320.0f);
  Require(single_wrapped.items.front().bounds.bottom -
                  single_wrapped.items.front().bounds.top >
              20.0f &&
              single_wrapped.width <= 320.0f,
          "A single long candidate was not wrapped completely");
  Require(layout.previous_page_button.top == first_bounds.top &&
              layout.page_indicator.left >= layout.previous_page_button.right &&
              layout.page_indicator.right <= layout.next_page_button.left,
          "Page controls are not anchored to the first candidate row");
  const auto vertical = llm_ime::BuildCandidateLayout(
      90.0f, measures, 16.0f, true, llm_ime::CandidateLayoutMode::Vertical);
  Require(vertical.items.size() == measures.size() &&
              vertical.height > layout.height && vertical.footer_height > 0.0f,
          "Vertical candidate layout did not use one row per item");
  bool vertical_rows = true;
  for (std::size_t index = 1; index < vertical.items.size(); ++index) {
    vertical_rows &= vertical.items[index].bounds.top > vertical.items[index - 1].bounds.top &&
                     vertical.items[index].bounds.left == vertical.items[index - 1].bounds.left;
  }
  Require(vertical_rows, "Vertical candidate rows are not top-to-bottom");
  const auto& first = layout.items.front().bounds;
  const auto hit = llm_ime::HitTestCandidate(
      layout, (first.left + first.right) / 2.0f,
      (first.top + first.bottom) / 2.0f);
  Require(hit.has_value() && *hit == 0 &&
              !llm_ime::HitTestCandidate(layout, layout.width + 1.0f, 0.0f),
          "Candidate hit testing failed");
  const auto& last = layout.items.back().bounds;
  const auto last_hit = llm_ime::HitTestCandidate(
      layout, (last.left + last.right) / 2.0f, (last.top + last.bottom) / 2.0f);
  Require(last_hit.has_value() && *last_hit == measures.back().candidate_index,
          "Wrapped candidate hit testing failed");
  const auto& next = layout.next_page_button;
  const auto navigation = llm_ime::HitTestPageNavigation(
      layout, (next.left + next.right) / 2.0f, (next.top + next.bottom) / 2.0f);
  Require(navigation.has_value() && *navigation,
          "Inline next-page hit testing failed");

  const SIZE at_96 = llm_ime::CandidateWindowPixelSize(layout, 96);
  const SIZE at_192 = llm_ime::CandidateWindowPixelSize(layout, 192);
  Require(std::abs(at_192.cx - at_96.cx * 2) <= 1 &&
              std::abs(at_192.cy - at_96.cy * 2) <= 1,
          "DPI scaling is not proportional");

  const RECT work = {0, 0, 1000, 700};
  const SIZE size = {300, 150};
  bool flipped = true;
  POINT point = llm_ime::PlaceCandidateWindow({100, 100, 100, 120}, size,
                                               work, 4, &flipped);
  Require(!flipped && point.x == 100 && point.y == 124,
          "Preferred below-caret placement failed");
  point = llm_ime::PlaceCandidateWindow({950, 650, 950, 660}, size, work, 4,
                                         &flipped);
  Require(flipped && point.x == 700 && point.y == 496,
          "Bottom/right edge flipping and clamping failed");

  const RECT negative_work = {-1200, -200, -200, 500};
  point = llm_ime::PlaceCandidateWindow({-250, 400, -250, 410}, size,
                                         negative_work, 4, &flipped);
  Require(flipped && point.x >= negative_work.left &&
              point.x + size.cx <= negative_work.right &&
              point.y >= negative_work.top,
          "Negative-origin monitor placement failed");
  const RECT short_work = {0, 0, 500, 100};
  point = llm_ime::PlaceCandidateWindow({100, 50, 100, 60}, size, short_work,
                                         4, &flipped);
  Require(point.y == short_work.top,
          "Oversized window was not clamped to the monitor work area");
}

void TestSettingsHttp() {
  WSADATA data = {};
  Require(WSAStartup(MAKEWORD(2, 2), &data) == 0, "WSAStartup failed");
  SOCKET listener = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
  Require(listener != INVALID_SOCKET, "Settings test socket failed");
  try {
    sockaddr_in address = {};
    address.sin_family = AF_INET;
    address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    address.sin_port = 0;
    Require(bind(listener, reinterpret_cast<sockaddr*>(&address), sizeof(address)) == 0,
            "Settings test bind failed");
    socklen_t address_size = sizeof(address);
    Require(getsockname(listener, reinterpret_cast<sockaddr*>(&address),
                        &address_size) == 0,
            "Settings test getsockname failed");
    Require(listen(listener, 1) == 0, "Settings test listen failed");
    const unsigned short port = ntohs(address.sin_port);

    std::exception_ptr server_error;
    std::thread server([&]() {
      try {
        fd_set read_set;
        FD_ZERO(&read_set);
        FD_SET(listener, &read_set);
        timeval timeout = {5, 0};
        Require(select(0, &read_set, nullptr, nullptr, &timeout) == 1,
                "Settings test accept timed out");
        SOCKET client = accept(listener, nullptr, nullptr);
        Require(client != INVALID_SOCKET, "Settings test accept failed");
        std::array<char, 4096> buffer = {};
        const int received = recv(client, buffer.data(), static_cast<int>(buffer.size()), 0);
        Require(received > 0, "Settings HTTP request was not received");
        const std::string request(buffer.data(), static_cast<std::size_t>(received));
        Require(request.starts_with("GET /api/settings HTTP/"),
                "Settings HTTP path is incorrect");
        const std::string body =
            "{\"settings\":{\"pageSize\":5,\"fontSize\":19,"
            "\"pageKeys\":{\"pageUpDown\":true,\"minusEqual\":false}}}";
        const std::string response =
            "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\n"
            "Content-Length: " + std::to_string(body.size()) +
            "\r\nConnection: close\r\n\r\n" + body;
        std::size_t offset = 0;
        while (offset < response.size()) {
          const int sent = send(client, response.data() + offset,
                                static_cast<int>(response.size() - offset), 0);
          Require(sent > 0, "Settings HTTP response send failed");
          offset += static_cast<std::size_t>(sent);
        }
        closesocket(client);
      } catch (...) {
        server_error = std::current_exception();
      }
    });

    llm_ime::FrontendSettings settings;
    std::exception_ptr client_error;
    try {
      const std::string url = "http://127.0.0.1:" + std::to_string(port);
      settings = llm_ime::ParseFrontendSettings(
          llm_ime::FetchFrontendSettingsJson(llm_ime::WideFromUtf8(url)));
    } catch (...) {
      client_error = std::current_exception();
    }
    server.join();
    if (server_error) std::rethrow_exception(server_error);
    if (client_error) std::rethrow_exception(client_error);
    Require(settings.page_size == 5 && settings.font_size == 19 &&
                settings.page_up_down && !settings.minus_equal,
            "Live isolated HTTP settings fetch failed");
  } catch (...) {
    closesocket(listener);
    WSACleanup();
    throw;
  }
  closesocket(listener);
  WSACleanup();
}

void TestHiddenCandidateWindow() {
  llm_ime::CandidateWindow window;
  Require(SUCCEEDED(window.Create(nullptr)), "CandidateWindow::Create failed");
  std::size_t selected = 999;
  int page_navigation = 99;
  window.SetSelectionCallback([&](std::size_t index) { selected = index; });
  window.SetPageCallback([&](bool next) { page_navigation = next ? 1 : 0; });

  llm_ime::CandidateWindowContent content;
  content.preedit = L"nihao";
  content.page_index = 1;
  content.page_count = 2;
  content.selected_index = 10;
  content.font_size = 16.0f;
  for (std::size_t index = 0; index < 12; ++index) {
    content.items.push_back(
        {index, static_cast<unsigned>(index + 1),
         index % 3 == 0 ? L"一个很长的中文候选词" : L"候选"});
  }
  window.SetContent(std::move(content));
  bool wrapped = false;
  for (const auto& item : window.layout().items) {
    wrapped |= item.bounds.top > window.layout().items.front().bounds.top;
  }
  Require(window.layout().height > 70.0f && wrapped &&
              window.layout().footer_height == 0.0f &&
              window.layout().items.front().bounds.bottom -
                      window.layout().items.front().bounds.top ==
                  20.0f &&
              window.layout().page_indicator.top ==
                  window.layout().items.front().bounds.top,
          "Hidden window did not use wrapped 1.25-height rows");
  Require(SUCCEEDED(window.ShowAt({100, 100, 100, 120}, false)) &&
              !window.visible(),
          "Hidden candidate window became visible");
  HRESULT hr = window.Render();
  if (hr == D2DERR_RECREATE_TARGET) hr = window.Render();
  Require(SUCCEEDED(hr), "Direct2D/DirectWrite hidden render failed");
  Require(!window.layout().items.empty(), "Window did not produce candidate geometry");
  Require(SendMessageW(window.hwnd(), WM_GETOBJECT, 0, UiaRootObjectId) != 0,
          "WM_GETOBJECT did not return the raw UIA provider");

  const UINT initial_dpi = GetDpiForWindow(window.hwnd());
  const float half_screen_dips =
      static_cast<float>(GetSystemMetrics(SM_CXSCREEN)) * 96.0f /
      (2.0f * static_cast<float>(initial_dpi));
  Require(window.layout().width <= half_screen_dips + 1.0f,
          "Candidate width exceeded half the monitor width");
  const UINT target_dpi = initial_dpi * 2;
  RECT suggested = {100, 100, 500, 400};
  SendMessageW(window.hwnd(), WM_DPICHANGED, MAKEWPARAM(target_dpi, target_dpi),
               reinterpret_cast<LPARAM>(&suggested));
  const SIZE expected = llm_ime::CandidateWindowPixelSize(window.layout(), target_dpi);
  RECT client = {};
  GetClientRect(window.hwnd(), &client);
  Require(client.right == expected.cx && client.bottom == expected.cy,
          "WM_DPICHANGED did not resize rendering geometry");
  hr = window.Render();
  if (hr == D2DERR_RECREATE_TARGET) hr = window.Render();
  Require(SUCCEEDED(hr), "Render after DPI change failed");

  const auto& item = window.layout().items.front();
  const int x = static_cast<int>((item.bounds.left + item.bounds.right) * 0.5f *
                                target_dpi / 96.0f);
  const int y = static_cast<int>((item.bounds.top + item.bounds.bottom) * 0.5f *
                                target_dpi / 96.0f);
  SendMessageW(window.hwnd(), WM_MOUSEMOVE, 0, MAKELPARAM(x, y));
  SendMessageW(window.hwnd(), WM_LBUTTONUP, 0, MAKELPARAM(x, y));
  Require(selected == item.candidate_index,
          "Mouse click did not select the absolute candidate index");
  const auto& previous = window.layout().previous_page_button;
  const int previous_x = static_cast<int>((previous.left + previous.right) * 0.5f *
                                          target_dpi / 96.0f);
  const int previous_y = static_cast<int>((previous.top + previous.bottom) * 0.5f *
                                          target_dpi / 96.0f);
  SendMessageW(window.hwnd(), WM_LBUTTONUP, 0,
               MAKELPARAM(previous_x, previous_y));
  Require(page_navigation == 0, "Mouse previous-page navigation failed");

  llm_ime::CandidateWindowContent offline;
  offline.preedit = L"ni";
  offline.status = llm_ime::CandidateWindowStatus::Offline;
  window.SetContent(std::move(offline));
  hr = window.Render();
  if (hr == D2DERR_RECREATE_TARGET) hr = window.Render();
  Require(SUCCEEDED(hr) && window.layout().items.empty(),
          "Offline status rendering failed");

  llm_ime::CandidateWindowContent loading;
  loading.preedit = L"n";
  loading.status = llm_ime::CandidateWindowStatus::Loading;
  window.SetContent(std::move(loading));
  hr = window.Render();
  if (hr == D2DERR_RECREATE_TARGET) hr = window.Render();
  Require(SUCCEEDED(hr), "Loading status rendering failed");
  llm_ime::CandidateWindowContent vertical;
  vertical.preedit = L"nihao";
  vertical.layout_mode = llm_ime::CandidateLayoutMode::Vertical;
  vertical.page_count = 1;
  vertical.total_count = 3;
  vertical.items = {{0, 1, L"你"}, {1, 2, L"好"}, {2, 3, L"吗"}};
  window.SetContent(std::move(vertical));
  hr = window.Render();
  if (hr == D2DERR_RECREATE_TARGET) hr = window.Render();
  Require(SUCCEEDED(hr), "Vertical candidate rendering failed");
  window.Destroy();
}

void TestCandidateWindowDoesNotTakeFocus() {
  HWND owner = CreateWindowExW(
      0, L"EDIT", L"", WS_OVERLAPPEDWINDOW, 80, 80, 400, 120, nullptr, nullptr,
      GetModuleHandleW(nullptr), nullptr);
  Require(owner != nullptr, "Could not create candidate focus test owner");
  ShowWindow(owner, SW_SHOWNOACTIVATE);
  SetFocus(owner);
  Require(GetFocus() == owner, "Could not establish candidate focus test owner");

  llm_ime::CandidateWindow window;
  Require(SUCCEEDED(window.Create(owner)), "Focus CandidateWindow::Create failed");
  const RECT caret = {100, 100, 120, 120};
  Require(SUCCEEDED(window.ShowAt(caret, false)),
          "Hidden placement before focus test failed");
  Require(SUCCEEDED(window.ShowAt(caret, true)) && window.visible(),
          "Same-position candidate window display failed");
  Require(GetFocus() == owner && GetForegroundWindow() != window.hwnd(),
          "Candidate window took focus when redisplayed at the same position");
  window.Destroy();
  DestroyWindow(owner);
}

void TestInvalidCaretUsesLastValidPlacement() {
  llm_ime::CandidateWindow window;
  Require(SUCCEEDED(window.Create(nullptr)),
          "Fallback CandidateWindow::Create failed");
  const RECT valid_caret = {100, 100, 120, 120};
  Require(SUCCEEDED(window.ShowAt(valid_caret, false)),
          "Valid caret placement failed");
  RECT before = {};
  Require(GetWindowRect(window.hwnd(), &before), "Could not read valid placement");
  Require(SUCCEEDED(window.ShowAt({0, 0, 0, 0}, false)),
          "Invalid caret fallback failed");
  RECT after = {};
  Require(GetWindowRect(window.hwnd(), &after),
          "Could not read fallback placement");
  Require(after.left == before.left && after.top == before.top &&
              after.right == before.right && after.bottom == before.bottom,
          "Degenerate caret moved the candidate window away from its last valid caret");
  window.Destroy();
}

void TestLoadingPreservesVisibleWindow() {
  llm_ime::CandidateWindow window;
  Require(SUCCEEDED(window.Create(nullptr)), "Loading CandidateWindow::Create failed");
  llm_ime::InputStateMachine input;
  input.Apply(input.PreviewKey('A', {}));
  Require(input.ApplyCandidates(1, "a", {{L"旧", 1}}),
          "Initial candidates were rejected");

  llm_ime::CandidateWindowContent content;
  content.font_size = 16.0f;
  content.page_count = 1;
  content.total_count = 1;
  content.items = {{0, 1, L"旧"}};
  window.SetContent(content);
  Require(SUCCEEDED(window.ShowAt({100, 100, 100, 120}, false)),
          "Initial candidate window placement failed");
  const auto initial_positions = window.set_window_pos_count();
  bool visible = true;
  int preserved = 0;
  int updates = 0;
  int hides = 0;
  const auto update = [&]() {
    if (llm_ime::ShouldPreserveCandidateWindow(
            input.loading(), input.has_fresh_candidates(), visible)) {
      ++preserved;
      return;
    }
    if (!input.composing()) {
      ++hides;
      visible = false;
      window.Hide();
      return;
    }
    ++updates;
    content.items.clear();
    content.total_count = input.candidates().size();
    for (std::size_t index = 0; index < input.candidates().size(); ++index) {
      content.items.push_back(
          {index, static_cast<unsigned>(index + 1), input.candidates()[index].word});
    }
    window.SetContent(content);
    Require(SUCCEEDED(window.ShowAt({100, 100, 100, 120}, false)),
            "Candidate window update failed");
  };

  input.Apply(input.PreviewKey('I', {}));
  Require(input.loading() && !input.has_fresh_candidates(),
          "Append did not enter empty loading state");
  update();
  Require(preserved == 1 && updates == 0 && hides == 0 &&
              window.set_window_pos_count() == initial_positions,
          "Loading changed the existing window or hid it");

  std::vector<llm_ime::Candidate> candidates;
  for (std::size_t index = 0; index < 12; ++index) {
    candidates.push_back({L"新候选内容" + std::to_wstring(index), 2});
  }
  Require(input.ApplyCandidates(input.generation(), "ai", candidates),
          "Fresh candidates were rejected");
  update();
  Require(updates == 1 && hides == 0 &&
              window.set_window_pos_count() == initial_positions + 1,
          "Fresh candidates did not update exactly once");

  input.Cancel();
  update();
  Require(hides == 1, "Cancel did not hide the candidate window");
  window.Destroy();
}

void TestLargeFooterViewportAndCaching() {
  llm_ime::CandidateWindow window;
  Require(SUCCEEDED(window.Create(nullptr)), "Large-font CandidateWindow::Create failed");
  std::size_t selected = 999;
  window.SetSelectionCallback([&](std::size_t index) { selected = index; });
  llm_ime::CandidateWindowContent content;
  content.font_size = 32.0f;
  content.page_count = 43;
  content.page_index = 0;
  for (std::size_t index = 0; index < 12; ++index) {
    content.items.push_back(
        {index, static_cast<unsigned>(index + 1),
         index % 3 == 0 ? L"一个很长的中文候选词" : L"候选"});
  }
  window.SetContent(std::move(content));
  const auto& indicator = window.layout().page_indicator;
  Microsoft::WRL::ComPtr<IDWriteFactory> dwrite_factory;
  Require(SUCCEEDED(DWriteCreateFactory(
              DWRITE_FACTORY_TYPE_SHARED, __uuidof(IDWriteFactory),
              reinterpret_cast<IUnknown**>(dwrite_factory.GetAddressOf()))),
          "Could not create footer measurement factory");
  Microsoft::WRL::ComPtr<IDWriteTextFormat> footer_format;
  Require(SUCCEEDED(dwrite_factory->CreateTextFormat(
              L"Microsoft YaHei UI", nullptr, DWRITE_FONT_WEIGHT_NORMAL,
              DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, 30.0f, L"zh-CN",
              &footer_format)),
          "Could not create footer measurement format");
  footer_format->SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
  Microsoft::WRL::ComPtr<IDWriteTextLayout> footer_text;
  Require(SUCCEEDED(dwrite_factory->CreateTextLayout(
              L"99 / 99", 7, footer_format.Get(), 4096.0f, 256.0f, &footer_text)),
          "Could not measure two-digit page indicator");
  DWRITE_TEXT_METRICS footer_metrics = {};
  Require(SUCCEEDED(footer_text->GetMetrics(&footer_metrics)),
          "Could not read two-digit page indicator metrics");
  Require(indicator.right - indicator.left >=
                  footer_metrics.widthIncludingTrailingWhitespace &&
              indicator.right - indicator.left > 48.0f &&
              indicator.bottom - indicator.top == 40.0f &&
              window.layout().height ==
                  window.layout().items.back().bounds.bottom + 12.0f,
          "Large-font page indicator width or total height is incorrect");
  HRESULT hr = window.Render();
  if (hr == D2DERR_RECREATE_TARGET) hr = window.Render();
  Require(SUCCEEDED(hr), "Large-font footer rendering failed");

  window.SetViewportHeightLimit(45.0f);
  Require(SUCCEEDED(window.ShowAt({100, 100, 100, 120}, false)) &&
              window.viewport_height() == 45.0f &&
              window.layout().height > window.viewport_height(),
          "Viewport did not constrain height without truncating layout");
  const auto positions = window.set_window_pos_count();
  const auto regions = window.region_rebuild_count();
  Require(SUCCEEDED(window.ShowAt({100, 100, 100, 120}, false)) &&
              window.set_window_pos_count() == positions &&
              window.region_rebuild_count() == regions,
          "Repeated ShowAt rebuilt the region or repositioned the window");

  window.ScrollByLines(1);
  Require(window.scroll_offset() == 40.0f,
          "Viewport did not scroll by one 1.25-height row");
  Require(SUCCEEDED(window.ShowAt({100, 100, 100, 120}, false)) &&
              window.scroll_offset() == 40.0f &&
              window.set_window_pos_count() == positions &&
              window.region_rebuild_count() == regions,
          "ShowAt reset scrolling or invalidated the window unnecessarily");
  hr = window.Render();
  if (hr == D2DERR_RECREATE_TARGET) hr = window.Render();
  Require(SUCCEEDED(hr), "Scrolled candidate rendering failed");

  const UINT dpi = GetDpiForWindow(window.hwnd());
  for (const auto& item : window.layout().items) {
    const float top = item.bounds.top - window.scroll_offset();
    const float bottom = item.bounds.bottom - window.scroll_offset();
    if (bottom > 0.0f && top < window.viewport_height()) {
      const int x = static_cast<int>((item.bounds.left + item.bounds.right) * 0.5f *
                                    dpi / 96.0f);
      const int y = static_cast<int>((std::max(0.0f, top) +
                                     std::min(window.viewport_height(), bottom)) *
                                    0.5f * dpi / 96.0f);
      SendMessageW(window.hwnd(), WM_LBUTTONUP, 0, MAKELPARAM(x, y));
      Require(selected == item.candidate_index,
              "Scrolled candidate hit testing used the wrong offset");
      break;
    }
  }
  window.ScrollByLines(1000);
  Require(window.scroll_offset() <=
              window.layout().height - window.viewport_height(),
          "Scrolling exceeded the complete layout");
  window.ScrollByLines(-1000);
  Require(window.scroll_offset() == 0.0f, "Scrolling did not return to the first row");
  window.Destroy();
}

void TestSingleLayoutPerContentUpdate() {
  llm_ime::CandidateWindow window;
  Require(SUCCEEDED(window.Create(nullptr)),
          "Layout-count CandidateWindow::Create failed");
  llm_ime::CandidateWindowContent content;
  content.font_size = 14.0f;
  content.page_count = 1;
  content.items = {{0, 1, L"你"}, {1, 2, L"好"}};
  window.SetContent(content);
  const auto before = window.layout_rebuild_count();
  Require(SUCCEEDED(window.ShowAt({100, 100, 120, 140}, false)),
          "Layout-count ShowAt failed");
  Require(window.layout_rebuild_count() == before + 1,
          "SetContent followed by ShowAt did not lay out exactly once");
  Require(SUCCEEDED(window.ShowAt({200, 200, 220, 240}, false)),
          "Layout-count reposition failed");
  Require(window.layout_rebuild_count() == before + 1,
          "Position-only ShowAt rebuilt the layout");
  window.SetContent(content);
  Require(SUCCEEDED(window.ShowAt({200, 200, 220, 240}, false)),
          "Layout-count content update failed");
  Require(window.layout_rebuild_count() == before + 2,
          "Changed content did not rebuild exactly once");
  window.Destroy();
}

}  // namespace

int wmain() {
  try {
    TestLayoutAndPlacement();
    TestSettingsHttp();
    TestHiddenCandidateWindow();
    TestCandidateWindowDoesNotTakeFocus();
    TestInvalidCaretUsesLastValidPlacement();
    TestLoadingPreservesVisibleWindow();
    TestLargeFooterViewportAndCaching();
    TestSingleLayoutPerContentUpdate();
    std::cout << "LLM IME candidate layout/settings/hidden-render tests passed\n";
    return 0;
  } catch (const std::exception& error) {
    std::cerr << "Candidate window test failed: " << error.what() << '\n';
    return 1;
  }
}
