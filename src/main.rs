#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_ui;
mod background;
mod media;
mod settings;
mod video;

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::path::Path;
use std::slice;

use windows::core::{s, w, Error, Interface, Result, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCOMPILE_ENABLE_STRICTNESS};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader,
    ID3D11RenderTargetView, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BUFFER_DESC,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice3, IDCompositionDesktopDevice, IDCompositionScaleTransform,
    IDCompositionTarget, IDCompositionVisual, IDCompositionVisual3,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIFactory2, IDXGISwapChain1, DXGI_PRESENT, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, KillTimer, LoadIconW, MessageBoxW,
    PostQuitMessage, RegisterClassW, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow,
    TrackPopupMenu, TranslateMessage, CS_HREDRAW, CS_VREDRAW, HTCAPTION, IDI_APPLICATION,
    MB_ICONERROR, MB_OK, MF_STRING, MSG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SW_HIDE,
    SW_SHOW, TPM_RIGHTBUTTON, WM_APP, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY,
    WM_LBUTTONDBLCLK, WM_NCHITTEST, WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

const INITIAL_WIDTH: u32 = 400;
const INITIAL_HEIGHT: u32 = 400;
const WINDOW_X: i32 = 160;
const WINDOW_Y: i32 = 150;
const WM_TRAYICON: u32 = WM_APP + 1;
pub const WM_VIDEO_ENGINE_EVENT: u32 = WM_APP + 2;
const ID_TRAY_LOAD: usize = 1000;
const ID_TRAY_EXIT: usize = 1001;
const ID_TRAY_TOGGLE_BACKGROUND: usize = 1002;
const ID_TRAY_SETTINGS: usize = 1003;
const TRAY_ICON_ID: u32 = 1;
const ID_TRAY_OPEN: usize = 1004;
const VIDEO_FRAME_TIMER_ID: usize = 0xA11;

const VERTEX_SHADER: &str = r#"
struct VertexOut {
    float4 position : SV_POSITION;
    float2 uv       : TEXCOORD0;
};

VertexOut main(uint vertex_id : SV_VertexID) {
    // One oversized triangle covers the viewport without a vertex buffer.
    float2 uv = float2((vertex_id << 1) & 2, vertex_id & 2);
    float2 position = uv * float2(2.0, -2.0) + float2(-1.0, 1.0);

    VertexOut output;
    output.position = float4(position, 0.0, 1.0);
    output.uv = uv;
    return output;
}
"#;

const PIXEL_SHADER: &str = r#"
Texture2D spriteTexture : register(t0);
SamplerState spriteSampler : register(s0);
cbuffer DisplaySettings : register(b0) { float opacity; float3 padding; };

struct PixelIn {
    float4 position : SV_POSITION;
    float2 uv       : TEXCOORD0;
};

float4 main(PixelIn input) : SV_TARGET {
    // WIC supplies premultiplied BGRA pixels. Multiply color and alpha together
    // so the requested opacity remains correct for the DirectComposition surface.
    return spriteTexture.Sample(spriteSampler, input.uv) * opacity;
}
"#;

struct ComApartment;

impl ComApartment {
    fn initialize() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        }
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct Renderer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain1,
    render_target: Option<ID3D11RenderTargetView>,
    vertex_shader: ID3D11VertexShader,
    pixel_shader: ID3D11PixelShader,
    opacity_buffer: ID3D11Buffer,
    texture_view: Option<ID3D11ShaderResourceView>,
    source_pixels: Option<Vec<u8>>,
    video_texture: Option<ID3D11Texture2D>,
    video_upload_pixels: Vec<u8>,
    video_background_workspace: background::BackgroundWorkspace,
    remove_checkerboard: bool,
    width: u32,
    height: u32,
    display_width: u32,
    display_height: u32,
    opacity_percent: u32,
    scale_percent: u32,
}

