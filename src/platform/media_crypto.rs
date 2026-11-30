//! 原生 WIC 图像编解码/54px 双三次缩放与 CNG BCrypt SHA-256 哈希、四阶段图片缓存清理工具。

use std::collections::HashSet;
use std::fs;
use std::path::Path;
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
const MAX_IMAGE_DIM: u32 = 16_384;

/// 校验 BGRA 缓冲尺寸并安全计算 `stride`，防止溢出或越界传入 WIC。
fn validate_bgra_layout(bgra: &[u8], width: u32, height: u32) -> Result<u32> {
    if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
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

/// 规范化文件路径键（统一分隔符、去除冗余斜杠、小写化，防止孤立文件误删）。
fn normalize_path_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(canon) = fs::canonicalize(trimmed) {
        let s = canon.to_string_lossy();
        let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
        return stripped.replace('/', "\\").to_ascii_lowercase();
    }
    let replaced = trimmed.replace('/', "\\");
    let mut out = String::with_capacity(replaced.len());
    let mut prev_sep = false;
    for (i, ch) in replaced.chars().enumerate() {
        if ch == '\\' {
            // 保留 UNC 前缀 `\\`
            if i < 2 || !prev_sep {
                out.push('\\');
            }
            prev_sep = true;
        } else {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        }
    }
    out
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

/// 通过 WIC 从磁盘 PNG 缩略图加载为 Direct2D 预乘 Alpha `ID2D1Bitmap1` 纹理（直接接收 `ID2D1DeviceContext`，保持单向分层）。
pub fn load_png_as_d2d_bitmap(d2d_ctx: &ID2D1DeviceContext, path: &Path) -> Option<ID2D1Bitmap1> {
    if !path.is_file() {
        return None;
    }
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
        if w == 0 || h == 0 || w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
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

/// 将磁盘 PNG 解码为标准 `CF_DIB`（`BITMAPINFOHEADER` + bottom-up 32bpp BGRA）字节流，供写回系统剪贴板。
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
        if w == 0 || h == 0 || w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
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

        let mut top_down = vec![0u8; pixel_bytes];
        converter.CopyPixels(std::ptr::null(), stride, &mut top_down).ok()?;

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
        let hdr_bytes = std::slice::from_raw_parts(
            (&hdr as *const BITMAPINFOHEADER).cast::<u8>(),
            size_of::<BITMAPINFOHEADER>(),
        );
        let mut dib = Vec::with_capacity(hdr_bytes.len() + pixel_bytes);
        dib.extend_from_slice(hdr_bytes);
        for row in (0..h as usize).rev() {
            let start = row * (stride as usize);
            dib.extend_from_slice(&top_down[start..start + (stride as usize)]);
        }
        Some(dib)
    }
}

/// 安全删除剪贴板图片条目关联的原图与缩略图磁盘文件。
pub fn safe_delete_item_files(item: &ClipboardItem) {
    if let Some(p) = item.image_path.as_deref()
        && !p.is_empty()
    {
        let _ = fs::remove_file(p);
    }
    if let Some(p) = item.thumbnail_path.as_deref()
        && !p.is_empty()
    {
        let _ = fs::remove_file(p);
    }
}

/// 执行阶段 4 孤立 PNG 缓存文件物理清理（严格遵守 3 分钟宽限期与路径规范化比对）。
pub fn cleanup_orphan_png_files(paths: &AppPaths, live_items: &[ClipboardItem]) -> usize {
    let mut refs: HashSet<String> = HashSet::new();
    for item in live_items {
        if let Some(p) = item.image_path.as_deref() {
            let k = normalize_path_key(p);
            if !k.is_empty() {
                refs.insert(k);
            }
        }
        if let Some(p) = item.thumbnail_path.as_deref() {
            let k = normalize_path_key(p);
            if !k.is_empty() {
                refs.insert(k);
            }
        }
    }

    let mut disk_entries: Vec<(String, String, i64)> = Vec::new();
    for dir in [paths.clipboard_images_dir(), paths.clipboard_thumbnails_dir()] {
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
                {
                    let mtime = entry
                        .metadata()
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0);
                    let raw_str = path.to_string_lossy().into_owned();
                    let norm_key = normalize_path_key(&raw_str);
                    disk_entries.push((norm_key, raw_str, mtime));
                }
            }
        }
    }

    let plan_input: Vec<(String, i64)> = disk_entries
        .iter()
        .map(|(norm_key, _, mtime)| (norm_key.clone(), *mtime))
        .collect();
    let delete_keys: HashSet<String> =
        plan_orphan_image_files(&plan_input, &refs, now_epoch_secs())
            .into_iter()
            .collect();

    let mut deleted = 0usize;
    for (norm_key, raw_path, _) in disk_entries {
        if delete_keys.contains(&norm_key) && fs::remove_file(&raw_path).is_ok() {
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
}
