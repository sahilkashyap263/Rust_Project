//! AnimaLite control center — compact native Win32/GDI interface.
//! No WebView, Electron, browser runtime, or external UI framework.

use std::cell::RefCell;

use windows::core::{w, Result};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontIndirectW, CreatePen, CreateSolidBrush, DeleteObject, EndPaint, FillRect,
    InvalidateRect, RoundRect, SelectObject, SetBkMode, SetTextColor, TextOutW, FONT_CHARSET,
    FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FONT_QUALITY, HDC, HGDIOBJ, LOGFONTW, PAINTSTRUCT,
    PS_SOLID, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetClientRect, KillTimer, RegisterClassW, SetForegroundWindow,
    SetTimer, ShowWindow, CS_HREDRAW, CS_VREDRAW, SW_HIDE, SW_SHOW, WM_CLOSE, WM_DESTROY,
    WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_TIMER, WNDCLASSW,
    WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW,
};

const WINDOW_WIDTH: i32 = 980;
const WINDOW_HEIGHT: i32 = 700;
const UI_TIMER_ID: usize = 1;

// Main cards and interactive control hit boxes.
const LOAD_BUTTON: (i32, i32, i32, i32) = (704, 145, 928, 194);
const CLEAR_BUTTON: (i32, i32, i32, i32) = (704, 207, 928, 256);
const BACKGROUND_BUTTON: (i32, i32, i32, i32) = (704, 269, 928, 318);
const OVERLAY_BUTTON: (i32, i32, i32, i32) = (704, 331, 928, 380);
const PLAY_BUTTON: (i32, i32, i32, i32) = (58, 326, 170, 374);
const LOOP_BUTTON: (i32, i32, i32, i32) = (184, 326, 326, 374);
const MUTE_BUTTON: (i32, i32, i32, i32) = (340, 326, 482, 374);

const TIMELINE_LEFT: i32 = 60;
const TIMELINE_RIGHT: i32 = 632;
const TIMELINE_Y: i32 = 282;
const SETTINGS_SLIDER_LEFT: i32 = 258;
const SETTINGS_SLIDER_RIGHT: i32 = 862;
const OPACITY_Y: i32 = 526;
const SCALE_Y: i32 = 596;

#[derive(Clone, Copy)]
enum Dragging {
    Opacity,
    Scale,
    Timeline,
}

struct UiState {
    hwnd: Option<HWND>,
    overlay: HWND,
    opacity: u32,
    scale: u32,
    dragging: Option<Dragging>,
}

thread_local! {
    static STATE: RefCell<Option<UiState>> = const { RefCell::new(None) };
}

/// Opens the control center. Repeated calls bring the existing window forward.
pub fn show(overlay: HWND) -> Result<()> {
    if let Some(existing) = STATE.with(|slot| {
        let mut slot = slot.borrow_mut();
        slot.as_mut().and_then(|state| {
            state.overlay = overlay;
            state.hwnd
        })
    }) {
        unsafe {
            let _ = ShowWindow(existing, SW_SHOW);
            let _ = SetForegroundWindow(existing);
            let _ = SetTimer(Some(existing), UI_TIMER_ID, 200, None);
        }
        refresh();
        return Ok(());
    }

    let (opacity, scale) = crate::current_visual_settings();
    STATE.with(|slot| {
        *slot.borrow_mut() = Some(UiState {
            hwnd: None,
            overlay,
            opacity,
            scale,
            dragging: None,
        });
    });

    unsafe {
        let module = GetModuleHandleW(None)?;
        let instance = HINSTANCE(module.0);
        let class_name = w!("AnimaLiteControlCenter");
        let window_class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(main_window_proc),
            hInstance: instance,
            lpszClassName: class_name,
            ..Default::default()
        };

        // RegisterClassW can report that the class already exists; window creation
        // below is the operation whose failure matters to the caller.
        let _ = RegisterClassW(&window_class);

        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            class_name,
            w!("AnimaLite — Control Center"),
            WS_OVERLAPPEDWINDOW,
            120,
            80,
            WINDOW_WIDTH,
            WINDOW_HEIGHT,
            None,
            None,
            Some(instance),
            None,
        )?;

        STATE.with(|slot| {
            if let Some(state) = slot.borrow_mut().as_mut() {
                state.hwnd = Some(hwnd);
            }
        });

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetTimer(Some(hwnd), UI_TIMER_ID, 200, None);
        Ok(())
    }
}