impl Renderer {
    fn new() -> Result<(Self, IDXGIDevice)> {
        unsafe {
            let feature_levels = [D3D_FEATURE_LEVEL_11_0];
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;

            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;

            let device = device.ok_or_else(Error::from_thread)?;
            let context = context.ok_or_else(Error::from_thread)?;
            let dxgi_device: IDXGIDevice = device.cast()?;
            let adapter = dxgi_device.GetAdapter()?;
            let factory: IDXGIFactory2 = adapter.GetParent()?;

            let swap_chain_desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: INITIAL_WIDTH,
                Height: INITIAL_HEIGHT,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };

            let swap_chain =
                factory.CreateSwapChainForComposition(&device, &swap_chain_desc, None)?;

            let back_buffer: ID3D11Texture2D = swap_chain.GetBuffer(0)?;
            let mut render_target: Option<ID3D11RenderTargetView> = None;
            device.CreateRenderTargetView(&back_buffer, None, Some(&mut render_target))?;
            let render_target = render_target.ok_or_else(Error::from_thread)?;

            let vertex_blob = compile_shader(VERTEX_SHADER, s!("vs_4_0"))?;
            let pixel_blob = compile_shader(PIXEL_SHADER, s!("ps_4_0"))?;

            let vertex_bytes = slice::from_raw_parts(
                vertex_blob.GetBufferPointer() as *const u8,
                vertex_blob.GetBufferSize(),
            );
            let pixel_bytes = slice::from_raw_parts(
                pixel_blob.GetBufferPointer() as *const u8,
                pixel_blob.GetBufferSize(),
            );

            let mut vertex_shader: Option<ID3D11VertexShader> = None;
            device.CreateVertexShader(vertex_bytes, None, Some(&mut vertex_shader))?;
            let vertex_shader = vertex_shader.ok_or_else(Error::from_thread)?;

            let mut pixel_shader: Option<ID3D11PixelShader> = None;
            device.CreatePixelShader(pixel_bytes, None, Some(&mut pixel_shader))?;
            let pixel_shader = pixel_shader.ok_or_else(Error::from_thread)?;

            let opacity_values = [1.0_f32, 0.0, 0.0, 0.0];
            let opacity_initial_data = D3D11_SUBRESOURCE_DATA {
                pSysMem: opacity_values.as_ptr() as *const c_void,
                SysMemPitch: 0,
                SysMemSlicePitch: 0,
            };
            let opacity_desc = D3D11_BUFFER_DESC {
                ByteWidth: 16,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut opacity_buffer: Option<ID3D11Buffer> = None;
            device.CreateBuffer(
                &opacity_desc,
                Some(&opacity_initial_data as *const _),
                Some(&mut opacity_buffer),
            )?;
            let opacity_buffer = opacity_buffer.ok_or_else(Error::from_thread)?;

            Ok((
                Self {
                    device,
                    context,
                    swap_chain,
                    render_target: Some(render_target),
                    vertex_shader,
                    pixel_shader,
                    opacity_buffer,
                    texture_view: None,
                    source_pixels: None,
                    video_texture: None,
                    video_upload_pixels: Vec::new(),
                    video_background_workspace: background::BackgroundWorkspace::default(),
                    remove_checkerboard: false,
                    width: INITIAL_WIDTH,
                    height: INITIAL_HEIGHT,
                    display_width: INITIAL_WIDTH,
                    display_height: INITIAL_HEIGHT,
                    opacity_percent: 100,
                    scale_percent: 100,
                },
                dxgi_device,
            ))
        }
    }

    fn load_image(&mut self, path: &[u16]) -> Result<(u32, u32)> {
        let image = media::decode_first_frame(path)?;
        self.width = image.width;
        self.height = image.height;
        self.video_texture = None;
        self.video_upload_pixels.clear();
        self.source_pixels = Some(image.pixels);
        self.resize_display_buffers()?;
        self.rebuild_sprite_texture()?;
        Ok((self.display_width, self.display_height))
    }

    fn prepare_video(&mut self, width: u32, height: u32) -> Result<(u32, u32)> {
        if width == 0 || height == 0 {
            return Err(Error::from_thread());
        }

        let byte_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|count| count.checked_mul(4))
            .ok_or_else(Error::from_thread)?;

        self.source_pixels = None;
        self.video_texture = None;
        self.texture_view = None;
        self.width = width;
        self.height = height;
        self.video_upload_pixels.resize(byte_len, 0);
        self.resize_display_buffers()?;

        unsafe {
            let texture_desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };

            let mut texture: Option<ID3D11Texture2D> = None;
            self.device
                .CreateTexture2D(&texture_desc, None, Some(&mut texture))?;
            let texture = texture.ok_or_else(Error::from_thread)?;

            let mut view: Option<ID3D11ShaderResourceView> = None;
            self.device
                .CreateShaderResourceView(&texture, None, Some(&mut view))?;

