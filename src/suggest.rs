//! The list under the address field: earlier searches and pages matching what is being typed.
//! A small window of its own, because pages are drawn above everything in the main one. It never
//! takes the keyboard focus.

use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{ClientToScreen, InvalidateRect};
use windows::Win32::UI::Controls::{EM_SETMODIFY, EM_SETSEL, WM_MOUSELEAVE};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::layout::Rect;
use crate::store::Suggestion;
use crate::{address, load_and_show, paint, with, App};

#[derive(Default)]
pub struct List {
    hwnd: HWND,
    pub items: Vec<Suggestion>,
    /// Chosen with the arrow keys.
    pub chosen: Option<usize>,
    pub hover: Option<usize>,
    /// The pointer is on that row's remove button.
    pub on_remove: bool,
    /// What the user typed, to return to when moving above the first row.
    typed: String,
}

pub const LIMIT: usize = 8;

fn px(a: &App, v: i32) -> i32 {
    v * a.dpi / 96
}

pub fn row(a: &App, i: usize, width: i32) -> Rect {
    let h = px(a, 34);
    Rect { x: px(a, 5), y: px(a, 5) + h * i as i32, w: width - px(a, 10), h }
}

pub fn remove_button(a: &App, i: usize, width: i32) -> Rect {
    let r = row(a, i, width);
    let s = px(a, 24);
    Rect { x: r.x + r.w - s - px(a, 6), y: r.y + (r.h - s) / 2, w: s, h: s }
}

pub fn create(owner: HWND, instance: HINSTANCE) {
    unsafe {
        let class = WNDCLASSW {
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: w!("LightBrowserList"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let made = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, class.lpszClassName, None, WS_POPUP, 0, 0, 0, 0,
            Some(owner), None, Some(instance), None,
        );
        if let Ok(hwnd) = made {
            paint::round_window(hwnd);
            with(|a| a.list.hwnd = hwnd);
        }
    }
}

/// Shows what matches, or hides the list if nothing does.
pub fn update(typed: &str) {
    let place = with(|a| {
        a.list.items = a.store.suggest(typed.trim(), LIMIT).unwrap_or_default();
        a.list.chosen = None;
        a.list.hover = None;
        a.list.typed = typed.to_string();
        if a.list.items.is_empty() || a.fullscreen.is_some() {
            a.list.items.clear();
            return None;
        }
        let field = a.layout().address();
        let height = px(a, 10) + px(a, 34) * a.list.items.len() as i32;
        let width = field.w.max(px(a, 420)).min(a.layout().width - field.x);
        Some((a.hwnd, a.list.hwnd, POINT { x: field.x, y: field.y + field.h + px(a, 5) }, width, height))
    });
    match place {
        Some(Some((main, list, mut at, w, h))) => unsafe {
            let _ = ClientToScreen(main, &mut at);
            let _ = SetWindowPos(list, Some(HWND_TOP), at.x, at.y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let _ = InvalidateRect(Some(list), None, false);
        },
        _ => hide(),
    }
}

pub fn hide() {
    let list = with(|a| {
        a.list.items.clear();
        a.list.chosen = None;
        a.list.hwnd
    });
    if let Some(h) = list.filter(|h| !h.is_invalid()) {
        let _ = unsafe { ShowWindow(h, SW_HIDE) };
    }
}

fn address_of(s: &Suggestion) -> String {
    s.url.clone().unwrap_or_else(|| address::search_url(&s.text))
}

/// Arrow keys, Enter and Escape while the list is open. True if used.
pub fn key(edit: HWND, key: VIRTUAL_KEY) -> bool {
    let Some(n) = with(|a| a.list.items.len()).filter(|n| *n > 0) else { return false };
    match key {
        VK_DOWN | VK_UP => {
            let text = with(|a| {
                // One extra stop for the user's own text.
                let now = a.list.chosen.map_or(0, |i| i + 1);
                let next = if key == VK_DOWN { (now + 1) % (n + 1) } else { (now + n) % (n + 1) };
                a.list.chosen = next.checked_sub(1);
                match a.list.chosen {
                    Some(i) => {
                        let s = &a.list.items[i];
                        s.url.clone().unwrap_or_else(|| s.text.clone())
                    }
                    None => a.list.typed.clone(),
                }
            });
            crate::set_address_text(edit, &text.unwrap_or_default());
            unsafe {
                SendMessageW(edit, EM_SETSEL, Some(WPARAM(i32::MAX as usize)), Some(LPARAM(i32::MAX as isize)));
                SendMessageW(edit, EM_SETMODIFY, Some(WPARAM(1)), None);
            }
            repaint();
            true
        }
        VK_RETURN => match with(|a| a.list.chosen.map(|i| address_of(&a.list.items[i]))).flatten() {
            Some(url) => {
                load_and_show(url, false);
                true
            }
            None => false,
        },
        VK_ESCAPE => {
            hide();
            true
        }
        _ => false,
    }
}

fn repaint() {
    if let Some(h) = with(|a| a.list.hwnd) {
        let _ = unsafe { InvalidateRect(Some(h), None, false) };
    }
}

fn under(hwnd: HWND, l: LPARAM) -> Option<(usize, bool)> {
    let (x, y) = crate::point(l);
    let mut r = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut r) };
    with(|a| {
        (0..a.list.items.len())
            .find(|&i| row(a, i, r.right).contains(x, y))
            .map(|i| (i, remove_button(a, i, r.right).contains(x, y)))
    })
    .flatten()
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_PAINT => {
                paint::paint_list(hwnd);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_MOUSEMOVE | WM_MOUSELEAVE => {
                let at = if msg == WM_MOUSEMOVE { under(hwnd, lp) } else { None };
                let changed = with(|a| {
                    let new = (at.map(|x| x.0), at.is_some_and(|x| x.1));
                    let old = (a.list.hover, a.list.on_remove);
                    (a.list.hover, a.list.on_remove) = new;
                    old != new
                });
                if changed == Some(true) {
                    repaint();
                }
                if msg == WM_MOUSEMOVE {
                    let mut t = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut t);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP | WM_MBUTTONUP => {
                match under(hwnd, lp) {
                    Some((i, true)) => {
                        let typed = with(|a| {
                            let s = a.list.items.get(i).cloned()?;
                            let _ = match &s.url {
                                Some(url) => a.store.forget(url),
                                None => a.store.forget_search(&s.text),
                            };
                            Some(a.list.typed.clone())
                        });
                        if let Some(Some(t)) = typed {
                            update(&t);
                        }
                    }
                    Some((i, false)) => {
                        let url = with(|a| a.list.items.get(i).map(address_of)).flatten();
                        if let Some(url) = url {
                            load_and_show(url, msg == WM_MBUTTONUP || GetKeyState(VK_CONTROL.0 as i32) < 0);
                        }
                    }
                    None => {}
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
