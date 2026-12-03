//! 8 窗口共享最小 Direct2D 自绘原语（变体 B 无界冰晶流 · MinimalHairline）。

use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_COLOR_F, D2D1_GRADIENT_STOP,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_ROUNDED_RECT, ID2D1DeviceContext,
    ID2D1RenderTarget,
};
use windows::Win32::Graphics::DirectWrite::IDWriteTextFormat;
use windows_numerics::Vector2;

use crate::platform::theme_sys::ThemePalette;
use crate::ui::gpu::SharedGpu;
use crate::ui::tokens::{H_PAD, RADIUS_CARD, RADIUS_CONTROL, RADIUS_MINI_BTN, RADIUS_WINDOW};

/// 轻量 DIP 矩形与命中测试辅助。
#[derive(Debug, Clone, Copy, Default)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    #[inline]
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    #[inline]
    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    #[inline]
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    #[inline]
    pub fn cx(&self) -> f32 {
        self.x + self.w * 0.5
    }

    #[inline]
    pub fn cy(&self) -> f32 {
        self.y + self.h * 0.5
    }

    #[inline]
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.right() && py >= self.y && py <= self.bottom()
    }

    #[inline]
    pub fn inset(&self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            w: (self.w - dx * 2.0).max(0.0),
            h: (self.h - dy * 2.0).max(0.0),
        }
    }

    #[inline]
    pub fn to_d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.x,
            top: self.y,
            right: self.right(),
            bottom: self.bottom(),
        }
    }
}

/// 渲染统一窗口外壳：圆角纯半透明底色 + 1px 内高光描边 + 可选置顶微光蓝线 `1.5px`。
pub fn draw_window_shell(
    ctx: &ID2D1DeviceContext,
    width_dip: f32,
    height_dip: f32,
    palette: &ThemePalette,
    show_topmost_line: bool,
) {
    unsafe {
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: 0.5,
                top: 0.5,
                right: (width_dip - 0.5).max(1.0),
                bottom: (height_dip - 0.5).max(1.0),
            },
            radiusX: RADIUS_WINDOW,
            radiusY: RADIUS_WINDOW,
        };
        if let Ok(bg_brush) = ctx.CreateSolidColorBrush(&palette.window_bg, None) {
            ctx.FillRoundedRectangle(&rr, &bg_brush);
        }
        if let Ok(border_brush) = ctx.CreateSolidColorBrush(&palette.window_border, None) {
            ctx.DrawRoundedRectangle(&rr, &border_brush, 1.0, None);
        }

        if show_topmost_line {
            let line_left = H_PAD;
            let line_right = (width_dip - H_PAD).max(line_left + 10.0);
            let mut c0 = palette.topmost_accent_line;
            c0.a = 0.0;
            let c1 = palette.topmost_accent_line;
            let stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color: c0 },
                D2D1_GRADIENT_STOP { position: 0.5, color: c1 },
                D2D1_GRADIENT_STOP { position: 1.0, color: c0 },
            ];
            let rt: &ID2D1RenderTarget = ctx;
            if let Ok(stop_col) =
                rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
            {
                let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2 { X: line_left, Y: 0.75 },
                    endPoint: Vector2 { X: line_right, Y: 0.75 },
                };
                if let Ok(grad) = ctx.CreateLinearGradientBrush(&props, None, &stop_col) {
                    ctx.FillRectangle(
                        &D2D_RECT_F {
                            left: line_left,
                            top: 0.5,
                            right: line_right,
                            bottom: 2.0,
                        },
                        &grad,
                    );
                }
            }
        }
    }
}