            self.texture_view = Some(view.ok_or_else(Error::from_thread)?);
            self.video_texture = Some(texture);
        }

        Ok((self.display_width, self.display_height))
    }

    fn update_video_frame(&mut self, width: u32, height: u32, source_pixels: &[u8]) -> Result<()> {
        if width != self.width || height != self.height {
            return Err(Error::from_thread());
        }
        if source_pixels.len() != self.video_upload_pixels.len() {
            return Err(Error::from_thread());
        }

        let Some(texture) = self.video_texture.as_ref() else {
            return Err(Error::from_thread());
        };

        let upload_pixels: &[u8] = if self.remove_checkerboard {
            self.video_upload_pixels.copy_from_slice(source_pixels);
            background::remove_video_background_bgra_with_workspace(
                &mut self.video_upload_pixels,
                width,
                height,
                &mut self.video_background_workspace,
            );
            &self.video_upload_pixels
        } else {
            source_pixels
        };

        unsafe {
            self.context.UpdateSubresource(
                texture,
                0,
                None,
                upload_pixels.as_ptr() as *const c_void,
                width * 4,
                0,
            );
        }

        self.render_once()
    }

    fn clear_media(&mut self) -> Result<()> {
        self.source_pixels = None;
        self.texture_view = None;
        self.video_texture = None;
        self.video_upload_pixels.clear();
        self.remove_checkerboard = false;
        self.render_once()
    }

    fn resize_display_buffers(&mut self) -> Result<()> {
        let new_width = ((self.width as u64 * self.scale_percent as u64 + 50) / 100).max(1) as u32;
        let new_height =
            ((self.height as u64 * self.scale_percent as u64 + 50) / 100).max(1) as u32;

        if new_width == self.display_width && new_height == self.display_height {
            return Ok(());
        }

        unsafe {
            self.context.OMSetRenderTargets(None, None);
            self.render_target = None;
            self.swap_chain.ResizeBuffers(
                0,
                new_width,
                new_height,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_SWAP_CHAIN_FLAG(0),
            )?;

            let back_buffer: ID3D11Texture2D = self.swap_chain.GetBuffer(0)?;
            let mut render_target: Option<ID3D11RenderTargetView> = None;
            self.device
                .CreateRenderTargetView(&back_buffer, None, Some(&mut render_target))?;
            self.render_target = Some(render_target.ok_or_else(Error::from_thread)?);
        }

        self.display_width = new_width;
        self.display_height = new_height;
        Ok(())
    }

    fn set_visual_settings(&mut self, opacity: u32, scale: u32) -> Result<(u32, u32, bool)> {
        self.opacity_percent = opacity.clamp(1, 100);
        self.scale_percent = scale.clamp(25, 200);

        let opacity_values = [self.opacity_percent as f32 / 100.0, 0.0, 0.0, 0.0];
        unsafe {
            self.context.UpdateSubresource(
                &self.opacity_buffer,
                0,
                None,
                opacity_values.as_ptr() as *const c_void,
                0,
                0,
            );
        }

        let has_image = self.source_pixels.is_some() || self.video_texture.is_some();
        if has_image {
            self.resize_display_buffers()?;
            self.render_once()?;
        }

        Ok((self.display_width, self.display_height, has_image))
    }

    fn visual_settings(&self) -> (u32, u32) {
        (self.opacity_percent, self.scale_percent)
    }

    fn set_checkerboard_removal(&mut self, enabled: bool) -> Result<()> {
        self.remove_checkerboard = enabled;
        if self.source_pixels.is_some() {
            self.rebuild_sprite_texture()?;
        }
        Ok(())
    }

    fn rebuild_sprite_texture(&mut self) -> Result<()> {
        let Some(source_pixels) = self.source_pixels.as_ref() else {
            return Ok(());
        };

        // Always process a copy. Turning the option off restores the original pixels exactly.
        let mut pixels = source_pixels.clone();
        if self.remove_checkerboard {
            background::remove_light_checkerboard_bgra(&mut pixels, self.width, self.height);
        }

        unsafe {
            let texture_desc = D3D11_TEXTURE2D_DESC {
                Width: self.width,
                Height: self.height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let initial_data = D3D11_SUBRESOURCE_DATA {
                pSysMem: pixels.as_ptr() as *const c_void,
                SysMemPitch: self.width * 4,
                SysMemSlicePitch: 0,
            };

            let mut texture: Option<ID3D11Texture2D> = None;
            self.device
                .CreateTexture2D(&texture_desc, Some(&initial_data), Some(&mut texture))?;
            let texture = texture.ok_or_else(Error::from_thread)?;

            let mut texture_view: Option<ID3D11ShaderResourceView> = None;
            self.device
                .CreateShaderResourceView(&texture, None, Some(&mut texture_view))?;
            self.texture_view = Some(texture_view.ok_or_else(Error::from_thread)?);
        }

        Ok(())
    }

    fn render_once(&self) -> Result<()> {
        unsafe {
            let Some(render_target) = self.render_target.as_ref() else {
                return Ok(());
            };

            let viewport = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: self.display_width as f32,
                Height: self.display_height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let transparent = [0.0_f32, 0.0, 0.0, 0.0];
            let targets = [Some(render_target.clone())];
            let resources = [self.texture_view.clone()];
            let default_sampler = [None];
            let opacity_buffers = [Some(self.opacity_buffer.clone())];

            self.context.OMSetRenderTargets(Some(&targets), None);
            self.context.RSSetViewports(Some(&[viewport]));
            self.context
                .ClearRenderTargetView(render_target, &transparent);
            self.context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.context.VSSetShader(&self.vertex_shader, None);
            self.context.PSSetShader(&self.pixel_shader, None);
            self.context.PSSetShaderResources(0, Some(&resources));
            // A null sampler selects D3D11's default linear/clamp sampler.
            self.context.PSSetSamplers(0, Some(&default_sampler));
            self.context.PSSetConstantBuffers(0, Some(&opacity_buffers));
            self.context.Draw(3, 0);
            self.swap_chain.Present(1, DXGI_PRESENT(0)).ok()?;
        }
        Ok(())
    }
}

