const MIN_WIDTH: f32 = 320.0;
const MAX_WIDTH: f32 = 720.0;
const VERTICAL_MIN_WIDTH: f32 = 360.0;
const PADDING: f32 = 12.0;
const ITEM_GAP: f32 = 8.0;
const ITEM_HORIZONTAL_PADDING: f32 = 20.0;
const PAGE_BUTTON_WIDTH: f32 = 28.0;
const PAGE_SECTION_GAP: f32 = 12.0;
const VERTICAL_FOOTER_HEIGHT: f32 = 22.0;
const DEFAULT_CARET_GAP: i32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CandidateLayoutMode {
    #[default]
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CandidateWindowStatus {
    #[default]
    Ready,
    Loading,
    Offline,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CandidateWindowItem {
    pub candidate_index: usize,
    pub number: u32,
    pub word: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CandidateWindowContent {
    pub preedit: String,
    pub items: Vec<CandidateWindowItem>,
    pub selected_index: usize,
    pub page_index: usize,
    pub page_count: usize,
    pub page_size: usize,
    pub total_count: usize,
    pub font_size: f32,
    pub layout_mode: CandidateLayoutMode,
    pub status: CandidateWindowStatus,
}

impl Default for CandidateWindowContent {
    fn default() -> Self {
        Self {
            preedit: String::new(),
            items: Vec::new(),
            selected_index: 0,
            page_index: 0,
            page_count: 0,
            page_size: 9,
            total_count: 0,
            font_size: 14.0,
            layout_mode: CandidateLayoutMode::Horizontal,
            status: CandidateWindowStatus::Ready,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RectF {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl RectF {
    pub const fn new(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Half-open containment test: `[left, right) × [top, bottom)`.
    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RectI {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SizeI {
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PointI {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CandidateMeasure {
    pub candidate_index: usize,
    pub text_width: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CandidateLayoutItem {
    pub candidate_index: usize,
    pub bounds: RectF,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CandidateLayout {
    pub width: f32,
    pub height: f32,
    pub footer_height: f32,
    pub previous_page_button: RectF,
    pub next_page_button: RectF,
    pub page_indicator: RectF,
    pub items: Vec<CandidateLayoutItem>,
}

impl Default for CandidateLayout {
    fn default() -> Self {
        Self {
            width: MIN_WIDTH,
            height: 64.0,
            footer_height: 0.0,
            previous_page_button: RectF::default(),
            next_page_button: RectF::default(),
            page_indicator: RectF::default(),
            items: Vec::new(),
        }
    }
}

fn clamp_width(value: f32, max_width: f32) -> f32 {
    let upper = max_width.max(1.0);
    let lower = MIN_WIDTH.min(upper);
    value.clamp(lower, upper)
}

fn item_height(row_height: f32, text_width: f32, width: f32) -> f32 {
    let available_text = (width - 16.0).max(1.0);
    let lines = (text_width / available_text).ceil().max(1.0);
    lines * row_height
}

pub fn build_horizontal_layout(
    status_width: f32,
    items: &[CandidateMeasure],
    font_size: f32,
    show_page_navigation: bool,
    max_width: f32,
    page_indicator_width: f32,
) -> CandidateLayout {
    build_candidate_layout(
        status_width,
        items,
        font_size,
        show_page_navigation,
        CandidateLayoutMode::Horizontal,
        max_width,
        page_indicator_width,
    )
}

pub fn build_vertical_layout(
    status_width: f32,
    items: &[CandidateMeasure],
    font_size: f32,
    show_page_navigation: bool,
    max_width: f32,
    page_indicator_width: f32,
) -> CandidateLayout {
    build_candidate_layout(
        status_width,
        items,
        font_size,
        show_page_navigation,
        CandidateLayoutMode::Vertical,
        max_width,
        page_indicator_width,
    )
}

pub fn build_candidate_layout(
    status_width: f32,
    items: &[CandidateMeasure],
    font_size: f32,
    show_page_navigation: bool,
    mode: CandidateLayoutMode,
    max_width: f32,
    page_indicator_width: f32,
) -> CandidateLayout {
    let mut layout = CandidateLayout::default();
    let width_limit = if max_width > 0.0 {
        max_width
    } else {
        MAX_WIDTH
    };
    let safe_font_size = font_size.clamp(8.0, 32.0);
    let row_height = safe_font_size * 1.25;
    layout.footer_height = if mode == CandidateLayoutMode::Vertical && show_page_navigation {
        VERTICAL_FOOTER_HEIGHT
    } else {
        0.0
    };

    if mode == CandidateLayoutMode::Vertical {
        layout.width = clamp_width(
            VERTICAL_MIN_WIDTH.max(status_width + 2.0 * PADDING),
            width_limit,
        );
        let item_width = layout.width - 2.0 * PADDING;
        let mut y = PADDING;
        for item in items {
            let height = item_height(row_height, item.text_width, item_width);
            layout.items.push(CandidateLayoutItem {
                candidate_index: item.candidate_index,
                bounds: RectF::new(PADDING, y, PADDING + item_width, y + height),
            });
            y += height;
        }
        if items.is_empty() {
            y += item_height(row_height, status_width, item_width);
        }
        layout.height = y + layout.footer_height + PADDING;
    } else {
        let mut natural_width = 0.0_f32;
        for item in items {
            natural_width += (item.text_width.max(0.0) + ITEM_HORIZONTAL_PADDING).max(48.0);
        }
        let gaps_width = if items.len() > 1 {
            (items.len() - 1) as f32 * ITEM_GAP
        } else {
            0.0
        };
        let navigation_width = if show_page_navigation {
            2.0 * PAGE_BUTTON_WIDTH + page_indicator_width + PAGE_SECTION_GAP
        } else {
            0.0
        };
        layout.width = clamp_width(
            (natural_width + gaps_width + navigation_width + 2.0 * PADDING)
                .max(status_width.max(0.0) + navigation_width + 2.0 * PADDING),
            width_limit,
        );

        let mut x = PADDING;
        let mut y = PADDING;
        let mut current_row_height = row_height;
        let mut row: usize = 0;
        for item in items {
            let row_nav = if row == 0 { navigation_width } else { 0.0 };
            let available = layout.width - 2.0 * PADDING - row_nav;
            let natural_item_width =
                (item.text_width.max(0.0) + ITEM_HORIZONTAL_PADDING).max(48.0);
            let mut item_width = natural_item_width.min(available.max(1.0));
            if x > PADDING && x + item_width > layout.width - PADDING - row_nav {
                y += current_row_height;
                current_row_height = row_height;
                row += 1;
                x = PADDING;
                let next_available = layout.width - 2.0 * PADDING;
                item_width = natural_item_width.min(next_available.max(1.0));
            }
            let height = item_height(row_height, item.text_width, item_width);
            layout.items.push(CandidateLayoutItem {
                candidate_index: item.candidate_index,
                bounds: RectF::new(x, y, x + item_width, y + height),
            });
            current_row_height = current_row_height.max(height);
            x += item_width + ITEM_GAP;
        }
        if items.is_empty() {
            current_row_height = item_height(
                row_height,
                status_width,
                layout.width - 2.0 * PADDING,
            );
        }
        layout.height = y + current_row_height + PADDING;
    }

    if show_page_navigation {
        let compact = mode == CandidateLayoutMode::Horizontal;
        let top = if compact {
            PADDING
        } else {
            layout.height - layout.footer_height
        };
        let bottom = if compact {
            top + row_height
        } else {
            layout.height - 4.0
        };
        let previous_left = if compact {
            layout.width - PADDING - 2.0 * PAGE_BUTTON_WIDTH - page_indicator_width
        } else {
            8.0
        };
        let next_left = if compact {
            layout.width - PADDING - PAGE_BUTTON_WIDTH
        } else {
            layout.width - 44.0
        };
        layout.previous_page_button =
            RectF::new(previous_left, top, previous_left + PAGE_BUTTON_WIDTH, bottom);
        layout.next_page_button =
            RectF::new(next_left, top, next_left + PAGE_BUTTON_WIDTH, bottom);
        layout.page_indicator = RectF::new(
            layout.previous_page_button.right + 4.0,
            top,
            layout.next_page_button.left - 4.0,
            bottom,
        );
    }

    layout
}

pub fn hit_test_candidate(layout: &CandidateLayout, x: f32, y: f32) -> Option<usize> {
    layout
        .items
        .iter()
        .find(|item| item.bounds.contains(x, y))
        .map(|item| item.candidate_index)
}

pub fn hit_test_page_navigation(layout: &CandidateLayout, x: f32, y: f32) -> Option<bool> {
    if layout.previous_page_button.contains(x, y) {
        return Some(false);
    }
    if layout.next_page_button.contains(x, y) {
        return Some(true);
    }
    None
}

pub fn candidate_window_pixel_size(layout: &CandidateLayout, dpi: u32) -> SizeI {
    let scale = |value: f32| -> i32 { (value * dpi as f32 / 96.0).round() as i32 };
    SizeI {
        width: scale(layout.width).max(1),
        height: scale(layout.height).max(1),
    }
}

/// Computes the candidate window top-left coordinate using `i64` arithmetic so
/// negative secondary-monitor coordinates never overflow.
pub fn place_candidate_window(caret: RectI, win: SizeI, work: RectI) -> PointI {
    place_candidate_window_with_gap(caret, win, work, DEFAULT_CARET_GAP).0
}

pub fn place_candidate_window_with_gap(
    caret: RectI,
    win: SizeI,
    work: RectI,
    gap: i32,
) -> (PointI, bool) {
    let work_left = i64::from(work.left);
    let work_top = i64::from(work.top);
    let work_right = i64::from(work.right);
    let work_bottom = i64::from(work.bottom);
    let caret_left = i64::from(caret.left);
    let caret_top = i64::from(caret.top);
    let caret_bottom = i64::from(caret.bottom);
    let win_w = i64::from(win.width);
    let win_h = i64::from(win.height);
    let gap = i64::from(gap);

    let left = work_left.max(caret_left.min(work_right - win_w));
    let below = caret_bottom + gap;
    let above = caret_top - win_h - gap;
    let below_space = work_bottom - caret_bottom;
    let above_space = caret_top - work_top;
    let flip = below + win_h > work_bottom && (above >= work_top || above_space > below_space);
    let mut top = if flip { above } else { below };
    top = work_top.max(top.min(work_bottom - win_h));
    if work_bottom - work_top < win_h {
        top = work_top;
    }

    (
        PointI {
            x: left.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            y: top.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        },
        flip,
    )
}

pub fn limit_work_area_for_input_pane(mut work: RectI, pane: RectI) -> RectI {
    if pane.left == pane.right
        || pane.top == pane.bottom
        || pane.bottom <= work.top
        || pane.top >= work.bottom
    {
        return work;
    }
    if pane.top > work.top {
        work.bottom = work.top.max(pane.top);
    } else if pane.bottom < work.bottom {
        work.top = pane.bottom;
    }
    work
}

pub fn should_preserve_candidate_window(
    composing: bool,
    loading: bool,
    has_fresh: bool,
    visible: bool,
    has_items: bool,
) -> bool {
    composing && loading && !has_fresh && visible && has_items
}