/// Refreshes values which can also be changed by the settings panel or video player.
pub fn refresh() {
    let (opacity, scale) = crate::current_visual_settings();
    let hwnd = STATE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let state = slot.as_mut()?;
        state.opacity = opacity;
        state.scale = scale;
        state.hwnd
    });

    if let Some(hwnd) = hwnd {
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
    }
}

unsafe extern "system" fn main_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut paint);
            draw_main_window(hwnd, hdc);
            let _ = EndPaint(hwnd, &paint);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == UI_TIMER_ID => {
            if crate::video_snapshot().is_some() {
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = mouse_position(lparam);
            if video_controls_ready()
                && point_on_track(x, y, TIMELINE_LEFT, TIMELINE_RIGHT, TIMELINE_Y)
            {
                set_dragging(Dragging::Timeline);
                let _ = SetCapture(hwnd);
                update_slider_from_x(x, Dragging::Timeline);
            } else if point_on_track(x, y, SETTINGS_SLIDER_LEFT, SETTINGS_SLIDER_RIGHT, OPACITY_Y) {
                set_dragging(Dragging::Opacity);
                let _ = SetCapture(hwnd);
                update_slider_from_x(x, Dragging::Opacity);
            } else if point_on_track(x, y, SETTINGS_SLIDER_LEFT, SETTINGS_SLIDER_RIGHT, SCALE_Y) {
                set_dragging(Dragging::Scale);
                let _ = SetCapture(hwnd);
                update_slider_from_x(x, Dragging::Scale);
            } else {
                handle_button_click(x, y);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, _) = mouse_position(lparam);
            let dragging =
                STATE.with(|slot| slot.borrow().as_ref().and_then(|state| state.dragging));
            if let Some(dragging) = dragging {
                update_slider_from_x(x, dragging);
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
            let _ = KillTimer(Some(hwnd), UI_TIMER_ID);
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(Some(hwnd), UI_TIMER_ID);
            STATE.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.hwnd = None;
                    state.dragging = None;
                }
            });
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

fn set_dragging(dragging: Dragging) {
    STATE.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            state.dragging = Some(dragging);
        }
    });
}

fn handle_button_click(x: i32, y: i32) {
    let overlay = STATE.with(|slot| slot.borrow().as_ref().map(|state| state.overlay));
    let Some(overlay) = overlay else { return };

    if point_in_rect(x, y, LOAD_BUTTON) {
        crate::load_image_from_picker(overlay);
    } else if point_in_rect(x, y, CLEAR_BUTTON) {
        crate::clear_current_media(overlay);
    } else if video_controls_ready() && point_in_rect(x, y, PLAY_BUTTON) {
        crate::toggle_video_play_pause(overlay);
    } else if video_controls_ready() && point_in_rect(x, y, LOOP_BUTTON) {
        crate::toggle_video_loop(overlay);
    } else if video_controls_ready() && point_in_rect(x, y, MUTE_BUTTON) {
        crate::toggle_video_mute(overlay);
    } else if crate::has_loaded_media() && point_in_rect(x, y, BACKGROUND_BUTTON) {
        crate::toggle_checkerboard_removal(overlay);
    } else if crate::has_loaded_media() && point_in_rect(x, y, OVERLAY_BUTTON) {
        crate::toggle_overlay(overlay);
    }

    refresh();
}

fn update_slider_from_x(x: i32, dragging: Dragging) {
    let (left, right) = match dragging {
        Dragging::Timeline => (TIMELINE_LEFT, TIMELINE_RIGHT),
        Dragging::Opacity | Dragging::Scale => (SETTINGS_SLIDER_LEFT, SETTINGS_SLIDER_RIGHT),
    };
    let position = x.clamp(left, right);
    let fraction = (position - left) as f64 / (right - left) as f64;

    if matches!(dragging, Dragging::Timeline) {
        if let Some(snapshot) = crate::video_snapshot() {
            if snapshot.duration.is_finite() && snapshot.duration > 0.0 {
                crate::seek_video(snapshot.duration * fraction);
            }
        }
        refresh();
        return;
    }

    let values = STATE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let state = slot.as_mut()?;
        match dragging {
            Dragging::Opacity => state.opacity = 1 + (fraction * 99.0).round() as u32,
            Dragging::Scale => state.scale = 25 + (fraction * 175.0).round() as u32,
            Dragging::Timeline => unreachable!(),
        }
        Some((state.overlay, state.opacity, state.scale))
    });

    if let Some((overlay, opacity, scale)) = values {
        crate::apply_visual_settings(overlay, opacity, scale);
    }
    refresh();
}

