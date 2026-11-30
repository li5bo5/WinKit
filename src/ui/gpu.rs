use std::cell::RefCell;

use crate::domain::model::{
    DEFAULT_CONTENT_FONT_SIZE, FONT_SIZE_EXTRA_LARGE, FONT_SIZE_LARGE, FONT_SIZE_SMALL,
    FONT_SIZE_STANDARD, normalize_content_font_size,
};

use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_CAP_STYLE_ROUND, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_STROKE_STYLE_PROPERTIES1,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1Device, ID2D1DeviceContext,
    ID2D1Factory1, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice2, IDCompositionDesktopDevice,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_LINE_SPACING_METHOD_UNIFORM,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory, IDWriteFactory,
    IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIDevice, IDXGIFactory2};
use windows::core::{Error, Interface, PCWSTR, Result, w};

/// 易失的设备相关 COM 核；在 GPU 驱动重启/休眠唤醒触发设备丢失时可原地重建并递增 `epoch`。
pub(crate) struct GpuDeviceCore {
    pub dxgi_dev: IDXGIDevice,
    pub dxgi_factory: IDXGIFactory2,
    pub _d2d_dev: ID2D1Device,
    pub d2d_ctx: ID2D1DeviceContext,
    pub dcomp: IDCompositionDesktopDevice,
    pub epoch: u64,
}

/// 4 档全局字号全套联动排版与容器度量表（DIP），覆盖全软件全部 9 个可视窗口与控件。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContentTypography {
    pub preset_size: i32,
    pub heading_lg: f32,
    pub heading_md: f32,
    pub subheading: f32,
    pub title_font: f32,
    pub todo_font: f32,
    pub todo_line_h: f32,
    pub todo_baseline: f32,
    pub clip_font: f32,
    pub clip_line_h: f32,
    pub clip_baseline: f32,
    pub body_sm_font: f32,
    pub edit_font: f32,
    pub phrase_title_font: f32,
    pub search_font: f32,
    pub index_font: f32,
    pub index_col_w: f32,
    pub meta_font: f32,
    pub meta_wrap_line_h: f32,
    pub meta_wrap_baseline: f32,
    pub meta_center_font: f32,
    pub bullet_radius: f32,
    pub todo_text_offset_x: f32,
    pub todo_row_pad_y: f32,
    pub phrase_row_h: f32,
    pub clip_text_row_h: f32,
    pub clip_min_w: f32,
    pub search_w: f32,
    pub search_h: f32,
    pub edit_win_w: f32,
    pub phrase_win_w: f32,
    pub tray_menu_w: f32,
    pub tray_item_h: f32,
    pub settings_w: f32,
    pub settings_h: f32,
    pub settings_row_h: f32,
    pub settings_ctrl_h: f32,
    pub settings_dd_item_h: f32,
    pub about_w: f32,
    pub about_h: f32,
    pub already_w: f32,
    pub already_h: f32,
}

