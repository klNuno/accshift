//! Windows Imaging Component (WIC) JPEG, BMP and ICO codecs.
//!
//! Uses only COM (`CoCreateInstance` on `CLSID_WICImagingFactory`) and `ole32`
//! (`CreateStreamOnHGlobal`), so `windowscodecs.dll` is never statically
//! imported and stays unloaded at launch. Callers run on worker threads; COM is
//! initialized and balanced per call.
//!
//! Native built-in WIC codecs (BMP, ICO, JPEG, PNG) ship in `windowscodecs.dll`
//! on all Windows desktop editions, including Windows N and LTSC (unlike
//! optional Microsoft Store codecs such as WebP and HEIF):
//! - <https://learn.microsoft.com/en-us/windows/win32/wic/-wic-about-windows-imaging-codec>
//! - <https://learn.microsoft.com/en-us/windows/win32/wic/native-wic-codecs>
//! - <https://support.microsoft.com/en-us/windows/media-feature-pack-for-windows-n-8622b390-4ce6-43c9-9b42-549e5328e407>

use std::mem::ManuallyDrop;

use windows::core::{GUID, PWSTR};
use windows::Win32::Foundation::{HGLOBAL, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatBmp, GUID_ContainerFormatIco,
    GUID_ContainerFormatJpeg, GUID_VendorMicrosoftBuiltIn, GUID_WICPixelFormat24bppBGR,
    GUID_WICPixelFormat32bppRGBA, IWICBitmapDecoder, IWICBitmapFrameEncode, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapEncoderNoCache, WICBitmapPaletteTypeMedianCut,
    WICDecodeMetadataCacheOnDemand, WICJpegYCrCbSubsampling444,
};
use windows::Win32::System::Com::StructuredStorage::{
    CreateStreamOnHGlobal, GetHGlobalFromStream, IPropertyBag2, PROPBAG2,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    STATFLAG_NONAME, STATSTG,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::Variant::{
    VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_R4, VT_UI1,
};

/// Maximum decoded RGBA8 buffer size, matching `image::Limits::default().max_alloc`.
pub const MAX_DECODE_BYTES: u64 = 512 * 1024 * 1024;

/// A decoded image in straight 8-bit RGBA order (`width * height * 4` bytes).
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Balances `CoInitializeEx` on the calling worker thread.
///
/// If the thread is already initialized as STA (for example after an `rfd`
/// file dialog on the same worker), `CoInitializeEx` returns
/// `RPC_E_CHANGED_MODE` without incrementing the init count; WIC supports both
/// apartment models so we proceed without calling `CoUninitialize`.
struct ComGuard {
    uninit: bool,
}

impl ComGuard {
    fn enter() -> Result<Self, String> {
        // SAFETY: Initializes COM for the calling thread; balanced in Drop
        // whenever CoInitializeEx succeeded (S_OK or S_FALSE).
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self { uninit: true })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self { uninit: false })
        } else {
            Err(format!("CoInitializeEx failed: {hr}"))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.uninit {
            // SAFETY: Matches the successful CoInitializeEx on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// Runs `f` with a freshly created `IWICImagingFactory`, ensuring every COM
/// object created inside `f` is released before `CoUninitialize`.
fn with_factory<T>(f: impl FnOnce(&IWICImagingFactory) -> Result<T, String>) -> Result<T, String> {
    let _com = ComGuard::enter()?;
    // SAFETY: COM is initialized for this thread; CLSID_WICImagingFactory is a
    // standard in-proc Windows COM class.
    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| format!("WIC factory creation failed: {e}"))?;
    f(&factory)
}

/// Decodes a baseline, progressive, greyscale or CMYK JPEG to straight RGBA8.
///
/// EXIF orientation is not applied, matching `image::load_from_memory`.
pub fn decode_jpeg(bytes: &[u8]) -> Result<DecodedImage, String> {
    decode_container(bytes, &GUID_ContainerFormatJpeg, false)
}

/// Decodes a BMP (1, 4, 8, 16, 24 or 32 bpp) to straight RGBA8.
pub fn decode_bmp(bytes: &[u8]) -> Result<DecodedImage, String> {
    decode_container(bytes, &GUID_ContainerFormatBmp, false)
}

/// Decodes an ICO to straight RGBA8, picking the highest `(bpp, area)` entry
/// to match `image::codecs::ico::IcoDecoder`.
pub fn decode_ico(bytes: &[u8]) -> Result<DecodedImage, String> {
    decode_container(bytes, &GUID_ContainerFormatIco, true)
}

fn decode_container(
    bytes: &[u8],
    container: &GUID,
    select_best_ico: bool,
) -> Result<DecodedImage, String> {
    if bytes.is_empty() {
        return Err("empty image input".into());
    }
    if bytes.len() > u32::MAX as usize {
        return Err("image input exceeds 4 GiB".into());
    }
    with_factory(|factory| unsafe {
        let stream = factory
            .CreateStream()
            .map_err(|e| format!("WIC CreateStream: {e}"))?;
        stream
            .InitializeFromMemory(bytes)
            .map_err(|e| format!("WIC InitializeFromMemory: {e}"))?;

        let decoder = factory
            .CreateDecoder(container, &GUID_VendorMicrosoftBuiltIn)
            .map_err(|e| format!("WIC CreateDecoder: {e}"))?;
        decoder
            .Initialize(&stream, WICDecodeMetadataCacheOnDemand)
            .map_err(|e| format!("WIC decoder Initialize: {e}"))?;

        let frame_count = decoder
            .GetFrameCount()
            .map_err(|e| format!("WIC GetFrameCount: {e}"))?;
        if frame_count == 0 {
            return Err("image contains no frames".into());
        }

        let frame_index = if select_best_ico && frame_count > 1 {
            pick_ico_frame(bytes, &decoder, frame_count)
        } else {
            0
        };

        let frame = decoder
            .GetFrame(frame_index)
            .map_err(|e| format!("WIC GetFrame: {e}"))?;

        let mut width = 0u32;
        let mut height = 0u32;
        frame
            .GetSize(&mut width, &mut height)
            .map_err(|e| format!("WIC GetSize: {e}"))?;
        let (stride, total) = checked_rgba_size(width, height)?;

        let converter = factory
            .CreateFormatConverter()
            .map_err(|e| format!("WIC CreateFormatConverter: {e}"))?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppRGBA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeMedianCut,
            )
            .map_err(|e| format!("WIC converter Initialize: {e}"))?;

        let mut rgba = vec![0u8; total];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut rgba)
            .map_err(|e| format!("WIC CopyPixels: {e}"))?;

        Ok(DecodedImage {
            width,
            height,
            rgba,
        })
    })
}

