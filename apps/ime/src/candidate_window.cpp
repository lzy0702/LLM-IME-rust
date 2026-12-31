#include "llm_ime/candidate_window.h"

#include "llm_ime/candidate_accessibility.h"

#include <algorithm>
#include <cmath>
#include <utility>

namespace llm_ime {
namespace {

constexpr wchar_t kWindowClass[] = L"LlmImeCandidateWindow";
constexpr wchar_t kFontFamily[] = L"Microsoft YaHei UI";
constexpr float kPadding = 12.0f;

struct CandidateColors {
  D2D1_COLOR_F background;
  D2D1_COLOR_F foreground;
  D2D1_COLOR_F secondary;
  D2D1_COLOR_F selected;
  D2D1_COLOR_F hovered;
  D2D1_COLOR_F border;
};

CandidateColors ColorsForTheme(bool dark) {
  return {D2D1::ColorF(dark ? 0x202124 : 0xffffff),
          D2D1::ColorF(dark ? 0xf1f3f4 : 0x202124),
          D2D1::ColorF(dark ? 0xbdc1c6 : 0x5f6368),
          D2D1::ColorF(dark ? 0x385574 : 0xcfe5ff),
          D2D1::ColorF(dark ? 0x303b48 : 0xe8f2fc),
          D2D1::ColorF(dark ? 0x5f6368 : 0xdadce0)};
}

int Scale(int value, UINT dpi) {
  return MulDiv(value, static_cast<int>(dpi), 96);
}

float PixelsToDips(LONG value, UINT dpi) {
  return static_cast<float>(value) * 96.0f / static_cast<float>(dpi);
}

bool GetInputPaneRect(RECT* rectangle) {
  if (rectangle == nullptr) return false;
  HWND pane = FindWindowW(L"IPTip_Main_Window", nullptr);
  return pane != nullptr && IsWindowVisible(pane) && GetWindowRect(pane, rectangle);
}

}  // namespace

CandidateWindow::~CandidateWindow() {
  Destroy();
}

HRESULT CandidateWindow::Create(HWND owner) {
  if (hwnd_ != nullptr) {
    SetWindowLongPtrW(hwnd_, GWLP_HWNDPARENT, reinterpret_cast<LONG_PTR>(owner));
    return S_OK;
  }

  HRESULT hr = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED,
                                 d2d_factory_.GetAddressOf());
  if (FAILED(hr)) return hr;
  hr = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED, __uuidof(IDWriteFactory),
                           reinterpret_cast<IUnknown**>(
                               dwrite_factory_.GetAddressOf()));
  if (FAILED(hr)) return hr;

  HMODULE module = nullptr;
  if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS |
                              GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                          reinterpret_cast<LPCWSTR>(&WindowProc), &module)) {
    return HRESULT_FROM_WIN32(GetLastError());
  }

  WNDCLASSEXW window_class = {sizeof(window_class)};
  window_class.style = 0;
  window_class.lpfnWndProc = &WindowProc;
  window_class.hInstance = module;
  window_class.hCursor = LoadCursorW(nullptr, IDC_ARROW);
  window_class.lpszClassName = kWindowClass;
  if (RegisterClassExW(&window_class) == 0 &&
      GetLastError() != ERROR_CLASS_ALREADY_EXISTS) {
    return HRESULT_FROM_WIN32(GetLastError());
  }

  hwnd_ = CreateWindowExW(
      WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE, kWindowClass,
      L"LLM IME Candidates", WS_POPUP, 0, 0, 320, 96, owner, nullptr, module,
      this);
  if (hwnd_ == nullptr) return HRESULT_FROM_WIN32(GetLastError());
  dpi_ = GetDpiForWindow(hwnd_);
  if (dpi_ == 0) dpi_ = 96;
  accessibility_ = new CandidateAccessibilityRoot(hwnd_);
  accessibility_->SetSelectionCallback([this](std::size_t index) {
    if (selection_callback_) selection_callback_(index);
  });
  accessibility_->SetContent(content_);
  return EnsureLayout(0.0f);
}

void CandidateWindow::SetSelectionCallback(SelectionCallback callback) {
  selection_callback_ = std::move(callback);
}

void CandidateWindow::SetPageCallback(PageCallback callback) {
  page_callback_ = std::move(callback);
}

