//! JPEG through the Windows Imaging Component (WIC).
//!
//! Uses only COM (`CoCreateInstance` on `CLSID_WICImagingFactory`) and `ole32`
//! (`CreateStreamOnHGlobal`), so `windowscodecs.dll` is never statically
//! imported and stays unloaded at launch. Callers run on worker threads; COM is
//! initialized and balanced per call.
//!
//! The JPEG codec ships in `windowscodecs.dll` on every desktop edition,
//! Windows N and LTSC included:
//! <https://learn.microsoft.com/en-us/windows/win32/wic/native-wic-codecs>

use std::mem::ManuallyDrop;

use windows::core::{w, PWSTR};
use windows::Win32::Foundation::{HGLOBAL, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_VendorMicrosoftBuiltIn,
    GUID_WICPixelFormat24bppBGR, IWICBitmapFrameEncode, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapEncoderNoCache, WICBitmapPaletteTypeCustom,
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

/// Largest decoded image, `image::Limits::default().max_alloc`.
pub const MAX_DECODE_BYTES: u64 = 512 * 1024 * 1024;

/// Packed 8-bit RGB, `width * height * 3` bytes.
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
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

/// Decodes a baseline, progressive, greyscale or CMYK JPEG.
///
/// As `image` does: the EXIF orientation is not applied, and a file cut in its
/// pixel data gives the rows it holds, the rest grey.
pub fn decode_jpeg(bytes: &[u8]) -> Result<DecodedImage, String> {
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
            .CreateDecoder(&GUID_ContainerFormatJpeg, &GUID_VendorMicrosoftBuiltIn)
            .map_err(|e| format!("WIC CreateDecoder: {e}"))?;
        decoder
            .Initialize(&stream, WICDecodeMetadataCacheOnDemand)
            .map_err(|e| format!("WIC decoder Initialize: {e}"))?;
        let frame = decoder
            .GetFrame(0)
            .map_err(|e| format!("WIC GetFrame: {e}"))?;

        let (mut width, mut height) = (0u32, 0u32);
        frame
            .GetSize(&mut width, &mut height)
            .map_err(|e| format!("WIC GetSize: {e}"))?;
        let (stride, total) = checked_rgb_size(width, height)?;

        let converter = factory
            .CreateFormatConverter()
            .map_err(|e| format!("WIC CreateFormatConverter: {e}"))?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat24bppBGR,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| format!("WIC converter Initialize: {e}"))?;

        let mut rgb = vec![0u8; total];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut rgb)
            .map_err(|e| format!("WIC CopyPixels: {e}"))?;
        for px in rgb.as_chunks_mut::<3>().0 {
            px.swap(0, 2);
        }
        Ok(DecodedImage { width, height, rgb })
    })
}