/// 根据全局字号预设（自动吸附至 `12` / `13` / `15` / `16`）返回全软件完整视觉联动度量表。
pub fn content_typography_for(size: i32) -> ContentTypography {
    match normalize_content_font_size(size) {
        FONT_SIZE_SMALL => ContentTypography {
            preset_size: FONT_SIZE_SMALL,
            heading_lg: 16.5,
            heading_md: 15.0,
            subheading: 13.5,
            title_font: 12.5,
            todo_font: 12.0,
            todo_line_h: 17.0,
            todo_baseline: 13.0,
            clip_font: 11.5,
            clip_line_h: 16.0,
            clip_baseline: 12.5,
            body_sm_font: 11.0,
            edit_font: 11.0,
            phrase_title_font: 11.5,
            search_font: 10.5,
            index_font: 10.0,
            index_col_w: 14.0,
            meta_font: 10.0,
            meta_wrap_line_h: 13.5,
            meta_wrap_baseline: 10.8,
            meta_center_font: 9.5,
            bullet_radius: 2.5,
            todo_text_offset_x: 12.0,
            todo_row_pad_y: 14.0,
            phrase_row_h: 30.0,
            clip_text_row_h: 44.0,
            clip_min_w: 260.0,
            search_w: 112.0,
            search_h: 23.0,
            edit_win_w: 240.0,
            phrase_win_w: 300.0,
            tray_menu_w: 122.0,
            tray_item_h: 28.0,
            settings_w: 352.0,
            settings_h: 548.0,
            settings_row_h: 36.0,
            settings_ctrl_h: 25.0,
            settings_dd_item_h: 25.0,
            about_w: 272.0,
            about_h: 170.0,
            already_w: 252.0,
            already_h: 146.0,
        },
        FONT_SIZE_LARGE => ContentTypography {
            preset_size: FONT_SIZE_LARGE,
            heading_lg: 20.0,
            heading_md: 18.0,
            subheading: 16.0,
            title_font: 15.0,
            todo_font: 14.5,
            todo_line_h: 20.0,
            todo_baseline: 15.5,
            clip_font: 14.0,
            clip_line_h: 19.0,
            clip_baseline: 15.0,
            body_sm_font: 13.5,
            edit_font: 13.5,
            phrase_title_font: 13.5,
            search_font: 13.0,
            index_font: 12.0,
            index_col_w: 16.0,
            meta_font: 11.5,
            meta_wrap_line_h: 15.5,
            meta_wrap_baseline: 12.4,
            meta_center_font: 11.0,
            bullet_radius: 3.1,
            todo_text_offset_x: 15.0,
            todo_row_pad_y: 18.0,
            phrase_row_h: 36.0,
            clip_text_row_h: 52.0,
            clip_min_w: 284.0,
            search_w: 130.0,
            search_h: 26.0,
            edit_win_w: 264.0,
            phrase_win_w: 324.0,
            tray_menu_w: 142.0,
            tray_item_h: 33.0,
            settings_w: 400.0,
            settings_h: 590.0,
            settings_row_h: 42.0,
            settings_ctrl_h: 29.0,
            settings_dd_item_h: 29.0,
            about_w: 312.0,
            about_h: 192.0,
            already_w: 286.0,
            already_h: 164.0,
        },
        FONT_SIZE_EXTRA_LARGE => ContentTypography {
            preset_size: FONT_SIZE_EXTRA_LARGE,
            heading_lg: 22.0,
            heading_md: 19.5,
            subheading: 17.5,
            title_font: 16.5,
            todo_font: 16.0,
            todo_line_h: 22.0,
            todo_baseline: 17.0,
            clip_font: 15.5,
            clip_line_h: 21.0,
            clip_baseline: 16.5,
            body_sm_font: 15.0,
            edit_font: 15.0,
            phrase_title_font: 15.0,
            search_font: 14.0,
            index_font: 13.0,
            index_col_w: 18.0,
            meta_font: 12.5,
            meta_wrap_line_h: 17.0,
            meta_wrap_baseline: 13.6,
            meta_center_font: 12.0,
            bullet_radius: 3.4,
            todo_text_offset_x: 16.0,
            todo_row_pad_y: 20.0,
            phrase_row_h: 40.0,
            clip_text_row_h: 58.0,
            clip_min_w: 308.0,
            search_w: 144.0,
            search_h: 28.0,
            edit_win_w: 288.0,
            phrase_win_w: 348.0,
            tray_menu_w: 156.0,
            tray_item_h: 36.0,
            settings_w: 436.0,
            settings_h: 620.0,
            settings_row_h: 46.0,
            settings_ctrl_h: 32.0,
            settings_dd_item_h: 32.0,
            about_w: 344.0,
            about_h: 210.0,
            already_w: 312.0,
            already_h: 178.0,
        },
        _ => ContentTypography {
            preset_size: FONT_SIZE_STANDARD,
            heading_lg: 18.0,
            heading_md: 16.0,
            subheading: 14.5,
            title_font: 13.5,
            todo_font: 13.0,
            todo_line_h: 18.0,
            todo_baseline: 14.0,
            clip_font: 12.5,
            clip_line_h: 17.0,
            clip_baseline: 13.5,
            body_sm_font: 12.0,
            edit_font: 12.0,
            phrase_title_font: 12.0,
            search_font: 11.5,
            index_font: 10.5,
            index_col_w: 14.0,
            meta_font: 10.5,
            meta_wrap_line_h: 14.0,
            meta_wrap_baseline: 11.2,
            meta_center_font: 10.0,
            bullet_radius: 2.8,
            todo_text_offset_x: 13.0,
            todo_row_pad_y: 16.0,
            phrase_row_h: 32.0,
            clip_text_row_h: 46.0,
            clip_min_w: 260.0,
            search_w: 116.0,
            search_h: 24.0,
            edit_win_w: 240.0,
            phrase_win_w: 300.0,
            tray_menu_w: 128.0,
            tray_item_h: 30.0,
            settings_w: 360.0,
            settings_h: 560.0,
            settings_row_h: 38.0,
            settings_ctrl_h: 26.0,
            settings_dd_item_h: 26.0,
            about_w: 280.0,
            about_h: 175.0,
            already_w: 260.0,
            already_h: 150.0,
        },
    }
}

