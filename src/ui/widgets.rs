//! 8 窗口共享最小 Direct2D 自绘原语（变体 B 无界冰晶流 · MinimalHairline）。

use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_COLOR_F, D2D1_GRADIENT_STOP,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_BRUSH_PROPERTIES1, D2D1_BRUSH_PROPERTIES, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2, D2D1_INTERPOLATION_MODE_LINEAR,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_ROUNDED_RECT, ID2D1Bitmap, ID2D1Bitmap1,
    ID2D1DeviceContext, ID2D1RenderTarget,
};
use windows::Win32::Graphics::DirectWrite::IDWriteTextFormat;
use windows_numerics::{Matrix3x2, Vector2};

use crate::platform::theme_sys::ThemePalette;
use crate::ui::gpu::SharedGpu;
use crate::ui::tokens::{
    EmptyGlyph, H_PAD, RADIUS_CARD, RADIUS_CONTROL, RADIUS_MINI_BTN, RADIUS_WINDOW,
    draw_empty_glyph, draw_icon_check,
};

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
        } else if width_dip > RADIUS_WINDOW * 2.0 + 4.0 {
            // 非置顶态顶部 1px 内侧光学受光微高光（位于边框内侧 y = 1..2，两端羽化淡出，避免覆盖浅色外描边）
            let hl_left = RADIUS_WINDOW;
            let hl_right = width_dip - RADIUS_WINDOW;
            let mut c0 = palette.window_top_highlight;
            c0.a = 0.0;
            let c1 = palette.window_top_highlight;
            let stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color: c0 },
                D2D1_GRADIENT_STOP { position: 0.14, color: c1 },
                D2D1_GRADIENT_STOP { position: 0.86, color: c1 },
                D2D1_GRADIENT_STOP { position: 1.0, color: c0 },
            ];
            let rt: &ID2D1RenderTarget = ctx;
            if let Ok(stop_col) =
                rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
            {
                let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2 { X: hl_left, Y: 1.5 },
                    endPoint: Vector2 { X: hl_right, Y: 1.5 },
                };
                if let Ok(grad) = ctx.CreateLinearGradientBrush(&props, None, &stop_col) {
                    ctx.FillRectangle(
                        &D2D_RECT_F {
                            left: hl_left,
                            top: 1.0,
                            right: hl_right,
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

/// 绘制按钮悬停/按下圆角微背板（用于标题栏按钮或行内操作图标）。
pub fn draw_icon_btn_bg(
    ctx: &ID2D1DeviceContext,
    rect: RectF,
    hovered: bool,
    pressed: bool,
    danger: bool,
    palette: &ThemePalette,
) {
    if !hovered && !pressed {
        return;
    }
    let color = match (danger, pressed) {
        (true, true) => palette.danger_pressed,
        (true, false) => palette.danger_hover,
        (false, true) => palette.btn_pressed,
        (false, false) => palette.btn_hover,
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

/// 绘制标准 / 品牌主色胶囊按钮（Win11 Fluent 2 双阶立体描边 + `Pressed` 按下微沉反馈）。
#[allow(clippy::too_many_arguments)]
pub fn draw_pill_button(
    ctx: &ID2D1DeviceContext,
    gpu: &SharedGpu,
    rect: RectF,
    label: &str,
    primary: bool,
    hovered: bool,
    pressed: bool,
    disabled: bool,
    palette: &ThemePalette,
) {
    draw_pill_button_styled(
        ctx, gpu, rect, label, primary, false, hovered, pressed, disabled, palette,
    );
}

/// 绘制带克制悬停/按下警示反馈的次级胶囊按钮（静止态柔和统一，悬停/按下态警示描边与文字防误触）。
#[allow(clippy::too_many_arguments)]
pub fn draw_danger_pill_button(
    ctx: &ID2D1DeviceContext,
    gpu: &SharedGpu,
    rect: RectF,
    label: &str,
    hovered: bool,
    pressed: bool,
    disabled: bool,
    palette: &ThemePalette,
) {
    draw_pill_button_styled(
        ctx, gpu, rect, label, false, true, hovered, pressed, disabled, palette,
    );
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
    pressed: bool,
    disabled: bool,
    palette: &ThemePalette,
) {
    let eff_hover = hovered && !disabled;
    let eff_press = pressed && !disabled;
    let (bg, fg, border) = if primary {
        let mut b = if eff_press {
            palette.brand_pressed
        } else if eff_hover {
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
    } else if danger_hover_accent && (eff_hover || eff_press) {
        let mut bg = palette.danger_soft_bg;
        if eff_press {
            bg.a = (bg.a * 1.65).min(0.32);
        }
        (bg, palette.error_text, Some(palette.danger_border))
    } else {
        let mut bg = if eff_press {
            palette.btn_pressed
        } else if eff_hover {
            palette.control_hover_bg
        } else {
            palette.control_bg
        };
        let mut bd = if eff_press || eff_hover {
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
        // Win11 Fluent 2 微立体底边阴影（按下态或禁用态收平，严格限于圆角直边内不溢出）
        if !eff_press && !disabled && rect.w > RADIUS_CONTROL * 2.0 + 2.0 {
            let bevel_l = rect.x + RADIUS_CONTROL;
            let bevel_r = rect.right() - RADIUS_CONTROL;
            let bevel_col = if primary {
                D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: if palette.is_dark { 0.24 } else { 0.20 },
                }
            } else if danger_hover_accent && eff_hover {
                palette.danger_border
            } else {
                palette.control_bottom_border
            };
            if let Ok(bevel_b) = ctx.CreateSolidColorBrush(&bevel_col, None) {
                let by = rect.bottom() - 0.5;
                ctx.DrawLine(
                    Vector2 { X: bevel_l, Y: by },
                    Vector2 { X: bevel_r, Y: by },
                    &bevel_b,
                    1.0,
                    None,
                );
            }
            if primary {
                let sheen = D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: if palette.is_dark { 0.30 } else { 0.18 },
                };
                if let Ok(sb) = ctx.CreateSolidColorBrush(&sheen, None) {
                    let ty = rect.y + 0.5;
                    ctx.DrawLine(
                        Vector2 { X: bevel_l, Y: ty },
                        Vector2 { X: bevel_r, Y: ty },
                        &sb,
                        1.0,
                        None,
                    );
                }
            }
        }
    }
    let fmt_btn = gpu.fmt_btn();
    let label_rc = if eff_press {
        RectF::new(rect.x, rect.y + 0.5, rect.w, rect.h)
    } else {
        rect
    };
    draw_text(ctx, label, &fmt_btn, label_rc, fg);
}

/// 绘制卡片容器（`8 DIP` 圆角，`0.5` 内缩锐利描边）。
pub fn draw_card(ctx: &ID2D1DeviceContext, rect: RectF, palette: &ThemePalette) {
    draw_card_interactive(ctx, rect, false, palette);
}

/// 绘制支持悬停边框提亮的卡片容器（用于待办历史条目卡）。
pub fn draw_card_interactive(
    ctx: &ID2D1DeviceContext,
    rect: RectF,
    hovered: bool,
    palette: &ThemePalette,
) {
    let stroke_rc = rect.inset(0.5, 0.5);
    let border_col = if hovered {
        palette.control_hover_border
    } else {
        palette.card_border
    };
    unsafe {
        let fill_rr = D2D1_ROUNDED_RECT {
            rect: rect.to_d2d(),
            radiusX: RADIUS_CARD,
            radiusY: RADIUS_CARD,
        };
        if let Ok(bg) = ctx.CreateSolidColorBrush(&palette.card_bg, None) {
            ctx.FillRoundedRectangle(&fill_rr, &bg);
        }
        if let Ok(bd) = ctx.CreateSolidColorBrush(&border_col, None) {
            let stroke_rr = D2D1_ROUNDED_RECT {
                rect: stroke_rc.to_d2d(),
                radiusX: (RADIUS_CARD - 0.5).max(1.0),
                radiusY: (RADIUS_CARD - 0.5).max(1.0),
            };
            ctx.DrawRoundedRectangle(&stroke_rr, &bd, 1.0, None);
        }
    }
}

/// 绘制卡片内部极淡行间水平分隔线（半像素对齐防发虚）。
pub fn draw_card_divider(
    ctx: &ID2D1DeviceContext,
    y: f32,
    left: f32,
    right: f32,
    palette: &ThemePalette,
) {
    let aligned_y = y.floor() + 0.5;
    unsafe {
        if let Ok(brush) = ctx.CreateSolidColorBrush(&palette.card_divider, None) {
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

/// 绘制 Windows 11 原生紧凑胶囊拨动开关（`ToggleSwitch`，`36×18 DIP`，纯事件驱动零定时器）。
pub fn draw_toggle_switch(
    ctx: &ID2D1DeviceContext,
    rect: RectF,
    checked: bool,
    hovered: bool,
    pressed: bool,
    palette: &ThemePalette,
) {
    let track_w = 36.0f32;
    let track_h = 18.0f32;
    let tx = (rect.right() - track_w).round();
    let ty = (rect.y + (rect.h - track_h) * 0.5).round();
    let track_rc = RectF::new(tx, ty, track_w, track_h);
    let r = track_h * 0.5;

    let knob_r = if pressed {
        5.8
    } else if hovered {
        5.5
    } else {
        5.0
    };
    let knob_pad = 4.0;
    let knob_cy = ty + r;
    let knob_cx = if checked {
        tx + track_w - knob_pad - 5.0 - if pressed { 1.0 } else { 0.0 }
    } else {
        tx + knob_pad + 5.0 + if pressed { 1.0 } else { 0.0 }
    };
    let knob_rx = if pressed { knob_r + 1.2 } else { knob_r };

    unsafe {
        if checked {
            let bg = if pressed {
                palette.brand_pressed
            } else if hovered {
                palette.brand_hover
            } else {
                palette.brand
            };
            if let Ok(brush) = ctx.CreateSolidColorBrush(&bg, None) {
                ctx.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: track_rc.to_d2d(),
                        radiusX: r,
                        radiusY: r,
                    },
                    &brush,
                );
            }
            if let Ok(kb) = ctx.CreateSolidColorBrush(&palette.text_on_brand, None) {
                ctx.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: knob_cx - knob_rx,
                            top: knob_cy - knob_r,
                            right: knob_cx + knob_rx,
                            bottom: knob_cy + knob_r,
                        },
                        radiusX: knob_r,
                        radiusY: knob_r,
                    },
                    &kb,
                );
            }
        } else {
            let bg = if pressed {
                palette.btn_pressed
            } else if hovered {
                palette.btn_hover
            } else {
                palette.control_bg
            };
            if let Ok(brush) = ctx.CreateSolidColorBrush(&bg, None) {
                ctx.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: track_rc.to_d2d(),
                        radiusX: r,
                        radiusY: r,
                    },
                    &brush,
                );
            }
            let stroke_rc = track_rc.inset(0.5, 0.5);
            if let Ok(bd) = ctx.CreateSolidColorBrush(&palette.toggle_off_border, None) {
                ctx.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: stroke_rc.to_d2d(),
                        radiusX: (r - 0.5).max(1.0),
                        radiusY: (r - 0.5).max(1.0),
                    },
                    &bd,
                    1.0,
                    None,
                );
            }
            if let Ok(kb) = ctx.CreateSolidColorBrush(&palette.toggle_off_knob, None) {
                ctx.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: knob_cx - knob_rx,
                            top: knob_cy - knob_r,
                            right: knob_cx + knob_rx,
                            bottom: knob_cy + knob_r,
                        },
                        radiusX: knob_r,
                        radiusY: knob_r,
                    },
                    &kb,
                );
            }
        }
    }
}