/// 绘制裁剪文本的快捷封装。
pub fn draw_text(
    ctx: &ID2D1DeviceContext,
    text: &str,
    fmt: &IDWriteTextFormat,
    rect: RectF,
    color: D2D1_COLOR_F,
) {
    if rect.w <= 0.5 || rect.h <= 0.5 {
        return;
    }
    let wide: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        if let Ok(brush) = ctx.CreateSolidColorBrush(&color, None) {
            ctx.DrawText(
                &wide,
                fmt,
                &rect.to_d2d(),
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
}

/// 绘制按钮悬停圆角微背板（用于标题栏按钮或行内操作图标）。
pub fn draw_icon_btn_bg(
    ctx: &ID2D1DeviceContext,
    rect: RectF,
    hovered: bool,
    danger: bool,
    palette: &ThemePalette,
) {
    if !hovered {
        return;
    }
    let color = if danger {
        palette.danger_hover
    } else {
        palette.btn_hover
    };
    unsafe {
        if let Ok(brush) = ctx.CreateSolidColorBrush(&color, None) {
            ctx.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: rect.to_d2d(),
                    radiusX: RADIUS_MINI_BTN,
                    radiusY: RADIUS_MINI_BTN,
                },
                &brush,
            );
        }
    }
}

/// 绘制标准 / 品牌主色胶囊按钮（`PillButton`，圆角 `6 DIP`，`0.5` 内缩锐利描边）。
#[allow(clippy::too_many_arguments)]
pub fn draw_pill_button(
    ctx: &ID2D1DeviceContext,
    gpu: &SharedGpu,
    rect: RectF,
    label: &str,
    primary: bool,
    hovered: bool,
    disabled: bool,
    palette: &ThemePalette,
) {
    draw_pill_button_styled(ctx, gpu, rect, label, primary, false, hovered, disabled, palette);
}

/// 绘制带克制悬停警示反馈的次级胶囊按钮（静止态柔和统一，悬停态微红描边与文字防误触）。
#[allow(clippy::too_many_arguments)]
pub fn draw_danger_pill_button(
    ctx: &ID2D1DeviceContext,
    gpu: &SharedGpu,
    rect: RectF,
    label: &str,
    hovered: bool,
    disabled: bool,
    palette: &ThemePalette,
) {
    draw_pill_button_styled(ctx, gpu, rect, label, false, true, hovered, disabled, palette);
}

#[allow(clippy::too_many_arguments)]
fn draw_pill_button_styled(
    ctx: &ID2D1DeviceContext,
    gpu: &SharedGpu,
    rect: RectF,
    label: &str,
    primary: bool,
    danger_hover_accent: bool,
    hovered: bool,
    disabled: bool,
    palette: &ThemePalette,
) {
    let eff_hover = hovered && !disabled;
    let (bg, fg, border) = if primary {
        let mut b = if eff_hover {
            palette.brand_hover
        } else {
            palette.brand
        };
        if disabled {
            b.a *= 0.45;
        }
        let mut text_col = palette.text_on_brand;
        if disabled {
            text_col.a = 0.65;
        }
        (b, text_col, None)
    } else if danger_hover_accent && eff_hover {
        (palette.danger_soft_bg, palette.error_text, Some(palette.danger_border))
    } else {
        let mut bg = if eff_hover {
            palette.control_hover_bg
        } else {
            palette.control_bg
        };
        let mut bd = if eff_hover {
            palette.control_hover_border
        } else {
            palette.control_border
        };
        let mut fg = palette.text_primary;
        if disabled {
            bg.a *= 0.55;
            bd.a *= 0.55;
            fg.a *= 0.45;
        }
        (bg, fg, Some(bd))
    };

    let stroke_rc = rect.inset(0.5, 0.5);
    unsafe {
        let fill_rr = D2D1_ROUNDED_RECT {
            rect: rect.to_d2d(),
            radiusX: RADIUS_CONTROL,
            radiusY: RADIUS_CONTROL,
        };
        if let Ok(brush) = ctx.CreateSolidColorBrush(&bg, None) {
            ctx.FillRoundedRectangle(&fill_rr, &brush);
        }
        if let Some(bc) = border
            && let Ok(brush) = ctx.CreateSolidColorBrush(&bc, None)
        {
            let stroke_rr = D2D1_ROUNDED_RECT {
                rect: stroke_rc.to_d2d(),
                radiusX: (RADIUS_CONTROL - 0.5).max(1.0),
                radiusY: (RADIUS_CONTROL - 0.5).max(1.0),
            };
            ctx.DrawRoundedRectangle(&stroke_rr, &brush, 1.0, None);
        }
    }
    let fmt_btn = gpu.fmt_btn();
    draw_text(ctx, label, &fmt_btn, rect, fg);
}