fn mouse_position(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 as u32 & 0xFFFF) as u16 as i16 as i32;
    let y = ((lparam.0 as u32 >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

fn video_controls_ready() -> bool {
    crate::video_snapshot()
        .map(|snapshot| snapshot.duration.is_finite() && snapshot.duration > 0.0)
        .unwrap_or(false)
}

fn point_on_track(x: i32, y: i32, left: i32, right: i32, center_y: i32) -> bool {
    x >= left - 12 && x <= right + 12 && y >= center_y - 16 && y <= center_y + 16
}

fn point_in_rect(x: i32, y: i32, rect: (i32, i32, i32, i32)) -> bool {
    x >= rect.0 && x <= rect.2 && y >= rect.1 && y <= rect.3
}

unsafe fn draw_main_window(hwnd: HWND, hdc: HDC) {
    let mut client = RECT::default();
    let _ = GetClientRect(hwnd, &mut client);
    fill_rect(hdc, client, rgb(9, 13, 20));

    // Header
    fill_rect(
        hdc,
        RECT {
            left: 0,
            top: 0,
            right: client.right,
            bottom: 5,
        },
        rgb(45, 218, 194),
    );
    text(hdc, "AnimaLite", 30, 26, rgb(240, 248, 250), 30, true);
    text(hdc, "CONTROL CENTER", 33, 68, rgb(119, 148, 161), 11, true);

    let overlay = STATE.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|state| state.overlay)
            .unwrap_or_default()
    });
    let visible = crate::overlay_is_visible(overlay);
    draw_pill(
        hdc,
        (790, 29, 944, 66),
        if visible {
            "OVERLAY ACTIVE"
        } else {
            "OVERLAY HIDDEN"
        },
        visible,
    );

    // Main media panel
    card(hdc, (24, 100, 660, 414));
    section_label(hdc, "NOW PLAYING", 52, 134);

    let video = crate::video_snapshot();
    let loaded = crate::has_loaded_media();
    match video {
        Some(snapshot) => {
            let ready = snapshot.duration.is_finite() && snapshot.duration > 0.0;
            text(
                hdc,
                if ready { "MP4 VIDEO" } else { "LOADING VIDEO" },
                56,
                178,
                rgb(235, 245, 247),
                22,
                true,
            );
            text(
                hdc,
                if !ready {
                    "Preparing"
                } else if snapshot.paused {
                    "Paused"
                } else {
                    "Playing"
                },
                58,
                207,
                if snapshot.paused {
                    rgb(173, 185, 194)
                } else {
                    rgb(45, 218, 194)
                },
                13,
                true,
            );

            if ready {
                draw_timeline(hdc, snapshot);
            } else {
                rounded_fill(
                    hdc,
                    (
                        TIMELINE_LEFT,
                        TIMELINE_Y - 4,
                        TIMELINE_RIGHT,
                        TIMELINE_Y + 5,
                    ),
                    rgb(39, 54, 66),
                    9,
                );
            }

            draw_button(
                hdc,
                PLAY_BUTTON,
                if snapshot.paused { "PLAY" } else { "PAUSE" },
                ready,
                false,
            );
            draw_button(
                hdc,
                LOOP_BUTTON,
                if snapshot.looping {
                    "LOOP  ON"
                } else {
                    "LOOP  OFF"
                },
                ready && snapshot.looping,
                false,
            );
            draw_button(
                hdc,
                MUTE_BUTTON,
                if snapshot.muted { "MUTED" } else { "SOUND ON" },
                ready && snapshot.muted,
                false,
            );
        }
        None if loaded => {
            text(hdc, "IMAGE READY", 56, 178, rgb(235, 245, 247), 22, true);
            text(hdc, "Still image", 58, 207, rgb(45, 218, 194), 13, true);
            draw_pill(hdc, (56, 260, 190, 296), "IMAGE", true);
        }
        None => {
            text(
                hdc,
                "No media loaded",
                56,
                185,
                rgb(235, 245, 247),
                22,
                true,
            );
        }
    }

    // Quick actions panel
    card(hdc, (680, 100, 956, 414));
    section_label(hdc, "QUICK ACTIONS", 706, 134);
    draw_button(hdc, LOAD_BUTTON, "LOAD MEDIA", true, true);
    draw_button(hdc, CLEAR_BUTTON, "CLEAR MEDIA", false, true);

    let bg_enabled = crate::background_removal_enabled();
    draw_button(
        hdc,
        BACKGROUND_BUTTON,
        if bg_enabled {
            "REMOVE BG  ON"
        } else {
            "REMOVE BG  OFF"
        },
        bg_enabled,
        true,
    );
    draw_button(
        hdc,
        OVERLAY_BUTTON,
        if visible {
            "HIDE OVERLAY"
        } else {
            "SHOW OVERLAY"
        },
        visible,
        true,
    );

    // Display panel
    card(hdc, (24, 432, 956, 656));
    section_label(hdc, "DISPLAY", 52, 466);

    let (opacity, scale) = STATE.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|state| (state.opacity, state.scale))
            .unwrap_or((100, 100))
    });

    text(hdc, "OPACITY", 56, 494, rgb(229, 239, 242), 14, true);
    text(
        hdc,
        &format!("{opacity}%"),
        884,
        494,
        rgb(45, 218, 194),
        14,
        true,
    );
    draw_slider(hdc, OPACITY_Y, opacity, 1, 100);

    text(hdc, "SIZE", 56, 564, rgb(229, 239, 242), 14, true);
    text(
        hdc,
        &format!("{scale}%"),
        884,
        564,
        rgb(45, 218, 194),
        14,
        true,
    );
    draw_slider(hdc, SCALE_Y, scale, 25, 200);
}

