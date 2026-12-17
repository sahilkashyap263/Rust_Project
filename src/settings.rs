//! Small native AnimaLite settings panel.
//! The panel is custom-drawn with Win32/GDI to keep the UI lightweight.

use std::cell::RefCell;

use windows::core::{w, Result};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect, SetBkMode,
    SetTextColor, TextOutW, HDC, HGDIOBJ, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetWindowRect, RegisterClassW, SetForegroundWindow,
    ShowWindow, CS_HREDRAW, CS_VREDRAW, HTCAPTION, HTCLIENT, SW_HIDE, SW_SHOW, WM_CLOSE,
    WM_DESTROY, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCHITTEST, WM_PAINT,
    WNDCLASSW, WS_BORDER, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

const PANEL_WIDTH: i32 = 440;
const PANEL_HEIGHT: i32 = 350;
const SLIDER_LEFT: i32 = 42;
const SLIDER_RIGHT: i32 = 398;
const OPACITY_TRACK_Y: i32 = 119;
const SCALE_TRACK_Y: i32 = 225;
const RESET_BUTTON: (i32, i32, i32, i32) = (28, 284, 205, 328);
const APPLY_BUTTON: (i32, i32, i32, i32) = (235, 284, 412, 328);

#[derive(Clone, Copy)]
enum Dragging {
    Opacity,
    Scale,
}

struct SettingsState {
    hwnd: Option<HWND>,
    owner: HWND,
    opacity: u32,
    scale: u32,
    dragging: Option<Dragging>,
}

thread_local! {
    static STATE: RefCell<Option<SettingsState>> = const { RefCell::new(None) };
}

pub fn show_settings(owner: HWND) -> Result<()> {
    if let Some(existing) = STATE.with(|state| state.borrow().as_ref().and_then(|state| state.hwnd))
    {
        unsafe {
            let _ = ShowWindow(existing, SW_SHOW);
            let _ = SetForegroundWindow(existing);
        }
        return Ok(());
    }

    let (opacity, scale) = crate::current_visual_settings();
    STATE.with(|state| {
        *state.borrow_mut() = Some(SettingsState {
            hwnd: None,
            owner,
            opacity,
            scale,
            dragging: None,
        });
    });

    unsafe {
        let instance_module = GetModuleHandleW(None)?;
        let instance = HINSTANCE(instance_module.0);
        let class_name = w!("AnimaLiteSettingsWindow");
        let window_class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(settings_window_proc),
            hInstance: instance,
            lpszClassName: class_name,
            ..Default::default()
        };

        // A zero return can mean that the class was already registered.
        let _ = RegisterClassW(&window_class);

        let mut owner_rect = RECT::default();
        let _ = GetWindowRect(owner, &mut owner_rect);
        let x = owner_rect.left + 24;
        let y = owner_rect.top + 24;

        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            class_name,
            w!("AnimaLite Settings"),
            WS_POPUP | WS_BORDER,
            x,
            y,
            PANEL_WIDTH,
            PANEL_HEIGHT,
            Some(owner),
            None,
            Some(instance),
            None,
        )?;

        STATE.with(|state| {
            if let Some(state) = state.borrow_mut().as_mut() {
                state.hwnd = Some(hwnd);
            }
        });

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        Ok(())
    }
}

unsafe extern "system" fn settings_window_proc(
    hwnd: HWND,
    message: u32,
    _wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut paint);
            draw_panel(hwnd, hdc);
            let _ = EndPaint(hwnd, &paint);
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let screen_y = ((lparam.0 >> 16) as i16) as i32;
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_ok() && screen_y < rect.top + 44 {
                LRESULT(HTCAPTION as isize)
            } else {
                LRESULT(HTCLIENT as isize)
            }
        }
        WM_LBUTTONDOWN => {
            let (x, y) = mouse_position(lparam);
            if point_in_slider(x, y, 93, 141) {
                STATE.with(|slot| {
                    if let Some(state) = slot.borrow_mut().as_mut() {
                        state.dragging = Some(Dragging::Opacity);
                    }
                });
                let _ = SetCapture(hwnd);
                update_slider_from_x(hwnd, x, Dragging::Opacity);
            } else if point_in_slider(x, y, 199, 247) {
                STATE.with(|slot| {
                    if let Some(state) = slot.borrow_mut().as_mut() {
                        state.dragging = Some(Dragging::Scale);
                    }
                });
                let _ = SetCapture(hwnd);
                update_slider_from_x(hwnd, x, Dragging::Scale);
            } else if point_in_rect(x, y, RESET_BUTTON) {
                reset_settings(hwnd);
            } else if point_in_rect(x, y, APPLY_BUTTON) {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, _) = mouse_position(lparam);
            let dragging =
                STATE.with(|slot| slot.borrow().as_ref().and_then(|state| state.dragging));
            if let Some(dragging) = dragging {
                update_slider_from_x(hwnd, x, dragging);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            STATE.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.dragging = None;
                }
            });
            let _ = ReleaseCapture();
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_DESTROY => {
            STATE.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.hwnd = None;
                    state.dragging = None;
                }
            });
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, _wparam, lparam),
    }
}