/// 绘制偏好设置卡片容器（`8 DIP` 圆角，`0.5` 内缩锐利描边）。
pub fn draw_card(ctx: &ID2D1DeviceContext, rect: RectF, palette: &ThemePalette) {
    let stroke_rc = rect.inset(0.5, 0.5);
    unsafe {
        let fill_rr = D2D1_ROUNDED_RECT {
            rect: rect.to_d2d(),
            radiusX: RADIUS_CARD,
            radiusY: RADIUS_CARD,
        };
        if let Ok(bg) = ctx.CreateSolidColorBrush(&palette.card_bg, None) {
            ctx.FillRoundedRectangle(&fill_rr, &bg);
        }
        if let Ok(bd) = ctx.CreateSolidColorBrush(&palette.card_border, None) {
            let stroke_rr = D2D1_ROUNDED_RECT {
                rect: stroke_rc.to_d2d(),
                radiusX: (RADIUS_CARD - 0.5).max(1.0),
                radiusY: (RADIUS_CARD - 0.5).max(1.0),
            };
            ctx.DrawRoundedRectangle(&stroke_rr, &bd, 1.0, None);
        }
    }
}

/// 绘制自定义复选框（用于偏好设置，锐利描边与光学居中对钩）。
pub fn draw_checkbox(
    ctx: &ID2D1DeviceContext,
    gpu: &SharedGpu,
    rect: RectF,
    checked: bool,
    hovered: bool,
    palette: &ThemePalette,
) {
    let box_sz = 16.0;
    let bx = rect.x;
    let by = (rect.y + (rect.h - box_sz) * 0.5).round();
    let box_rc = RectF::new(bx, by, box_sz, box_sz);
    let stroke_rc = box_rc.inset(0.5, 0.5);
    let fill_rr = D2D1_ROUNDED_RECT {
        rect: box_rc.to_d2d(),
        radiusX: 4.5,
        radiusY: 4.5,
    };
    unsafe {
        if checked {
            let bg = if hovered {
                palette.brand_hover
            } else {
                palette.brand
            };
            if let Ok(brush) = ctx.CreateSolidColorBrush(&bg, None) {
                ctx.FillRoundedRectangle(&fill_rr, &brush);
            }
            if let Ok(check) = ctx.CreateSolidColorBrush(&palette.text_on_brand, None) {
                ctx.DrawLine(
                    Vector2 { X: bx + 3.8, Y: by + 8.2 },
                    Vector2 { X: bx + 6.7, Y: by + 11.2 },
                    &check,
                    1.65,
                    &gpu.round_stroke,
                );
                ctx.DrawLine(
                    Vector2 { X: bx + 6.7, Y: by + 11.2 },
                    Vector2 { X: bx + 12.2, Y: by + 5.0 },
                    &check,
                    1.65,
                    &gpu.round_stroke,
                );
            }
        } else {
            let bg = if hovered {
                palette.control_hover_bg
            } else {
                palette.control_bg
            };
            let bd_col = if hovered {
                palette.control_hover_border
            } else {
                palette.control_border
            };
            if let Ok(brush) = ctx.CreateSolidColorBrush(&bg, None) {
                ctx.FillRoundedRectangle(&fill_rr, &brush);
            }
            if let Ok(bd) = ctx.CreateSolidColorBrush(&bd_col, None) {
                let stroke_rr = D2D1_ROUNDED_RECT {
                    rect: stroke_rc.to_d2d(),
                    radiusX: 4.0,
                    radiusY: 4.0,
                };
                ctx.DrawRoundedRectangle(&stroke_rr, &bd, 1.0, None);
            }
        }
    }
}