/// 绘制下拉选择器外框（`6 DIP` 圆角 + `0.5` 内缩锐利细描边，无底部强调横条）。
pub fn draw_dropdown_frame(
    ctx: &ID2D1DeviceContext,
    rect: RectF,
    open: bool,
    hovered: bool,
    pressed: bool,
    palette: &ThemePalette,
) {
    let stroke_rc = rect.inset(0.5, 0.5);
    unsafe {
        let bg = if pressed {
            palette.btn_pressed
        } else if open {
            palette.input_bg
        } else if hovered {
            palette.control_hover_bg
        } else {
            palette.control_bg
        };
        let fill_rr = D2D1_ROUNDED_RECT {
            rect: rect.to_d2d(),
            radiusX: RADIUS_CONTROL,
            radiusY: RADIUS_CONTROL,
        };
        if let Ok(b) = ctx.CreateSolidColorBrush(&bg, None) {
            ctx.FillRoundedRectangle(&fill_rr, &b);
        }
        let bd = if open || hovered || pressed {
            palette.control_hover_border
        } else {
            palette.control_border
        };
        if let Ok(b) = ctx.CreateSolidColorBrush(&bd, None) {
            ctx.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: stroke_rc.to_d2d(),
                    radiusX: (RADIUS_CONTROL - 0.5).max(1.0),
                    radiusY: (RADIUS_CONTROL - 0.5).max(1.0),
                },
                &b,
                1.0,
                None,
            );
        }
        if !open
            && !pressed
            && rect.w > RADIUS_CONTROL * 2.0 + 2.0
            && let Ok(bb) = ctx.CreateSolidColorBrush(&palette.control_bottom_border, None)
        {
            let lx = rect.x + RADIUS_CONTROL;
            let rx = rect.right() - RADIUS_CONTROL;
            let by = rect.bottom() - 0.5;
            ctx.DrawLine(
                Vector2 { X: lx, Y: by },
                Vector2 { X: rx, Y: by },
                &bb,
                1.0,
                None,
            );
        }
    }
}