void CandidateWindow::SetContent(CandidateWindowContent content) {
  content_ = std::move(content);
  if (accessibility_ != nullptr) accessibility_->SetContent(content_);
  hover_index_.reset();
  scroll_offset_ = 0.0f;
  viewport_height_ = 0.0f;
  // Layout is deferred to the following ShowAt/layout query so a candidate
  // update lays out exactly once; ShowAt emits the single accessibility event.
  layout_dirty_ = true;
  content_changed_ = true;
  if (hwnd_ != nullptr) InvalidateRect(hwnd_, nullptr, FALSE);
}

const CandidateLayout& CandidateWindow::layout() {
  EnsureLayout();
  return layout_;
}

void CandidateWindow::SetViewportHeightLimit(float height_dips) {
  viewport_height_limit_ = std::max(0.0f, height_dips);
  EnsureLayout();
  ClampScrollOffset();
  if (accessibility_ != nullptr) {
    accessibility_->SetLayout(layout_, dpi_, scroll_offset_, viewport_height_);
  }
  if (hwnd_ != nullptr) InvalidateRect(hwnd_, nullptr, FALSE);
}

void CandidateWindow::ClampScrollOffset() {
  const float visible_height =
      viewport_height_ > 0.0f ? viewport_height_ : layout_.height;
  scroll_offset_ = std::clamp(scroll_offset_, 0.0f,
                              std::max(0.0f, layout_.height - visible_height));
}

void CandidateWindow::ScrollByLines(int lines) {
  EnsureLayout();
  scroll_offset_ += static_cast<float>(lines) * content_.font_size * 1.25f;
  ClampScrollOffset();
  if (accessibility_ != nullptr) {
    accessibility_->SetLayout(layout_, dpi_, scroll_offset_, viewport_height_);
  }
  if (hwnd_ != nullptr) InvalidateRect(hwnd_, nullptr, FALSE);
}

HRESULT CandidateWindow::ShowAt(const RECT& caret_rect, bool show_window) {
  if (hwnd_ == nullptr) return E_UNEXPECTED;
  RECT effective_caret = caret_rect;
  if (caret_rect.right <= caret_rect.left || caret_rect.bottom <= caret_rect.top) {
    if (last_valid_caret_.has_value()) effective_caret = *last_valid_caret_;
  } else {
    last_valid_caret_ = caret_rect;
  }
  dpi_ = GetDpiForWindow(hwnd_);
  if (dpi_ == 0) dpi_ = 96;
  if (render_target_ != nullptr) {
    render_target_->SetDpi(static_cast<float>(dpi_), static_cast<float>(dpi_));
  }

  MONITORINFO monitor_info = {sizeof(monitor_info)};
  HMONITOR monitor = MonitorFromRect(&effective_caret, MONITOR_DEFAULTTONEAREST);
  RECT screen_area = {0, 0, GetSystemMetrics(SM_CXSCREEN),
                      GetSystemMetrics(SM_CYSCREEN)};
  RECT work_area = screen_area;
  if (monitor != nullptr && GetMonitorInfoW(monitor, &monitor_info)) {
    screen_area = monitor_info.rcMonitor;
    work_area = monitor_info.rcWork;
  }
  RECT input_pane = {};
  if (GetInputPaneRect(&input_pane)) {
    work_area = LimitWorkAreaForInputPane(work_area, input_pane);
  }
  // Positioning inputs are resolved first so the single layout below already
  // knows its maximum width; a pure position change reuses the cached layout.
  const HRESULT layout_hr = EnsureLayout(
      PixelsToDips(screen_area.right - screen_area.left, dpi_) / 2.0f);
  if (FAILED(layout_hr)) return layout_hr;
  float available_height = PixelsToDips(work_area.bottom - work_area.top, dpi_);
  if (viewport_height_limit_ > 0.0f) {
    available_height = std::min(available_height, viewport_height_limit_);
  }
  viewport_height_ = std::min(layout_.height, std::max(1.0f, available_height));
  ClampScrollOffset();
  if (accessibility_ != nullptr) {
    accessibility_->SetLayout(layout_, dpi_, scroll_offset_, viewport_height_);
  }
  SIZE size = CandidateWindowPixelSize(layout_, dpi_);
  size.cx = std::min<LONG>(size.cx, std::max<LONG>(1, work_area.right - work_area.left));
  size.cy = std::max<LONG>(1, std::lround(viewport_height_ * dpi_ / 96.0f));
  const POINT point = PlaceCandidateWindow(effective_caret, size, work_area,
                                           Scale(4, dpi_));
  const bool placement_changed =
      !placement_valid_ || placement_size_.cx != size.cx ||
      placement_size_.cy != size.cy || placement_point_.x != point.x ||
      placement_point_.y != point.y;
  if (placement_changed) {
    const UINT flags = SWP_NOACTIVATE |
                       (show_window && !visible_ ? SWP_SHOWWINDOW : 0);
    if (!SetWindowPos(hwnd_, HWND_TOPMOST, point.x, point.y, size.cx, size.cy,
                      flags)) {
      return HRESULT_FROM_WIN32(GetLastError());
    }
    ++set_window_pos_count_;
    placement_valid_ = true;
    placement_size_ = size;
    placement_point_ = point;
  } else if (show_window && !visible_) {
    ShowWindow(hwnd_, SW_SHOWNOACTIVATE);
  }
  UpdateWindowRegion();
  InvalidateRect(hwnd_, nullptr, FALSE);
  // One event per candidate change: showing announces SHOW, a content update
  // of an already visible window announces CHANGE, and repeated positioning
  // with unchanged content stays silent.
  if (show_window && !visible_) {
    visible_ = true;
    NotifyEvent(EVENT_OBJECT_IME_SHOW);
  } else if (show_window && content_changed_) {
    NotifyEvent(EVENT_OBJECT_IME_CHANGE);
  }
  content_changed_ = false;
  return S_OK;
}

