//! 工单 03 / 05 冻结视觉 Token、6 枚圆头细线矢量图标与 120Hz 微动效阻尼曲线。

use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ELLIPSE, D2D1_ROUNDED_RECT, ID2D1DeviceContext, ID2D1StrokeStyle,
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

/// 绘制矢量图标 8：搜索放大镜（用于剪贴板搜索框左侧引导）。
pub fn draw_icon_search(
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
        let lens = D2D1_ELLIPSE {
            point: Vector2 {
                X: cx - 1.1,
                Y: cy - 1.1,
            },
            radiusX: 3.3,
            radiusY: 3.3,
        };
        ctx.DrawEllipse(&lens, &brush, 1.3, stroke);
        ctx.DrawLine(
            Vector2 {
                X: cx + 1.35,
                Y: cy + 1.35,
            },
            Vector2 {
                X: cx + 4.0,
                Y: cy + 4.0,
            },
            &brush,
            1.45,
            stroke,
        );
    }
}

/// 绘制矢量图标 9：光学居中微对钩（用于待办圆环勾选态与悬停预览）。
pub fn draw_icon_check(
    ctx: &ID2D1DeviceContext,
    stroke: &ID2D1StrokeStyle,
    cx: f32,
    cy: f32,
    half: f32,
    stroke_w: f32,
    color: D2D1_COLOR_F,
) {
    unsafe {
        let Ok(brush) = ctx.CreateSolidColorBrush(&color, None) else {
            return;
        };
        let p0 = Vector2 {
            X: cx - half * 0.92,
            Y: cy + half * 0.08,
        };
        let p1 = Vector2 {
            X: cx - half * 0.18,
            Y: cy + half * 0.82,
        };
        let p2 = Vector2 {
            X: cx + half * 1.0,
            Y: cy - half * 0.72,
        };
        ctx.DrawLine(p0, p1, &brush, stroke_w, stroke);
        ctx.DrawLine(p1, p2, &brush, stroke_w, stroke);
    }
}

/// 列表空状态极简线框徽标类型（纯 Direct2D 几何实时绘制，零资源体积）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyGlyph {
    Todo,
    Clipboard,
    History,
    Phrase,
}

/// 绘制约 `24×24 DIP` 的低干扰原生线框空状态徽标。
pub fn draw_empty_glyph(
    ctx: &ID2D1DeviceContext,
    stroke: &ID2D1StrokeStyle,
    cx: f32,
    cy: f32,
    kind: EmptyGlyph,
    color: D2D1_COLOR_F,
) {
    unsafe {
        let Ok(brush) = ctx.CreateSolidColorBrush(&color, None) else {
            return;
        };
        match kind {
            EmptyGlyph::Todo => {
                let rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - 9.0,
                        top: cy - 10.0,
                        right: cx + 9.0,
                        bottom: cy + 10.0,
                    },
                    radiusX: 3.2,
                    radiusY: 3.2,
                };
                ctx.DrawRoundedRectangle(&rr, &brush, 1.35, stroke);
                draw_icon_check(ctx, stroke, cx - 3.6, cy - 3.2, 2.2, 1.3, color);
                ctx.DrawLine(
                    Vector2 { X: cx + 0.5, Y: cy - 3.2 },
                    Vector2 { X: cx + 5.2, Y: cy - 3.2 },
                    &brush,
                    1.3,
                    stroke,
                );
                ctx.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: cx - 3.6, Y: cy + 3.4 },
                        radiusX: 1.8,
                        radiusY: 1.8,
                    },
                    &brush,
                    1.25,
                    stroke,
                );
                ctx.DrawLine(
                    Vector2 { X: cx + 0.5, Y: cy + 3.4 },
                    Vector2 { X: cx + 5.2, Y: cy + 3.4 },
                    &brush,
                    1.3,
                    stroke,
                );
            }
            EmptyGlyph::Clipboard => {
                let body = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - 8.5,
                        top: cy - 8.2,
                        right: cx + 8.5,
                        bottom: cy + 10.2,
                    },
                    radiusX: 3.0,
                    radiusY: 3.0,
                };
                ctx.DrawRoundedRectangle(&body, &brush, 1.35, stroke);
                let clip = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - 4.0,
                        top: cy - 10.8,
                        right: cx + 4.0,
                        bottom: cy - 6.0,
                    },
                    radiusX: 1.8,
                    radiusY: 1.8,
                };
                ctx.DrawRoundedRectangle(&clip, &brush, 1.3, stroke);
                ctx.DrawLine(
                    Vector2 { X: cx - 4.5, Y: cy - 0.5 },
                    Vector2 { X: cx + 4.5, Y: cy - 0.5 },
                    &brush,
                    1.3,
                    stroke,
                );
                ctx.DrawLine(
                    Vector2 { X: cx - 4.5, Y: cy + 4.2 },
                    Vector2 { X: cx + 2.2, Y: cy + 4.2 },
                    &brush,
                    1.3,
                    stroke,
                );
            }
            EmptyGlyph::History => {
                ctx.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: cx, Y: cy },
                        radiusX: 9.2,
                        radiusY: 9.2,
                    },
                    &brush,
                    1.35,
                    stroke,
                );
                ctx.DrawLine(
                    Vector2 { X: cx, Y: cy - 4.8 },
                    Vector2 { X: cx, Y: cy + 0.4 },
                    &brush,
                    1.35,
                    stroke,
                );
                ctx.DrawLine(
                    Vector2 { X: cx, Y: cy + 0.4 },
                    Vector2 { X: cx + 3.8, Y: cy + 2.6 },
                    &brush,
                    1.35,
                    stroke,
                );
            }
            EmptyGlyph::Phrase => {
                let rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - 10.0,
                        top: cy - 7.8,
                        right: cx + 10.0,
                        bottom: cy + 7.8,
                    },
                    radiusX: 3.4,
                    radiusY: 3.4,
                };
                ctx.DrawRoundedRectangle(&rr, &brush, 1.35, stroke);
                ctx.DrawLine(
                    Vector2 { X: cx - 5.5, Y: cy - 2.1 },
                    Vector2 { X: cx + 5.5, Y: cy - 2.1 },
                    &brush,
                    1.3,
                    stroke,
                );
                ctx.DrawLine(
                    Vector2 { X: cx - 5.5, Y: cy + 2.5 },
                    Vector2 { X: cx + 2.0, Y: cy + 2.5 },
                    &brush,
                    1.3,
                    stroke,
                );
            }
        }
    }
}
