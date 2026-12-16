#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LayerState {
    is_pinned: bool,
    is_pass_through: bool,
}

impl LayerState {
    pub fn from_persisted(is_pinned: bool, is_pass_through: bool) -> Self {
        let mut s = Self {
            is_pinned,
            is_pass_through,
        };
        if s.is_pass_through {
            s.is_pinned = true;
        }
        s
    }

    pub fn is_pinned(&self) -> bool {
        self.is_pinned
    }

    pub fn is_pass_through(&self) -> bool {
        self.is_pass_through
    }

    pub fn set_pinned(&mut self, pinned: bool) {
        self.is_pinned = pinned;
        if !pinned {
            self.is_pass_through = false;
        }
    }

    pub fn set_pass_through(&mut self, pass_through: bool) {
        self.is_pass_through = pass_through;
        if pass_through {
            self.is_pinned = true;
        }
    }

    pub fn toggle_pinned(&mut self) {
        self.set_pinned(!self.is_pinned);
    }

    pub fn toggle_pass_through(&mut self) {
        self.set_pass_through(!self.is_pass_through);
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RectDip {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

impl RectDip {
    pub fn new(left: f64, top: f64, width: f64, height: f64) -> Self {
        Self {
            left,
            top,
            width,
            height,
        }
    }

    pub fn right(&self) -> f64 {
        self.left + self.width
    }

    pub fn bottom(&self) -> f64 {
        self.top + self.height
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.left && x <= self.right() && y >= self.top && y <= self.bottom()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RectPx {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl RectPx {
    pub fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub fn width(&self) -> i32 {
        (self.right - self.left).max(0)
    }

    pub fn height(&self) -> i32 {
        (self.bottom - self.top).max(0)
    }
}

pub fn default_todo_bounds(primary_work_area: RectDip) -> RectDip {
    const W: f64 = 280.0;
    const H: f64 = 364.0;
    RectDip::new(
        primary_work_area.right() - W - 20.0,
        primary_work_area.top + 20.0,
        W,
        H,
    )
}

pub fn is_window_bounds_visible(
    bounds: RectDip,
    virtual_screen: RectDip,
    monitors: &[RectDip],
) -> bool {
    if !bounds.left.is_finite()
        || !bounds.top.is_finite()
        || !bounds.width.is_finite()
        || !bounds.height.is_finite()
        || bounds.width < 100.0
        || bounds.height < 100.0
    {
        return false;
    }

    let inter_left = bounds.left.max(virtual_screen.left);
    let inter_top = bounds.top.max(virtual_screen.top);
    let inter_right = bounds.right().min(virtual_screen.right());
    let inter_bottom = bounds.bottom().min(virtual_screen.bottom());
    let inter_w = inter_right - inter_left;
    let inter_h = inter_bottom - inter_top;
    if inter_w < 60.0 || inter_h < 40.0 {
        return false;
    }

    let title_probe = (bounds.left + 30.0, bounds.top + 20.0);
    let center_probe = (
        bounds.left + bounds.width * 0.5,
        bounds.top + bounds.height * 0.5,
    );

    monitors
        .iter()
        .any(|m| m.contains(title_probe.0, title_probe.1) || m.contains(center_probe.0, center_probe.1))
}

pub fn clamp_drag_bounds(window: RectPx, cur_work: RectPx, all_works: &[RectPx]) -> (i32, i32) {
    let mut min_area_left = cur_work.left;
    let mut max_area_right = cur_work.right;
    let mut min_area_top = cur_work.top;
    let mut max_area_bottom = cur_work.bottom;

    for s in all_works {
        let v_overlap = s.bottom > cur_work.top && s.top < cur_work.bottom;
        if v_overlap {
            if (s.right - cur_work.left).abs() <= 4 {
                min_area_left = min_area_left.min(s.left);
            }
            if (s.left - cur_work.right).abs() <= 4 {
                max_area_right = max_area_right.max(s.right);
            }
        }
        let h_overlap = s.right > cur_work.left && s.left < cur_work.right;
        if h_overlap {
            if (s.bottom - cur_work.top).abs() <= 4 {
                min_area_top = min_area_top.min(s.top);
            }
            if (s.top - cur_work.bottom).abs() <= 4 {
                max_area_bottom = max_area_bottom.max(s.bottom);
            }
        }
    }

    let width = window.width().max(1);
    let height = window.height().max(1);
    let min_keep_w = (width / 5).max(1);
    let min_keep_h = ((height * 2) / 5).max(1);

    let left_low = min_area_left - (width - min_keep_w);
    let left_high = max_area_right - min_keep_w;
    let new_left = window.left.clamp(left_low, left_high.max(left_low));

    // 按窗口水平中心所在屏幕列限制顶边，防止错位多屏下标题栏越出屏幕上沿
    let center_x = new_left + width / 2;
    let column_top = all_works
        .iter()
        .filter(|s| center_x >= s.left && center_x < s.right)
        .map(|s| s.top)
        .min()
        .unwrap_or(cur_work.top);

    let min_top = min_area_top.max(column_top);
    let top_high = (max_area_bottom - min_keep_h).max(min_top);
    let new_top = window.top.clamp(min_top, top_high);

    (new_left, new_top)
}

pub fn compute_popup_position(
    anchor_x: i32,
    anchor_y: i32,
    offset_px: i32,
    win_w: i32,
    win_h: i32,
    work_area: RectPx,
    dpi_scale: f32,
) -> (i32, i32) {
    let margin = (10.0 * dpi_scale.max(1.0)).round() as i32;
    let mut x = anchor_x + offset_px;
    let mut y = anchor_y + offset_px;

    if x + win_w > work_area.right {
        x = if offset_px > 0 {
            anchor_x - win_w - offset_px
        } else {
            work_area.right - win_w - margin
        };
    }
    if y + win_h > work_area.bottom {
        let flip_gap = if offset_px > 0 { offset_px } else { margin };
        y = anchor_y - win_h - flip_gap;
    }

    x = x.clamp(work_area.left, (work_area.right - win_w).max(work_area.left));
    y = y.clamp(work_area.top, (work_area.bottom - win_h).max(work_area.top));
    (x, y)
}

pub fn compute_drag_scroll_step(rel_y: f32, list_height: f32) -> f32 {
    const EDGE_ZONE: f32 = 36.0;
    if list_height <= 0.0 {
        return 0.0;
    }
    if rel_y < EDGE_ZONE {
        let d = (EDGE_ZONE - rel_y).max(0.0);
        -(d * 0.25).clamp(2.0, 9.0)
    } else if rel_y > list_height - EDGE_ZONE {
        let d = (rel_y - (list_height - EDGE_ZONE)).max(0.0);
        (d * 0.25).clamp(2.0, 9.0)
    } else {
        0.0
    }
}

pub fn compute_drag_target_index(
    drag_top: f32,
    drag_height: f32,
    list_height: f32,
    item_centers: &[f32],
    from_index: usize,
    at_scroll_top: bool,
    at_scroll_bottom: bool,
) -> usize {
    if item_centers.is_empty() {
        return 0;
    }
    if at_scroll_top && drag_top <= 6.0 {
        return 0;
    }
    if at_scroll_bottom && drag_top + drag_height >= list_height - 6.0 {
        return item_centers.len() - 1;
    }
    let drag_center = drag_top + drag_height * 0.5;
    let mut target = from_index;
    for (idx, &center) in item_centers.iter().enumerate() {
        if idx < from_index && drag_center < center {
            target = target.min(idx);
        } else if idx > from_index && drag_center > center {
            target = target.max(idx);
        }
    }
    target
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer_state_enforces_pass_through_implies_pinned() {
        let mut st = LayerState::default();
        st.set_pass_through(true);
        assert!(st.is_pinned());
        assert!(st.is_pass_through());

        st.set_pinned(false);
        assert!(!st.is_pinned());
        assert!(!st.is_pass_through());

        let normalized = LayerState::from_persisted(false, true);
        assert!(normalized.is_pinned());
        assert!(normalized.is_pass_through());
    }

    #[test]
    fn clamp_drag_bounds_respects_negative_left_monitor_and_fractions() {
        let left_mon = RectPx::new(-1920, 200, 0, 1080);
        let main_mon = RectPx::new(0, 0, 1920, 1040);
        let all = [left_mon, main_mon];

        let win = RectPx::new(-2300, 50, -2300 + 280, 50 + 364);
        let (x, y) = clamp_drag_bounds(win, left_mon, &all);
        assert_eq!(x, -2144);
        assert_eq!(y, 200);

        let low_win = RectPx::new(500, 1000, 780, 1364);
        let (_, y2) = clamp_drag_bounds(low_win, main_mon, &all);
        assert_eq!(y2, 895);
    }

    #[test]
    fn popup_position_flips_when_overflowing_bottom_right() {
        let work = RectPx::new(0, 0, 1920, 1040);
        let (x, y) = compute_popup_position(1850, 950, 10, 300, 420, work, 1.0);
        assert_eq!(x, 1850 - 300 - 10);
        assert_eq!(y, 950 - 420 - 10);
    }

    #[test]
    fn checks_window_visibility_across_monitors() {
        let main_mon = RectDip::new(0.0, 0.0, 1920.0, 1040.0);
        let virt = RectDip::new(0.0, 0.0, 1920.0, 1040.0);
        let ok = default_todo_bounds(main_mon);
        assert_eq!((ok.width, ok.height), (280.0, 364.0));
        assert!(is_window_bounds_visible(ok, virt, &[main_mon]));

        let offscreen = RectDip::new(3000.0, 100.0, 280.0, 364.0);
        assert!(!is_window_bounds_visible(offscreen, virt, &[main_mon]));
    }

    #[test]
    fn drag_target_does_not_snap_to_ends_while_not_at_scroll_boundary() {
        let centers = [-80.0, -40.0, 0.0, 40.0, 80.0, 120.0];
        let target_mid = compute_drag_target_index(2.0, 40.0, 140.0, &centers, 4, false, false);
        assert_eq!(target_mid, 3);
        let target_top = compute_drag_target_index(2.0, 40.0, 140.0, &centers, 4, true, false);
        assert_eq!(target_top, 0);
    }
}