void CandidateWindow::Hide() {
  if (hwnd_ == nullptr) return;
  ShowWindow(hwnd_, SW_HIDE);
  hover_index_.reset();
  if (visible_) {
    visible_ = false;
    NotifyEvent(EVENT_OBJECT_IME_HIDE);
  }
}

void CandidateWindow::Destroy() {
  last_valid_caret_.reset();
  if (hwnd_ != nullptr) {
    Hide();
    DestroyWindow(hwnd_);
  }
  if (accessibility_ != nullptr) {
    UiaDisconnectProvider(accessibility_);
    delete accessibility_;
    accessibility_ = nullptr;
  }
  DiscardRenderTarget();
}

HRESULT CandidateWindow::Render() {
  const HRESULT hr = EnsureLayout();
  if (FAILED(hr)) return hr;
  return OnPaint();
}

HRESULT CandidateWindow::EnsureRenderTarget() {
  if (render_target_ != nullptr) return S_OK;
  if (hwnd_ == nullptr || d2d_factory_ == nullptr) return E_UNEXPECTED;
  RECT client = {};
  if (!GetClientRect(hwnd_, &client)) {
    return HRESULT_FROM_WIN32(GetLastError());
  }
  const D2D1_SIZE_U size =
      D2D1::SizeU(static_cast<UINT32>(std::max<LONG>(1, client.right - client.left)),
                  static_cast<UINT32>(std::max<LONG>(1, client.bottom - client.top)));
  const HRESULT hr = d2d_factory_->CreateHwndRenderTarget(
      D2D1::RenderTargetProperties(), D2D1::HwndRenderTargetProperties(hwnd_, size),
      &render_target_);
  if (SUCCEEDED(hr)) {
    render_target_->SetDpi(static_cast<float>(dpi_), static_cast<float>(dpi_));
    render_target_->SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
  }
  return hr;
}

void CandidateWindow::DiscardRenderTarget() {
  DiscardBrushes();
  render_target_.Reset();
}

void CandidateWindow::DiscardBrushes() {
  background_brush_.Reset();
  text_brush_.Reset();
  secondary_brush_.Reset();
  selected_brush_.Reset();
  hover_brush_.Reset();
  border_brush_.Reset();
  brush_target_ = nullptr;
  brushes_valid_ = false;
}