fn mouse_position(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 as u32 & 0xFFFF) as u16 as i16 as i32;
    let y = ((lparam.0 as u32 >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

fn point_in_slider(x: i32, y: i32, top: i32, bottom: i32) -> bool {
    x >= SLIDER_LEFT - 10 && x <= SLIDER_RIGHT + 10 && y >= top && y <= bottom
}

fn point_in_rect(x: i32, y: i32, rect: (i32, i32, i32, i32)) -> bool {
    x >= rect.0 && x <= rect.2 && y >= rect.1 && y <= rect.3
}

fn update_slider_from_x(hwnd: HWND, x: i32, dragging: Dragging) {
    let position = x.clamp(SLIDER_LEFT, SLIDER_RIGHT);
    let range = (SLIDER_RIGHT - SLIDER_LEFT) as u32;

    let values = STATE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let state = slot.as_mut()?;
        let step = (position - SLIDER_LEFT) as u32;

        match dragging {
            Dragging::Opacity => {
                state.opacity = 1 + (step * 99 / range);
            }
            Dragging::Scale => {
                state.scale = 25 + (step * 175 / range);
            }
        }

        Some((state.owner, state.opacity, state.scale))
    });

    if let Some((owner, opacity, scale)) = values {
        crate::apply_visual_settings(owner, opacity, scale);
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
    }
}

fn reset_settings(hwnd: HWND) {
    let values = STATE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let state = slot.as_mut()?;
        state.opacity = 100;
        state.scale = 100;
        Some((state.owner, state.opacity, state.scale))
    });

    if let Some((owner, opacity, scale)) = values {
        crate::apply_visual_settings(owner, opacity, scale);
    }

    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

unsafe fn draw_panel(hwnd: HWND, hdc: HDC) {
    let mut client = RECT::default();
    let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut client);

    fill(hdc, client, rgb(8, 13, 18));
    fill(
        hdc,
        RECT {
            left: 0,
            top: 0,
            right: PANEL_WIDTH,
            bottom: 3,
        },
        rgb(18, 207, 195),
    );

    text(hdc, "AnimaLite", 26, 18, rgb(235, 255, 253));
    text(hdc, "IMAGE SETTINGS", 300, 22, rgb(18, 207, 195));
    text(hdc, "Live preview", 26, 53, rgb(119, 153, 157));

    fill(
        hdc,
        RECT {
            left: 20,
            top: 76,
            right: 420,
            bottom: 166,
        },
        rgb(16, 28, 34),
    );
    text(hdc, "OPACITY", 38, 87, rgb(218, 239, 237));

    let (opacity, scale) = STATE.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|state| (state.opacity, state.scale))
            .unwrap_or((100, 100))
    });
    let opacity_text = format!("{opacity}%");
    text(hdc, &opacity_text, 360, 87, rgb(18, 207, 195));
    draw_slider(hdc, OPACITY_TRACK_Y, opacity, 1, 100);
    text(
        hdc,
        "1%  •  Almost transparent",
        38,
        143,
        rgb(119, 153, 157),
    );
    text(hdc, "100%  •  Fully visible", 268, 143, rgb(119, 153, 157));

    fill(
        hdc,
        RECT {
            left: 20,
            top: 182,
            right: 420,
            bottom: 272,
        },
        rgb(16, 28, 34),
    );
    text(hdc, "IMAGE SCALE", 38, 193, rgb(218, 239, 237));
    let scale_text = format!("{scale}%");
    text(hdc, &scale_text, 360, 193, rgb(18, 207, 195));
    draw_slider(hdc, SCALE_TRACK_Y, scale, 25, 200);
    text(hdc, "25%  •  Smaller", 38, 249, rgb(119, 153, 157));
    text(hdc, "200%  •  Larger", 294, 249, rgb(119, 153, 157));

    fill(
        hdc,
        RECT {
            left: RESET_BUTTON.0,
            top: RESET_BUTTON.1,
            right: RESET_BUTTON.2,
            bottom: RESET_BUTTON.3,
        },
        rgb(26, 43, 49),
    );
    text(hdc, "RESET", 92, 298, rgb(224, 243, 241));
    fill(
        hdc,
        RECT {
            left: APPLY_BUTTON.0,
            top: APPLY_BUTTON.1,
            right: APPLY_BUTTON.2,
            bottom: APPLY_BUTTON.3,
        },
        rgb(18, 207, 195),
    );
    text(hdc, "APPLY", 304, 298, rgb(5, 18, 20));

    text(
        hdc,
        "Aspect ratio is always preserved",
        105,
        336,
        rgb(119, 153, 157),
    );
}

unsafe fn draw_slider(hdc: HDC, y: i32, value: u32, min: u32, max: u32) {
    let ratio = (value - min) as i32 * (SLIDER_RIGHT - SLIDER_LEFT) / (max - min) as i32;
    let thumb_x = SLIDER_LEFT + ratio;

    fill(
        hdc,
        RECT {
            left: SLIDER_LEFT,
            top: y - 3,
            right: SLIDER_RIGHT,
            bottom: y + 4,
        },
        rgb(42, 61, 66),
    );
    fill(
        hdc,
        RECT {
            left: SLIDER_LEFT,
            top: y - 3,
            right: thumb_x,
            bottom: y + 4,
        },
        rgb(18, 207, 195),
    );
    fill(
        hdc,
        RECT {
            left: thumb_x - 6,
            top: y - 10,
            right: thumb_x + 7,
            bottom: y + 11,
        },
        rgb(231, 255, 252),
    );
}

unsafe fn fill(hdc: HDC, rect: RECT, color: COLORREF) {
    let brush = CreateSolidBrush(color);
    let _ = FillRect(hdc, &rect, brush);
    let _ = DeleteObject(HGDIOBJ(brush.0));
}

unsafe fn text(hdc: HDC, value: &str, x: i32, y: i32, color: COLORREF) {
    let wide: Vec<u16> = value.encode_utf16().collect();
    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, color);
    let _ = TextOutW(hdc, x, y, &wide);
}

fn rgb(red: u8, green: u8, blue: u8) -> COLORREF {
    COLORREF(red as u32 | ((green as u32) << 8) | ((blue as u32) << 16))
}