/// `(stride, total bytes)` of an RGB image within `MAX_DECODE_BYTES`.
fn checked_rgb_size(width: u32, height: u32) -> Result<(u32, usize), String> {
    if width == 0 || height == 0 {
        return Err("image has zero dimension".into());
    }
    let stride = width.checked_mul(3).ok_or("image stride overflow")?;
    let total = u64::from(stride) * u64::from(height);
    if total > MAX_DECODE_BYTES {
        return Err(format!("image exceeds {MAX_DECODE_BYTES} bytes decoded"));
    }
    Ok((stride, total as usize))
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
    let props = [
        PROPBAG2 {
            pstrName: PWSTR(w!("ImageQuality").as_ptr().cast_mut()),
            ..Default::default()
        },
        PROPBAG2 {
            pstrName: PWSTR(w!("JpegYCrCbSubsampling").as_ptr().cast_mut()),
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
            .into_rgb8();
        let got = decode_jpeg(&jpeg).unwrap();
        assert_eq!((got.width, got.height), expected.dimensions());
        let max_diff = max_channel_diff(&got.rgb, expected.as_raw());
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
            .into_rgb8();
        let got = decode_jpeg(&jpeg).unwrap();
        assert_eq!((got.width, got.height), expected.dimensions());
        let max_diff = max_channel_diff(&got.rgb, expected.as_raw());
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
            .into_rgb8();
        let got = decode_jpeg(&jpeg).unwrap();
        assert_eq!((got.width, got.height), expected.dimensions());
        let max_diff = max_channel_diff(&got.rgb, expected.as_raw());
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
        // Equal-ink Adobe CMYK (128, 128, 128, 128): WIC uses its built-in
        // CMYK-to-sRGB transform (warm dark grey, around [88, 77, 70]) whereas
        // `zune-jpeg` uses naive `C * K / 255` ([64, 64, 64]).
        let grey = make_cmyk_jpeg(false);
        let expected_grey = image::load_from_memory_with_format(&grey, image::ImageFormat::Jpeg)
            .unwrap()
            .into_rgb8();
        let got_grey = decode_jpeg(&grey).unwrap();
        assert_eq!(
            (got_grey.width, got_grey.height),
            expected_grey.dimensions()
        );
        let first = &got_grey.rgb[..3];
        for px in got_grey.rgb.as_chunks::<3>().0 {
            assert_eq!(px, first);
        }
        let max_diff = max_channel_diff(&got_grey.rgb, expected_grey.as_raw());
        assert!(max_diff <= 32, "CMYK grey max diff {max_diff} > 32");

        // Red Adobe CMYK (228, 28, 28, 228): verifies Adobe CMYK polarity is
        // not inverted (red stays red, not cyan).
        let red = make_cmyk_jpeg(true);
        let expected_red = image::load_from_memory_with_format(&red, image::ImageFormat::Jpeg)
            .unwrap()
            .into_rgb8();
        let got_red = decode_jpeg(&red).unwrap();
        assert_eq!((got_red.width, got_red.height), expected_red.dimensions());
        let [er, eg, eb] = expected_red.get_pixel(0, 0).0;
        assert!(er > 150 && eg < 60 && eb < 60);
        for px in got_red.rgb.as_chunks::<3>().0 {
            assert!(
                px[0] > 150 && px[1] < 80 && px[2] < 80,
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
            .into_rgb8();
        let got = decode_jpeg(&jpeg).unwrap();
        assert_eq!((got.width, got.height), expected.dimensions());
        assert_eq!((got.width, got.height), (24, 12));
        assert!(max_channel_diff(&got.rgb, expected.as_raw()) <= 2);
    }

    /// A cut download still shows the rows it holds.
    #[test]
    fn a_cut_jpeg_keeps_the_rows_it_holds() {
        let (w, h) = (256, 256);
        let whole = encode_image_jpeg(&sample_rgb(w, h), w, h, 85);
        for percent in [40, 70, 95] {
            let cut = &whole[..whole.len() * percent / 100];
            let expected = image::load_from_memory_with_format(cut, image::ImageFormat::Jpeg)
                .unwrap()
                .into_rgb8();
            let got = decode_jpeg(cut).unwrap();
            assert_eq!((got.width, got.height), expected.dimensions());
            let row = (w * 3) as usize;
            let same = got
                .rgb
                .chunks_exact(row)
                .zip(expected.as_raw().chunks_exact(row))
                .take_while(|(a, b)| max_channel_diff(a, b) <= 2)
                .count();
            println!("cut at {percent} %: {same} rows of {h} as image reads them");
            assert!(same * 100 >= (h as usize) * (percent - 15), "{same} rows");
        }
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
        assert!(decode_jpeg(b"not a jpeg").is_err());
        // Header-only truncated JPEG.
        assert!(decode_jpeg(&[0xff, 0xd8, 0xff, 0xe0]).is_err());
        // Oversized decode dimension limit (20000 x 20000 * 3 = 1.2 GB > 512 MiB).
        assert!(checked_rgb_size(20_000, 20_000).is_err());
        assert!(checked_rgb_size(0, 10).is_err());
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