HRESULT CandidateWindow::EnsureTextFormats() {
  // The font family is fixed, so font size alone invalidates the pair.
  if (text_format_ != nullptr && footer_format_ != nullptr &&
      format_font_size_ == content_.font_size) {
    return S_OK;
  }
  text_format_.Reset();
  footer_format_.Reset();
  HRESULT hr = dwrite_factory_->CreateTextFormat(
      kFontFamily, nullptr, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL,
      DWRITE_FONT_STRETCH_NORMAL, content_.font_size, L"zh-CN", &text_format_);
  if (FAILED(hr)) return hr;
  text_format_->SetWordWrapping(DWRITE_WORD_WRAPPING_CHARACTER);
  text_format_->SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
  hr = dwrite_factory_->CreateTextFormat(
      kFontFamily, nullptr, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL,
      DWRITE_FONT_STRETCH_NORMAL, std::max(10.0f, content_.font_size - 2.0f),
      L"zh-CN", &footer_format_);
  if (FAILED(hr)) {
    text_format_.Reset();
    return hr;
  }
  footer_format_->SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
  footer_format_->SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
  format_font_size_ = content_.font_size;
  return S_OK;
}

HRESULT CandidateWindow::EnsureBrushes(bool dark) {
  if (brushes_valid_ && brush_target_ == render_target_.Get() &&
      brush_dark_ == dark) {
    return S_OK;
  }
  DiscardBrushes();
  const CandidateColors colors = ColorsForTheme(dark);
  HRESULT hr = render_target_->CreateSolidColorBrush(colors.background, &background_brush_);
  if (SUCCEEDED(hr)) hr = render_target_->CreateSolidColorBrush(colors.foreground, &text_brush_);
  if (SUCCEEDED(hr)) hr = render_target_->CreateSolidColorBrush(colors.secondary, &secondary_brush_);
  if (SUCCEEDED(hr)) hr = render_target_->CreateSolidColorBrush(colors.selected, &selected_brush_);
  if (SUCCEEDED(hr)) hr = render_target_->CreateSolidColorBrush(colors.hovered, &hover_brush_);
  if (SUCCEEDED(hr)) hr = render_target_->CreateSolidColorBrush(colors.border, &border_brush_);
  if (FAILED(hr)) {
    DiscardBrushes();
    return hr;
  }
  brush_target_ = render_target_.Get();
  brush_dark_ = dark;
  brushes_valid_ = true;
  return S_OK;
}

float CandidateWindow::MeasureText(const std::wstring& text,
                                   IDWriteTextFormat* format) {
  IDWriteTextFormat* selected_format = format != nullptr ? format : text_format_.Get();
  if (text.empty() || selected_format == nullptr) return 0.0f;
  Microsoft::WRL::ComPtr<IDWriteTextLayout> text_layout;
  const HRESULT hr = dwrite_factory_->CreateTextLayout(
      text.c_str(), static_cast<UINT32>(text.size()), selected_format, 4096.0f,
      256.0f, &text_layout);
  if (FAILED(hr)) return static_cast<float>(text.size()) * content_.font_size * 0.55f;
  DWRITE_TEXT_METRICS metrics = {};
  if (FAILED(text_layout->GetMetrics(&metrics))) return 0.0f;
  return metrics.widthIncludingTrailingWhitespace;
}

HRESULT CandidateWindow::EnsureLayout(float max_width) {
  if (!layout_dirty_ && (max_width < 0.0f || max_width == layout_max_width_)) {
    return S_OK;
  }
  return RebuildLayout(max_width < 0.0f ? layout_max_width_ : max_width);
}

HRESULT CandidateWindow::RebuildLayout(float max_width) {
  item_text_.clear();
  if (dwrite_factory_ == nullptr) return S_FALSE;

  const HRESULT hr = EnsureTextFormats();
  if (FAILED(hr)) return hr;

  std::vector<CandidateMeasure> measures;
  measures.reserve(content_.items.size());
  for (const CandidateWindowItem& item : content_.items) {
    std::wstring text = std::to_wstring(item.number) + L". " + item.word;
    measures.push_back({item.candidate_index, MeasureText(text)});
    item_text_.push_back(std::move(text));
  }
  const std::wstring status = content_.status == CandidateWindowStatus::Loading
                                  ? L"正在获取候选…"
                                  : content_.status == CandidateWindowStatus::Offline
                                        ? L"后端离线，Enter 上屏拼音"
                                        : L"";
  const std::wstring current_footer =
      std::to_wstring(content_.page_index + 1) + L" / " +
      std::to_wstring(content_.page_count);
  const std::wstring last_footer =
      std::to_wstring(content_.page_count) + L" / " +
      std::to_wstring(content_.page_count);
  const float page_indicator_width =
      std::max({MeasureText(current_footer, footer_format_.Get()),
                MeasureText(last_footer, footer_format_.Get()),
                MeasureText(L"99 / 99", footer_format_.Get())}) +
      8.0f;
  layout_ = BuildCandidateLayout(MeasureText(status), measures, content_.font_size,
                                 content_.page_count > 1, content_.layout_mode,
                                 max_width, page_indicator_width);
  layout_max_width_ = max_width;
  layout_dirty_ = false;
  ++layout_rebuild_count_;
  if (accessibility_ != nullptr) {
    accessibility_->SetLayout(layout_, dpi_, scroll_offset_, viewport_height_);
  }
  return S_OK;
}