struct CompositionVisuals {
    device: IDCompositionDesktopDevice,
    image: IDCompositionVisual3,
    video: IDCompositionVisual3,
    video_scale: IDCompositionScaleTransform,
}

thread_local! {
    static COMPOSITION: RefCell<Option<CompositionVisuals>> = const { RefCell::new(None) };
    static VIDEO_PLAYER: RefCell<Option<video::VideoPlayer>> = const { RefCell::new(None) };
}

unsafe fn compile_shader(source: &str, target: windows::core::PCSTR) -> Result<ID3DBlob> {
    let mut bytecode: Option<ID3DBlob> = None;
    D3DCompile(
        source.as_ptr() as *const c_void,
        source.len(),
        s!("AnimaLite-inline-shader"),
        None,
        None,
        s!("main"),
        target,
        D3DCOMPILE_ENABLE_STRICTNESS,
        0,
        &mut bytecode,
        None,
    )?;
    bytecode.ok_or_else(Error::from_thread)
}

fn register_overlay_window() -> Result<HWND> {
    unsafe {
        let module = GetModuleHandleW(None)?;
        let instance = HINSTANCE(module.0);
        let class_name = w!("AnimaLiteOverlayWindow");

        let window_class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: class_name,
            ..Default::default()
        };

        if RegisterClassW(&window_class) == 0 {
            return Err(Error::from_thread());
        }

        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
            class_name,
            w!("AnimaLite"),
            WS_POPUP,
            WINDOW_X,
            WINDOW_Y,
            INITIAL_WIDTH as i32,
            INITIAL_HEIGHT as i32,
            None,
            None,
            Some(instance),
            None,
        )
    }
}

fn attach_direct_composition(
    hwnd: HWND,
    dxgi_device: &IDXGIDevice,
    swap_chain: &IDXGISwapChain1,
) -> Result<(
    IDCompositionDesktopDevice,
    IDCompositionTarget,
    IDCompositionVisual,
    IDCompositionVisual3,
    IDCompositionVisual3,
    IDCompositionScaleTransform,
)> {
    unsafe {
        let dcomp_device: IDCompositionDesktopDevice = DCompositionCreateDevice3(dxgi_device)?;
        let target = dcomp_device.CreateTargetForHwnd(hwnd, true)?;

        // The image visual continues to display the existing D3D11 swap chain.
        let image_visual = dcomp_device.CreateVisual()?;
        image_visual.SetContent(swap_chain)?;
        let image_visual3: IDCompositionVisual3 = image_visual
            .cast()
            .map_err(|e| Error::new(e.code(), format!("Image visual IDCompositionVisual3: {e}")))?;

        // Media Foundation writes video directly to this DirectComposition visual.
        let video_visual = dcomp_device.CreateVisual()?;
        let video_visual3: IDCompositionVisual3 = video_visual
            .cast()
            .map_err(|e| Error::new(e.code(), format!("Video visual IDCompositionVisual3: {e}")))?;
        video_visual3.SetVisible(false)?;

        // Scales the video content itself; resizing the window alone only clips it.
        let video_scale = dcomp_device.CreateScaleTransform()?;
        video_scale.SetCenterX2(0.0)?;
        video_scale.SetCenterY2(0.0)?;
        video_scale.SetScaleX2(1.0)?;
        video_scale.SetScaleY2(1.0)?;
        // Set on the base visual: IDCompositionVisual3::SetTransform expects a 3D transform.
        video_visual.SetTransform(&video_scale)?;

        let root_visual = dcomp_device.CreateVisual()?;
        root_visual.AddVisual(&image_visual, false, None::<&IDCompositionVisual>)?;
        root_visual.AddVisual(&video_visual, true, None::<&IDCompositionVisual>)?;

        target.SetRoot(&root_visual)?;
        dcomp_device.Commit()?;

        Ok((
            dcomp_device,
            target,
            root_visual.cast()?,
            image_visual3,
            video_visual3,
            video_scale,
        ))
    }
}

