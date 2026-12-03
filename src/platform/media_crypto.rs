//! 原生 WIC 图像编解码/54px 双三次缩放与 CNG BCrypt SHA-256 哈希、四阶段图片缓存清理工具。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, GENERIC_READ};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_PROPERTIES1, ID2D1Bitmap1, ID2D1DeviceContext,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA,
    GUID_WICPixelFormat32bppPBGRA, IWICBitmap, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeHighQualityCubic,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS, BCRYPT_SHA256_ALGORITHM,
    BCryptCloseAlgorithmProvider, BCryptHash, BCryptOpenAlgorithmProvider,
};
use windows::Win32::System::Com::StructuredStorage::{
    CreateStreamOnHGlobal, GetHGlobalFromStream,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IStream, STATFLAG_NONAME, STATSTG,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::core::{Error, PCWSTR, Result};

use crate::domain::clipboard_policy::plan_orphan_image_files;
use crate::domain::model::{ClipboardItem, new_uuid_n};
use crate::platform::win_layer::{encode_wide_nul, now_epoch_secs, now_iso8601_local};
use crate::storage::paths::AppPaths;

/// 单张图片 PNG 落盘上限（5 MB，对齐 C# `ImageProcessingService.MaxImageFileSizeBytes`）。
pub const MAX_IMAGE_FILE_SIZE_BYTES: usize = 5 * 1024 * 1024;

/// 剪贴板图片缩略图固定高度（54px，对齐 C# `ImageProcessingService.ThumbnailHeight`）。
pub const THUMBNAIL_HEIGHT: u32 = 54;

/// 安全允许的最大图像单边像素尺寸（防止畸形大尺寸整数溢出与 OOM）。
pub const MAX_IMAGE_DIM: u32 = 16_384;

/// 单张图像允许的最大总像素数（6400 万像素，覆盖 8K 与长截图同时阻断 GiB 级分配峰值）。
pub const MAX_IMAGE_PIXELS: u64 = 64_000_000;

/// 校验图像宽高是否在安全范围内（非零、单边 `<= 16384` 且总像素 `<= 6400 万`）。
#[inline]
pub fn is_image_dimensions_allowed(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= MAX_IMAGE_DIM
        && height <= MAX_IMAGE_DIM
        && (width as u64) * (height as u64) <= MAX_IMAGE_PIXELS
}

/// 校验 BGRA 缓冲尺寸并安全计算 `stride`，防止溢出或越界传入 WIC。
fn validate_bgra_layout(bgra: &[u8], width: u32, height: u32) -> Result<u32> {
    if !is_image_dimensions_allowed(width, height) {
        return Err(Error::from(E_INVALIDARG));
    }
    let stride = width.checked_mul(4).ok_or_else(|| Error::from(E_INVALIDARG))?;
    let expected = (stride as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| Error::from(E_INVALIDARG))?;
    if bgra.len() < expected {
        return Err(Error::from(E_INVALIDARG));
    }
    Ok(stride)
}

/// 使用 Windows CNG BCrypt 计算 SHA-256 并返回 64 位大写 HEX（与 C# `Convert.ToHexString` 一致）。
pub fn compute_sha256_upper_hex(data: &[u8]) -> Result<String> {
    unsafe {
        let mut alg = BCRYPT_ALG_HANDLE::default();
        BCryptOpenAlgorithmProvider(
            &mut alg,
            BCRYPT_SHA256_ALGORITHM,
            None,
            BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0),
        )
        .ok()?;

        let mut digest = [0u8; 32];
        let hash_res = BCryptHash(alg, None, data, &mut digest).ok();
        let _ = BCryptCloseAlgorithmProvider(alg, 0);
        hash_res?;

        let mut hex = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{b:02X}");
        }
        Ok(hex)
    }
}

/// 线程级 COM RAII 初始化守卫（安全兼容后台未初始化线程、已初始化 STA 线程与 MTA 线程）。
struct ComInitGuard {
    should_uninit: bool,
}

impl ComInitGuard {
    fn enter() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self {
            should_uninit: hr.is_ok(),
        }
    }
}