void CandidateWindow::UpdateWindowRegion() {
  if (hwnd_ == nullptr) return;
  RECT client = {};
  if (!GetClientRect(hwnd_, &client)) return;
  const SIZE size = {client.right, client.bottom};
  if (region_dpi_ == dpi_ && region_size_.cx == size.cx &&
      region_size_.cy == size.cy) {
    return;
  }
  HRGN region = CreateRoundRectRgn(0, 0, client.right + 1, client.bottom + 1,
                                   Scale(16, dpi_), Scale(16, dpi_));
  if (region != nullptr && SetWindowRgn(hwnd_, region, FALSE)) {
    region_size_ = size;
    region_dpi_ = dpi_;
    ++region_rebuild_count_;
  }
}

HRESULT CandidateWindow::OnPaint() {
  HRESULT hr = EnsureRenderTarget();
  if (FAILED(hr)) return hr;
  hr = EnsureLayout();
  if (FAILED(hr)) return hr;

  const COLORREF system_background = GetSysColor(COLOR_WINDOW);
  const int brightness = static_cast<int>(0.299 * GetRValue(system_background) +
                                          0.587 * GetGValue(system_background) +
                                          0.114 * GetBValue(system_background));
  const bool dark = brightness < 128;
  const CandidateColors colors = ColorsForTheme(dark);
  hr = EnsureBrushes(dark);
  if (FAILED(hr)) return hr;

  render_target_->BeginDraw();
  render_target_->Clear(colors.background);
  const float visible_height =
      viewport_height_ > 0.0f ? viewport_height_ : layout_.height;
  const D2D1_ROUNDED_RECT window_rect = D2D1::RoundedRect(
      D2D1::RectF(0.5f, 0.5f, layout_.width - 0.5f, visible_height - 0.5f), 8.0f,
      8.0f);
  render_target_->FillRoundedRectangle(window_rect, background_brush_.Get());
  render_target_->DrawRoundedRectangle(window_rect, border_brush_.Get(), 1.0f);

  for (std::size_t index = 0; index < layout_.items.size(); ++index) {
    const CandidateLayoutItem& item = layout_.items[index];
    D2D1_RECT_F bounds = item.bounds;
    bounds.top -= scroll_offset_;
    bounds.bottom -= scroll_offset_;
    if (bounds.bottom <= 0.0f || bounds.top >= visible_height) continue;
    const D2D1_RECT_F clip = D2D1::RectF(
        bounds.left, std::max(0.0f, bounds.top), bounds.right,
        std::min(visible_height, bounds.bottom));
    render_target_->PushAxisAlignedClip(clip, D2D1_ANTIALIAS_MODE_ALIASED);
    if (item.candidate_index == content_.selected_index) {
      render_target_->FillRoundedRectangle(D2D1::RoundedRect(bounds, 4.0f, 4.0f),
                                           selected_brush_.Get());
    } else if (hover_index_ == item.candidate_index) {
      render_target_->FillRoundedRectangle(D2D1::RoundedRect(bounds, 4.0f, 4.0f),
                                           hover_brush_.Get());
    }
    if (index < item_text_.size()) {
      const std::wstring& text = item_text_[index];
      const float inset = std::min(8.0f, (bounds.right - bounds.left) / 4.0f);
      const D2D1_RECT_F text_rect = D2D1::RectF(
          bounds.left + inset, bounds.top, bounds.right - inset, bounds.bottom);
      render_target_->DrawText(text.c_str(), static_cast<UINT32>(text.size()),
                               text_format_.Get(), text_rect, text_brush_.Get());
    }
    render_target_->PopAxisAlignedClip();
  }

  if (layout_.items.empty() && content_.status != CandidateWindowStatus::Ready) {
    const std::wstring status = content_.status == CandidateWindowStatus::Loading
                                    ? L"正在获取候选…"
                                    : L"后端离线，Enter 上屏拼音";
    const float top = kPadding;
    const D2D1_RECT_F rect = D2D1::RectF(kPadding, top, layout_.width - kPadding,
                                         visible_height - kPadding);
    render_target_->DrawText(status.c_str(), static_cast<UINT32>(status.size()),
                             text_format_.Get(), rect, secondary_brush_.Get());
  }

  if (content_.page_count > 1 && footer_format_ != nullptr) {
    const std::wstring previous = L"‹";
    const std::wstring next = L"›";
    render_target_->DrawText(previous.c_str(), 1, text_format_.Get(),
                             layout_.previous_page_button, secondary_brush_.Get());
    render_target_->DrawText(next.c_str(), 1, text_format_.Get(),
                             layout_.next_page_button, secondary_brush_.Get());
    const std::wstring footer = std::to_wstring(content_.page_index + 1) + L" / " +
                                std::to_wstring(content_.page_count);
    render_target_->DrawText(footer.c_str(), static_cast<UINT32>(footer.size()),
                             footer_format_.Get(), layout_.page_indicator,
                             secondary_brush_.Get());
  }

  hr = render_target_->EndDraw();
  if (hr == D2DERR_RECREATE_TARGET) DiscardRenderTarget();
  return hr;
}