/// 绘制文本输入框外框（`6 DIP` 圆角，`1px` 清爽细描边，聚焦时整圈微提亮无底部附加条）。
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
    let stroke_rc = rect.inset(0.5, 0.5);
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
                radiusX: (RADIUS_CONTROL - 0.5).max(1.0),
                radiusY: (RADIUS_CONTROL - 0.5).max(1.0),
            };
            ctx.DrawRoundedRectangle(&stroke_rr, &b, 1.0, None);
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
    draw_row_highlight_state(ctx, rect, selected, false, false, palette);
}

/// 绘制支持按下态与拖拽浮起描边的列表行背板（圆角 `6 DIP`）。
pub fn draw_row_highlight_state(
    ctx: &ID2D1DeviceContext,
    rect: RectF,
    selected: bool,
    pressed: bool,
    outlined: bool,
    palette: &ThemePalette,
) {
    let col = if pressed {
        palette.item_pressed
    } else if selected {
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
        if outlined
            && let Ok(bd) = ctx.CreateSolidColorBrush(&palette.control_hover_border, None)
        {
            ctx.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: rect.inset(0.5, 0.5).to_d2d(),
                    radiusX: (RADIUS_CONTROL - 0.5).max(1.0),
                    radiusY: (RADIUS_CONTROL - 0.5).max(1.0),
                },
                &bd,
                1.0,
                None,
            );
        }
    }
}