fn add_tray_icon(hwnd: HWND) -> Result<NOTIFYICONDATAW> {
    unsafe {
        let mut data = NOTIFYICONDATAW::default();
        data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = hwnd;
        data.uID = TRAY_ICON_ID;
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = WM_TRAYICON;
        data.hIcon = LoadIconW(None, IDI_APPLICATION)?;

        let tip = "AnimaLite overlay";
        for (slot, unit) in data.szTip.iter_mut().zip(tip.encode_utf16()) {
            *slot = unit;
        }

        if !Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
            return Err(Error::from_thread());
        }
        Ok(data)
    }
}

unsafe fn show_tray_menu(hwnd: HWND) {
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };

    let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_OPEN, w!("Open AnimaLite"));
    let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_LOAD, w!("Load image..."));
    let removal_enabled = RENDERER.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|renderer| renderer.remove_checkerboard)
            .unwrap_or(false)
    });
    let removal_label = if removal_enabled {
        w!("Remove checkerboard: ON")
    } else {
        w!("Remove checkerboard: OFF")
    };
    let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_TOGGLE_BACKGROUND, removal_label);
    let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_SETTINGS, w!("Image Settings..."));
    let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_EXIT, w!("Exit AnimaLite"));
    let _ = SetForegroundWindow(hwnd);

    let mut cursor = POINT::default();
    if GetCursorPos(&mut cursor).is_ok() {
        let _ = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON,
            cursor.x,
            cursor.y,
            Some(0),
            hwnd,
            None,
        );
    }

    let _ = DestroyMenu(menu);
}

fn current_visual_settings() -> (u32, u32) {
    RENDERER.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(Renderer::visual_settings)
            .unwrap_or((100, 100))
    })
}

fn set_media_visuals(image_visible: bool, video_visible: bool, _opacity: u32) -> Result<()> {
    COMPOSITION.with(|slot| -> Result<()> {
        let slot = slot.borrow();
        if let Some(visuals) = slot.as_ref() {
            unsafe {
                visuals.image.SetVisible(image_visible)?;
                visuals.video.SetVisible(video_visible)?;
                visuals.device.Commit()?;
            }
        }
        Ok(())
    })
}

fn set_video_scale(scale_percent: u32) -> Result<()> {
    COMPOSITION.with(|slot| -> Result<()> {
        let slot = slot.borrow();
        let Some(visuals) = slot.as_ref() else {
            return Ok(());
        };

        let factor = scale_percent.clamp(25, 200) as f32 / 100.0;
        unsafe {
            visuals.video_scale.SetScaleX2(factor)?;
            visuals.video_scale.SetScaleY2(factor)?;
            visuals.device.Commit()?;
        }
        Ok(())
    })
}

fn resize_video_overlay(hwnd: HWND) {
    let dimensions = VIDEO_PLAYER.with(|slot| {
        slot.borrow()
            .as_ref()
            .and_then(|player| player.native_video_size().ok())
    });

    let Some((width, height)) = dimensions else {
        return;
    };
    if width == 0 || height == 0 {
        return;
    }

    let scale = current_visual_settings().1;
    if let Err(error) = set_video_scale(scale) {
        show_error(hwnd, &error);
        return;
    }
    let scaled_width = ((u64::from(width) * u64::from(scale) + 50) / 100)
        .max(1)
        .min(i32::MAX as u64) as i32;
    let scaled_height = ((u64::from(height) * u64::from(scale) + 50) / 100)
        .max(1)
        .min(i32::MAX as u64) as i32;

    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            scaled_width,
            scaled_height,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

fn prepare_video_overlay(hwnd: HWND) -> Result<()> {
    let (frame_width, frame_height) = VIDEO_PLAYER.with(|slot| -> Result<(u32, u32)> {
        let mut slot = slot.borrow_mut();
        let player = slot.as_mut().ok_or_else(Error::from_thread)?;
        player.prepare_frame_buffer()
    })?;

    let (display_width, display_height) = RENDERER.with(|slot| -> Result<(u32, u32)> {
        let mut slot = slot.borrow_mut();
        let renderer = slot.as_mut().ok_or_else(Error::from_thread)?;
        renderer.prepare_video(frame_width, frame_height)
    })?;

    // Frame-server frames are presented by the existing D3D11 swap chain,
    // which is attached to the image visual.
    set_media_visuals(true, false, 100)?;

    unsafe {
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            display_width as i32,
            display_height as i32,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        )?;
        let _ = SetTimer(Some(hwnd), VIDEO_FRAME_TIMER_ID, 16, None);
    }

    Ok(())
}

