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

    pub fn contains_point(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
}

pub const DEFAULT_TODO_W_DIP: f32 = 280.0;
pub const DEFAULT_TODO_H_DIP: f32 = 364.0;
pub const MIN_TODO_W_DIP: f32 = 200.0;
pub const MIN_TODO_H_DIP: f32 = 200.0;
pub const SNAP_EDGE_MARGIN_PX: i32 = 5;
const MONITOR_ADJACENCY_TOLERANCE_PX: i32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorMetricsPx {
    pub monitor: RectPx,
    pub work: RectPx,
    pub dpi: u32,
}

impl MonitorMetricsPx {
    pub fn new(monitor: RectPx, work: RectPx, dpi: u32) -> Self {
        Self {
            monitor,
            work,
            dpi: dpi.max(96),
        }
    }

    pub fn scale(self) -> f32 {
        self.dpi.max(96) as f32 / 96.0
    }
}

fn rect_intersection_area(a: RectPx, b: RectPx) -> i64 {
    let iw = i64::from(a.right.min(b.right)) - i64::from(a.left.max(b.left));
    let ih = i64::from(a.bottom.min(b.bottom)) - i64::from(a.top.max(b.top));
    if iw > 0 && ih > 0 { iw * ih } else { 0 }
}

fn rect_distance_sq(a: RectPx, b: RectPx) -> i64 {
    let dx = if a.right <= b.left {
        i64::from(b.left) - i64::from(a.right)
    } else if a.left >= b.right {
        i64::from(a.left) - i64::from(b.right)
    } else {
        0
    };
    let dy = if a.bottom <= b.top {
        i64::from(b.top) - i64::from(a.bottom)
    } else if a.top >= b.bottom {
        i64::from(a.top) - i64::from(b.bottom)
    } else {
        0
    };
    dx * dx + dy * dy
}

pub fn select_host_monitor_index(rect: RectPx, monitors: &[MonitorMetricsPx]) -> Option<usize> {
    if monitors.is_empty() {
        return None;
    }

    let mut best_area_idx: Option<usize> = None;
    let mut best_area: i64 = 0;
    for (idx, m) in monitors.iter().enumerate() {
        let area = rect_intersection_area(rect, m.monitor);
        if area > best_area {
            best_area = area;
            best_area_idx = Some(idx);
        }
    }
    if best_area_idx.is_some() {
        return best_area_idx;
    }

    monitors
        .iter()
        .enumerate()
        .min_by_key(|(_, m)| rect_distance_sq(rect, m.monitor))
        .map(|(idx, _)| idx)
}

fn has_adjacent_horizontal_edge(
    host_idx: usize,
    is_left: bool,
    window: RectPx,
    monitors: &[MonitorMetricsPx],
) -> bool {
    let host = monitors[host_idx];
    // 取窗口顶边与宿主工作区顶边的较大值，保证等高双屏顶边微越界时不误弹水平，
    // 同时防止高低错位双屏将标题栏拖入矮屏上方的无显示器黑洞区
    let eff_top = window.top.max(host.work.top);

    monitors.iter().enumerate().any(|(i, s)| {
        if i == host_idx {
            return false;
        }
        let edge_touches = if is_left {
            (s.monitor.right - host.monitor.left).abs() <= MONITOR_ADJACENCY_TOLERANCE_PX
        } else {
            (s.monitor.left - host.monitor.right).abs() <= MONITOR_ADJACENCY_TOLERANCE_PX
        };
        if !edge_touches {
            return false;
        }
        let adj_top = s.monitor.top.max(host.monitor.top);
        let adj_bottom = s.monitor.bottom.min(host.monitor.bottom);
        if adj_bottom <= adj_top {
            return false;
        }
        window.bottom > adj_top
            && window.top < adj_bottom
            && eff_top >= s.work.top
            && eff_top < s.monitor.bottom
    })
}