impl Drop for ComInitGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn create_wic_factory() -> Result<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

/// 将 32bpp BGRA 像素编码为内存 PNG 字节流。
pub fn encode_bgra_to_png_bytes(bgra: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let stride = validate_bgra_layout(bgra, width, height)?;
    let _com = ComInitGuard::enter();
    let wic = create_wic_factory()?;
    unsafe {
        let src_bmp: IWICBitmap = wic.CreateBitmapFromMemory(
            width,
            height,
            &GUID_WICPixelFormat32bppBGRA,
            stride,
            bgra,
        )?;
        encode_wic_source_to_png(&wic, &src_bmp.into())
    }
}

/// 使用 WIC 将任意源图双三次等比缩放至高度精确 `54px` 并编码为 PNG 字节流。
pub fn scale_bgra_to_54px_png_bytes(bgra: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let stride = validate_bgra_layout(bgra, width, height)?;
    let _com = ComInitGuard::enter();
    let wic = create_wic_factory()?;
    unsafe {
        let src_bmp: IWICBitmap = wic.CreateBitmapFromMemory(
            width,
            height,
            &GUID_WICPixelFormat32bppBGRA,
            stride,
            bgra,
        )?;
        let thumb_h = THUMBNAIL_HEIGHT;
        let thumb_w = (((f64::from(width) * f64::from(thumb_h)) / f64::from(height.max(1)))
            .round() as u32)
            .clamp(1, MAX_IMAGE_DIM);
        let scaler = wic.CreateBitmapScaler()?;
        scaler.Initialize(
            &src_bmp,
            thumb_w,
            thumb_h,
            WICBitmapInterpolationModeHighQualityCubic,
        )?;
        encode_wic_source_to_png(&wic, &scaler.into())
    }
}

unsafe fn encode_wic_source_to_png(
    wic: &IWICImagingFactory,
    source: &IWICBitmapSource,
) -> Result<Vec<u8>> {
    unsafe {
        let stream: IStream = CreateStreamOnHGlobal(Default::default(), true)?;
        let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(
            &stream,
            windows::Win32::Graphics::Imaging::WICBitmapEncoderNoCache,
        )?;
        let mut frame = None;
        let mut bag = None;
        encoder.CreateNewFrame(&mut frame, &mut bag)?;
        let frame = frame.ok_or_else(|| Error::from(E_FAIL))?;
        frame.Initialize(bag.as_ref())?;
        let mut w = 0u32;
        let mut h = 0u32;
        source.GetSize(&mut w, &mut h)?;
        frame.SetSize(w, h)?;
        let mut fmt = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut fmt)?;
        frame.WriteSource(source, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;

        let mut stat = STATSTG::default();
        stream.Stat(&mut stat, STATFLAG_NONAME)?;
        let stream_len = usize::try_from(stat.cbSize).unwrap_or(0);
        let hglobal = GetHGlobalFromStream(&stream)?;
        let alloc_sz = GlobalSize(hglobal);
        let exact_len = stream_len.min(alloc_sz);
        let ptr = GlobalLock(hglobal);
        if ptr.is_null() || exact_len == 0 {
            if !ptr.is_null() {
                let _ = GlobalUnlock(hglobal);
            }
            return Ok(Vec::new());
        }
        let slice = std::slice::from_raw_parts(ptr.cast::<u8>(), exact_len);
        let out = slice.to_vec();
        let _ = GlobalUnlock(hglobal);
        Ok(out)
    }
}