/// 绘制 Windows 11 标志性左侧品牌色选中胶囊竖条（`Selection Pill`，`3×16 DIP`）。
pub fn draw_selection_pill(ctx: &ID2D1DeviceContext, row_rect: RectF, palette: &ThemePalette) {
    let pill_w = 3.0f32;
    let pill_h = (row_rect.h * 0.48).clamp(12.0, 18.0);
    let px = row_rect.x + 1.5;
    let py = row_rect.y + (row_rect.h - pill_h) * 0.5;
    unsafe {
        if let Ok(brush) = ctx.CreateSolidColorBrush(&palette.accent_text, None) {
            ctx.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: px,
                        top: py,
                        right: px + pill_w,
                        bottom: py + pill_h,
                    },
                    radiusX: pill_w * 0.5,
                    radiusY: pill_w * 0.5,
                },
                &brush,
            );
        }
    }
}

/// 绘制待办项左侧状态圆环（未完成：空心圆环 + 悬停微对钩预览；已完成：柔和实心圆 + 对钩）。
#[allow(clippy::too_many_arguments)]
pub fn draw_todo_check_circle(
    ctx: &ID2D1DeviceContext,
    gpu: &SharedGpu,
    cx: f32,
    cy: f32,
    base_radius: f32,
    completed: bool,
    hovered: bool,
    pressed: bool,
    alpha_scale: f32,
    palette: &ThemePalette,
) {
    let r = (base_radius + 1.4 - if pressed { 0.3 } else { 0.0 }).max(3.6);
    let ellipse = D2D1_ELLIPSE {
        point: Vector2 { X: cx, Y: cy },
        radiusX: r,
        radiusY: r,
    };
    unsafe {
        if completed {
            let mut fill = if hovered {
                palette.accent_text
            } else {
                palette.text_tertiary
            };
            fill.a *= if hovered { 0.85 } else { 0.52 } * alpha_scale;
            if let Ok(brush) = ctx.CreateSolidColorBrush(&fill, None) {
                ctx.FillEllipse(&ellipse, &brush);
            }
            let mut chk = if hovered || !palette.is_dark {
                palette.text_on_brand
            } else {
                palette.text_primary
            };
            chk.a *= 0.92 * alpha_scale;
            draw_icon_check(ctx, &gpu.round_stroke, cx, cy, r * 0.52, 1.3, chk);
        } else {
            let mut ring = if pressed || hovered {
                palette.accent_text
            } else {
                palette.text_secondary
            };
            ring.a *= if hovered || pressed { 0.95 } else { 0.72 } * alpha_scale;
            if hovered || pressed {
                let mut soft = palette.focus_fill;
                soft.a *= alpha_scale;
                if let Ok(sb) = ctx.CreateSolidColorBrush(&soft, None) {
                    ctx.FillEllipse(&ellipse, &sb);
                }
            }
            if let Ok(brush) = ctx.CreateSolidColorBrush(&ring, None) {
                ctx.DrawEllipse(&ellipse, &brush, 1.3, None);
            }
            if hovered || pressed {
                let mut preview = palette.accent_text;
                preview.a *= if pressed { 0.95 } else { 0.65 } * alpha_scale;
                draw_icon_check(ctx, &gpu.round_stroke, cx, cy, r * 0.48, 1.2, preview);
            }
        }
    }
}