fn has_adjacent_vertical_edge(
    host_idx: usize,
    is_top: bool,
    window: RectPx,
    monitors: &[MonitorMetricsPx],
) -> bool {
    let host = monitors[host_idx];
    monitors.iter().enumerate().any(|(i, s)| {
        if i == host_idx {
            return false;
        }
        let edge_touches = if is_top {
            (s.monitor.bottom - host.monitor.top).abs() <= MONITOR_ADJACENCY_TOLERANCE_PX
        } else {
            (s.monitor.top - host.monitor.bottom).abs() <= MONITOR_ADJACENCY_TOLERANCE_PX
        };
        if !edge_touches {
            return false;
        }
        let adj_left = s.monitor.left.max(host.monitor.left);
        let adj_right = s.monitor.right.min(host.monitor.right);
        adj_right > adj_left && window.right > adj_left && window.left < adj_right
    })
}

pub fn snap_window_to_screen_edges(window: RectPx, monitors: &[MonitorMetricsPx]) -> (i32, i32) {
    if monitors.is_empty() {
        return (window.left, window.top);
    }

    let width = window.width().max(1);
    let height = window.height().max(1);
    let is_multi_screen = monitors.len() > 1;

    let host_idx = select_host_monitor_index(window, monitors).unwrap_or(0);
    let host = monitors[host_idx];

    let mut new_left = window.left;
    if window.left < host.work.left {
        let is_adjacent =
            is_multi_screen && has_adjacent_horizontal_edge(host_idx, true, window, monitors);
        if !is_adjacent {
            new_left = host.work.left + SNAP_EDGE_MARGIN_PX;
        }
    } else if window.right > host.work.right {
        let is_adjacent =
            is_multi_screen && has_adjacent_horizontal_edge(host_idx, false, window, monitors);
        if !is_adjacent {
            new_left = (host.work.right - width - SNAP_EDGE_MARGIN_PX).max(host.work.left);
        }
    }

    let h_rect = RectPx::new(new_left, window.top, new_left + width, window.top + height);
    let v_host_idx = select_host_monitor_index(h_rect, monitors).unwrap_or(host_idx);
    let v_host = monitors[v_host_idx];

    let mut new_top = window.top;
    if h_rect.top < v_host.work.top {
        let is_adjacent =
            is_multi_screen && has_adjacent_vertical_edge(v_host_idx, true, h_rect, monitors);
        if !is_adjacent {
            new_top = v_host.work.top + SNAP_EDGE_MARGIN_PX;
        }
    } else if h_rect.bottom > v_host.work.bottom {
        let is_adjacent =
            is_multi_screen && has_adjacent_vertical_edge(v_host_idx, false, h_rect, monitors);
        if !is_adjacent {
            new_top = (v_host.work.bottom - height - SNAP_EDGE_MARGIN_PX).max(v_host.work.top);
        }
    }

    (new_left, new_top)
}

pub fn default_todo_bounds_px(
    primary: MonitorMetricsPx,
    width_dip: f32,
    height_dip: f32,
) -> (RectPx, u32) {
    let dpi = primary.dpi.max(96);
    let scale = dpi as f32 / 96.0;
    let pw = (width_dip.max(MIN_TODO_W_DIP) * scale).round().max(1.0) as i32;
    let ph = (height_dip.max(MIN_TODO_H_DIP) * scale).round().max(1.0) as i32;
    let margin = (20.0 * scale).round() as i32;
    let x = (primary.work.right - pw - margin).max(primary.work.left);
    let y = (primary.work.top + margin).min((primary.work.bottom - ph).max(primary.work.top));
    (RectPx::new(x, y, x + pw, y + ph), dpi)
}

