//! MP4 playback in Media Foundation frame-server mode.
//!
//! The Media Engine still owns decoding, audio, mute, looping, and A/V timing.
//! AnimaLite pulls decoded frames into a reusable WIC bitmap so it can apply
//! the existing lightweight background-removal algorithm before D3D11 presents
//! each frame.

use windows::core::{Interface, Result, BSTR};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICBitmap, IWICImagingFactory,
    WICBitmapCacheOnDemand,
};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MFMediaEngineClassFactory, IMFAttributes, IMFMediaEngine, IMFMediaEngineClassFactory,
    IMFMediaEngineNotify, IMFMediaEngineNotify_Impl, MFCreateAttributes, MFShutdown, MFStartup,
    MFSTARTUP_FULL, MF_MEDIA_ENGINE_CALLBACK, MF_MEDIA_ENGINE_EVENT_ERROR,
    MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA, MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, MF_VERSION,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::UrlCreateFromPathW;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows_core::implement;

use crate::WM_VIDEO_ENGINE_EVENT;

const MAX_VIDEO_EDGE: u32 = 720;

pub const EVENT_LOADED_METADATA: u32 = MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0 as u32;
pub const EVENT_ERROR: u32 = MF_MEDIA_ENGINE_EVENT_ERROR.0 as u32;

#[derive(Clone, Copy, Debug)]
pub struct VideoSnapshot {
    pub current_time: f64,
    pub duration: f64,
    pub paused: bool,
    pub looping: bool,
    pub muted: bool,
}

struct MediaFoundationSession;

impl MediaFoundationSession {
    fn start() -> Result<Self> {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        }
        Ok(Self)
    }
}

impl Drop for MediaFoundationSession {
    fn drop(&mut self) {
        // The Media Engine is shut down by VideoPlayer::drop before this guard.
        unsafe {
            let _ = MFShutdown();
        }
    }
}

/// The callback may be invoked away from the UI thread. It only posts a message;
/// all Media Engine, WIC, and D3D11 work remains on AnimaLite's UI thread.
#[implement(IMFMediaEngineNotify)]
struct EngineNotify {
    hwnd: HWND,
}

impl IMFMediaEngineNotify_Impl for EngineNotify_Impl {
    fn EventNotify(&self, event: u32, _param1: usize, param2: u32) -> Result<()> {
        unsafe {
            let _ = PostMessageW(
                Some(self.hwnd),
                WM_VIDEO_ENGINE_EVENT,
                WPARAM(event as usize),
                LPARAM(param2 as isize),
            );
        }
        Ok(())
    }
}

/// One native Media Engine instance plus reusable frame-transfer storage.
pub struct VideoPlayer {
    engine: IMFMediaEngine,
    _notify: IMFMediaEngineNotify,
    _mf_session: MediaFoundationSession,
    wic_factory: IWICImagingFactory,
    frame_bitmap: Option<IWICBitmap>,
    frame_width: u32,
    frame_height: u32,
    frame_pixels: Vec<u8>,
    last_frame_pts: Option<i64>,
}