/// 全软件统一的动态 DirectWrite 字号池（所有 9 个窗口全部从此池获取字体，零静态孤立字号）。
struct TypographyPool {
    metrics: ContentTypography,
    title: IDWriteTextFormat,
    phrase_title: IDWriteTextFormat,
    heading_lg: IDWriteTextFormat,
    heading_md: IDWriteTextFormat,
    subheading: IDWriteTextFormat,
    todo_wrap: IDWriteTextFormat,
    todo_single: IDWriteTextFormat,
    clip_wrap: IDWriteTextFormat,
    body_sm: IDWriteTextFormat,
    body_sm_bold: IDWriteTextFormat,
    body_sm_right: IDWriteTextFormat,
    btn: IDWriteTextFormat,
    search: IDWriteTextFormat,
    meta: IDWriteTextFormat,
    meta_wrap: IDWriteTextFormat,
    meta_center: IDWriteTextFormat,
    index: IDWriteTextFormat,
}

unsafe fn build_typography_pool(dwrite: &IDWriteFactory, size: i32) -> Result<TypographyPool> {
    let m = content_typography_for(size);
    let yahei = w!("Microsoft YaHei UI");
    let mono = w!("Consolas");
    unsafe {
        let title = make_fmt(
            dwrite,
            yahei,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            m.title_font,
            false,
            true,
            None,
        )?;
        title.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;

        let phrase_title = make_fmt(
            dwrite,
            yahei,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            m.phrase_title_font,
            false,
            true,
            None,
        )?;
        phrase_title.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;

        let heading_lg = make_fmt(
            dwrite,
            yahei,
            DWRITE_FONT_WEIGHT_BOLD,
            m.heading_lg,
            false,
            false,
            None,
        )?;
        heading_lg.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;

        let heading_md = make_fmt(
            dwrite,
            yahei,
            DWRITE_FONT_WEIGHT_BOLD,
            m.heading_md,
            false,
            false,
            None,
        )?;
        heading_md.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        heading_md.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;

        let subheading = make_fmt(
            dwrite,
            yahei,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            m.subheading,
            false,
            false,
            None,
        )?;
        subheading.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        subheading.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;

        let todo_wrap = make_fmt(
            dwrite,
            yahei,
            DWRITE_FONT_WEIGHT_NORMAL,
            m.todo_font,
            true,
            true,
            Some((m.todo_line_h, m.todo_baseline)),
        )?;
        todo_wrap.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;

        let todo_single = make_fmt(
            dwrite,
            yahei,
            DWRITE_FONT_WEIGHT_NORMAL,
            m.todo_font,
            false,
            true,
            None,
        )?;
        todo_single.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;

        let clip_wrap = make_fmt(
            dwrite,
            yahei,
            DWRITE_FONT_WEIGHT_NORMAL,
            m.clip_font,
            true,
            true,
            Some((m.clip_line_h, m.clip_baseline)),
        )?;
        clip_wrap.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;

        let body_sm = make_fmt(
            dwrite,
            yahei,
            DWRITE_FONT_WEIGHT_NORMAL,
            m.body_sm_font,
            false,
            true,
            None,
        )?;
        body_sm.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        body_sm.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;

        let body_sm_bold = make_fmt(
            dwrite,
            yahei,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            m.body_sm_font,
            false,
            true,
            None,
        )?;
        body_sm_bold.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;

        let body_sm_right = make_fmt(
            dwrite,
            yahei,
            DWRITE_FONT_WEIGHT_NORMAL,
            m.body_sm_font,
            false,
            false,
            None,
        )?;
        body_sm_right.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        body_sm_right.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)?;

        let btn = make_fmt(
            dwrite,
            yahei,
            DWRITE_FONT_WEIGHT_MEDIUM,
            m.body_sm_font,
            false,
            true,
            None,
        )?;
        btn.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        btn.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;

        let search = make_fmt(
            dwrite,
            yahei,
            DWRITE_FONT_WEIGHT_NORMAL,
            m.search_font,
            false,
            true,
            None,
        )?;
        search.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;

        let meta = make_fmt(
            dwrite,
            yahei,
            DWRITE_FONT_WEIGHT_NORMAL,
            m.meta_font,
            false,
            true,
            None,
        )?;
        meta.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;

        let meta_wrap = make_fmt(
            dwrite,
            yahei,
            DWRITE_FONT_WEIGHT_NORMAL,
            m.meta_font,
            true,
            true,
            Some((m.meta_wrap_line_h, m.meta_wrap_baseline)),
        )?;
        meta_wrap.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;

        let meta_center = make_fmt(
            dwrite,
            yahei,
            DWRITE_FONT_WEIGHT_NORMAL,
            m.meta_center_font,
            false,
            false,
            None,
        )?;
        meta_center.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        meta_center.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;

        let index = make_fmt(
            dwrite,
            mono,
            DWRITE_FONT_WEIGHT_MEDIUM,
            m.index_font,
            false,
            false,
            None,
        )?;
        index.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        index.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;

        Ok(TypographyPool {
            metrics: m,
            title,
            phrase_title,
            heading_lg,
            heading_md,
            subheading,
            todo_wrap,
            todo_single,
            clip_wrap,
            body_sm,
            body_sm_bold,
            body_sm_right,
            btn,
            search,
            meta,
            meta_wrap,
            meta_center,
            index,
        })
    }
}