/// 将内存 32bpp BGRA 位图编码为 PNG（超 5MB 拒收）、生成 `54px` 缩略图并持久化落盘。
pub fn process_and_save_bgra_image(
    paths: &AppPaths,
    bgra: &[u8],
    width: u32,
    height: u32,
) -> Result<Option<ClipboardItem>> {
    if validate_bgra_layout(bgra, width, height).is_err() {
        return Ok(None);
    }

    let _ = paths.ensure_directories();
    let png_bytes = encode_bgra_to_png_bytes(bgra, width, height)?;
    if png_bytes.is_empty() || png_bytes.len() > MAX_IMAGE_FILE_SIZE_BYTES {
        return Ok(None);
    }

    let hash = compute_sha256_upper_hex(&png_bytes)?;
    let file_guid = new_uuid_n();
    let orig_path = paths.clipboard_images_dir().join(format!("{file_guid}.png"));
    let thumb_path = paths
        .clipboard_thumbnails_dir()
        .join(format!("{file_guid}_thumb.png"));

    if fs::write(&orig_path, &png_bytes).is_err() {
        return Ok(None);
    }

    let thumb_bytes = match scale_bgra_to_54px_png_bytes(bgra, width, height) {
        Ok(b) if !b.is_empty() => b,
        _ => {
            let _ = fs::remove_file(&orig_path);
            return Ok(None);
        }
    };
    if fs::write(&thumb_path, &thumb_bytes).is_err() {
        let _ = fs::remove_file(&orig_path);
        let _ = fs::remove_file(&thumb_path);
        return Ok(None);
    }

    Ok(Some(ClipboardItem::new_image(
        orig_path.to_string_lossy().into_owned(),
        thumb_path.to_string_lossy().into_owned(),
        hash,
        png_bytes.len() as i64,
        format!("{width}×{height}"),
        now_iso8601_local(),
    )))
}

/// 单帧批量通过共享 `IWICImagingFactory` 将磁盘 PNG 缩略图加载为 Direct2D 预乘 Alpha `ID2D1Bitmap1` 纹理。
pub fn load_png_batch_as_d2d_bitmaps(
    d2d_ctx: &ID2D1DeviceContext,
    requests: &[(String, PathBuf)],
) -> Vec<(String, ID2D1Bitmap1)> {
    if requests.is_empty() {
        return Vec::new();
    }
    let Ok(wic) = create_wic_factory() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(requests.len());
    for (id, path) in requests {
        if let Some(bmp) = load_png_with_wic(&wic, d2d_ctx, path) {
            out.push((id.clone(), bmp));
        }
    }
    out
}

fn load_png_with_wic(
    wic: &IWICImagingFactory,
    d2d_ctx: &ID2D1DeviceContext,
    path: &Path,
) -> Option<ID2D1Bitmap1> {
    if !path.is_file() {
        return None;
    }
    let wide = encode_wide_nul(path.as_os_str());
    unsafe {
        let decoder = wic
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnLoad,
            )
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let mut w = 0u32;
        let mut h = 0u32;
        frame.GetSize(&mut w, &mut h).ok()?;
        if !is_image_dimensions_allowed(w, h) {
            return None;
        }
        let converter = wic.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        d2d_ctx
            .CreateBitmapFromWicBitmap(&converter, Some(&props))
            .ok()
    }
}

/// 将磁盘 PNG 解码为标准 `CF_DIB`（`BITMAPINFOHEADER` + bottom-up 32bpp BGRA）字节流（单缓冲原地上下翻转，消除双倍内存峰值）。
pub fn decode_png_to_cf_dib_bytes(path: &Path) -> Option<Vec<u8>> {
    if !path.is_file() {
        return None;
    }
    let _com = ComInitGuard::enter();
    let wic = create_wic_factory().ok()?;
    let wide = encode_wide_nul(path.as_os_str());
    unsafe {
        let decoder = wic
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnLoad,
            )
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let mut w = 0u32;
        let mut h = 0u32;
        frame.GetSize(&mut w, &mut h).ok()?;
        if !is_image_dimensions_allowed(w, h) {
            return None;
        }
        let converter = wic.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        let stride = w.checked_mul(4)?;
        let pixel_bytes = (stride as usize).checked_mul(h as usize)?;
        let bi_size_image = u32::try_from(pixel_bytes).ok()?;
        let bi_width = i32::try_from(w).ok()?;
        let bi_height = i32::try_from(h).ok()?;

        let hdr = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: bi_width,
            biHeight: bi_height, // 正高度 = bottom-up
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: bi_size_image,
            ..Default::default()
        };
        let hdr_len = size_of::<BITMAPINFOHEADER>();
        let hdr_bytes =
            std::slice::from_raw_parts((&hdr as *const BITMAPINFOHEADER).cast::<u8>(), hdr_len);

        let total_len = hdr_len.checked_add(pixel_bytes)?;
        let mut dib = vec![0u8; total_len];
        dib[..hdr_len].copy_from_slice(hdr_bytes);
        converter
            .CopyPixels(std::ptr::null(), stride, &mut dib[hdr_len..])
            .ok()?;

        let row_bytes = stride as usize;
        let rows = h as usize;
        let pixels = &mut dib[hdr_len..];
        for top in 0..(rows / 2) {
            let bot = rows - 1 - top;
            let (upper, lower) = pixels.split_at_mut(bot * row_bytes);
            upper[top * row_bytes..(top + 1) * row_bytes].swap_with_slice(&mut lower[..row_bytes]);
        }
        Some(dib)
    }
}