void CandidateWindow::UpdateHover(POINT point) {
  EnsureLayout();
  const auto hit = HitTestCandidate(layout_, PixelsToDips(point.x, dpi_),
                                    PixelsToDips(point.y, dpi_) + scroll_offset_);
  const bool changed = hover_index_ != hit;
  hover_index_ = hit;
  if (changed) InvalidateRect(hwnd_, nullptr, FALSE);
}

void CandidateWindow::NotifyEvent(DWORD event) {
  if (hwnd_ != nullptr) NotifyWinEvent(event, hwnd_, OBJID_CLIENT, CHILDID_SELF);
}

LRESULT CALLBACK CandidateWindow::WindowProc(HWND hwnd, UINT message,
                                             WPARAM wparam, LPARAM lparam) {
  CandidateWindow* self = reinterpret_cast<CandidateWindow*>(
      GetWindowLongPtrW(hwnd, GWLP_USERDATA));
  if (message == WM_NCCREATE) {
    const auto* create = reinterpret_cast<CREATESTRUCTW*>(lparam);
    self = static_cast<CandidateWindow*>(create->lpCreateParams);
    self->hwnd_ = hwnd;
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(self));
  }

  const LRESULT result = self != nullptr
                             ? self->HandleMessage(message, wparam, lparam)
                             : DefWindowProcW(hwnd, message, wparam, lparam);
  if (message == WM_NCDESTROY) SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
  return result;
}