fn render_video_frame_tick() -> Result<()> {
    VIDEO_PLAYER.with(|slot| -> Result<()> {
        let mut slot = slot.borrow_mut();
        let Some(player) = slot.as_mut() else {
            return Ok(());
        };

        if player.transfer_next_frame()? {
            let (width, height) = player.frame_dimensions();
            let pixels = player.frame_pixels();

            RENDERER.with(|renderer_slot| -> Result<()> {
                let mut renderer_slot = renderer_slot.borrow_mut();
                let renderer = renderer_slot.as_mut().ok_or_else(Error::from_thread)?;
                renderer.update_video_frame(width, height, pixels)
            })?;
        }
        Ok(())
    })
}

fn render_current_video_frame() -> Result<()> {
    VIDEO_PLAYER.with(|slot| -> Result<()> {
        let slot = slot.borrow();
        let player = slot.as_ref().ok_or_else(Error::from_thread)?;
        let (width, height) = player.frame_dimensions();
        let pixels = player.frame_pixels();

        RENDERER.with(|renderer_slot| -> Result<()> {
            let mut renderer_slot = renderer_slot.borrow_mut();
            let renderer = renderer_slot.as_mut().ok_or_else(Error::from_thread)?;
            renderer.update_video_frame(width, height, pixels)
        })
    })
}

fn load_video(hwnd: HWND, path: &[u16]) -> Result<()> {
    unsafe {
        let _ = KillTimer(Some(hwnd), VIDEO_FRAME_TIMER_ID);
    }

    // Shut down a previous player before reusing its DirectComposition visual.
    let previous = VIDEO_PLAYER.with(|slot| slot.borrow_mut().take());
    drop(previous);
    set_media_visuals(false, false, 100)?;

    RENDERER.with(|slot| -> Result<()> {
        let mut slot = slot.borrow_mut();
        let renderer = slot.as_mut().ok_or_else(Error::from_thread)?;
        renderer.clear_media()
    })?;

    let player = video::VideoPlayer::open(path, hwnd)?;
    VIDEO_PLAYER.with(|slot| *slot.borrow_mut() = Some(player));

    set_media_visuals(false, false, current_visual_settings().0)?;

    // Use a temporary size until Media Engine reports the video's native dimensions.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            INITIAL_WIDTH as i32,
            INITIAL_HEIGHT as i32,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let _ = ShowWindow(hwnd, SW_SHOW);
    }

    Ok(())
}

pub fn video_snapshot() -> Option<video::VideoSnapshot> {
    VIDEO_PLAYER.with(|slot| slot.borrow().as_ref().map(video::VideoPlayer::snapshot))
}

pub fn toggle_video_play_pause(hwnd: HWND) {
    let result = VIDEO_PLAYER.with(|slot| {
        let slot = slot.borrow();
        slot.as_ref()
            .ok_or_else(Error::from_thread)?
            .toggle_play_pause()
    });
    if let Err(error) = result {
        show_error(hwnd, &error);
    }
    app_ui::refresh();
}

pub fn toggle_video_loop(hwnd: HWND) {
    let result = VIDEO_PLAYER.with(|slot| {
        let slot = slot.borrow();
        slot.as_ref()
            .ok_or_else(Error::from_thread)?
            .toggle_loop()
            .map(|_| ())
    });
    if let Err(error) = result {
        show_error(hwnd, &error);
    }
    app_ui::refresh();
}

pub fn toggle_video_mute(hwnd: HWND) {
    let result = VIDEO_PLAYER.with(|slot| {
        let slot = slot.borrow();
        slot.as_ref()
            .ok_or_else(Error::from_thread)?
            .toggle_mute()
            .map(|_| ())
    });
    if let Err(error) = result {
        show_error(hwnd, &error);
    }
    app_ui::refresh();
}

pub fn seek_video(seconds: f64) {
    let result = VIDEO_PLAYER.with(|slot| {
        let slot = slot.borrow();
        slot.as_ref()
            .ok_or_else(Error::from_thread)?
            .seek_to(seconds)
    });
    if let Err(error) = result {
        // Seeking can be requested while a file is still loading. The UI only
        // exposes the timeline after metadata is available, so report other failures.
        let wide: Vec<u16> = format!("Could not seek in the video.\n\n{error}")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let _ = MessageBoxW(
                None,
                PCWSTR(wide.as_ptr()),
                w!("AnimaLite video"),
                MB_OK | MB_ICONERROR,
            );
        }
    }
    app_ui::refresh();
}

fn has_loaded_media() -> bool {
    let has_image = RENDERER.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|renderer| renderer.source_pixels.is_some() || renderer.video_texture.is_some())
            .unwrap_or(false)
    });
    has_image || VIDEO_PLAYER.with(|slot| slot.borrow().is_some())
}

fn background_removal_enabled() -> bool {
    RENDERER.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|renderer| renderer.remove_checkerboard)
            .unwrap_or(false)
    })
}

