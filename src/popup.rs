//! The small window an extension opens from its toolbar button. It closes when it loses focus.

use std::cell::{Cell, RefCell};

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::*;
use windows::core::{w, Result, HSTRING};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{ClientToScreen, GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::layout::Rect;
use crate::{engine, paint, post, with, Cmd};

struct Open {
    hwnd: HWND,
    view: Option<ICoreWebView2Controller>,
    /// Top right corner on the screen, and the page zoom of the monitor.
    at: POINT,
    dpi: i32,
}

thread_local! {
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
    /// Where the last one was and when it closed, in milliseconds.
    static CLOSED: Cell<(i32, u64)> = const { Cell::new((0, 0)) };
}

/// The page's own idea of its size, in its pixels.
const SIZE: &str = "(()=>{const h=document.documentElement,o=h.style.width;h.style.width='max-content';\
    const r=h.getBoundingClientRect(),b=document.body?document.body.getBoundingClientRect():r;\
    const s=[Math.max(r.width,b.width),Math.max(r.height,b.height)];h.style.width=o;return s})()";
/// The engine takes every view for a window of its own, so a popup asking for the current tab would
/// be given itself. This answers with the tab the user was looking at.
const CURRENT_TAB: &str = "(()=>{const t=globalThis.chrome&&chrome.tabs;if(!t||!t.query)return;const q=t.query.bind(t);\
    const ask=async i=>{if(!i||i.active!==true||i.windowId>=0)return q(i);\
    const{active,currentWindow,lastFocusedWindow,...rest}=i,own=await t.getCurrent();\
    return(await q(rest)).filter(x=>!own||x.id!==own.id).sort((a,b)=>b.lastAccessed-a.lastAccessed).slice(0,1)};\
    t.query=(i,done)=>{const p=ask(i);if(!done)return p;p.then(done)}})()";
/// The limits Chrome uses.
const MIN: f64 = 25.0;
const MAX: (f64, f64) = (800.0, 600.0);

pub fn close() {
    if let Some(hwnd) = OPEN.with(|o| o.borrow().as_ref().map(|o| o.hwnd)) {
        let _ = unsafe { DestroyWindow(hwnd) };
    }
}

/// Opens `url` under the toolbar button at `button`, or closes it if it was open there.
pub fn open(url: String, button: Rect) {
    let Some((main, dpi)) = with(|a| (a.hwnd, a.dpi)) else { return };
    let mut at = POINT { x: button.x + button.w, y: button.y + button.h + 4 * dpi / 96 };
    let _ = unsafe { ClientToScreen(main, &mut at) };
    close();
    // The click that brought us here may itself have closed it a moment ago.
    let (x, when) = CLOSED.with(Cell::get);
    if x == at.x && unsafe { GetTickCount64() }.saturating_sub(when) < 250 {
        return;
    }
    let made = unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class = WNDCLASSW {
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: w!("LightBrowserPopup"),
            ..Default::default()
        };
        RegisterClassW(&class);
        CreateWindowExW(WS_EX_TOOLWINDOW, class.lpszClassName, None, WS_POPUP | WS_CLIPCHILDREN, 0, 0, 0, 0, Some(main), None, Some(instance), None)
    };
    let Ok(hwnd) = made else { return };
    paint::round_window(hwnd);
    OPEN.with(|o| *o.borrow_mut() = Some(Open { hwnd, view: None, at, dpi }));
    place(hwnd, 300.0, 120.0);
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    engine::with_env(move |env| {
        let done = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |_, view| {
            let Some(view) = view else { return Ok(()) };
            let still = OPEN.with(|o| {
                let mut o = o.borrow_mut();
                let open = o.as_mut().filter(|o| o.hwnd == hwnd);
                open.map(|o| o.view = Some(view.clone())).is_some()
            });
            if !still {
                return unsafe { view.Close() };
            }
            start(hwnd, &view, &url)
        }));
        let _ = unsafe { env.CreateCoreWebView2Controller(hwnd, &done) };
    });
}