pub fn resolve_saved_todo_bounds_px(
    left_norm: f64,
    top_norm: f64,
    width_dip: f64,
    height_dip: f64,
    primary_scale: f64,
    monitors: &[MonitorMetricsPx],
) -> Option<(RectPx, u32, f32, f32)> {
    if !left_norm.is_finite()
        || !top_norm.is_finite()
        || !width_dip.is_finite()
        || !height_dip.is_finite()
        || !primary_scale.is_finite()
        || primary_scale <= 0.0
        || width_dip < 100.0
        || height_dip < 100.0
        || left_norm.abs() > 100_000.0
        || top_norm.abs() > 100_000.0
        || monitors.is_empty()
    {
        return None;
    }

    let w_dip = (width_dip as f32).max(MIN_TODO_W_DIP);
    let h_dip = (height_dip as f32).max(MIN_TODO_H_DIP);
    let x_px = (left_norm * primary_scale).round() as i32;
    let y_px = (top_norm * primary_scale).round() as i32;

    let rect_for_dpi = |x: i32, y: i32, dpi: u32| -> RectPx {
        let scale = dpi.max(96) as f32 / 96.0;
        let pw = (w_dip * scale).round().max(1.0) as i32;
        let ph = (h_dip * scale).round().max(1.0) as i32;
        RectPx::new(x, y, x + pw, y + ph)
    };

    // 优先匹配按该屏 DPI 展开后宿主仍归属该屏的自洽显示器，避免异构多屏交界膨胀抢错 DPI
    let mut chosen: Option<(usize, RectPx, bool, i64)> = None;
    for (idx, m) in monitors.iter().enumerate() {
        let cand = rect_for_dpi(x_px, y_px, m.dpi);
        if select_host_monitor_index(cand, monitors) == Some(idx) {
            let contains_origin = m.monitor.contains_point(x_px, y_px);
            let area = rect_intersection_area(cand, m.monitor);
            let better = match chosen {
                None => true,
                Some((_, _, prev_contains, prev_area)) => {
                    (contains_origin && !prev_contains)
                        || (contains_origin == prev_contains && area > prev_area)
                }
            };
            if better {
                chosen = Some((idx, cand, contains_origin, area));
            }
        }
    }

    let (init_dpi, raw_rect) = if let Some((idx, rect, _, _)) = chosen {
        (monitors[idx].dpi.max(96), rect)
    } else {
        let pt_rect = RectPx::new(x_px, y_px, x_px + 1, y_px + 1);
        let near_idx = select_host_monitor_index(pt_rect, monitors).unwrap_or(0);
        let near_cand = rect_for_dpi(x_px, y_px, monitors[near_idx].dpi);
        let owner_idx = select_host_monitor_index(near_cand, monitors).unwrap_or(near_idx);
        let dpi = monitors[owner_idx].dpi.max(96);
        (dpi, rect_for_dpi(x_px, y_px, dpi))
    };

    let (nx, ny) = snap_window_to_screen_edges(raw_rect, monitors);
    let snapped = RectPx::new(nx, ny, nx + raw_rect.width(), ny + raw_rect.height());
    let final_idx = select_host_monitor_index(snapped, monitors).unwrap_or(0);
    let final_dpi = monitors[final_idx].dpi.max(96);

    if final_dpi != init_dpi {
        let rescaled = rect_for_dpi(nx, ny, final_dpi);
        let (fx, fy) = snap_window_to_screen_edges(rescaled, monitors);
        let final_rect = RectPx::new(fx, fy, fx + rescaled.width(), fy + rescaled.height());
        Some((final_rect, final_dpi, w_dip, h_dip))
    } else {
        Some((snapped, final_dpi, w_dip, h_dip))
    }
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
    fn single_screen_snaps_out_of_bounds_to_5px_and_keeps_inside_unchanged() {
        let primary = MonitorMetricsPx::new(
            RectPx::new(0, 0, 1920, 1080),
            RectPx::new(0, 0, 1920, 1032),
            96,
        );
        let mons = [primary];

        // 屏内贴近边缘（0..4px）未出界时不触发吸附
        let inside = RectPx::new(2, 3, 282, 367);
        assert_eq!(snap_window_to_screen_edges(inside, &mons), (2, 3));

        // 左/上越界 -> 吸附至距边缘 5px
        let out_lt = RectPx::new(-10, -2, 270, 362);
        assert_eq!(snap_window_to_screen_edges(out_lt, &mons), (5, 5));

        // 右/下越界（下边缘碰任务栏）-> 吸附至距工作区右/下边缘 5px
        let out_rb = RectPx::new(1700, 700, 1980, 1064);
        assert_eq!(
            snap_window_to_screen_edges(out_rb, &mons),
            (1920 - 280 - 5, 1032 - 364 - 5)
        );
    }

    #[test]
    fn multi_screen_allows_free_crossing_on_adjacent_edges_and_snaps_outer_edges() {
        // 左右双屏
        let left_mon = MonitorMetricsPx::new(
            RectPx::new(-1920, 0, 0, 1080),
            RectPx::new(-1920, 0, 0, 1032),
            96,
        );
        let right_mon = MonitorMetricsPx::new(
            RectPx::new(0, 0, 1920, 1080),
            RectPx::new(0, 0, 1920, 1032),
            96,
        );
        let lr = [left_mon, right_mon];

        // 跨左右相邻边缘自由停放
        let cross_lr = RectPx::new(-100, 120, 180, 484);
        assert_eq!(snap_window_to_screen_edges(cross_lr, &lr), (-100, 120));

        // 跨左右相邻边缘且顶边出界：水平保持原位，垂直吸附 5px
        let cross_lr_top = RectPx::new(-100, -15, 180, 349);
        assert_eq!(snap_window_to_screen_edges(cross_lr_top, &lr), (-100, 5));

        // 移出左屏外侧非相邻边 -> 吸附至 -1920 + 5
        let out_outer_left = RectPx::new(-1950, 120, -1670, 484);
        assert_eq!(
            snap_window_to_screen_edges(out_outer_left, &lr),
            (-1915, 120)
        );

        // 上下双屏（上屏底部含 48px 任务栏，rcWork 相差 48px 但 rcMonitor 物理紧贴）
        let top_mon = MonitorMetricsPx::new(
            RectPx::new(0, -1080, 1920, 0),
            RectPx::new(0, -1080, 1920, -48),
            96,
        );
        let bot_mon = MonitorMetricsPx::new(
            RectPx::new(0, 0, 1920, 1080),
            RectPx::new(0, 0, 1920, 1032),
            96,
        );
        let tb = [top_mon, bot_mon];
        let cross_tb = RectPx::new(300, -200, 580, 164);
        assert_eq!(snap_window_to_screen_edges(cross_tb, &tb), (300, -200));
    }

    #[test]
    fn offset_and_l_shaped_monitors_block_dead_zone_and_allow_shared_segment() {
        // 高低错位左右双屏：左屏矮（top = 360），右屏高（top = 0）
        let left_low = MonitorMetricsPx::new(
            RectPx::new(-1920, 360, 0, 1440),
            RectPx::new(-1920, 360, 0, 1392),
            96,
        );
        let right_high = MonitorMetricsPx::new(
            RectPx::new(0, 0, 2560, 1440),
            RectPx::new(0, 0, 2560, 1392),
            96,
        );
        let staggered = [left_low, right_high];

        // 右屏高处向左移入左上无显示器黑洞 -> 吸附回右屏左边缘 5px
        let into_notch = RectPx::new(-120, 50, 160, 414);
        assert_eq!(snap_window_to_screen_edges(into_notch, &staggered), (5, 50));

        // 共享高度段跨屏 -> 允许自由停放
        let shared_band = RectPx::new(-120, 400, 160, 764);
        assert_eq!(
            snap_window_to_screen_edges(shared_band, &staggered),
            (-120, 400)
        );

        // L 形三屏：M1(左下) 与 M3(右上) 仅对角相接，并非上下相邻边
        let m1 = MonitorMetricsPx::new(
            RectPx::new(0, 0, 1920, 1080),
            RectPx::new(0, 0, 1920, 1032),
            96,
        );
        let m2 = MonitorMetricsPx::new(
            RectPx::new(1920, 0, 3840, 1080),
            RectPx::new(1920, 0, 3840, 1032),
            96,
        );
        let m3 = MonitorMetricsPx::new(
            RectPx::new(1920, -1080, 3840, 0),
            RectPx::new(1920, -1080, 3840, -48),
            96,
        );
        let l_shape = [m1, m2, m3];
        let diag_leak = RectPx::new(1660, -100, 1940, 264);
        assert_eq!(snap_window_to_screen_edges(diag_leak, &l_shape), (1660, 5));
    }

    #[test]
    fn mixed_dpi_saved_bounds_roundtrip_and_auto_restore_after_disconnect() {
        // 4K 笔记本主屏 225% (216 DPI) + 1080p 副屏 100% (96 DPI)
        let primary = MonitorMetricsPx::new(
            RectPx::new(0, 0, 3840, 2160),
            RectPx::new(0, 0, 3840, 2064),
            216,
        );
        let secondary = MonitorMetricsPx::new(
            RectPx::new(3840, 0, 5760, 1080),
            RectPx::new(3840, 0, 5760, 1032),
            96,
        );
        let p_scale = 216.0 / 96.0;

        // 停在副屏 (4200, 120) 且宽度 220 DIP（物理 220px）
        let left_norm = 4200.0 / p_scale;
        let top_norm = 120.0 / p_scale;

        let both = [primary, secondary];
        let (rc, dpi, w_dip, h_dip) =
            resolve_saved_todo_bounds_px(left_norm, top_norm, 220.0, 364.0, p_scale, &both).unwrap();
        assert_eq!(dpi, 96);
        assert_eq!((w_dip, h_dip), (220.0, 364.0));
        assert_eq!(rc, RectPx::new(4200, 120, 4420, 484));

        // 模拟副屏拔除：自动就近吸附到主屏右边缘 5px，并按主屏 225% DPI 换算尺寸
        let only_primary = [primary];
        let (fb_rc, fb_dpi, fb_w, fb_h) =
            resolve_saved_todo_bounds_px(left_norm, top_norm, 220.0, 364.0, p_scale, &only_primary)
                .unwrap();
        assert_eq!(fb_dpi, 216);
        assert_eq!((fb_w, fb_h), (220.0, 364.0));
        let expected_w_px = (220.0_f32 * (216.0 / 96.0)).round() as i32;
        assert_eq!(fb_rc.left, 3840 - expected_w_px - 5);
        assert_eq!(fb_rc.top, 120);

        // 模拟副屏重连：同一份持久化坐标重新解析，精准回归副屏原位
        let (restored_rc, restored_dpi, _, _) =
            resolve_saved_todo_bounds_px(left_norm, top_norm, 220.0, 364.0, p_scale, &both).unwrap();
        assert_eq!(restored_dpi, 96);
        assert_eq!(restored_rc, RectPx::new(4200, 120, 4420, 484));
    }

    #[test]
    fn mixed_dpi_left_secondary_near_border_never_inflates_into_primary() {
        // 左侧 100% 副屏 + 右侧 200% 主屏，窗口停在左副屏靠右处（距交界 10px）
        let left_sec = MonitorMetricsPx::new(
            RectPx::new(-1920, 0, 0, 1080),
            RectPx::new(-1920, 0, 0, 1032),
            96,
        );
        let right_primary = MonitorMetricsPx::new(
            RectPx::new(0, 0, 3840, 2160),
            RectPx::new(0, 0, 3840, 2064),
            192,
        );
        let p_scale = 2.0;
        let (rc, dpi, _, _) = resolve_saved_todo_bounds_px(
            -290.0 / p_scale,
            40.0 / p_scale,
            280.0,
            364.0,
            p_scale,
            &[left_sec, right_primary],
        )
        .unwrap();
        assert_eq!(dpi, 96);
        assert_eq!(rc, RectPx::new(-290, 40, -10, 404));
    }

    #[test]
    fn popup_position_flips_when_overflowing_bottom_right() {
        let work = RectPx::new(0, 0, 1920, 1040);
        let (x, y) = compute_popup_position(1850, 950, 10, 300, 420, work, 1.0);
        assert_eq!(x, 1850 - 300 - 10);
        assert_eq!(y, 950 - 420 - 10);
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