/// 零离屏内存开销绘制圆角位图缩略图 + `1px` 微描边（使用 `ID2D1BitmapBrush` 单次填充）。
pub fn draw_rounded_bitmap(
    ctx: &ID2D1DeviceContext,
    bmp: &ID2D1Bitmap1,
    dst: RectF,
    radius: f32,
    palette: &ThemePalette,
) {
    unsafe {
        let sz = bmp.GetSize();
        let sx = dst.w / sz.width.max(1.0);
        let sy = dst.h / sz.height.max(1.0);
        let bmp_props = D2D1_BITMAP_BRUSH_PROPERTIES1 {
            extendModeX: D2D1_EXTEND_MODE_CLAMP,
            extendModeY: D2D1_EXTEND_MODE_CLAMP,
            interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR,
        };
        let brush_props = D2D1_BRUSH_PROPERTIES {
            opacity: 1.0,
            transform: Matrix3x2 {
                M11: sx,
                M12: 0.0,
                M21: 0.0,
                M22: sy,
                M31: dst.x,
                M32: dst.y,
            },
        };
        let fill_rr = D2D1_ROUNDED_RECT {
            rect: dst.to_d2d(),
            radiusX: radius,
            radiusY: radius,
        };
        let base_bmp: &ID2D1Bitmap = bmp;
        if let Ok(brush) =
            ctx.CreateBitmapBrush(Some(base_bmp), Some(&bmp_props), Some(&brush_props))
        {
            ctx.FillRoundedRectangle(&fill_rr, &brush);
        } else {
            ctx.DrawBitmap(
                bmp,
                Some(&dst.to_d2d()),
                1.0,
                D2D1_INTERPOLATION_MODE_LINEAR,
                None,
                None,
            );
        }
        let mut bd_col = palette.card_border;
        bd_col.a = (bd_col.a * 1.45).min(0.24);
        if let Ok(bd) = ctx.CreateSolidColorBrush(&bd_col, None) {
            ctx.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: dst.inset(0.5, 0.5).to_d2d(),
                    radiusX: (radius - 0.5).max(1.0),
                    radiusY: (radius - 0.5).max(1.0),
                },
                &bd,
                1.0,
                None,
            );
        }
    }
}

