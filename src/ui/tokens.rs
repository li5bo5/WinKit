//! 工单 03 / 05 冻结视觉 Token、6 枚圆头细线矢量图标与 120Hz 微动效阻尼曲线。

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Direct2D::{
    D2D1_ELLIPSE, ID2D1DeviceContext, ID2D1StrokeStyle,
};
use windows_numerics::Vector2;

/// 全局左右严格对称边距（16 DIP）。
pub const H_PAD: f32 = 16.0;

/// 冻结圆角层级（DIP）。
pub const RADIUS_WINDOW: f32 = 10.0;
pub const RADIUS_CARD: f32 = 8.0;
pub const RADIUS_CONTROL: f32 = 6.0;
pub const RADIUS_MINI_BTN: f32 = 4.5;

/// 120Hz 指数阻尼微动效追踪器（收敛后自动归静以便 `KillTimer` 达成 0% CPU）。
#[derive(Debug, Clone, Copy)]
pub struct SpringTrack {
    pub current: f32,
    pub target: f32,
    pub speed: f32,
}

impl SpringTrack {
    pub fn new(initial: f32, speed: f32) -> Self {
        Self {
            current: initial,
            target: initial,
            speed,
        }
    }

    pub fn snap(&mut self, value: f32) {
        self.current = value;
        self.target = value;
    }

    pub fn set_target(&mut self, value: f32) {
        self.target = value;
    }

    /// 推进 `dt_sec` 秒，返回是否仍在动画中。
    pub fn step(&mut self, dt_sec: f32) -> bool {
        let diff = self.target - self.current;
        if diff.abs() <= 0.25 {
            self.current = self.target;
            return false;
        }
        let k = 1.0 - (-self.speed * dt_sec.clamp(0.001, 0.05)).exp();
        self.current += diff * k;
        (self.target - self.current).abs() > 0.25
    }

    pub fn is_moving(&self) -> bool {
        (self.target - self.current).abs() > 0.25
    }
}

/// 绘制矢量图标 1：`＋`（新建待办）。
pub fn draw_icon_plus(
    ctx: &ID2D1DeviceContext,
    stroke: &ID2D1StrokeStyle,
    cx: f32,
    cy: f32,
    color: D2D1_COLOR_F,
) {
    unsafe {
        let Ok(brush) = ctx.CreateSolidColorBrush(&color, None) else {
            return;
        };
        let r = 4.5;
        ctx.DrawLine(
            Vector2 { X: cx - r, Y: cy },
            Vector2 { X: cx + r, Y: cy },
            &brush,
            1.5,
            stroke,
        );
        ctx.DrawLine(
            Vector2 { X: cx, Y: cy - r },
            Vector2 { X: cx, Y: cy + r },
            &brush,
            1.5,
            stroke,
        );
    }
}

/// 绘制矢量图标 2：`📌`（置顶图钉；`active = true` 竖直高亮，`false` 45° 倾斜常规态）。
pub fn draw_icon_pin(
    ctx: &ID2D1DeviceContext,
    stroke: &ID2D1StrokeStyle,
    cx: f32,
    cy: f32,
    active: bool,
    color: D2D1_COLOR_F,
) {
    unsafe {
        let Ok(brush) = ctx.CreateSolidColorBrush(&color, None) else {
            return;
        };
        if active {
            // 竖直钉入态
            ctx.DrawLine(
                Vector2 { X: cx - 3.5, Y: cy - 4.0 },
                Vector2 { X: cx + 3.5, Y: cy - 4.0 },
                &brush,
                1.5,
                stroke,
            );
            ctx.DrawLine(
                Vector2 { X: cx - 4.2, Y: cy + 0.5 },
                Vector2 { X: cx + 4.2, Y: cy + 0.5 },
                &brush,
                1.5,
                stroke,
            );
            ctx.DrawLine(
                Vector2 { X: cx - 2.3, Y: cy - 4.0 },
                Vector2 { X: cx - 3.0, Y: cy + 0.5 },
                &brush,
                1.4,
                stroke,
            );
            ctx.DrawLine(
                Vector2 { X: cx + 2.3, Y: cy - 4.0 },
                Vector2 { X: cx + 3.0, Y: cy + 0.5 },
                &brush,
                1.4,
                stroke,
            );
            ctx.DrawLine(
                Vector2 { X: cx, Y: cy + 0.5 },
                Vector2 { X: cx, Y: cy + 5.0 },
                &brush,
                1.5,
                stroke,
            );
        } else {
            // 45° 倾斜常规态
            ctx.DrawLine(
                Vector2 { X: cx + 0.5, Y: cy - 4.6 },
                Vector2 { X: cx + 4.6, Y: cy - 0.5 },
                &brush,
                1.4,
                stroke,
            );
            ctx.DrawLine(
                Vector2 { X: cx - 3.0, Y: cy - 1.2 },
                Vector2 { X: cx + 1.2, Y: cy + 3.0 },
                &brush,
                1.4,
                stroke,
            );
            ctx.DrawLine(
                Vector2 { X: cx + 1.2, Y: cy - 3.8 },
                Vector2 { X: cx - 1.8, Y: cy - 0.8 },
                &brush,
                1.4,
                stroke,
            );
            ctx.DrawLine(
                Vector2 { X: cx + 3.8, Y: cy - 1.2 },
                Vector2 { X: cx + 0.8, Y: cy + 1.8 },
                &brush,
                1.4,
                stroke,
            );
            ctx.DrawLine(
                Vector2 { X: cx - 0.9, Y: cy + 0.9 },
                Vector2 { X: cx - 4.6, Y: cy + 4.6 },
                &brush,
                1.4,
                stroke,
            );
        }
    }
}

