#pragma once

#include <Windows.h>
#include <d2d1.h>
#include <dwrite.h>
#include <wrl/client.h>

#include <cstdint>
#include <functional>
#include <optional>
#include <string>
#include <vector>

#include "llm_ime/candidate_layout.h"

namespace llm_ime {

class CandidateAccessibilityRoot;

enum class CandidateWindowStatus { Ready, Loading, Offline };

inline bool ShouldPreserveCandidateWindow(bool loading, bool has_fresh_candidates,
                                          bool visible) noexcept {
  return loading && !has_fresh_candidates && visible;
}

struct CandidateWindowItem {
  std::size_t candidate_index = 0;
  unsigned number = 0;
  std::wstring word;
};

struct CandidateWindowContent {
  std::wstring preedit;
  std::vector<CandidateWindowItem> items;
  std::size_t selected_index = 0;
  std::size_t page_index = 0;
  std::size_t page_count = 0;
  std::size_t page_size = 9;
  std::size_t total_count = 0;
  float font_size = 14.0f;
  CandidateLayoutMode layout_mode = CandidateLayoutMode::Horizontal;
  CandidateWindowStatus status = CandidateWindowStatus::Ready;
};

class CandidateWindow final {
 public:
  using SelectionCallback = std::function<void(std::size_t candidate_index)>;
  using PageCallback = std::function<void(bool next)>;

  CandidateWindow() = default;
  ~CandidateWindow();

  CandidateWindow(const CandidateWindow&) = delete;
  CandidateWindow& operator=(const CandidateWindow&) = delete;

  HRESULT Create(HWND owner);
  void SetSelectionCallback(SelectionCallback callback);
  void SetPageCallback(PageCallback callback);
  void SetContent(CandidateWindowContent content);
  void SetViewportHeightLimit(float height_dips);
  void ScrollByLines(int lines);
  HRESULT ShowAt(const RECT& caret_rect, bool show_window = true);
  void Hide();
  void Destroy();
  HRESULT Render();

  HWND hwnd() const { return hwnd_; }
  bool visible() const { return visible_; }
  // Returns the current layout, rebuilding it lazily when content changed.
  const CandidateLayout& layout();
  float scroll_offset() const { return scroll_offset_; }
  float viewport_height() const { return viewport_height_; }
  std::uint32_t region_rebuild_count() const { return region_rebuild_count_; }
  std::uint32_t set_window_pos_count() const { return set_window_pos_count_; }
  std::uint32_t layout_rebuild_count() const { return layout_rebuild_count_; }

 private:
  static LRESULT CALLBACK WindowProc(HWND hwnd, UINT message, WPARAM wparam,
                                     LPARAM lparam);
  LRESULT HandleMessage(UINT message, WPARAM wparam, LPARAM lparam);
  HRESULT EnsureRenderTarget();
  void DiscardRenderTarget();
  HRESULT EnsureTextFormats();
  HRESULT EnsureBrushes(bool dark);
  void DiscardBrushes();
  HRESULT OnPaint();
  // max_width < 0 keeps the width of the last layout.
  HRESULT EnsureLayout(float max_width = -1.0f);
  HRESULT RebuildLayout(float max_width = 0.0f);
  float MeasureText(const std::wstring& text, IDWriteTextFormat* format = nullptr);
  void UpdateWindowRegion();
  void ClampScrollOffset();
  void UpdateHover(POINT point);
  void NotifyEvent(DWORD event);

  HWND hwnd_ = nullptr;
  UINT dpi_ = 96;
  bool visible_ = false;
  CandidateWindowContent content_;
  CandidateLayout layout_;
  float scroll_offset_ = 0.0f;
  float viewport_height_ = 0.0f;
  float viewport_height_limit_ = 0.0f;
  SIZE region_size_ = {};
  UINT region_dpi_ = 0;
  bool placement_valid_ = false;
  SIZE placement_size_ = {};
  POINT placement_point_ = {};
  std::optional<RECT> last_valid_caret_;
  std::uint32_t region_rebuild_count_ = 0;
  std::uint32_t set_window_pos_count_ = 0;
  std::uint32_t layout_rebuild_count_ = 0;
  bool layout_dirty_ = true;
  bool content_changed_ = false;
  float layout_max_width_ = 0.0f;
  float format_font_size_ = 0.0f;
  std::vector<std::wstring> item_text_;
  std::optional<std::size_t> hover_index_;
  SelectionCallback selection_callback_;
  PageCallback page_callback_;
  CandidateAccessibilityRoot* accessibility_ = nullptr;
  Microsoft::WRL::ComPtr<ID2D1Factory> d2d_factory_;
  Microsoft::WRL::ComPtr<IDWriteFactory> dwrite_factory_;
  Microsoft::WRL::ComPtr<IDWriteTextFormat> text_format_;
  Microsoft::WRL::ComPtr<IDWriteTextFormat> footer_format_;
  Microsoft::WRL::ComPtr<ID2D1HwndRenderTarget> render_target_;
  Microsoft::WRL::ComPtr<ID2D1SolidColorBrush> background_brush_;
  Microsoft::WRL::ComPtr<ID2D1SolidColorBrush> text_brush_;
  Microsoft::WRL::ComPtr<ID2D1SolidColorBrush> secondary_brush_;
  Microsoft::WRL::ComPtr<ID2D1SolidColorBrush> selected_brush_;
  Microsoft::WRL::ComPtr<ID2D1SolidColorBrush> hover_brush_;
  Microsoft::WRL::ComPtr<ID2D1SolidColorBrush> border_brush_;
  ID2D1HwndRenderTarget* brush_target_ = nullptr;
  bool brush_dark_ = false;
  bool brushes_valid_ = false;
};

}  // namespace llm_ime