/// 绘制统一极简列表空状态（低干扰原生线框徽标 + 主文案 + 可选引导副文案）。
pub fn draw_empty_state(
    ctx: &ID2D1DeviceContext,
    gpu: &SharedGpu,
    vp: RectF,
    glyph: EmptyGlyph,
    title: &str,
    hint: Option<&str>,
    palette: &ThemePalette,
) {
    let m = gpu.content_metrics();
    let title_h = (m.body_sm_font + 6.0).round();
    let hint_h = if hint.is_some() {
        (m.meta_center_font + 6.0).round()
    } else {
        0.0
    };
    let show_glyph = vp.h >= 92.0;
    let glyph_block = if show_glyph { 30.0 } else { 0.0 };
    let total_h = glyph_block + title_h + if hint.is_some() { 2.0 + hint_h } else { 0.0 };
    let top_y = vp.y + ((vp.h - total_h) * 0.44).max(8.0);
    let inner_x = vp.x + H_PAD;
    let inner_w = (vp.w - H_PAD * 2.0).max(40.0);

    if show_glyph {
        let mut g_col = palette.text_tertiary;
        g_col.a *= 0.42;
        draw_empty_glyph(
            ctx,
            &gpu.round_stroke,
            vp.x + vp.w * 0.5,
            top_y + 12.0,
            glyph,
            g_col,
        );
    }

    let fmt_center = gpu.fmt_meta_center();
    let title_y = top_y + glyph_block;
    draw_text(
        ctx,
        title,
        &fmt_center,
        RectF::new(inner_x, title_y, inner_w, title_h),
        palette.text_secondary,
    );
    if let Some(sub) = hint {
        let mut h_col = palette.text_tertiary;
        h_col.a *= 0.85;
        draw_text(
            ctx,
            sub,
            &fmt_center,
            RectF::new(inner_x, title_y + title_h + 2.0, inner_w, hint_h),
            h_col,
        );
    }
}

/// 绘制常用短语前 9 项行首等宽极简小数字（无底块，居左且支持当前选中行提亮）。
#[allow(clippy::too_many_arguments)]
pub fn draw_quick_pick_index(
    ctx: &ID2D1DeviceContext,
    gpu: &SharedGpu,
    x: f32,
    y: f32,
    h: f32,
    index_zero_based: usize,
    highlighted: bool,
    palette: &ThemePalette,
) {
    if index_zero_based >= 9 {
        return;
    }
    let digit = (b'1' + index_zero_based as u8) as char;
    let mut buf = [0u8; 4];
    let s = digit.encode_utf8(&mut buf);
    let col = if highlighted {
        palette.accent_text
    } else {
        let mut c = palette.text_secondary;
        c.a *= 0.72;
        c
    };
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