/// 全进程共享的原生图形设备与全局动态 DirectWrite 字号池。
///
/// 硬件 D3D11 优先，失败时自动降级 WARP 软件后端；所有 9 个窗口复用此单一设备以将常驻内存压至最低，
/// 并支持在 `DXGI_ERROR_DEVICE_REMOVED` / `D2DERR_RECREATE_TARGET` 时无感热重建。
pub struct SharedGpu {
    force_warp: bool,
    device: RefCell<GpuDeviceCore>,
    fonts: RefCell<TypographyPool>,
    pub d2d_factory: ID2D1Factory1,
    pub dwrite: IDWriteFactory,
    pub round_stroke: ID2D1StrokeStyle,
}

impl SharedGpu {
    /// 创建共享 GPU 实例（硬件优先，自动降级 WARP）。
    pub fn new() -> Result<Self> {
        Self::create_with_warp_only(false)
    }

    /// 显式使用 WARP 创建（用于离屏自动化测试验证回退路径）。
    pub fn new_warp() -> Result<Self> {
        Self::create_with_warp_only(true)
    }

    /// 返回当前图形设备代际号（每次设备丢失重建后会单调递增）。
    pub fn device_epoch(&self) -> u64 {
        self.device.borrow().epoch
    }

    /// 获取当前活跃的 `ID2D1DeviceContext` 克隆句柄。
    pub fn d2d_ctx(&self) -> ID2D1DeviceContext {
        self.device.borrow().d2d_ctx.clone()
    }