/// Validates dimensions against `MAX_DECODE_BYTES` and returns `(stride, total_bytes)`.
fn checked_rgba_size(width: u32, height: u32) -> Result<(u32, usize), String> {
    if width == 0 || height == 0 {
        return Err("image has zero dimension".into());
    }
    let stride = width
        .checked_mul(4)
        .ok_or_else(|| "image stride overflow".to_string())?;
    let total = u64::from(stride)
        .checked_mul(u64::from(height))
        .ok_or_else(|| "image size overflow".to_string())?;
    if total > MAX_DECODE_BYTES {
        return Err(format!(
            "image exceeds {MAX_DECODE_BYTES} byte decode limit"
        ));
    }
    let total =
        usize::try_from(total).map_err(|_| "image size exceeds address space".to_string())?;
    Ok((stride, total))
}

/// Picks the ICO frame index matching `image::codecs::ico::IcoDecoder`'s
/// `(bits_per_pixel, area)` rule, falling back to WIC's largest frame when the
/// ICO directory header does not match WIC's frame count.
unsafe fn pick_ico_frame(bytes: &[u8], decoder: &IWICBitmapDecoder, frame_count: u32) -> u32 {
    if let Some(index) = ico_best_entry_index(bytes, frame_count) {
        return index;
    }
    let mut best_index = 0u32;
    let mut best_area = 0u64;
    for i in 0..frame_count {
        if let Ok(frame) = decoder.GetFrame(i) {
            let (mut w, mut h) = (0u32, 0u32);
            if frame.GetSize(&mut w, &mut h).is_ok() {
                let area = u64::from(w) * u64::from(h);
                if area > best_area {
                    best_area = area;
                    best_index = i;
                }
            }
        }
    }
    best_index
}

