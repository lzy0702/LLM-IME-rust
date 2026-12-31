#pragma once

#include <Windows.h>
#include <d2d1.h>

#include <cstddef>
#include <optional>
#include <vector>

namespace llm_ime {

enum class CandidateLayoutMode { Horizontal, Vertical };

struct CandidateMeasure {
  std::size_t candidate_index = 0;
  float text_width = 0.0f;
};

struct CandidateLayoutItem {
  std::size_t candidate_index = 0;
  D2D1_RECT_F bounds = {};
};

struct CandidateLayout {
  float width = 320.0f;
  float height = 64.0f;
  float footer_height = 0.0f;
  D2D1_RECT_F previous_page_button = {};
  D2D1_RECT_F next_page_button = {};
  D2D1_RECT_F page_indicator = {};
  std::vector<CandidateLayoutItem> items;
};

CandidateLayout BuildCandidateLayout(
    float status_width, const std::vector<CandidateMeasure>& items,
    float font_size, bool show_page_navigation,
    CandidateLayoutMode mode = CandidateLayoutMode::Horizontal,
    float max_width = 0.0f, float page_indicator_width = 48.0f);
std::optional<std::size_t> HitTestCandidate(const CandidateLayout& layout,
                                            float x, float y);
std::optional<bool> HitTestPageNavigation(const CandidateLayout& layout,
                                          float x, float y);
SIZE CandidateWindowPixelSize(const CandidateLayout& layout, UINT dpi);
POINT PlaceCandidateWindow(RECT caret_rect, SIZE window_size, RECT work_area,
                           int gap, bool* flipped = nullptr);
RECT LimitWorkAreaForInputPane(RECT work_area, RECT input_pane_rect);

}  // namespace llm_ime