unsafe fn draw_timeline(hdc: HDC, snapshot: crate::video::VideoSnapshot) {
    text(
        hdc,
        &format_time(snapshot.current_time),
        TIMELINE_LEFT,
        250,
        rgb(184, 201, 208),
        12,
        false,
    );
    text(
        hdc,
        &format_time(snapshot.duration),
        TIMELINE_RIGHT - 48,
        250,
        rgb(184, 201, 208),
        12,
        false,
    );

    let fraction = if snapshot.duration.is_finite() && snapshot.duration > 0.0 {
        (snapshot.current_time / snapshot.duration).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let thumb_x = TIMELINE_LEFT + ((TIMELINE_RIGHT - TIMELINE_LEFT) as f64 * fraction) as i32;
    rounded_fill(
        hdc,
        (
            TIMELINE_LEFT,
            TIMELINE_Y - 4,
            TIMELINE_RIGHT,
            TIMELINE_Y + 5,
        ),
        rgb(39, 54, 66),
        9,
    );
    rounded_fill(
        hdc,
        (
            TIMELINE_LEFT,
            TIMELINE_Y - 4,
            thumb_x.max(TIMELINE_LEFT + 1),
            TIMELINE_Y + 5,
        ),
        rgb(45, 218, 194),
        9,
    );
    rounded_fill(
        hdc,
        (thumb_x - 6, TIMELINE_Y - 10, thumb_x + 7, TIMELINE_Y + 11),
        rgb(237, 251, 249),
        12,
    );
}

fn format_time(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return "--:--".to_string();
    }
    let total = seconds.floor() as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

unsafe fn section_label(hdc: HDC, label: &str, x: i32, y: i32) {
    text(hdc, label, x, y, rgb(45, 218, 194), 11, true);
}

unsafe fn card(hdc: HDC, rect: (i32, i32, i32, i32)) {
    rounded_box(hdc, rect, rgb(17, 25, 35), rgb(37, 51, 64), 18);
}

unsafe fn draw_pill(hdc: HDC, rect: (i32, i32, i32, i32), label: &str, active: bool) {
    let (fill, border, foreground) = if active {
        (rgb(20, 60, 59), rgb(34, 132, 122), rgb(80, 230, 207))
    } else {
        (rgb(35, 43, 55), rgb(57, 68, 82), rgb(164, 180, 190))
    };
    rounded_box(hdc, rect, fill, border, 18);
    text(hdc, label, rect.0 + 13, rect.1 + 11, foreground, 10, true);
}

unsafe fn draw_button(hdc: HDC, rect: (i32, i32, i32, i32), label: &str, active: bool, wide: bool) {
    let (fill, border, foreground) = if active {
        (rgb(39, 211, 190), rgb(39, 211, 190), rgb(7, 24, 27))
    } else {
        (rgb(28, 39, 51), rgb(48, 64, 78), rgb(222, 234, 237))
    };
    rounded_box(hdc, rect, fill, border, 14);

    let text_width_estimate = label.chars().count() as i32 * if wide { 8 } else { 8 };
    let x = if wide {
        rect.0 + 18
    } else {
        rect.0 + ((rect.2 - rect.0 - text_width_estimate) / 2).max(12)
    };
    let y = rect.1 + ((rect.3 - rect.1 - 16) / 2).max(7);
    text(hdc, label, x, y, foreground, 12, true);
}

unsafe fn draw_slider(hdc: HDC, y: i32, value: u32, min: u32, max: u32) {
    let fraction = (value.saturating_sub(min)) as f64 / (max - min).max(1) as f64;
    let thumb_x = SETTINGS_SLIDER_LEFT
        + ((SETTINGS_SLIDER_RIGHT - SETTINGS_SLIDER_LEFT) as f64 * fraction) as i32;

    rounded_fill(
        hdc,
        (SETTINGS_SLIDER_LEFT, y - 4, SETTINGS_SLIDER_RIGHT, y + 5),
        rgb(42, 57, 69),
        9,
    );
    rounded_fill(
        hdc,
        (
            SETTINGS_SLIDER_LEFT,
            y - 4,
            thumb_x.max(SETTINGS_SLIDER_LEFT + 1),
            y + 5,
        ),
        rgb(45, 218, 194),
        9,
    );
    rounded_box(
        hdc,
        (thumb_x - 7, y - 11, thumb_x + 8, y + 12),
        rgb(235, 249, 248),
        rgb(235, 249, 248),
        12,
    );
}

unsafe fn rounded_box(
    hdc: HDC,
    rect: (i32, i32, i32, i32),
    fill_color: COLORREF,
    border_color: COLORREF,
    radius: i32,
) {
    let brush = CreateSolidBrush(fill_color);
    let pen = CreatePen(PS_SOLID, 1, border_color);
    let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
    let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));

    let _ = RoundRect(hdc, rect.0, rect.1, rect.2, rect.3, radius, radius);

    let _ = SelectObject(hdc, old_pen);
    let _ = SelectObject(hdc, old_brush);
    let _ = DeleteObject(HGDIOBJ(pen.0));
    let _ = DeleteObject(HGDIOBJ(brush.0));
}

