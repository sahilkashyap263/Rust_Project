//! Native media picker and still-image decoding through Windows Imaging Component (WIC).
//! MP4 decoding is handled separately by video.rs through Windows Media Foundation.

use std::mem::size_of;

use windows::core::{Error, Result, PCWSTR, PWSTR};
use windows::Win32::Foundation::{GENERIC_READ, HWND};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OPENFILENAMEW};

const MAX_IMAGE_EDGE: u32 = 720;

pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    /// Top-down, 32-bit premultiplied BGRA pixels. This matches the composition swap chain.
    pub pixels: Vec<u8>,
}

/// Opens the native Windows file picker. Returns a null-terminated UTF-16 path.
pub fn choose_image(owner: HWND) -> Option<Vec<u16>> {
    let filter: Vec<u16> = "Supported media\0*.png;*.jpg;*.jpeg;*.bmp;*.gif;*.tif;*.tiff;*.mp4\0Video files\0*.mp4\0Image files\0*.png;*.jpg;*.jpeg;*.bmp;*.gif;*.tif;*.tiff\0All files\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title: Vec<u16> = "Choose media for AnimaLite\0".encode_utf16().collect();
    let mut file_buffer = vec![0u16; 32_768];

    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(file_buffer.as_mut_ptr()),
        nMaxFile: file_buffer.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        ..Default::default()
    };

    let accepted = unsafe { GetOpenFileNameW(&mut dialog).as_bool() };
    if !accepted {
        return None;
    }

    let end = file_buffer
        .iter()
        .position(|value| *value == 0)
        .unwrap_or(file_buffer.len());
    file_buffer.truncate(end);
    file_buffer.push(0);
    Some(file_buffer)
}

/// Decodes the first frame of an image via Windows Imaging Component.
/// GIF files currently load their first frame; frame animation is a later milestone.
pub fn decode_first_frame(path: &[u16]) -> Result<DecodedImage> {
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;

        let decoder = factory.CreateDecoderFromFilename(
            PCWSTR(path.as_ptr()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )?;
        let frame = decoder.GetFrame(0)?;

        let mut source_width = 0u32;
        let mut source_height = 0u32;
        frame.GetSize(&mut source_width, &mut source_height)?;
        if source_width == 0 || source_height == 0 {
            return Err(Error::from_thread());
        }

        // Keep imported textures and overlay windows bounded in size.
        let longest_edge = source_width.max(source_height);
        let scale = (MAX_IMAGE_EDGE as f64 / longest_edge as f64).min(1.0);
        let width = ((source_width as f64 * scale).round() as u32).max(1);
        let height = ((source_height as f64 * scale).round() as u32).max(1);

        let converter = factory.CreateFormatConverter()?;
        if width != source_width || height != source_height {
            let scaler = factory.CreateBitmapScaler()?;
            scaler.Initialize(&frame, width, height, WICBitmapInterpolationModeFant)?;
            converter.Initialize(
                &scaler,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
        } else {
            converter.Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
        }

        let stride = width.checked_mul(4).ok_or_else(Error::from_thread)?;
        let byte_count = (stride as usize)
            .checked_mul(height as usize)
            .ok_or_else(Error::from_thread)?;
        let mut pixels = vec![0u8; byte_count];
        converter.CopyPixels(std::ptr::null(), stride, &mut pixels)?;

        Ok(DecodedImage {
            width,
            height,
            pixels,
        })
    }
}