/// Parses an ICO directory header (`ICONDIR` + `ICONDIRENTRY` table) to mirror
/// `image::codecs::ico::IcoDecoder::best_entry` (highest `(bpp, area)`).
fn ico_best_entry_index(bytes: &[u8], expected_count: u32) -> Option<u32> {
    if bytes.len() < 6 {
        return None;
    }
    let reserved = u16::from_le_bytes([bytes[0], bytes[1]]);
    let icon_type = u16::from_le_bytes([bytes[2], bytes[3]]);
    let count = u16::from_le_bytes([bytes[4], bytes[5]]);
    if reserved != 0 || (icon_type != 1 && icon_type != 2) || u32::from(count) != expected_count {
        return None;
    }
    let count = usize::from(count);
    let table_end = 6usize.checked_add(count.checked_mul(16)?)?;
    if bytes.len() < table_end || count == 0 {
        return None;
    }
    let score_at = |i: usize| -> (u16, u32) {
        let base = 6 + i * 16;
        let w = match bytes[base] {
            0 => 256u32,
            n => u32::from(n),
        };
        let h = match bytes[base + 1] {
            0 => 256u32,
            n => u32::from(n),
        };
        let bpp = u16::from_le_bytes([bytes[base + 6], bytes[base + 7]]);
        (bpp, w * h)
    };
    // Start from the last entry and scan 0..count-1 with strict `>`, matching
    // `image::codecs::ico::decoder::best_entry` (which calls `entries.pop()`).
    let mut best_index = count - 1;
    let mut best_score = score_at(best_index);
    for i in 0..count - 1 {
        let score = score_at(i);
        if score > best_score {
            best_index = i;
            best_score = score;
        }
    }
    u32::try_from(best_index).ok()
}

/// Encodes packed 24-bit BGR pixels (`width * height * 3` bytes) as JPEG with
/// quality `1..=100` and 4:4:4 chroma (matching `image::codecs::jpeg::JpegEncoder`).
pub fn encode_jpeg_bgr(
    bgr: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 || width > u32::from(u16::MAX) || height > u32::from(u16::MAX) {
        return Err(format!("invalid JPEG dimensions: {width}x{height}"));
    }
    let stride = width
        .checked_mul(3)
        .ok_or_else(|| "JPEG stride overflow".to_string())?;
    let expected = (stride as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "JPEG buffer size overflow".to_string())?;
    if bgr.len() != expected {
        return Err(format!(
            "JPEG buffer length mismatch: expected {expected}, got {}",
            bgr.len()
        ));
    }

    with_factory(|factory| unsafe {
        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true)
            .map_err(|e| format!("CreateStreamOnHGlobal: {e}"))?;
        let encoder = factory
            .CreateEncoder(&GUID_ContainerFormatJpeg, &GUID_VendorMicrosoftBuiltIn)
            .map_err(|e| format!("WIC CreateEncoder: {e}"))?;
        encoder
            .Initialize(&stream, WICBitmapEncoderNoCache)
            .map_err(|e| format!("WIC encoder Initialize: {e}"))?;

        let mut frame: Option<IWICBitmapFrameEncode> = None;
        let mut bag: Option<IPropertyBag2> = None;
        encoder
            .CreateNewFrame(&mut frame, &mut bag)
            .map_err(|e| format!("WIC CreateNewFrame: {e}"))?;
        let frame = frame.ok_or_else(|| "WIC CreateNewFrame returned null".to_string())?;

        if let Some(bag) = bag.as_ref() {
            set_jpeg_options(bag, quality)?;
        }

        frame
            .Initialize(bag.as_ref())
            .map_err(|e| format!("WIC frame Initialize: {e}"))?;
        frame
            .SetSize(width, height)
            .map_err(|e| format!("WIC frame SetSize: {e}"))?;

        // WIC's JPEG encoder natively accepts 24bppBGR (not 24bppRGB).
        let mut pixel_format = GUID_WICPixelFormat24bppBGR;
        frame
            .SetPixelFormat(&mut pixel_format)
            .map_err(|e| format!("WIC frame SetPixelFormat: {e}"))?;
        if pixel_format != GUID_WICPixelFormat24bppBGR {
            return Err("WIC JPEG encoder rejected 24bppBGR pixel format".into());
        }

        frame
            .WritePixels(height, stride, bgr)
            .map_err(|e| format!("WIC frame WritePixels: {e}"))?;
        frame
            .Commit()
            .map_err(|e| format!("WIC frame Commit: {e}"))?;
        encoder
            .Commit()
            .map_err(|e| format!("WIC encoder Commit: {e}"))?;

        let mut stat = STATSTG::default();
        stream
            .Stat(&mut stat, STATFLAG_NONAME)
            .map_err(|e| format!("IStream Stat: {e}"))?;
        let len = usize::try_from(stat.cbSize)
            .map_err(|_| "encoded JPEG exceeds address space".to_string())?;
        if len == 0 {
            return Err("WIC JPEG encoder produced empty output".into());
        }

        let hglobal =
            GetHGlobalFromStream(&stream).map_err(|e| format!("GetHGlobalFromStream: {e}"))?;
        let ptr = GlobalLock(hglobal);
        if ptr.is_null() {
            return Err("GlobalLock failed on encoded JPEG stream".into());
        }
        let out = std::slice::from_raw_parts(ptr.cast::<u8>(), len).to_vec();
        let _ = GlobalUnlock(hglobal);
        Ok(out)
    })
}