    /// 当前全局字体大小基准档位（`12` / `13` / `15` / `16`）。
    pub fn content_font_size(&self) -> i32 {
        self.fonts.borrow().metrics.preset_size
    }

    /// 获取当前全局字号档位对应的完整视觉联动度量表。
    pub fn content_metrics(&self) -> ContentTypography {
        self.fonts.borrow().metrics
    }

    /// 更新全局字体大小（自动吸附至 `12`/`13`/`15`/`16` 4 档），实际变化且重建成功时返回 `true`。
    pub fn set_content_font_size(&self, size: i32) -> bool {
        let target = normalize_content_font_size(size);
        if self.fonts.borrow().metrics.preset_size == target {
            return false;
        }
        let Ok(next) = (unsafe { build_typography_pool(&self.dwrite, target) }) else {
            return false;
        };
        *self.fonts.borrow_mut() = next;
        true
    }

    pub fn fmt_title(&self) -> IDWriteTextFormat {
        self.fonts.borrow().title.clone()
    }

    pub fn fmt_content_title(&self) -> IDWriteTextFormat {
        self.fonts.borrow().title.clone()
    }

    pub fn fmt_phrase_title(&self) -> IDWriteTextFormat {
        self.fonts.borrow().phrase_title.clone()
    }

    pub fn fmt_heading_lg(&self) -> IDWriteTextFormat {
        self.fonts.borrow().heading_lg.clone()
    }

    pub fn fmt_heading_md(&self) -> IDWriteTextFormat {
        self.fonts.borrow().heading_md.clone()
    }

    pub fn fmt_subheading(&self) -> IDWriteTextFormat {
        self.fonts.borrow().subheading.clone()
    }

    pub fn fmt_todo_wrap(&self) -> IDWriteTextFormat {
        self.fonts.borrow().todo_wrap.clone()
    }

    pub fn fmt_todo_single(&self) -> IDWriteTextFormat {
        self.fonts.borrow().todo_single.clone()
    }

    pub fn fmt_clip_wrap(&self) -> IDWriteTextFormat {
        self.fonts.borrow().clip_wrap.clone()
    }

    pub fn fmt_body_sm(&self) -> IDWriteTextFormat {
        self.fonts.borrow().body_sm.clone()
    }

    pub fn fmt_body_sm_bold(&self) -> IDWriteTextFormat {
        self.fonts.borrow().body_sm_bold.clone()
    }

    pub fn fmt_body_sm_right(&self) -> IDWriteTextFormat {
        self.fonts.borrow().body_sm_right.clone()
    }

    pub fn fmt_btn(&self) -> IDWriteTextFormat {
        self.fonts.borrow().btn.clone()
    }

    pub fn fmt_search(&self) -> IDWriteTextFormat {
        self.fonts.borrow().search.clone()
    }

    pub fn fmt_meta(&self) -> IDWriteTextFormat {
        self.fonts.borrow().meta.clone()
    }

    pub fn fmt_content_meta(&self) -> IDWriteTextFormat {
        self.fonts.borrow().meta.clone()
    }

    pub fn fmt_meta_wrap(&self) -> IDWriteTextFormat {
        self.fonts.borrow().meta_wrap.clone()
    }

    pub fn fmt_meta_center(&self) -> IDWriteTextFormat {
        self.fonts.borrow().meta_center.clone()
    }

    pub fn fmt_content_meta_center(&self) -> IDWriteTextFormat {
        self.fonts.borrow().meta_center.clone()
    }

    pub fn fmt_content_index(&self) -> IDWriteTextFormat {
        self.fonts.borrow().index.clone()
    }

    pub fn todo_line_height(&self) -> f32 {
        self.fonts.borrow().metrics.todo_line_h
    }

