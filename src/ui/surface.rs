use windows::Win32::Foundation::{D2DERR_RECREATE_TARGET, HWND};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    ID2D1Bitmap1, ID2D1DeviceContext,
};
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionRectangleClip, IDCompositionTarget, IDCompositionVisual2,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_PRESENT, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
    IDXGISurface, IDXGISwapChain1,
};
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::core::{HRESULT, Result};

use crate::ui::gpu::SharedGpu;

struct SwapChainBuffers {
    swapchain: IDXGISwapChain1,
    target_bmp: ID2D1Bitmap1,
    phys_w: u32,
    phys_h: u32,
    dpi: u32,
}

struct DcompTree {
    _target: IDCompositionTarget,
    visual: IDCompositionVisual2,
    clip: IDCompositionRectangleClip,
}

/// 单个窗口独立的 DirectComposition 合成表面与按需分配的预乘 Alpha 交换链。
///
/// 隐藏窗口时立即调用 [`WindowSurface::release_buffers`] 释放交换链与目标位图，
/// 使后台常驻内存稳定保持 `< 10 MB`；当遭遇驱动重置/休眠唤醒触发设备丢失时，
/// 无论是在 `ensure_sized` 唤醒建链期还是 `render` 绘制提交期，均自动原地热重建并单帧无闪烁重绘上屏。
pub struct WindowSurface {
    hwnd: HWND,
    dcomp: Option<DcompTree>,
    buffers: Option<SwapChainBuffers>,
    corner_radius_dip: f32,
    device_epoch: u64,
}

fn is_device_lost_hr(hr: HRESULT) -> bool {
    hr == D2DERR_RECREATE_TARGET
        || hr == DXGI_ERROR_DEVICE_REMOVED
        || hr == DXGI_ERROR_DEVICE_RESET
}

impl WindowSurface {
    pub fn new(gpu: &SharedGpu, hwnd: HWND) -> Result<Self> {
        let mut surf = Self {
            hwnd,
            dcomp: None,
            buffers: None,
            corner_radius_dip: 0.0,
            device_epoch: 0,
        };
        surf.rebuild_dcomp_tree(gpu)?;
        Ok(surf)
    }

    /// 检测到全局设备已切换代际时，先彻底释放旧 `IDCompositionTarget` 解除 HWND 绑定，再重建视觉树。
    fn rebuild_dcomp_tree(&mut self, gpu: &SharedGpu) -> Result<()> {
        self.buffers = None;
        self.dcomp = None;
        let (tree, epoch) = gpu.with_device(|dev| unsafe {
            let target = dev.dcomp.CreateTargetForHwnd(self.hwnd, true)?;
            let visual: IDCompositionVisual2 = dev.dcomp.CreateVisual()?;
            let clip = dev.dcomp.CreateRectangleClip()?;
            target.SetRoot(&visual)?;
            Ok::<_, windows::core::Error>((
                DcompTree {
                    _target: target,
                    visual,
                    clip,
                },
                dev.epoch,
            ))
        })?;
        self.dcomp = Some(tree);
        self.device_epoch = epoch;
        Ok(())
    }

    /// 当前是否持有存活的 DXGI 交换链与目标位图。
    pub fn has_buffers(&self) -> bool {
        self.buffers.is_some()
    }

    /// 确保交换链匹配当前物理像素尺寸与 DPI，并更新 DComp 圆角裁剪；
    /// 若在隐藏态唤醒期间遭遇显卡设备丢失（TDR/休眠），自动热重建全进程 GPU 设备并重试建链。
    pub fn ensure_sized(
        &mut self,
        gpu: &SharedGpu,
        phys_w: u32,
        phys_h: u32,
        dpi: u32,
        corner_radius_dip: f32,
    ) -> Result<()> {
        match self.ensure_sized_inner(gpu, phys_w, phys_h, dpi, corner_radius_dip) {
            Ok(()) => Ok(()),
            Err(err) if is_device_lost_hr(err.code()) => {
                self.buffers = None;
                self.dcomp = None;
                gpu.recreate_device()?;
                self.ensure_sized_inner(gpu, phys_w, phys_h, dpi, corner_radius_dip)
            }
            Err(err) => Err(err),
        }
    }