LRESULT CandidateWindow::HandleMessage(UINT message, WPARAM wparam,
                                       LPARAM lparam) {
  switch (message) {
    case WM_GETOBJECT:
      if (lparam == UiaRootObjectId && accessibility_ != nullptr) {
        return UiaReturnRawElementProvider(hwnd_, wparam, lparam,
                                           accessibility_);
      }
      return DefWindowProcW(hwnd_, message, wparam, lparam);
    case WM_PAINT: {
      PAINTSTRUCT paint = {};
      BeginPaint(hwnd_, &paint);
      OnPaint();
      EndPaint(hwnd_, &paint);
      return 0;
    }
    case WM_ERASEBKGND:
      return 1;
    case WM_SIZE:
      if (render_target_ != nullptr) {
        render_target_->Resize(D2D1::SizeU(LOWORD(lparam), HIWORD(lparam)));
      }
      return 0;
    case WM_DPICHANGED: {
      dpi_ = HIWORD(wparam);
      if (dpi_ == 0) dpi_ = 96;
      if (render_target_ != nullptr) {
        render_target_->SetDpi(static_cast<float>(dpi_), static_cast<float>(dpi_));
      }
      const RECT* suggested = reinterpret_cast<const RECT*>(lparam);
      // Relayout against the new DPI's half-screen cap, the same measure
      // ShowAt uses. Passing -1 here would reuse layout_max_width_ computed
      // for the previous DPI until the next ShowAt.
      RECT monitor_rect = {0, 0, GetSystemMetrics(SM_CXSCREEN),
                           GetSystemMetrics(SM_CYSCREEN)};
      MONITORINFO monitor_info = {sizeof(monitor_info)};
      const HMONITOR monitor =
          suggested != nullptr
              ? MonitorFromRect(suggested, MONITOR_DEFAULTTONEAREST)
              : MonitorFromWindow(hwnd_, MONITOR_DEFAULTTONEAREST);
      if (monitor != nullptr && GetMonitorInfoW(monitor, &monitor_info)) {
        monitor_rect = monitor_info.rcMonitor;
      }
      layout_dirty_ = true;
      EnsureLayout(PixelsToDips(monitor_rect.right - monitor_rect.left, dpi_) / 2.0f);
      SIZE size = CandidateWindowPixelSize(layout_, dpi_);
      if (viewport_height_limit_ > 0.0f) {
        viewport_height_ = std::min(layout_.height, viewport_height_limit_);
        size.cy = std::max<LONG>(1, std::lround(viewport_height_ * dpi_ / 96.0f));
      }
      if (suggested != nullptr &&
          SetWindowPos(hwnd_, nullptr, suggested->left, suggested->top, size.cx,
                       size.cy, SWP_NOACTIVATE | SWP_NOZORDER)) {
        ++set_window_pos_count_;
        placement_valid_ = true;
        placement_size_ = size;
        placement_point_ = {suggested->left, suggested->top};
      }
      UpdateWindowRegion();
      InvalidateRect(hwnd_, nullptr, FALSE);
      return 0;
    }
    case WM_MOUSEWHEEL:
      ScrollByLines(GET_WHEEL_DELTA_WPARAM(wparam) > 0 ? 1 : -1);
      return 0;
    case WM_MOUSEACTIVATE:
      return MA_NOACTIVATE;
    case WM_MOUSEMOVE: {
      POINT point = {static_cast<LONG>(static_cast<short>(LOWORD(lparam))),
                     static_cast<LONG>(static_cast<short>(HIWORD(lparam)))};
      UpdateHover(point);
      TRACKMOUSEEVENT tracking = {sizeof(tracking), TME_LEAVE, hwnd_, 0};
      TrackMouseEvent(&tracking);
      return 0;
    }
    case WM_MOUSELEAVE:
      hover_index_.reset();
      InvalidateRect(hwnd_, nullptr, FALSE);
      return 0;
    case WM_LBUTTONUP: {
      POINT point = {static_cast<LONG>(static_cast<short>(LOWORD(lparam))),
                     static_cast<LONG>(static_cast<short>(HIWORD(lparam)))};
      EnsureLayout();
      const auto navigation = HitTestPageNavigation(
          layout_, PixelsToDips(point.x, dpi_), PixelsToDips(point.y, dpi_));
      if (navigation.has_value() && page_callback_ &&
          ((*navigation && content_.page_index + 1 < content_.page_count) ||
           (!*navigation && content_.page_index > 0))) {
        page_callback_(*navigation);
        return 0;
      }
      const auto hit = HitTestCandidate(layout_, PixelsToDips(point.x, dpi_),
                                        PixelsToDips(point.y, dpi_) + scroll_offset_);
      if (hit.has_value() && selection_callback_) {
        selection_callback_(*hit);
      }
      return 0;
    }
    case WM_SETCURSOR: {
      POINT point = {};
      GetCursorPos(&point);
      ScreenToClient(hwnd_, &point);
      EnsureLayout();
      const auto hit = HitTestCandidate(layout_, PixelsToDips(point.x, dpi_),
                                        PixelsToDips(point.y, dpi_) + scroll_offset_);
      SetCursor(LoadCursorW(nullptr, hit.has_value() ? IDC_HAND : IDC_ARROW));
      return TRUE;
    }
    case WM_NCDESTROY:
      DiscardRenderTarget();
      visible_ = false;
      hwnd_ = nullptr;
      return 0;
    default:
      return DefWindowProc(hwnd_, message, wparam, lparam);
  }
}

}  // namespace llm_ime