    pub fn clip_line_height(&self) -> f32 {
        self.fonts.borrow().metrics.clip_line_h
    }

    /// 在借用周期内访问底层 DXGI/D2D/DComp 设备核。
    pub(crate) fn with_device<R>(&self, f: impl FnOnce(&GpuDeviceCore) -> R) -> R {
        let guard = self.device.borrow();
        f(&guard)
    }

    /// 遭遇设备移除/目标失效时原地重建 D3D11/DXGI/D2D/DComp 设备核并返回最新代际号。
    pub fn recreate_device(&self) -> Result<u64> {
        let next_epoch = self.device.borrow().epoch.saturating_add(1);
        let core = create_device_core(&self.d2d_factory, self.force_warp, next_epoch)?;
        *self.device.borrow_mut() = core;
        Ok(next_epoch)
    }

    fn create_with_warp_only(force_warp: bool) -> Result<Self> {
        unsafe {
            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let core = create_device_core(&d2d_factory, force_warp, 1)?;

            let stroke_props = D2D1_STROKE_STYLE_PROPERTIES1 {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                ..Default::default()
            };
            let round_stroke: ID2D1StrokeStyle =
                d2d_factory.CreateStrokeStyle(&stroke_props, None)?.into();

            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let fonts = build_typography_pool(&dwrite, DEFAULT_CONTENT_FONT_SIZE)?;

            Ok(Self {
                force_warp,
                device: RefCell::new(core),
                fonts: RefCell::new(fonts),
                d2d_factory,
                dwrite,
                round_stroke,
            })
        }
    }

    /// 测量多行文本在限定宽度下的实际排版高度（DIP）。
    pub fn measure_text_height(&self, text: &str, fmt: &IDWriteTextFormat, max_w: f32, max_h: f32) -> f32 {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let Ok(layout): Result<IDWriteTextLayout> =
                self.dwrite.CreateTextLayout(&wide, fmt, max_w.max(1.0), max_h.max(1.0))
            else {
                return self.todo_line_height();
            };
            let mut metrics = Default::default();
            if layout.GetMetrics(&mut metrics).is_ok() {
                metrics.height.max(1.0)
            } else {
                self.todo_line_height()
            }
        }
    }

    /// 测量单行文本的实际自然排版宽度（DIP）。
    pub fn measure_text_width(&self, text: &str, fmt: &IDWriteTextFormat) -> f32 {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let Ok(layout): Result<IDWriteTextLayout> =
                self.dwrite.CreateTextLayout(&wide, fmt, 4096.0, 200.0)
            else {
                return 0.0;
            };
            let mut metrics = Default::default();
            if layout.GetMetrics(&mut metrics).is_ok() {
                metrics.widthIncludingTrailingWhitespace.max(metrics.width)
            } else {
                0.0
            }
        }
    }
}

fn create_device_core(
    d2d_factory: &ID2D1Factory1,
    force_warp: bool,
    epoch: u64,
) -> Result<GpuDeviceCore> {
    unsafe {
        let mut d3d_dev: Option<ID3D11Device> = None;
        let hw_ok = if force_warp {
            false
        } else {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d_dev),
                None,
                None,
            )
            .is_ok()
        };

        if !hw_ok {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d_dev),
                None,
                None,
            )?;
        }

        let dxgi_dev: IDXGIDevice = d3d_dev.ok_or_else(|| Error::from(E_FAIL))?.cast()?;
        let dxgi_factory: IDXGIFactory2 = match dxgi_dev.GetAdapter().and_then(|a| a.GetParent()) {
            Ok(f) => f,
            Err(_) => CreateDXGIFactory1()?,
        };
        let d2d_dev = d2d_factory.CreateDevice(&dxgi_dev)?;
        let d2d_ctx = d2d_dev.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
        d2d_ctx.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        d2d_ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let dcomp: IDCompositionDesktopDevice = DCompositionCreateDevice2(&d2d_dev)?;

        Ok(GpuDeviceCore {
            dxgi_dev,
            dxgi_factory,
            _d2d_dev: d2d_dev,
            d2d_ctx,
            dcomp,
            epoch,
        })
    }
}

