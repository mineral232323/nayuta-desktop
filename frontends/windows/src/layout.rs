//! DPI-aware geometry and hit-testing for the Win32 candidate popup window.
//!
//! Pure arithmetic with zero Win32 calls so layout clamping and click hit-testing are unit-tested
//! on every OS.

use nayuta_proto::CandidateList;

/// Screen-space rectangle (matches Win32 `RECT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub const fn width(self) -> i32 {
        self.right - self.left
    }

    pub const fn height(self) -> i32 {
        self.bottom - self.top
    }
}

/// Computed metrics for one candidate popup render pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CandidateLayout {
    pub window: Rect,
    pub row_height: i32,
    pub padding: i32,
    pub aux_height: i32,
    pub page_start: usize,
    pub visible_count: usize,
}

fn scale(px: i32, dpi: u32) -> i32 {
    let dpi = dpi.max(96) as i32;
    (px * dpi + 48) / 96
}

/// Computes the candidate window rectangle anchored near `caret` and clamped inside `work_area`.
pub fn compute_layout(
    list: &CandidateList,
    aux_text: Option<&str>,
    caret: Rect,
    work_area: Rect,
    dpi: u32,
) -> CandidateLayout {
    let page_size = list.page_size.clamp(1, 9);
    let page_start = (list.cursor / page_size) * page_size;
    let visible_count = list.items.len().saturating_sub(page_start).min(page_size);

    let padding = scale(6, dpi);
    let row_height = scale(28, dpi);
    let has_aux = aux_text.is_some_and(|s| !s.is_empty());
    let aux_height = if has_aux { scale(22, dpi) } else { 0 };

    // Estimate width from the widest visible candidate surface + annotation.
    let max_chars = list
        .items
        .iter()
        .skip(page_start)
        .take(visible_count)
        .map(|item| {
            let base = item.surface.chars().count();
            let ann = item
                .annotation
                .as_deref()
                .map(|a| a.chars().count() + 2)
                .unwrap_or(0);
            base + ann
        })
        .max()
        .unwrap_or(4);
    let min_width = scale(180, dpi);
    let max_width = scale(420, dpi);
    let est_width = scale(52, dpi) + (max_chars as i32) * scale(15, dpi);
    let width = est_width.clamp(min_width, max_width);
    let height = padding * 2 + (visible_count as i32) * row_height + aux_height;

    let gap = scale(4, dpi);
    let mut left = caret.left;
    let mut top = caret.bottom + gap;

    // Flip above the caret if the popup would run off the bottom of the monitor.
    if top + height > work_area.bottom && caret.top - gap - height >= work_area.top {
        top = caret.top - gap - height;
    }
    // Clamp cleanly inside the monitor work area.
    if left + width > work_area.right {
        left = (work_area.right - width).max(work_area.left);
    }
    if left < work_area.left {
        left = work_area.left;
    }
    if top + height > work_area.bottom {
        top = (work_area.bottom - height).max(work_area.top);
    }
    if top < work_area.top {
        top = work_area.top;
    }

    CandidateLayout {
        window: Rect {
            left,
            top,
            right: left + width,
            bottom: top + height,
        },
        row_height,
        padding,
        aux_height,
        page_start,
        visible_count,
    }
}

/// Maps a client-area Y coordinate (`WM_LBUTTONDOWN`) to a global candidate index.
pub fn hit_test_row(layout: CandidateLayout, client_y: i32) -> Option<usize> {
    if client_y < layout.padding || layout.row_height <= 0 {
        return None;
    }
    let rel = (client_y - layout.padding) / layout.row_height;
    let idx = usize::try_from(rel).ok()?;
    if idx < layout.visible_count {
        Some(layout.page_start + idx)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_list(count: usize, cursor: usize) -> CandidateList {
        let surfaces = (0..count).map(|i| format!("候補{i}"));
        CandidateList::new(surfaces, cursor)
    }

    #[test]
    fn flips_above_caret_near_bottom_of_screen_and_clamps_right() {
        let list = sample_list(5, 0);
        let work = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let caret = Rect {
            left: 1850,
            top: 980,
            right: 1860,
            bottom: 1004,
        };
        let layout = compute_layout(&list, None, caret, work, 96);
        assert!(layout.window.bottom <= work.bottom);
        assert!(layout.window.right <= work.right);
        assert!(layout.window.bottom <= caret.top);
    }

    #[test]
    fn hit_test_respects_page_offset_and_bounds() {
        let list = sample_list(12, 10); // page 2: items 9, 10, 11
        let work = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let caret = Rect {
            left: 100,
            top: 100,
            right: 110,
            bottom: 120,
        };
        let layout = compute_layout(&list, Some("補助"), caret, work, 96);
        assert_eq!(layout.page_start, 9);
        assert_eq!(layout.visible_count, 3);
        assert_eq!(hit_test_row(layout, layout.padding - 1), None);
        assert_eq!(hit_test_row(layout, layout.padding), Some(9));
        assert_eq!(
            hit_test_row(layout, layout.padding + layout.row_height),
            Some(10)
        );
        assert_eq!(
            hit_test_row(layout, layout.padding + layout.row_height * 2),
            Some(11)
        );
        // Aux footer row is not selectable.
        assert_eq!(
            hit_test_row(layout, layout.padding + layout.row_height * 3),
            None
        );
    }
}