impl VideoPlayer {
    /// Opens a local MP4 in Media Foundation's default frame-server mode.
    ///
    /// Do not pass MF_MEDIA_ENGINE_PLAYBACK_VISUAL or PLAYBACK_HWND in this
    /// mode. The required output format is set instead; AnimaLite displays the
    /// transferred frames through its existing D3D11 swap chain.
    /// COM must already be initialized on the calling thread.
    pub fn open(path: &[u16], hwnd: HWND) -> Result<Self> {
        let mf_session = MediaFoundationSession::start()?;
        let notify: IMFMediaEngineNotify = EngineNotify { hwnd }.into();

        unsafe {
            let mut attributes: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attributes, 2)?;
            let attributes = attributes.ok_or_else(windows::core::Error::from_thread)?;

            attributes.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;

            // Frame-server mode requires a DXGI output format. No playback visual
            // is supplied, because that would switch the Media Engine to render mode.
            attributes.SetUINT32(
                &MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT,
                DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32,
            )?;

            let factory: IMFMediaEngineClassFactory = CoCreateInstance(
                &CLSID_MFMediaEngineClassFactory,
                None::<&windows::core::IUnknown>,
                CLSCTX_INPROC_SERVER,
            )?;
            let engine = factory.CreateInstance(0, &attributes)?;

            engine.SetAutoPlay(false)?;
            engine.SetLoop(true)?;
            engine.SetMuted(true)?;

            let source_url = path_to_file_url(path)?;
            engine.SetSource(&source_url)?;
            engine.Load()?;

            let wic_factory: IWICImagingFactory = CoCreateInstance(
                &CLSID_WICImagingFactory,
                None::<&windows::core::IUnknown>,
                CLSCTX_INPROC_SERVER,
            )?;

            Ok(Self {
                engine,
                _notify: notify,
                _mf_session: mf_session,
                wic_factory,
                frame_bitmap: None,
                frame_width: 0,
                frame_height: 0,
                frame_pixels: Vec::new(),
                last_frame_pts: None,
            })
        }
    }

    /// Creates a reusable WIC transfer bitmap after the metadata event.
    /// Large videos are transferred at a maximum 720-pixel long edge to keep
    /// CPU background processing bounded while preserving the aspect ratio.
    pub fn prepare_frame_buffer(&mut self) -> Result<(u32, u32)> {
        let (source_width, source_height) = self.native_video_size()?;
        if source_width == 0 || source_height == 0 {
            return Err(windows::core::Error::from_thread());
        }

        let longest = source_width.max(source_height);
        let scale = (MAX_VIDEO_EDGE as f64 / longest as f64).min(1.0);
        let width = ((source_width as f64 * scale).round() as u32).max(1);
        let height = ((source_height as f64 * scale).round() as u32).max(1);
        let byte_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|count| count.checked_mul(4))
            .ok_or_else(windows::core::Error::from_thread)?;

        let bitmap = unsafe {
            self.wic_factory.CreateBitmap(
                width,
                height,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapCacheOnDemand,
            )?
        };

        self.frame_width = width;
        self.frame_height = height;
        self.frame_pixels.resize(byte_len, 0);
        self.frame_bitmap = Some(bitmap);
        self.last_frame_pts = None;

        Ok((width, height))
    }

    /// Checks whether Media Engine has a new frame and transfers it into the
    /// reusable WIC bitmap. Returns false when there is no new frame.
    pub fn transfer_next_frame(&mut self) -> Result<bool> {
        let Some(bitmap) = self.frame_bitmap.as_ref() else {
            return Ok(false);
        };

        // The generated windows 0.62.2 convenience method maps both S_OK and
        // S_FALSE to Result::Ok. Call this one vtable method directly so we can
        // distinguish S_FALSE (no new frame) from S_OK (frame ready).
        let mut presentation_time = 0i64;
        let tick_result = unsafe {
            (self.engine.vtable().OnVideoStreamTick)(self.engine.as_raw(), &mut presentation_time)
        };

        if tick_result.0 == 1 {
            return Ok(false); // S_FALSE: no new frame is ready.
        }
        tick_result.ok()?;

        if self.last_frame_pts == Some(presentation_time) {
            return Ok(false);
        }

        let destination = RECT {
            left: 0,
            top: 0,
            right: self.frame_width as i32,
            bottom: self.frame_height as i32,
        };

        unsafe {
            self.engine
                .TransferVideoFrame(bitmap, None, &destination, None)?;
            bitmap.CopyPixels(
                std::ptr::null(),
                self.frame_width * 4,
                &mut self.frame_pixels,
            )?;
        }

        // Ordinary MP4 video frames have no alpha channel. Normalize BGRA alpha
        // to opaque so the existing background-removal detector can inspect RGB.
        for pixel in self.frame_pixels.chunks_exact_mut(4) {
            pixel[3] = 255;
        }

        self.last_frame_pts = Some(presentation_time);
        Ok(true)
    }

    pub fn frame_dimensions(&self) -> (u32, u32) {
        (self.frame_width, self.frame_height)
    }

    /// Raw BGRA frame. The caller should copy into its own upload buffer before
    /// background processing so this source buffer remains intact for re-toggles.
    pub fn frame_pixels(&self) -> &[u8] {
        &self.frame_pixels
    }

    pub fn play(&self) -> Result<()> {
        unsafe { self.engine.Play() }
    }

    pub fn toggle_play_pause(&self) -> Result<()> {
        unsafe {
            if self.engine.IsPaused().as_bool() {
                self.engine.Play()
            } else {
                self.engine.Pause()
            }
        }
    }

    pub fn toggle_loop(&self) -> Result<bool> {
        unsafe {
            let enabled = !self.engine.GetLoop().as_bool();
            self.engine.SetLoop(enabled)?;
            Ok(enabled)
        }
    }

    pub fn toggle_mute(&self) -> Result<bool> {
        unsafe {
            let muted = !self.engine.GetMuted().as_bool();
            self.engine.SetMuted(muted)?;
            Ok(muted)
        }
    }

    pub fn seek_to(&self, seconds: f64) -> Result<()> {
        if !seconds.is_finite() {
            return Ok(());
        }
        unsafe {
            let duration = self.engine.GetDuration();
            let target = if duration.is_finite() && duration > 0.0 {
                seconds.clamp(0.0, duration)
            } else {
                seconds.max(0.0)
            };
            self.engine.SetCurrentTime(target)
        }
    }

    pub fn native_video_size(&self) -> Result<(u32, u32)> {
        let mut width = 0u32;
        let mut height = 0u32;
        unsafe {
            self.engine
                .GetNativeVideoSize(Some(&mut width), Some(&mut height))?;
        }
        Ok((width, height))
    }

    pub fn snapshot(&self) -> VideoSnapshot {
        unsafe {
            VideoSnapshot {
                current_time: self.engine.GetCurrentTime(),
                duration: self.engine.GetDuration(),
                paused: self.engine.IsPaused().as_bool(),
                looping: self.engine.GetLoop().as_bool(),
                muted: self.engine.GetMuted().as_bool(),
            }
        }
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        unsafe {
            let _ = self.engine.Shutdown();
        }
    }
}

fn path_to_file_url(path: &[u16]) -> Result<BSTR> {
    let mut url_buffer = vec![0u16; 32_768];
    let mut capacity = url_buffer.len() as u32;

    unsafe {
        UrlCreateFromPathW(
            windows::core::PCWSTR(path.as_ptr()),
            windows::core::PWSTR(url_buffer.as_mut_ptr()),
            &mut capacity,
            0,
        )?;
    }

    let end = url_buffer
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or((capacity as usize).min(url_buffer.len()));
    let url_text = String::from_utf16_lossy(&url_buffer[..end]);
    Ok(BSTR::from(url_text.as_str()))
}