unsafe fn make_fmt(
    dwrite: &IDWriteFactory,
    font_name: PCWSTR,
    weight: DWRITE_FONT_WEIGHT,
    size: f32,
    wrap: bool,
    ellipsis: bool,
    line_spacing: Option<(f32, f32)>,
) -> Result<IDWriteTextFormat> {
    unsafe {
        let fmt = dwrite.CreateTextFormat(
            font_name,
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("zh-CN"),
        )?;
        fmt.SetWordWrapping(if wrap {
            DWRITE_WORD_WRAPPING_WRAP
        } else {
            DWRITE_WORD_WRAPPING_NO_WRAP
        })?;
        if let Some((spacing, baseline)) = line_spacing {
            let _ = fmt.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, spacing, baseline);
        }
        if ellipsis {
            let trim_opt = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            };
            if let Ok(sign) = dwrite.CreateEllipsisTrimmingSign(&fmt) {
                let _ = fmt.SetTrimming(&trim_opt, &sign);
            }
        }
        Ok(fmt)
    }
}

#[cfg(test)]
mod tests {
    use super::{SharedGpu, content_typography_for};
    use crate::domain::model::{
        FONT_SIZE_EXTRA_LARGE, FONT_SIZE_LARGE, FONT_SIZE_SMALL, FONT_SIZE_STANDARD,
    };
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

    #[test]
    fn shared_gpu_warp_fallback_initializes_and_measures_text() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let gpu = SharedGpu::new_warp().expect("WARP SharedGpu 初始化失败");
        let fmt = gpu.fmt_todo_wrap();
        let h1 = gpu.measure_text_height("单行短文本", &fmt, 240.0, 200.0);
        let h2 = gpu.measure_text_height(
            "这是一段较长的多行待办正文，用于验证 DirectWrite 自动折行测量高度准确性",
            &fmt,
            160.0,
            200.0,
        );
        assert!(h1 >= 16.0);
        assert!(h2 > h1);
    }

    #[test]
    fn content_typography_presets_preserve_hierarchy_and_sync_formats() {
        let std_m = content_typography_for(FONT_SIZE_STANDARD);
        assert_eq!(
            (std_m.todo_line_h, std_m.todo_baseline),
            (18.0, 14.0)
        );
        assert_eq!(
            (std_m.clip_font, std_m.clip_line_h, std_m.clip_baseline),
            (12.5, 17.0, 13.5)
        );

        let mut prev_lh = 0.0f32;
        for sz in [
            FONT_SIZE_SMALL,
            FONT_SIZE_STANDARD,
            FONT_SIZE_LARGE,
            FONT_SIZE_EXTRA_LARGE,
        ] {
            let m = content_typography_for(sz);
            assert_eq!(m.preset_size, sz);
            // 严格保持“主标题 > 正文 > 辅助信息”的和谐层级
            assert!(m.title_font > m.todo_font);
            assert!(m.todo_font > m.meta_font);
            assert!(m.todo_line_h > prev_lh);
            assert!(m.clip_line_h > 0.0);
            prev_lh = m.todo_line_h;
        }

        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let gpu = SharedGpu::new_warp().expect("WARP SharedGpu 初始化失败");
        assert_eq!(gpu.content_font_size(), FONT_SIZE_STANDARD);
        assert!(!gpu.set_content_font_size(13));
        assert!(gpu.set_content_font_size(16));
        assert_eq!(gpu.content_font_size(), FONT_SIZE_EXTRA_LARGE);
        assert_eq!(gpu.content_metrics().edit_win_w, 288.0);
        assert_eq!(gpu.content_metrics().phrase_win_w, 348.0);
        // 越界小值自动吸附到“小 (12)”
        assert!(gpu.set_content_font_size(10));
        assert_eq!(gpu.content_font_size(), FONT_SIZE_SMALL);
    }
}