unsafe fn rounded_fill(hdc: HDC, rect: (i32, i32, i32, i32), color: COLORREF, radius: i32) {
    rounded_box(hdc, rect, color, color, radius);
}

unsafe fn fill_rect(hdc: HDC, rect: RECT, color: COLORREF) {
    let brush = CreateSolidBrush(color);
    let _ = FillRect(hdc, &rect, brush);
    let _ = DeleteObject(HGDIOBJ(brush.0));
}

unsafe fn text(hdc: HDC, value: &str, x: i32, y: i32, color: COLORREF, size: i32, bold: bool) {
    let mut log_font = LOGFONTW::default();
    log_font.lfHeight = -size;
    log_font.lfWeight = if bold { 700 } else { 400 };
    log_font.lfCharSet = FONT_CHARSET(1);
    log_font.lfOutPrecision = FONT_OUTPUT_PRECISION(0);
    log_font.lfClipPrecision = FONT_CLIP_PRECISION(0);
    log_font.lfQuality = FONT_QUALITY(5);

    for (target, source) in log_font
        .lfFaceName
        .iter_mut()
        .zip("Segoe UI".encode_utf16())
    {
        *target = source;
    }

    let font = CreateFontIndirectW(&log_font);
    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, color);
    let wide: Vec<u16> = value.encode_utf16().collect();

    if !font.0.is_null() {
        let old_font = SelectObject(hdc, HGDIOBJ(font.0));
        let _ = TextOutW(hdc, x, y, &wide);
        let _ = SelectObject(hdc, old_font);
        let _ = DeleteObject(HGDIOBJ(font.0));
    } else {
        let _ = TextOutW(hdc, x, y, &wide);
    }
}

fn rgb(red: u8, green: u8, blue: u8) -> COLORREF {
    COLORREF(red as u32 | ((green as u32) << 8) | ((blue as u32) << 16))
}