/// 绘制下拉选择器、热键捕获框与文本输入框外框（`6 DIP` 圆角，`0.5` 内缩锐利描边）。
pub fn draw_input_frame(
    ctx: &ID2D1DeviceContext,
    rect: RectF,
    focused: bool,
    hovered: bool,
    palette: &ThemePalette,
) {
    draw_input_frame_tinted(ctx, rect, focused, hovered, false, palette);
}

/// 带可选柔和聚焦底色的输入框/热键框外框（`focus_tint = true` 供热键录入态凸显激活反馈）。
pub fn draw_input_frame_tinted(
    ctx: &ID2D1DeviceContext,
    rect: RectF,
    focused: bool,
    hovered: bool,
    focus_tint: bool,
    palette: &ThemePalette,
) {
    let stroke_w = if focused { 1.25 } else { 1.0 };
    let inset = stroke_w * 0.5;
    let stroke_rc = rect.inset(inset, inset);
    unsafe {
        let bg = if focused && focus_tint {
            palette.focus_fill
        } else if hovered && !focused {
            palette.control_hover_bg
        } else {
            palette.input_bg
        };
        let fill_rr = D2D1_ROUNDED_RECT {
            rect: rect.to_d2d(),
            radiusX: RADIUS_CONTROL,
            radiusY: RADIUS_CONTROL,
        };
        if let Ok(b) = ctx.CreateSolidColorBrush(&bg, None) {
            ctx.FillRoundedRectangle(&fill_rr, &b);
        }
        let bd = if focused {
            palette.input_focus_border
        } else if hovered {
            palette.control_hover_border
        } else {
            palette.input_border
        };
        if let Ok(b) = ctx.CreateSolidColorBrush(&bd, None) {
            let stroke_rr = D2D1_ROUNDED_RECT {
                rect: stroke_rc.to_d2d(),
                radiusX: (RADIUS_CONTROL - inset).max(1.0),
                radiusY: (RADIUS_CONTROL - inset).max(1.0),
            };
            ctx.DrawRoundedRectangle(&stroke_rr, &b, stroke_w, None);
        }
    }
}

/// 绘制变体 B 极简分割线（距左右各 `16 DIP`）。
pub fn draw_hairline_separator(
    ctx: &ID2D1DeviceContext,
    y: f32,
    width_dip: f32,
    palette: &ThemePalette,
) {
    draw_hairline_separator_inset(
        ctx,
        y,
        H_PAD,
        (width_dip - H_PAD).max(H_PAD + 10.0),
        palette,
    );
}

/// 绘制自定义左右端点的极简 1px 水平分割线（半像素对齐防发虚）。
pub fn draw_hairline_separator_inset(
    ctx: &ID2D1DeviceContext,
    y: f32,
    left: f32,
    right: f32,
    palette: &ThemePalette,
) {
    let aligned_y = y.floor() + 0.5;
    unsafe {
        if let Ok(brush) = ctx.CreateSolidColorBrush(&palette.separator, None) {
            ctx.DrawLine(
                Vector2 { X: left, Y: aligned_y },
                Vector2 {
                    X: right.max(left + 4.0),
                    Y: aligned_y,
                },
                &brush,
                1.0,
                None,
            );
        }
    }
}

/// 绘制单轨悬停/选中背板（圆角 `6 DIP`）。
pub fn draw_row_highlight(
    ctx: &ID2D1DeviceContext,
    rect: RectF,
    selected: bool,
    palette: &ThemePalette,
) {
    let col = if selected {
        palette.item_selected
    } else {
        palette.item_hover
    };
    unsafe {
        if let Ok(brush) = ctx.CreateSolidColorBrush(&col, None) {
            ctx.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: rect.to_d2d(),
                    radiusX: RADIUS_CONTROL,
                    radiusY: RADIUS_CONTROL,
                },
                &brush,
            );
        }
    }
}

/// 绘制待办项左侧实心圆点（未完成态，半径随全局字号档位联动）。
pub fn draw_todo_bullet(
    ctx: &ID2D1DeviceContext,
    cx: f32,
    cy: f32,
    radius: f32,
    color: D2D1_COLOR_F,
) {
    unsafe {
        if let Ok(brush) = ctx.CreateSolidColorBrush(&color, None) {
            ctx.FillEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2 { X: cx, Y: cy },
                    radiusX: radius,
                    radiusY: radius,
                },
                &brush,
            );
        }
    }
}