/// Configures WIC JPEG quality (`0.01..=1.0`) and 4:4:4 chroma subsampling.
unsafe fn set_jpeg_options(bag: &IPropertyBag2, quality: u8) -> Result<(), String> {
    const QUALITY_NAME: &[u16] = &[
        b'I' as u16,
        b'm' as u16,
        b'a' as u16,
        b'g' as u16,
        b'e' as u16,
        b'Q' as u16,
        b'u' as u16,
        b'a' as u16,
        b'l' as u16,
        b'i' as u16,
        b't' as u16,
        b'y' as u16,
        0,
    ];
    const SUBSAMPLING_NAME: &[u16] = &[
        b'J' as u16,
        b'p' as u16,
        b'e' as u16,
        b'g' as u16,
        b'Y' as u16,
        b'C' as u16,
        b'r' as u16,
        b'C' as u16,
        b'b' as u16,
        b'S' as u16,
        b'u' as u16,
        b'b' as u16,
        b's' as u16,
        b'a' as u16,
        b'm' as u16,
        b'p' as u16,
        b'l' as u16,
        b'i' as u16,
        b'n' as u16,
        b'g' as u16,
        0,
    ];

    let props = [
        PROPBAG2 {
            pstrName: PWSTR(QUALITY_NAME.as_ptr().cast_mut()),
            ..Default::default()
        },
        PROPBAG2 {
            pstrName: PWSTR(SUBSAMPLING_NAME.as_ptr().cast_mut()),
            ..Default::default()
        },
    ];
    let quality_f32 = f32::from(quality.clamp(1, 100)) / 100.0;
    let subsampling_u8 = WICJpegYCrCbSubsampling444.0 as u8;
    let values = [variant_f32(quality_f32), variant_u8(subsampling_u8)];

    bag.Write(props.len() as u32, props.as_ptr(), values.as_ptr())
        .map_err(|e| format!("WIC IPropertyBag2 Write: {e}"))
}

fn variant_f32(value: f32) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_R4,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 { fltVal: value },
            }),
        },
    }
}