/// 安全删除剪贴板图片条目在当前 `Data/clipboard/` 目录下关联的原图与缩略图磁盘文件。
pub fn safe_delete_item_files(paths: &AppPaths, item: &ClipboardItem) {
    if let Some(p) = item.image_path.as_deref()
        && let Some(resolved) = paths.resolve_clipboard_image_path(p)
    {
        let _ = fs::remove_file(resolved);
    }
    if let Some(p) = item.thumbnail_path.as_deref()
        && let Some(resolved) = paths.resolve_clipboard_thumb_path(p)
    {
        let _ = fs::remove_file(resolved);
    }
}

/// 执行阶段 4 孤立 PNG 缓存文件物理清理（按文件名定位当前 `Data/clipboard/` 目录，兼容整个文件夹迁移并严守 3 分钟宽限期）。
pub fn cleanup_orphan_png_files(paths: &AppPaths, live_items: &[ClipboardItem]) -> usize {
    let mut refs: HashSet<String> = HashSet::new();
    for item in live_items {
        if let Some(p) = item.image_path.as_deref()
            && let Some(name) = AppPaths::extract_png_filename(p)
        {
            refs.insert(format!("img/{}", name.to_ascii_lowercase()));
        }
        if let Some(p) = item.thumbnail_path.as_deref()
            && let Some(name) = AppPaths::extract_png_filename(p)
        {
            refs.insert(format!("thumb/{}", name.to_ascii_lowercase()));
        }
    }

    let mut disk_entries: Vec<(String, PathBuf, i64)> = Vec::new();
    for (prefix, dir) in [
        ("img", paths.clipboard_images_dir()),
        ("thumb", paths.clipboard_thumbnails_dir()),
    ] {
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if AppPaths::extract_png_filename(file_name).is_some() {
                    let mtime = entry
                        .metadata()
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0);
                    let key = format!("{prefix}/{}", file_name.to_ascii_lowercase());
                    disk_entries.push((key, path, mtime));
                }
            }
        }
    }

    let plan_input: Vec<(String, i64)> = disk_entries
        .iter()
        .map(|(key, _, mtime)| (key.clone(), *mtime))
        .collect();
    let delete_keys: HashSet<String> =
        plan_orphan_image_files(&plan_input, &refs, now_epoch_secs())
            .into_iter()
            .collect();

    let mut deleted = 0usize;
    for (key, full_path, _) in disk_entries {
        if delete_keys.contains(&key) && fs::remove_file(&full_path).is_ok() {
            deleted += 1;
        }
    }
    deleted
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

    #[test]
    fn bcrypt_sha256_matches_standard_vectors_uppercase_hex() {
        assert_eq!(
            compute_sha256_upper_hex(b"").unwrap(),
            "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855"
        );
        assert_eq!(
            compute_sha256_upper_hex(b"abc").unwrap(),
            "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"
        );
    }

    #[test]
    fn wic_scales_to_exact_54px_height_png_and_rejects_oversized_5mb() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let w = 216u32;
        let h = 108u32;
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                bgra[idx] = (x & 0xFF) as u8;
                bgra[idx + 1] = (y & 0xFF) as u8;
                bgra[idx + 2] = 180;
                bgra[idx + 3] = 255;
            }
        }

        let thumb_png = scale_bgra_to_54px_png_bytes(&bgra, w, h).expect("WIC 缩放失败");
        assert_eq!(&thumb_png[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        let out_w = u32::from_be_bytes([thumb_png[16], thumb_png[17], thumb_png[18], thumb_png[19]]);
        let out_h = u32::from_be_bytes([thumb_png[20], thumb_png[21], thumb_png[22], thumb_png[23]]);
        assert_eq!(out_h, 54);
        assert_eq!(out_w, 108);

        assert_eq!(MAX_IMAGE_FILE_SIZE_BYTES, 5 * 1024 * 1024);
        // 超大宽高或越界切片必须被安全拒绝而非溢出崩溃
        assert!(encode_bgra_to_png_bytes(&[], 20_000, 10).is_err());
        assert!(encode_bgra_to_png_bytes(&[0u8; 4], 10, 10).is_err());
    }

    #[test]
    fn background_thread_without_manual_com_encodes_exact_png_and_decodes_cf_dib() {
        let handle = std::thread::spawn(|| {
            let w = 16u32;
            let h = 12u32;
            let mut bgra = vec![0u8; (w * h * 4) as usize];
            for px in bgra.as_chunks_mut::<4>().0 {
                px[0] = 32;
                px[1] = 128;
                px[2] = 220;
                px[3] = 255;
            }
            let png = encode_bgra_to_png_bytes(&bgra, w, h).expect("后台线程 PNG 编码失败");
            const PNG_IEND: [u8; 12] = [
                0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
            ];
            assert!(png.ends_with(&PNG_IEND));

            let tmp_path = std::env::temp_dir().join(format!(
                "winkit_com_png_test_{}.png",
                std::process::id()
            ));
            fs::write(&tmp_path, &png).expect("写入测试 PNG 失败");
            let dib = decode_png_to_cf_dib_bytes(&tmp_path).expect("后台线程解码 PNG 转 CF_DIB 失败");
            let _ = fs::remove_file(&tmp_path);
            assert_eq!(dib.len(), size_of::<BITMAPINFOHEADER>() + (w * h * 4) as usize);
        });
        handle.join().expect("后台线程执行断言失败");
    }

    #[test]
    fn in_place_cf_dib_row_flip_preserves_exact_odd_and_even_rows_and_enforces_pixel_cap() {
        assert!(is_image_dimensions_allowed(8000, 8000)); // 64 MP 边界允许
        assert!(!is_image_dimensions_allowed(8001, 8000)); // 超 64 MP 拒绝
        assert!(!is_image_dimensions_allowed(16_384, 16_384)); // 268 MP 拒绝

        // 验证奇数高度（3 行）PNG -> bottom-up CF_DIB 翻转顺序精确无误
        let w = 2u32;
        let h = 3u32;
        // top-down 行 0=10, 行 1=20, 行 2=30
        let mut bgra = Vec::new();
        for row_val in [10u8, 20u8, 30u8] {
            for _ in 0..w {
                bgra.extend_from_slice(&[row_val, row_val, row_val, 255]);
            }
        }
        let png = encode_bgra_to_png_bytes(&bgra, w, h).expect("奇数行 PNG 编码失败");
        let tmp = std::env::temp_dir().join(format!(
            "winkit_odd_flip_test_{}.png",
            std::process::id()
        ));
        fs::write(&tmp, &png).unwrap();
        let dib = decode_png_to_cf_dib_bytes(&tmp).expect("奇数行 CF_DIB 解码失败");
        let _ = fs::remove_file(&tmp);

        let hdr_len = size_of::<BITMAPINFOHEADER>();
        let pixels = &dib[hdr_len..];
        let row_bytes = (w * 4) as usize;
        // bottom-up 第 0 行应为原底行(30)，第 1 行仍为中间行(20)，第 2 行应为原顶行(10)
        assert_eq!(pixels[0], 30);
        assert_eq!(pixels[row_bytes], 20);
        assert_eq!(pixels[row_bytes * 2], 10);
    }
}
