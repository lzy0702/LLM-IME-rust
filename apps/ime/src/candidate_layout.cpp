#include "llm_ime/candidate_layout.h"

#include <algorithm>
#include <cmath>

namespace llm_ime {
namespace {

constexpr float kMinWidth = 320.0f;
constexpr float kMaxWidth = 720.0f;
constexpr float kPadding = 12.0f;
constexpr float kItemGap = 8.0f;
constexpr float kItemHorizontalPadding = 20.0f;
constexpr float kPageButtonWidth = 28.0f;
constexpr float kPageSectionGap = 12.0f;

float ClampWidth(float value, float max_width) {
  const float upper = std::max(1.0f, max_width);
  const float lower = std::min(kMinWidth, upper);
  return std::clamp(value, lower, upper);
}

}  // namespace

CandidateLayout BuildCandidateLayout(
    float status_width, const std::vector<CandidateMeasure>& items,
    float font_size, bool show_page_navigation,
    CandidateLayoutMode mode, float max_width, float page_indicator_width) {
  CandidateLayout layout;
  const float width_limit = max_width > 0.0f ? max_width : kMaxWidth;
  const float safe_font_size = std::clamp(font_size, 8.0f, 32.0f);
  const float row_height = safe_font_size * 1.25f;
  layout.footer_height =
      mode == CandidateLayoutMode::Vertical && show_page_navigation ? 22.0f : 0.0f;

  const auto item_height = [row_height](const CandidateMeasure& item, float width) {
    const float text_width = std::max(1.0f, width - 16.0f);
    const float lines = std::max(1.0f, std::ceil(item.text_width / text_width));
    return lines * row_height;
  };
  if (mode == CandidateLayoutMode::Vertical) {
    layout.width = ClampWidth(std::max(360.0f, status_width + 2.0f * kPadding),
                              width_limit);
    const float item_width = layout.width - 2.0f * kPadding;
    float y = kPadding;
    for (const CandidateMeasure& item : items) {
      const float height = item_height(item, item_width);
      layout.items.push_back(
          {item.candidate_index,
           D2D1::RectF(kPadding, y, kPadding + item_width, y + height)});
      y += height;
    }
    if (items.empty()) y += item_height({0, status_width}, item_width);
    layout.height = y + layout.footer_height + kPadding;
  } else {
    float natural_width = 0.0f;
    for (const CandidateMeasure& item : items) {
      natural_width += std::max(48.0f, std::max(0.0f, item.text_width) +
                                            kItemHorizontalPadding);
    }
    const float gaps_width = items.size() > 1
                                 ? static_cast<float>(items.size() - 1) * kItemGap
                                 : 0.0f;
    const float navigation_width = show_page_navigation
                                       ? 2.0f * kPageButtonWidth +
                                             page_indicator_width + kPageSectionGap
                                       : 0.0f;
    layout.width = ClampWidth(
        std::max(natural_width + gaps_width + navigation_width + 2.0f * kPadding,
                 std::max(0.0f, status_width) + navigation_width +
                     2.0f * kPadding),
        width_limit);

    float x = kPadding;
    float y = kPadding;
    float current_row_height = row_height;
    std::size_t row = 0;
    for (const CandidateMeasure& item : items) {
      const float available = layout.width - 2.0f * kPadding -
                              (row == 0 ? navigation_width : 0.0f);
      const float natural_item_width =
          std::max(48.0f, std::max(0.0f, item.text_width) + kItemHorizontalPadding);
      float item_width = std::min(natural_item_width, std::max(1.0f, available));
      if (x > kPadding && x + item_width > layout.width - kPadding -
                                               (row == 0 ? navigation_width : 0.0f)) {
        y += current_row_height;
        current_row_height = row_height;
        ++row;
        x = kPadding;
        const float next_available = layout.width - 2.0f * kPadding;
        item_width = std::min(natural_item_width, std::max(1.0f, next_available));
      }
      const float height = item_height(item, item_width);
      layout.items.push_back(
          {item.candidate_index,
           D2D1::RectF(x, y, x + item_width, y + height)});
      current_row_height = std::max(current_row_height, height);
      x += item_width + kItemGap;
    }
    if (items.empty()) {
      current_row_height = item_height(
          {0, status_width}, layout.width - 2.0f * kPadding);
    }
    layout.height = y + current_row_height + kPadding;
  }

  if (show_page_navigation) {
    const bool compact = mode == CandidateLayoutMode::Horizontal;
    const float top = compact ? kPadding : layout.height - layout.footer_height;
    const float bottom = compact ? top + row_height : layout.height - 4.0f;
    const float previous_left = compact
                                    ? layout.width - kPadding -
                                          2.0f * kPageButtonWidth - page_indicator_width
                                    : 8.0f;
    const float next_left = compact ? layout.width - kPadding - kPageButtonWidth
                                    : layout.width - 44.0f;
    layout.previous_page_button = D2D1::RectF(
        previous_left, top, previous_left + kPageButtonWidth, bottom);
    layout.next_page_button =
        D2D1::RectF(next_left, top, next_left + kPageButtonWidth, bottom);
    layout.page_indicator = D2D1::RectF(layout.previous_page_button.right + 4.0f,
                                        top, layout.next_page_button.left - 4.0f,
                                        bottom);
  }
  return layout;
}

std::optional<std::size_t> HitTestCandidate(const CandidateLayout& layout,
                                            float x, float y) {
  for (const CandidateLayoutItem& item : layout.items) {
    if (x >= item.bounds.left && x < item.bounds.right &&
        y >= item.bounds.top && y < item.bounds.bottom) {
      return item.candidate_index;
    }
  }
  return std::nullopt;
}

std::optional<bool> HitTestPageNavigation(const CandidateLayout& layout,
                                          float x, float y) {
  const auto contains = [x, y](const D2D1_RECT_F& rect) {
    return x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom;
  };
  if (contains(layout.previous_page_button)) return false;
  if (contains(layout.next_page_button)) return true;
  return std::nullopt;
}

SIZE CandidateWindowPixelSize(const CandidateLayout& layout, UINT dpi) {
  const auto scale = [dpi](float value) {
    return static_cast<LONG>(std::lround(value * static_cast<float>(dpi) / 96.0f));
  };
  return {std::max<LONG>(1, scale(layout.width)),
          std::max<LONG>(1, scale(layout.height))};
}

POINT PlaceCandidateWindow(RECT caret_rect, SIZE window_size, RECT work_area,
                           int gap, bool* flipped) {
  const long long left = std::max<long long>(
      work_area.left,
      std::min<long long>(caret_rect.left,
                          static_cast<long long>(work_area.right) - window_size.cx));
  const long long below = static_cast<long long>(caret_rect.bottom) + gap;
  const long long above = static_cast<long long>(caret_rect.top) - window_size.cy - gap;
  const long long below_space = static_cast<long long>(work_area.bottom) - caret_rect.bottom;
  const long long above_space = static_cast<long long>(caret_rect.top) - work_area.top;
  bool flip = below + window_size.cy > work_area.bottom &&
              (above >= work_area.top || above_space > below_space);
  long long top = flip ? above : below;
  top = std::max<long long>(
      work_area.top,
      std::min<long long>(top, static_cast<long long>(work_area.bottom) - window_size.cy));
  if (work_area.bottom - work_area.top < window_size.cy) top = work_area.top;
  if (flipped != nullptr) *flipped = flip;
  return {static_cast<LONG>(left), static_cast<LONG>(top)};
}

RECT LimitWorkAreaForInputPane(RECT work_area, RECT input_pane_rect) {
  if (input_pane_rect.left == input_pane_rect.right ||
      input_pane_rect.top == input_pane_rect.bottom ||
      input_pane_rect.bottom <= work_area.top ||
      input_pane_rect.top >= work_area.bottom) {
    return work_area;
  }
  if (input_pane_rect.top > work_area.top) {
    work_area.bottom = std::max(work_area.top, input_pane_rect.top);
  } else if (input_pane_rect.bottom < work_area.bottom) {
    work_area.top = input_pane_rect.bottom;
  }
  return work_area;
}

}  // namespace llm_ime