fn variant_u8(value: u8) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_UI1,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 { bVal: value },
            }),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn max_channel_diff(a: &[u8], b: &[u8]) -> u8 {
        assert_eq!(a.len(), b.len());
        a.iter()
            .zip(b)
            .map(|(x, y)| x.abs_diff(*y))
            .max()
            .unwrap_or(0)
    }

    fn mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
        assert_eq!(a.len(), b.len());
        let sum: u64 = a
            .iter()
            .zip(b)
            .map(|(x, y)| u64::from(x.abs_diff(*y)))
            .sum();
        sum as f64 / a.len() as f64
    }

    fn sample_rgb(w: u32, h: u32) -> Vec<u8> {
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                let r = ((x * 255) / w.max(1)) as u8;
                let g = ((y * 255) / h.max(1)) as u8;
                let b = (((x + y) * 127) / (w + h).max(1)) as u8;
                rgb.extend_from_slice(&[r, g, b]);
            }
        }
        rgb
    }

    fn rgb_to_bgr(rgb: &[u8]) -> Vec<u8> {
        let mut bgr = Vec::with_capacity(rgb.len());
        for px in rgb.as_chunks::<3>().0 {
            bgr.extend_from_slice(&[px[2], px[1], px[0]]);
        }
        bgr
    }

    fn encode_image_jpeg(rgb: &[u8], w: u32, h: u32, quality: u8) -> Vec<u8> {
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
            .encode(rgb, w, h, image::ExtendedColorType::Rgb8)
            .unwrap();
        out
    }

    #[test]
    fn baseline_jpeg_decode_matches_image() {
        let (w, h) = (64, 48);
        let jpeg = encode_image_jpeg(&sample_rgb(w, h), w, h, 85);
        let expected = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)
            .unwrap()
            .into_rgba8();
        let got = decode_jpeg(&jpeg).unwrap();
        assert_eq!((got.width, got.height), expected.dimensions());
        let max_diff = max_channel_diff(&got.rgba, expected.as_raw());
        assert!(max_diff <= 2, "baseline JPEG max diff {max_diff} > 2");
    }

    #[test]
    fn greyscale_jpeg_decode_matches_image() {
        let (w, h) = (32, 24);
        let gray: Vec<u8> = (0..w * h).map(|i| ((i * 7) % 256) as u8).collect();
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
            .encode(&gray, w, h, image::ExtendedColorType::L8)
            .unwrap();
        let expected = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)
            .unwrap()
            .into_rgba8();
        let got = decode_jpeg(&jpeg).unwrap();
        assert_eq!((got.width, got.height), expected.dimensions());
        let max_diff = max_channel_diff(&got.rgba, expected.as_raw());
        assert!(max_diff <= 2, "greyscale JPEG max diff {max_diff} > 2");
    }

    /// Minimal valid 8x8 progressive JPEG (SOF2, DC-only scan) to verify WIC
    /// decodes progressive JPEGs identically to `image` (zune-jpeg).
    fn make_progressive_jpeg() -> Vec<u8> {
        let mut v = Vec::new();
        // SOI
        v.extend_from_slice(&[0xff, 0xd8]);
        // DQT (table 0, all 1s)
        v.extend_from_slice(&[0xff, 0xdb, 0x00, 0x43, 0x00]);
        v.extend_from_slice(&[1u8; 64]);
        // SOF2 (progressive, 8-bit, 8x8, 1 component Y)
        v.extend_from_slice(&[
            0xff, 0xc2, 0x00, 0x0b, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
        ]);
        // DHT (DC table 0: code 0 -> symbol 0, code 10 -> symbol 1)
        v.extend_from_slice(&[
            0xff, 0xc4, 0x00, 0x15, 0x00, // class 0, id 0
            1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, // lengths
            0x00, 0x01, // symbols
        ]);
        // DHT (AC table 0: code 0 -> EOB 0x00)
        v.extend_from_slice(&[
            0xff, 0xc4, 0x00, 0x14, 0x10, // class 1, id 0
            1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,    // lengths
            0x00, // EOB
        ]);
        // SOS 1: DC scan (Ss=0, Se=0, Ah=0, Al=0), DC diff = 0 -> bit `0`, padded with 1s -> 0x7f
        v.extend_from_slice(&[0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00]);
        v.push(0x7f);
        // SOS 2: AC scan (Ss=1, Se=63, Ah=0, Al=0), EOB -> bit `0`, padded with 1s -> 0x7f
        v.extend_from_slice(&[0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x01, 0x3f, 0x00]);
        v.push(0x7f);
        // EOI
        v.extend_from_slice(&[0xff, 0xd9]);
        v
    }

    #[test]
    fn progressive_jpeg_decode_matches_image() {
        let jpeg = make_progressive_jpeg();
        let expected = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)
            .unwrap()
            .into_rgba8();
        let got = decode_jpeg(&jpeg).unwrap();
        assert_eq!((got.width, got.height), expected.dimensions());
        let max_diff = max_channel_diff(&got.rgba, expected.as_raw());
        assert!(max_diff <= 2, "progressive JPEG max diff {max_diff} > 2");
    }

    /// Minimal 8x8 Adobe CMYK JPEG (4 components + APP14 transform=0).
    fn make_cmyk_jpeg(red: bool) -> Vec<u8> {
        let mut v = Vec::new();
        // SOI
        v.extend_from_slice(&[0xff, 0xd8]);
        // APP14 Adobe marker (transform = 0: CMYK)
        v.extend_from_slice(&[
            0xff, 0xee, 0x00, 0x0e, b'A', b'd', b'o', b'b', b'e', 0x00, 0x64, 0x00, 0x00, 0x00,
            0x00, 0x00,
        ]);
        // DQT (table 0): DC step 100 for red (+/-8 -> +/-100 around 128), 1 for mid-grey.
        v.extend_from_slice(&[0xff, 0xdb, 0x00, 0x43, 0x00]);
        v.push(if red { 100 } else { 1 });
        v.extend_from_slice(&[1u8; 63]);
        // SOF0 (baseline, 8-bit, 8x8, 4 components C, M, Y, K)
        v.extend_from_slice(&[
            0xff, 0xc0, 0x00, 0x14, 0x08, 0x00, 0x08, 0x00, 0x08, 0x04, //
            1, 0x11, 0, // C
            2, 0x11, 0, // M
            3, 0x11, 0, // Y
            4, 0x11, 0, // K
        ]);
        // DHT DC table 0: `0` -> category 4 (red) or category 0 (mid-grey)
        let dc_cat = if red { 0x04 } else { 0x00 };
        v.extend_from_slice(&[
            0xff, 0xc4, 0x00, 0x14, 0x00, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, dc_cat,
        ]);
        // DHT AC table 0: `0` -> EOB
        v.extend_from_slice(&[
            0xff, 0xc4, 0x00, 0x14, 0x10, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
        ]);
        // SOS: 4 components, all using DC 0 / AC 0.
        v.extend_from_slice(&[
            0xff, 0xda, 0x00, 0x0e, 0x04, //
            1, 0x00, 2, 0x00, 3, 0x00, 4, 0x00, //
            0x00, 0x3f, 0x00,
        ]);
        if red {
            // 4 blocks of (huff `0`, 4-bit diff, EOB `0`) for C=+8 (228), M=-8 (28),
            // Y=-8 (28), K=+8 (228): `010000 001110 001110 010000` -> red in Adobe CMYK.
            v.extend_from_slice(&[0x40, 0xe3, 0x90]);
        } else {
            // 4 blocks * (1 bit DC=0 + 1 bit AC=EOB) = 8 zero bits -> mid-grey (128).
            v.push(0x00);
        }
        // EOI
        v.extend_from_slice(&[0xff, 0xd9]);
        v
    }

    #[test]
    fn cmyk_jpeg_decodes_cleanly() {
        // Mid-grey Adobe CMYK (128, 128, 128, 128): WIC uses its built-in
        // CMYK-to-sRGB transform whereas `zune-jpeg` uses naive `C * K / 255`,
        // so both decode cleanly to a uniform dark neutral grey with alpha 255.
        let grey = make_cmyk_jpeg(false);
        let expected_grey = image::load_from_memory_with_format(&grey, image::ImageFormat::Jpeg)
            .unwrap()
            .into_rgba8();
        let got_grey = decode_jpeg(&grey).unwrap();
        assert_eq!(
            (got_grey.width, got_grey.height),
            expected_grey.dimensions()
        );
        for px in got_grey.rgba.as_chunks::<4>().0 {
            assert_eq!(px[3], 255);
            assert!(
                px[0].abs_diff(px[1]) <= 4 && px[1].abs_diff(px[2]) <= 4,
                "expected neutral grey, got {px:?}"
            );
        }
        let max_diff = max_channel_diff(&got_grey.rgba, expected_grey.as_raw());
        assert!(max_diff <= 32, "CMYK grey max diff {max_diff} > 32");

        // Red Adobe CMYK (228, 28, 28, 228): verifies Adobe CMYK polarity is
        // not inverted (red stays red, not cyan).
        let red = make_cmyk_jpeg(true);
        let expected_red = image::load_from_memory_with_format(&red, image::ImageFormat::Jpeg)
            .unwrap()
            .into_rgba8();
        let got_red = decode_jpeg(&red).unwrap();
        assert_eq!((got_red.width, got_red.height), expected_red.dimensions());
        let [er, eg, eb, ea] = expected_red.get_pixel(0, 0).0;
        assert!(er > 150 && eg < 60 && eb < 60 && ea == 255);
        for px in got_red.rgba.as_chunks::<4>().0 {
            assert!(
                px[0] > 150 && px[1] < 80 && px[2] < 80 && px[3] == 255,
                "expected red from Adobe CMYK, got {px:?}"
            );
        }
    }

    /// Inserts an APP1 EXIF Orientation = 6 (Rotate 90 CW) segment right after SOI.
    fn with_exif_orientation_6(jpeg: &[u8]) -> Vec<u8> {
        assert_eq!(&jpeg[..2], &[0xff, 0xd8]);
        // Minimal little-endian TIFF with 1 IFD entry: tag 0x0112 (Orientation), SHORT (3), count 1, value 6.
        let exif: &[u8] = &[
            0xff, 0xe1, 0x00, 0x22, // APP1, length 34
            b'E', b'x', b'i', b'f', 0x00, 0x00, // Exif header
            b'I', b'I', 0x2a, 0x00, 0x08, 0x00, 0x00,
            0x00, // TIFF LE header, IFD0 at offset 8
            0x01, 0x00, // 1 entry
            0x12, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00,
            0x00, // Orientation = 6
            0x00, 0x00, 0x00, 0x00, // next IFD = 0
        ];
        let mut out = Vec::with_capacity(jpeg.len() + exif.len());
        out.extend_from_slice(&jpeg[..2]);
        out.extend_from_slice(exif);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    #[test]
    fn exif_orientation_matches_image() {
        // Non-square (24x12) so applying orientation 6 would swap dimensions to 12x24.
        let jpeg = with_exif_orientation_6(&encode_image_jpeg(&sample_rgb(24, 12), 24, 12, 90));
        let expected = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)
            .unwrap()
            .into_rgba8();
        let got = decode_jpeg(&jpeg).unwrap();
        assert_eq!((got.width, got.height), expected.dimensions());
        assert_eq!((got.width, got.height), (24, 12));
        assert!(max_channel_diff(&got.rgba, expected.as_raw()) <= 2);
    }

    /// Builds a 16-bit BMP (either RGB555 with BI_RGB or RGB565 with BI_BITFIELDS).
    fn make_16bit_bmp(w: u32, h: u32, rgb565: bool) -> Vec<u8> {
        let row_bytes = (w as usize * 2).div_ceil(4) * 4;
        let pixel_bytes = row_bytes * h as usize;
        let masks_size = if rgb565 { 12usize } else { 0usize };
        let header_size = 40u32;
        let offset = 14 + header_size as usize + masks_size;
        let file_size = (offset + pixel_bytes) as u32;
        let mut out = Vec::with_capacity(file_size as usize);
        // BITMAPFILEHEADER
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&file_size.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        // BITMAPINFOHEADER
        out.extend_from_slice(&header_size.to_le_bytes());
        out.extend_from_slice(&(w as i32).to_le_bytes());
        out.extend_from_slice(&(-(h as i32)).to_le_bytes()); // top-down
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&16u16.to_le_bytes()); // bpp
        out.extend_from_slice(&(if rgb565 { 3u32 } else { 0u32 }).to_le_bytes());
        out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
        out.extend_from_slice(&[0u8; 16]);
        if rgb565 {
            out.extend_from_slice(&0xf800u32.to_le_bytes());
            out.extend_from_slice(&0x07e0u32.to_le_bytes());
            out.extend_from_slice(&0x001fu32.to_le_bytes());
        }
        for y in 0..h {
            let start = out.len();
            for x in 0..w {
                let pixel: u16 = if rgb565 {
                    let r = ((x * 31) / w.max(1)) as u16;
                    let g = ((y * 63) / h.max(1)) as u16;
                    let b = 15u16;
                    (r << 11) | (g << 5) | b
                } else {
                    let r = ((x * 31) / w.max(1)) as u16;
                    let g = ((y * 31) / h.max(1)) as u16;
                    let b = 15u16;
                    (r << 10) | (g << 5) | b
                };
                out.extend_from_slice(&pixel.to_le_bytes());
            }
            out.resize(start + row_bytes, 0);
        }
        out
    }

    #[test]
    fn bmp_16bit_and_32bit_match_image() {
        for (name, bmp) in [
            ("16bit-rgb555", make_16bit_bmp(16, 12, false)),
            ("16bit-rgb565", make_16bit_bmp(16, 12, true)),
        ] {
            let expected = image::load_from_memory_with_format(&bmp, image::ImageFormat::Bmp)
                .unwrap()
                .into_rgba8();
            let got = decode_bmp(&bmp).unwrap();
            assert_eq!((got.width, got.height), expected.dimensions(), "{name}");
            let max_diff = max_channel_diff(&got.rgba, expected.as_raw());
            assert!(max_diff <= 1, "{name}: max diff {max_diff} > 1");
        }

        // 32-bit RGBA BMP encoded by `image` (BITMAPV4HEADER with alpha mask).
        let rgba_src = image::RgbaImage::from_fn(12, 10, |x, y| {
            image::Rgba([
                (x * 20) as u8,
                (y * 25) as u8,
                180,
                if x < 6 { 128 } else { 255 },
            ])
        });
        let mut bmp32 = Vec::new();
        rgba_src
            .write_to(&mut Cursor::new(&mut bmp32), image::ImageFormat::Bmp)
            .unwrap();
        let expected = image::load_from_memory_with_format(&bmp32, image::ImageFormat::Bmp)
            .unwrap()
            .into_rgba8();
        let got = decode_bmp(&bmp32).unwrap();
        assert_eq!((got.width, got.height), expected.dimensions());
        assert_eq!(got.rgba, expected.as_raw().as_slice());
    }

    /// Builds a multi-entry ICO containing PNG-compressed frames with explicit
    /// `(width, height, bpp, color)` entries.
    fn make_multi_ico(entries: &[(u32, u32, u16, [u8; 4])]) -> Vec<u8> {
        let mut payloads = Vec::with_capacity(entries.len());
        for &(w, h, _, color) in entries {
            let img = image::RgbaImage::from_pixel(w, h, image::Rgba(color));
            let mut png = Vec::new();
            img.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
                .unwrap();
            payloads.push(png);
        }
        let mut out = Vec::new();
        // ICONDIR: reserved=0, type=1, count
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        let mut offset = 6 + entries.len() * 16;
        for (&(w, h, bpp, _), payload) in entries.iter().zip(&payloads) {
            out.push(if w >= 256 { 0 } else { w as u8 });
            out.push(if h >= 256 { 0 } else { h as u8 });
            out.push(0); // color_count
            out.push(0); // reserved
            out.extend_from_slice(&1u16.to_le_bytes()); // planes
            out.extend_from_slice(&bpp.to_le_bytes());
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&(offset as u32).to_le_bytes());
            offset += payload.len();
        }
        for payload in payloads {
            out.extend_from_slice(&payload);
        }
        out
    }

    #[test]
    fn ico_multi_size_matches_image_selection_and_pixels() {
        // 64x64 at 8 bpp must lose to 48x48 at 32 bpp, which beats 16x16 and 32x32 at 32 bpp.
        let ico = make_multi_ico(&[
            (16, 16, 32, [255, 0, 0, 255]),
            (64, 64, 8, [0, 255, 0, 255]),
            (48, 48, 32, [10, 120, 230, 200]),
            (32, 32, 32, [255, 255, 0, 255]),
        ]);
        let expected = image::load_from_memory_with_format(&ico, image::ImageFormat::Ico)
            .unwrap()
            .into_rgba8();
        let got = decode_ico(&ico).unwrap();
        assert_eq!((got.width, got.height), expected.dimensions());
        assert_eq!((got.width, got.height), (48, 48));
        assert_eq!(got.rgba, expected.as_raw().as_slice());
    }

    #[test]
    fn jpeg_encode_matches_image_quality_and_size() {
        let (w, h) = (256, 256);
        let rgb = sample_rgb(w, h);
        let bgr = rgb_to_bgr(&rgb);
        for quality in [82u8, 85u8] {
            let ref_jpeg = encode_image_jpeg(&rgb, w, h, quality);
            let wic_jpeg = encode_jpeg_bgr(&bgr, w, h, quality).unwrap();

            // Similar file size (within 2x of reference encoder).
            let ratio = wic_jpeg.len() as f64 / ref_jpeg.len() as f64;
            assert!(
                (0.5..=2.0).contains(&ratio),
                "q={quality}: wic={}B vs image={}B (ratio {ratio:.2})",
                wic_jpeg.len(),
                ref_jpeg.len()
            );

            // Decode WIC's JPEG with `image` to verify standard JFIF compatibility
            // and visual fidelity against the source RGB.
            let decoded = image::load_from_memory_with_format(&wic_jpeg, image::ImageFormat::Jpeg)
                .unwrap()
                .into_rgb8();
            assert_eq!(decoded.dimensions(), (w, h));
            let mad = mean_abs_diff(decoded.as_raw(), &rgb);
            assert!(mad < 3.0, "q={quality}: mean abs diff {mad:.2} >= 3.0");
        }
    }

    #[test]
    fn corrupt_truncated_and_oversized_inputs_return_error() {
        assert!(decode_jpeg(&[]).is_err());
        assert!(decode_bmp(&[]).is_err());
        assert!(decode_ico(&[]).is_err());
        assert!(decode_jpeg(b"not a jpeg").is_err());
        assert!(decode_bmp(b"not a bmp").is_err());
        assert!(decode_ico(b"not an ico").is_err());
        // Header-only truncated JPEG.
        assert!(decode_jpeg(&[0xff, 0xd8, 0xff, 0xe0]).is_err());
        // Mid-header truncated BMP.
        assert!(decode_bmp(&make_16bit_bmp(8, 8, false)[..20]).is_err());
        // Oversized decode dimension limit (20000 x 20000 * 4 = 1.6 GiB > 512 MiB).
        assert!(checked_rgba_size(20_000, 20_000).is_err());
        assert!(checked_rgba_size(0, 10).is_err());
        // Invalid encode dimensions / length.
        assert!(encode_jpeg_bgr(&[], 0, 10, 85).is_err());
        assert!(encode_jpeg_bgr(&[0; 3], 70_000, 1, 85).is_err());
        assert!(encode_jpeg_bgr(&[0; 2], 1, 1, 85).is_err());
    }

    #[test]
    fn works_on_sta_initialized_thread_without_breaking_com() {
        use windows::Win32::System::Com::COINIT_APARTMENTTHREADED;
        let handle = std::thread::spawn(|| {
            // Simulate a worker thread already put in STA by an rfd file dialog.
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            assert!(hr.is_ok(), "STA CoInitializeEx failed: {hr}");
            let jpeg = encode_image_jpeg(&sample_rgb(16, 16), 16, 16, 85);
            let decoded = decode_jpeg(&jpeg).unwrap();
            assert_eq!((decoded.width, decoded.height), (16, 16));
            // Thread must still be in STA, not uninitialized by our ComGuard.
            let hr2 = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            assert_eq!(hr2, RPC_E_CHANGED_MODE);
            unsafe { CoUninitialize() };
        });
        handle.join().unwrap();
    }
}