fn start(hwnd: HWND, view: &ICoreWebView2Controller, url: &str) -> Result<()> {
    let mut token = 0i64;
    unsafe {
        let w = view.CoreWebView2()?;
        fit(hwnd, view);
        if let Some(s) = with(|a| a.settings.clone()) {
            engine::color_scheme(&w, &s);
        }
        w.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    args.SetHandled(true)?;
                    let url = engine::text(|p| args.Uri(p));
                    if url.starts_with("https://") || url.starts_with("http://") || url.starts_with("chrome-extension://") {
                        let id = crate::add_tab(url, None);
                        // Selecting it takes the focus, which closes this window.
                        post(Cmd::ShowTab, id);
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        w.add_WindowCloseRequested(
            &WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                Ok(())
            })),
            &mut token,
        )?;
        view.add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                let mut vk = 0u32;
                if let Some(args) = args {
                    args.VirtualKey(&mut vk)?;
                    if vk == VK_ESCAPE.0 as u32 {
                        args.SetHandled(true)?;
                        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        let (page, url) = (w.clone(), HSTRING::from(url));
        w.AddScriptToExecuteOnDocumentCreated(
            &HSTRING::from(CURRENT_TAB),
            &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(move |_, _| page.Navigate(&url))),
        )?;
        view.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)?;
        // Pages build themselves after loading, so keep asking for the size.
        SetTimer(Some(hwnd), 1, 150, None);
    }
    Ok(())
}

fn fit(hwnd: HWND, view: &ICoreWebView2Controller) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut r);
        let _ = view.SetBounds(r);
    }
}

/// Sizes the window for a page of `w` by `h`, under its button and on the screen.
fn place(hwnd: HWND, w: f64, h: f64) {
    let Some((at, dpi)) = OPEN.with(|o| o.borrow().as_ref().map(|o| (o.at, o.dpi))) else { return };
    let px = |v: f64, max: f64| (v.clamp(MIN, max) * dpi as f64 / 96.0).ceil() as i32;
    let (w, h) = (px(w, MAX.0), px(h, MAX.1));
    unsafe {
        let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST), &mut m);
        let area = m.rcWork;
        let x = (at.x - w).min(area.right - w).max(area.left);
        let h = h.min((area.bottom - at.y).max(100));
        let mut now = RECT::default();
        let _ = GetWindowRect(hwnd, &mut now);
        if (now.left, now.top, now.right - now.left, now.bottom - now.top) != (x, at.y, w, h) {
            let _ = SetWindowPos(hwnd, None, x, at.y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let view = || OPEN.with(|o| o.borrow().as_ref().filter(|o| o.hwnd == hwnd).and_then(|o| o.view.clone()));
    unsafe {
        match msg {
            WM_TIMER => {
                let Some(w) = view().and_then(|v| v.CoreWebView2().ok()) else { return LRESULT(0) };
                let done = ExecuteScriptCompletedHandler::create(Box::new(move |_, json| {
                    if let Ok((w, h)) = serde_json::from_str::<(f64, f64)>(&json) {
                        if h > 0.0 && OPEN.with(|o| o.borrow().as_ref().is_some_and(|o| o.hwnd == hwnd)) {
                            place(hwnd, w, h);
                        }
                    }
                    Ok(())
                }));
                let _ = w.ExecuteScript(&HSTRING::from(SIZE), &done);
                LRESULT(0)
            }
            WM_SIZE => {
                if let Some(v) = view() {
                    fit(hwnd, &v);
                }
                LRESULT(0)
            }
            WM_ACTIVATE if wp.0 as u32 & 0xffff == WA_INACTIVE => {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                LRESULT(0)
            }
            WM_ERASEBKGND => {
                paint::background(hwnd, windows::Win32::Graphics::Gdi::HDC(wp.0 as *mut _));
                LRESULT(1)
            }
            WM_DESTROY => {
                let old = OPEN.with(|o| {
                    let mut o = o.borrow_mut();
                    if o.as_ref().is_some_and(|o| o.hwnd == hwnd) { o.take() } else { None }
                });
                if let Some(o) = &old {
                    CLOSED.with(|c| c.set((o.at.x, GetTickCount64())));
                }
                if let Some(v) = old.and_then(|o| o.view) {
                    let _ = v.Close();
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