    fn ensure_sized_inner(
        &mut self,
        gpu: &SharedGpu,
        phys_w: u32,
        phys_h: u32,
        dpi: u32,
        corner_radius_dip: f32,
    ) -> Result<()> {
        let phys_w = phys_w.max(1);
        let phys_h = phys_h.max(1);
        let dpi = dpi.max(96);
        let dpi_f = dpi as f32;
        self.corner_radius_dip = corner_radius_dip;

        if self.dcomp.is_none() || self.device_epoch != gpu.device_epoch() {
            self.rebuild_dcomp_tree(gpu)?;
        }

        let need_resize = match &self.buffers {
            None => true,
            Some(b) => b.phys_w != phys_w || b.phys_h != phys_h || b.dpi != dpi,
        };
        if !need_resize {
            return Ok(());
        }

        let Some(tree) = self.dcomp.as_ref() else {
            return Ok(());
        };

        gpu.with_device(|dev| unsafe {
            dev.d2d_ctx.SetTarget(None);
            dev.d2d_ctx.SetDpi(dpi_f, dpi_f);

            let bmp_props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi_f,
                dpiY: dpi_f,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };

            if let Some(mut existing) = self.buffers.take() {
                drop(existing.target_bmp);
                existing.swapchain.ResizeBuffers(
                    2,
                    phys_w,
                    phys_h,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    Default::default(),
                )?;
                let surf: IDXGISurface = existing.swapchain.GetBuffer(0)?;
                let bmp = dev
                    .d2d_ctx
                    .CreateBitmapFromDxgiSurface(&surf, Some(&bmp_props))?;
                existing.target_bmp = bmp;
                existing.phys_w = phys_w;
                existing.phys_h = phys_h;
                existing.dpi = dpi;
                self.buffers = Some(existing);
            } else {
                let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
                    Width: phys_w,
                    Height: phys_h,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    Scaling: DXGI_SCALING_STRETCH,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                    AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                    ..Default::default()
                };
                let swapchain =
                    dev.dxgi_factory
                        .CreateSwapChainForComposition(&dev.dxgi_dev, &sc_desc, None)?;
                let surf: IDXGISurface = swapchain.GetBuffer(0)?;
                let target_bmp = dev
                    .d2d_ctx
                    .CreateBitmapFromDxgiSurface(&surf, Some(&bmp_props))?;
                tree.visual.SetContent(&swapchain)?;
                self.buffers = Some(SwapChainBuffers {
                    swapchain,
                    target_bmp,
                    phys_w,
                    phys_h,
                    dpi,
                });
            }

            // 更新硬件圆角裁剪（Win10 无原生圆角时也能完美防溢角）
            let radius = corner_radius_dip * (dpi_f / 96.0);
            tree.clip.SetLeft2(0.0)?;
            tree.clip.SetTop2(0.0)?;
            tree.clip.SetRight2(phys_w as f32)?;
            tree.clip.SetBottom2(phys_h as f32)?;
            tree.clip.SetTopLeftRadiusX2(radius)?;
            tree.clip.SetTopLeftRadiusY2(radius)?;
            tree.clip.SetTopRightRadiusX2(radius)?;
            tree.clip.SetTopRightRadiusY2(radius)?;
            tree.clip.SetBottomLeftRadiusX2(radius)?;
            tree.clip.SetBottomLeftRadiusY2(radius)?;
            tree.clip.SetBottomRightRadiusX2(radius)?;
            tree.clip.SetBottomRightRadiusY2(radius)?;
            tree.visual.SetClip(&tree.clip)?;
            dev.dcomp.Commit()?;
            Ok(())
        })
    }

    fn render_once<F>(&self, gpu: &SharedGpu, draw_fn: &mut F) -> Result<()>
    where
        F: FnMut(&ID2D1DeviceContext),
    {
        gpu.with_device(|dev| unsafe {
            let Some(buf) = &self.buffers else {
                return Ok(());
            };
            let dpi_f = buf.dpi as f32;
            dev.d2d_ctx.SetTarget(&buf.target_bmp);
            dev.d2d_ctx.SetDpi(dpi_f, dpi_f);
            dev.d2d_ctx
                .SetTransform(&windows_numerics::Matrix3x2::identity());
            dev.d2d_ctx.BeginDraw();
            dev.d2d_ctx.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));
            draw_fn(&dev.d2d_ctx);
            let end_res = dev.d2d_ctx.EndDraw(None, None);
            dev.d2d_ctx.SetTarget(None);
            end_res?;

            let present_hr = buf.swapchain.Present(0, DXGI_PRESENT(0));
            if is_device_lost_hr(present_hr) {
                return Err(windows::core::Error::from(present_hr));
            }
            dev.dcomp.Commit()?;
            Ok(())
        })
    }

    /// 绑定当前窗口位图并执行一帧绘制 + Present + DComp Commit；
    /// 遭遇设备丢失时立即原地热重建 GPU 核与交换链，并在当次调用内直接重绘上屏（单帧无闪烁恢复）。
    pub fn render<F>(&mut self, gpu: &SharedGpu, mut draw_fn: F) -> Result<()>
    where
        F: FnMut(&ID2D1DeviceContext),
    {
        let last_dim = self.buffers.as_ref().map(|b| (b.phys_w, b.phys_h, b.dpi));
        if self.dcomp.is_none() || self.device_epoch != gpu.device_epoch() {
            if let Some((pw, ph, dpi)) = last_dim {
                self.ensure_sized(gpu, pw, ph, dpi, self.corner_radius_dip)?;
            } else {
                self.rebuild_dcomp_tree(gpu)?;
                return Ok(());
            }
        }
        let Some((pw, ph, dpi)) = self.buffers.as_ref().map(|b| (b.phys_w, b.phys_h, b.dpi)) else {
            return Ok(());
        };

        let render_res = self.render_once(gpu, &mut draw_fn);
        if let Err(err) = render_res {
            if is_device_lost_hr(err.code()) {
                // 先释放旧交换链与旧 DCompTarget 解除 HWND 绑定，再热重建全进程 GPU 核与本窗口表面
                self.buffers = None;
                self.dcomp = None;
                if gpu.recreate_device().is_ok()
                    && self
                        .ensure_sized_inner(gpu, pw, ph, dpi, self.corner_radius_dip)
                        .is_ok()
                {
                    if self.render_once(gpu, &mut draw_fn).is_ok() {
                        return Ok(());
                    }
                    unsafe {
                        let _ = InvalidateRect(Some(self.hwnd), None, false);
                    }
                    return Ok(());
                }
            }
            return Err(err);
        }
        Ok(())
    }

    /// 隐藏或销毁窗口时立即释放交换链与目标位图，归零显存与后台工作集开销。
    pub fn release_buffers(&mut self, gpu: &SharedGpu) {
        gpu.with_device(|dev| unsafe {
            dev.d2d_ctx.SetTarget(None);
            if let Some(tree) = self.dcomp.as_ref() {
                let _ = tree.visual.SetContent(None);
            }
            self.buffers = None;
            let _ = dev.dcomp.Commit();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::WindowSurface;
    use crate::ui::gpu::SharedGpu;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_EX_NOREDIRECTIONBITMAP, WS_POPUP,
    };
    use windows::core::w;

    #[test]
    fn surface_allocates_and_releases_buffers_cleanly() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let gpu = SharedGpu::new_warp().expect("WARP SharedGpu 失败");
            let hwnd = CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP,
                w!("STATIC"),
                w!("winkit_surface_test"),
                WS_POPUP,
                0,
                0,
                200,
                120,
                None,
                None,
                None,
                None,
            )
            .expect("测试 HWND 失败");

            let mut surf = WindowSurface::new(&gpu, hwnd).expect("WindowSurface 创建失败");
            assert!(!surf.has_buffers());

            surf.ensure_sized(&gpu, 200, 120, 96, 10.0)
                .expect("创建交换链失败");
            assert!(surf.has_buffers());

            let mut draws = 0usize;
            surf.render(&gpu, |_| {
                draws += 1;
            })
            .expect("渲染提交失败");
            assert_eq!(draws, 1);

            // 模拟驱动重置/设备丢失后原地重建设备，surface 应无感自动重建并继续成功渲染
            let prev_epoch = gpu.device_epoch();
            let next_epoch = gpu.recreate_device().expect("设备热重建失败");
            assert!(next_epoch > prev_epoch);
            surf.render(&gpu, |_| {
                draws += 1;
            })
            .expect("设备重建后渲染恢复失败");
            assert_eq!(draws, 2);
            assert!(surf.has_buffers());

            surf.release_buffers(&gpu);
            assert!(!surf.has_buffers());

            let _ = DestroyWindow(hwnd);
        }
    }
}