/// 绘制矢量图标 3：`⊙/◉`（穿透靶心；`active = true` 实心点激活）。
pub fn draw_icon_passthrough(
    ctx: &ID2D1DeviceContext,
    stroke: &ID2D1StrokeStyle,
    cx: f32,
    cy: f32,
    active: bool,
    color: D2D1_COLOR_F,
) {
    unsafe {
        let Ok(brush) = ctx.CreateSolidColorBrush(&color, None) else {
            return;
        };
        let outer = D2D1_ELLIPSE {
            point: Vector2 { X: cx, Y: cy },
            radiusX: 4.8,
            radiusY: 4.8,
        };
        ctx.DrawEllipse(&outer, &brush, 1.45, stroke);
        let inner_r = if active { 2.3 } else { 1.3 };
        let inner = D2D1_ELLIPSE {
            point: Vector2 { X: cx, Y: cy },
            radiusX: inner_r,
            radiusY: inner_r,
        };
        ctx.FillEllipse(&inner, &brush);
    }
}

/// 绘制矢量图标 4：`✕`（关闭 / 删除）。
pub fn draw_icon_close(
    ctx: &ID2D1DeviceContext,
    stroke: &ID2D1StrokeStyle,
    cx: f32,
    cy: f32,
    half: f32,
    color: D2D1_COLOR_F,
) {
    unsafe {
        let Ok(brush) = ctx.CreateSolidColorBrush(&color, None) else {
            return;
        };
        ctx.DrawLine(
            Vector2 { X: cx - half, Y: cy - half },
            Vector2 { X: cx + half, Y: cy + half },
            &brush,
            1.45,
            stroke,
        );
        ctx.DrawLine(
            Vector2 { X: cx + half, Y: cy - half },
            Vector2 { X: cx - half, Y: cy + half },
            &brush,
            1.45,
            stroke,
        );
    }
}

/// 绘制矢量图标 5：`✎`（铅笔编辑）。
pub fn draw_icon_edit(
    ctx: &ID2D1DeviceContext,
    stroke: &ID2D1StrokeStyle,
    cx: f32,
    cy: f32,
    color: D2D1_COLOR_F,
) {
    unsafe {
        let Ok(brush) = ctx.CreateSolidColorBrush(&color, None) else {
            return;
        };
        // 简洁 45° 铅笔轮廓
        ctx.DrawLine(
            Vector2 { X: cx - 3.6, Y: cy + 3.6 },
            Vector2 { X: cx + 2.8, Y: cy - 2.8 },
            &brush,
            1.45,
            stroke,
        );
        ctx.DrawLine(
            Vector2 { X: cx + 1.4, Y: cy - 4.0 },
            Vector2 { X: cx + 4.0, Y: cy - 1.4 },
            &brush,
            1.45,
            stroke,
        );
        ctx.DrawLine(
            Vector2 { X: cx - 4.2, Y: cy + 4.2 },
            Vector2 { X: cx - 1.8, Y: cy + 3.6 },
            &brush,
            1.4,
            stroke,
        );
    }
}

/// 绘制矢量图标 6：`⟲`（回收站逆时针还原弧箭）。
pub fn draw_icon_restore(
    ctx: &ID2D1DeviceContext,
    stroke: &ID2D1StrokeStyle,
    cx: f32,
    cy: f32,
    color: D2D1_COLOR_F,
) {
    unsafe {
        let Ok(brush) = ctx.CreateSolidColorBrush(&color, None) else {
            return;
        };
        let circle = D2D1_ELLIPSE {
            point: Vector2 { X: cx, Y: cy },
            radiusX: 4.2,
            radiusY: 4.2,
        };
        ctx.DrawEllipse(&circle, &brush, 1.35, stroke);
        // 左上角箭头指示逆时针还原
        ctx.DrawLine(
            Vector2 { X: cx - 4.6, Y: cy - 0.8 },
            Vector2 { X: cx - 2.2, Y: cy - 3.4 },
            &brush,
            1.45,
            stroke,
        );
        ctx.DrawLine(
            Vector2 { X: cx - 4.6, Y: cy - 0.8 },
            Vector2 { X: cx - 1.6, Y: cy + 0.6 },
            &brush,
            1.45,
            stroke,
        );
    }
}

/// 绘制矢量图标 7：`⌄ / ⌃`（下拉框圆头细线折角箭头；`up = true` 展开朝上，`false` 收起朝下）。
pub fn draw_icon_chevron(
    ctx: &ID2D1DeviceContext,
    stroke: &ID2D1StrokeStyle,
    cx: f32,
    cy: f32,
    up: bool,
    color: D2D1_COLOR_F,
) {
    unsafe {
        let Ok(brush) = ctx.CreateSolidColorBrush(&color, None) else {
            return;
        };
        let half_w = 3.5;
        let half_h = 1.9;
        let (tip_y, edge_y) = if up {
            (cy - half_h, cy + half_h)
        } else {
            (cy + half_h, cy - half_h)
        };
        ctx.DrawLine(
            Vector2 { X: cx - half_w, Y: edge_y },
            Vector2 { X: cx, Y: tip_y },
            &brush,
            1.4,
            stroke,
        );
        ctx.DrawLine(
            Vector2 { X: cx, Y: tip_y },
            Vector2 { X: cx + half_w, Y: edge_y },
            &brush,
            1.4,
            stroke,
        );
    }
}