/// 绘制待办项左侧同尺寸空心圆点（已完成态，半径随全局字号档位联动）。
pub fn draw_todo_bullet_hollow(
    ctx: &ID2D1DeviceContext,
    cx: f32,
    cy: f32,
    radius: f32,
    color: D2D1_COLOR_F,
) {
    let r = (radius - 0.3).max(2.0);
    unsafe {
        if let Ok(brush) = ctx.CreateSolidColorBrush(&color, None) {
            ctx.DrawEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2 { X: cx, Y: cy },
                    radiusX: r,
                    radiusY: r,
                },
                &brush,
                1.2,
                None,
            );
        }
    }
}

/// 绘制常用短语前 9 项行首等宽极简小数字（无底块，居左且字号/列宽随字号档位联动）。
pub fn draw_quick_pick_index(
    ctx: &ID2D1DeviceContext,
    gpu: &SharedGpu,
    x: f32,
    y: f32,
    h: f32,
    index_zero_based: usize,
    palette: &ThemePalette,
) {
    if index_zero_based >= 9 {
        return;
    }
    let digit = (b'1' + index_zero_based as u8) as char;
    let mut buf = [0u8; 4];
    let s = digit.encode_utf8(&mut buf);
    let mut col = palette.text_secondary;
    col.a *= 0.72;
    let fmt_idx = gpu.fmt_content_index();
    let col_w = gpu.content_metrics().index_col_w;
    draw_text(ctx, s, &fmt_idx, RectF::new(x, y, col_w, h), col);
}

/// 绘制右下角 `12~14 DIP` 精致斜线缩放手柄（置顶态隐藏禁用）。
pub fn draw_resize_grip(
    ctx: &ID2D1DeviceContext,
    gpu: &SharedGpu,
    width_dip: f32,
    height_dip: f32,
    palette: &ThemePalette,
) {
    let mut col = palette.text_tertiary;
    col.a *= 0.65;
    unsafe {
        let Ok(brush) = ctx.CreateSolidColorBrush(&col, None) else {
            return;
        };
        let x1 = width_dip - 4.0;
        let y1 = height_dip - 4.0;
        ctx.DrawLine(
            Vector2 { X: x1 - 7.5, Y: y1 },
            Vector2 { X: x1, Y: y1 - 7.5 },
            &brush,
            1.2,
            &gpu.round_stroke,
        );
        ctx.DrawLine(
            Vector2 { X: x1 - 3.8, Y: y1 },
            Vector2 { X: x1, Y: y1 - 3.8 },
            &brush,
            1.2,
            &gpu.round_stroke,
        );
    }
}

/// 绘制 7px 细滚动条（滑块实宽 5px，圆角 2.5px）。
pub fn draw_thin_scrollbar(
    ctx: &ID2D1DeviceContext,
    track: RectF,
    scroll_offset: f32,
    content_height: f32,
    alpha_scale: f32,
    palette: &ThemePalette,
) {
    if alpha_scale <= 0.01 || content_height <= track.h + 1.0 || track.h <= 10.0 {
        return;
    }
    let ratio = (track.h / content_height).clamp(0.08, 1.0);
    let thumb_h = (track.h * ratio).max(24.0);
    let max_scroll = (content_height - track.h).max(1.0);
    let frac = (scroll_offset / max_scroll).clamp(0.0, 1.0);
    let thumb_y = track.y + (track.h - thumb_h) * frac;

    let mut col = palette.scrollbar_thumb;
    col.a *= alpha_scale.clamp(0.0, 1.0);
    unsafe {
        if let Ok(brush) = ctx.CreateSolidColorBrush(&col, None) {
            ctx.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: track.x + 1.0,
                        top: thumb_y,
                        right: track.x + 6.0,
                        bottom: thumb_y + thumb_h,
                    },
                    radiusX: 2.5,
                    radiusY: 2.5,
                },
                &brush,
            );
        }
    }
}