fn overlay_is_visible(hwnd: HWND) -> bool {
    unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd).as_bool() }
}

fn toggle_overlay(hwnd: HWND) {
    unsafe {
        if overlay_is_visible(hwnd) {
            let _ = ShowWindow(hwnd, SW_HIDE);
        } else if has_loaded_media() {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
    }

    app_ui::refresh();
}

fn clear_current_media(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(Some(hwnd), VIDEO_FRAME_TIMER_ID);
    }

    let previous = VIDEO_PLAYER.with(|slot| slot.borrow_mut().take());
    drop(previous);

    let result = RENDERER.with(|slot| -> Result<()> {
        let mut slot = slot.borrow_mut();
        let renderer = slot.as_mut().ok_or_else(Error::from_thread)?;
        renderer.clear_media()
    });

    if let Err(error) = result {
        show_error(hwnd, &error);
    }
    if let Err(error) = set_media_visuals(false, false, 100) {
        show_error(hwnd, &error);
    }
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    app_ui::refresh();
}

fn apply_visual_settings(hwnd: HWND, opacity: u32, scale: u32) {
    let result = RENDERER.with(|slot| -> Result<(u32, u32, bool)> {
        let mut slot = slot.borrow_mut();
        let renderer = slot.as_mut().ok_or_else(Error::from_thread)?;
        renderer.set_visual_settings(opacity, scale)
    });

    match result {
        Ok((width, height, true)) => unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                width as i32,
                height as i32,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        },
        Ok(_) => {
            if VIDEO_PLAYER.with(|slot| slot.borrow().is_some()) {
                if let Err(error) = set_media_visuals(false, true, opacity) {
                    show_error(hwnd, &error);
                }
                resize_video_overlay(hwnd);
            }
        }
        Err(error) => show_error(hwnd, &error),
    }
    app_ui::refresh();
}

fn show_error(hwnd: HWND, error: &Error) {
    let message = format!("AnimaLite could not load or play that media file.\n\n{error}");
    let wide_message: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = MessageBoxW(
            Some(hwnd),
            PCWSTR(wide_message.as_ptr()),
            w!("AnimaLite media error"),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn toggle_checkerboard_removal(hwnd: HWND) {
    let is_video = VIDEO_PLAYER.with(|slot| slot.borrow().is_some());

    let result = RENDERER.with(|slot| -> Result<bool> {
        let mut slot = slot.borrow_mut();
        let renderer = slot.as_mut().ok_or_else(Error::from_thread)?;
        let enabled = !renderer.remove_checkerboard;
        renderer.set_checkerboard_removal(enabled)?;
        if !is_video {
            renderer.render_once()?;
        }
        Ok(enabled)
    });

    if let Err(error) = result {
        show_error(hwnd, &error);
    } else if is_video {
        // Re-render the last raw frame immediately so the toggle also works
        // while the video is paused. Future frames use the same toggle state.
        if let Err(error) = render_current_video_frame() {
            show_error(hwnd, &error);
        }
    }

    app_ui::refresh();
}

fn load_image_from_picker(hwnd: HWND) {
    let Some(path) = media::choose_image(hwnd) else {
        return;
    };

    unsafe {
        let _ = KillTimer(Some(hwnd), VIDEO_FRAME_TIMER_ID);
    }

    let path_len = path
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(path.len());
    let path_text = String::from_utf16_lossy(&path[..path_len]);
    let is_mp4 = Path::new(&path_text)
        .extension()
        .map(|extension| extension.to_string_lossy().eq_ignore_ascii_case("mp4"))
        .unwrap_or(false);

    if is_mp4 {
        if let Err(error) = load_video(hwnd, &path) {
            show_error(hwnd, &error);
        }
        app_ui::refresh();
        return;
    }

    let previous = VIDEO_PLAYER.with(|slot| slot.borrow_mut().take());
    drop(previous);
    if let Err(error) = set_media_visuals(false, false, 100) {
        show_error(hwnd, &error);
        app_ui::refresh();
        return;
    }

    let loaded = RENDERER.with(|slot| {
        let mut slot = slot.borrow_mut();
        match slot.as_mut() {
            Some(renderer) => renderer.load_image(&path),
            None => Err(Error::from_thread()),
        }
    });

    match loaded {
        Ok((width, height)) => {
            if let Err(error) = set_media_visuals(true, false, current_visual_settings().0) {
                show_error(hwnd, &error);
            }
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    width as i32,
                    height as i32,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            let render_result = RENDERER.with(|slot| {
                let slot = slot.borrow();
                match slot.as_ref() {
                    Some(renderer) => renderer.render_once(),
                    None => Ok(()),
                }
            });
            if let Err(error) = render_result {
                show_error(hwnd, &error);
            }
        }
        Err(error) => show_error(hwnd, &error),
    }

    app_ui::refresh();
}

thread_local! {
    // The renderer and its COM/D3D interfaces are created and used on the UI thread only.
    static RENDERER: RefCell<Option<Renderer>> = const { RefCell::new(None) };
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_TRAYICON => {
            let notification = lparam.0 as u32;
            if notification == WM_RBUTTONUP || notification == WM_CONTEXTMENU {
                show_tray_menu(hwnd);
            } else if notification == WM_LBUTTONDBLCLK {
                if let Err(error) = app_ui::show(hwnd) {
                    show_error(hwnd, &error);
                }
            }
            LRESULT(0)
        }
        WM_VIDEO_ENGINE_EVENT => {
            match wparam.0 as u32 {
                video::EVENT_LOADED_METADATA => {
                    if let Err(error) = prepare_video_overlay(hwnd) {
                        show_error(hwnd, &error);
                    } else {
                        let result = VIDEO_PLAYER.with(|slot| {
                            let slot = slot.borrow();
                            slot.as_ref().ok_or_else(Error::from_thread)?.play()
                        });
                        if let Err(error) = result {
                            show_error(hwnd, &error);
                        }
                    }
                    app_ui::refresh();
                }
                video::EVENT_ERROR => {
                    let code = lparam.0 as u32;
                    let message = format!(
                        "Windows Media Foundation could not play this video.\n\nHRESULT: 0x{code:08X}"
                    );
                    let wide: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
                    let _ = MessageBoxW(
                        Some(hwnd),
                        PCWSTR(wide.as_ptr()),
                        w!("AnimaLite video playback error"),
                        MB_OK | MB_ICONERROR,
                    );
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == VIDEO_FRAME_TIMER_ID {
                if let Err(error) = render_video_frame_tick() {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), VIDEO_FRAME_TIMER_ID);
                    }
                    show_error(hwnd, &error);
                }
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
        }
        WM_COMMAND => {
            let command_id = wparam.0 & 0xFFFF;
            if command_id == ID_TRAY_OPEN {
                if let Err(error) = app_ui::show(hwnd) {
                    show_error(hwnd, &error);
                }
                LRESULT(0)
            } else if command_id == ID_TRAY_LOAD {
                load_image_from_picker(hwnd);
                LRESULT(0)
            } else if command_id == ID_TRAY_TOGGLE_BACKGROUND {
                toggle_checkerboard_removal(hwnd);
                LRESULT(0)
            } else if command_id == ID_TRAY_SETTINGS {
                if let Err(error) = settings::show_settings(hwnd) {
                    show_error(hwnd, &error);
                }
                LRESULT(0)
            } else if command_id == ID_TRAY_EXIT {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
        }
        WM_NCHITTEST => {
            // Treat the image area like a title bar so click-and-drag moves the overlay.
            LRESULT(HTCAPTION as isize)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(Some(hwnd), VIDEO_FRAME_TIMER_ID);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

fn message_loop() -> Result<()> {
    unsafe {
        let mut message = MSG::default();
        loop {
            let status = GetMessageW(&mut message, None, 0, 0).0;
            if status == -1 {
                return Err(Error::from_thread());
            }
            if status == 0 {
                break;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    Ok(())
}

fn run() -> Result<()> {
    let _com = ComApartment::initialize()?;

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let (renderer, dxgi_device) = Renderer::new()?;
    let hwnd = register_overlay_window()?;
    let (dcomp_device, dcomp_target, root_visual, image_visual, video_visual, video_scale) =
        attach_direct_composition(hwnd, &dxgi_device, &renderer.swap_chain)?;
    COMPOSITION.with(|slot| {
        *slot.borrow_mut() = Some(CompositionVisuals {
            device: dcomp_device.clone(),
            image: image_visual,
            video: video_visual,
            video_scale,
        });
    });
    let (_dcomp_device, _dcomp_target, _root_visual) = (dcomp_device, dcomp_target, root_visual);

    RENDERER.with(|slot| {
        *slot.borrow_mut() = Some(renderer);
    });

    let tray_data = add_tray_icon(hwnd)?;

    // Keep the overlay hidden until the user chooses a file from the tray menu.
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }

    app_ui::show(hwnd)?;

    let loop_result = message_loop();
    let previous_player = VIDEO_PLAYER.with(|slot| slot.borrow_mut().take());
    drop(previous_player);
    COMPOSITION.with(|slot| {
        slot.borrow_mut().take();
    });

    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data);
    }

    loop_result
}

fn main() {
    if let Err(error) = run() {
        let message = format!("AnimaLite could not start.\n\n{error}");
        let wide_message: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = MessageBoxW(
                None,
                PCWSTR(wide_message.as_ptr()),
                w!("AnimaLite startup error"),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}
