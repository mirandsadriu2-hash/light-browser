//! Starting WebView2 and wiring one web view per loaded tab.

use std::cell::Cell;

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::*;
use windows::core::{Interface, Result, BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_INVALID_STATE, E_FAIL};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::SetTimer;

use crate::{add_tab, focus_page, internal, memory, post, sleep, redraw, select_tab, set_fullscreen, shortcut, sync_address, sync_title};
use crate::{to_rect, with, Cmd, Tab};

/// A page asked for a new window. The page keeps its link to it (needed by sign-in popups).
pub struct Popup {
    args: ICoreWebView2NewWindowRequestedEventArgs,
    deferral: ICoreWebView2Deferral,
}

#[derive(Default)]
pub struct Engine {
    pub env: Option<ICoreWebView2Environment>,
    starting: bool,
    generation: u64,
    waiting: Vec<(u64, Option<Popup>)>,
    /// Other work that needs the engine.
    then: Vec<Then>,
    /// Running without extensions, because an older window of ours started the engine that way.
    pub plain: bool,
    synced: bool,
    /// Tabs waiting for another try, and how many tries were made.
    again: Vec<u64>,
    tries: u32,
}

type Then = Box<dyn FnOnce(&ICoreWebView2Environment)>;

pub fn text(get: impl FnOnce(*mut PWSTR) -> Result<()>) -> String {
    let mut p = PWSTR::null();
    let ok = get(&mut p).is_ok();
    let s = CoTaskMemPWSTR::from(p);
    if ok { s.to_string() } else { String::new() }
}

fn flag(get: impl FnOnce(*mut BOOL) -> Result<()>) -> bool {
    let mut b = BOOL(0);
    get(&mut b).is_ok() && b.as_bool()
}

pub fn source(w: &ICoreWebView2) -> String {
    text(|p| unsafe { w.Source(p) })
}

/// Gives the tab a web view, starting the shared engine first if needed.
pub fn spawn(id: u64, popup: Option<Popup>) {
    with(|a| {
        if let Some(t) = a.tab(id) {
            t.spawning = true;
            t.error = None;
        }
        a.engine.waiting.push((id, popup));
    });
    start();
}

/// Runs `f` once the engine is there, starting it if needed.
pub fn with_env(f: impl FnOnce(&ICoreWebView2Environment) + 'static) {
    with(|a| a.engine.then.push(Box::new(f)));
    start();
}

fn start() {
    let start = with(|a| {
        let start = a.engine.env.is_none() && !a.engine.starting;
        a.engine.starting |= start;
        start.then(|| (a.data_dir.clone(), a.engine.plain))
    });
    match start {
        Some(Some((dir, plain))) => {
            // Older versions gave no options at all, and even default ones count as different.
            let options = (!plain).then(|| {
                let o = CoreWebView2EnvironmentOptions::default();
                unsafe { o.set_are_browser_extensions_enabled(true) };
                ICoreWebView2EnvironmentOptions::from(o)
            });
            let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(|result, env| {
                with(|a| {
                    a.engine.starting = false;
                    a.engine.env = env.clone();
                });
                match (result, env) {
                    (Ok(()), Some(_)) => create_waiting(),
                    (r, _) => fail_waiting(&describe(r.err())),
                }
                Ok(())
            }));
            let started = unsafe {
                CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &HSTRING::from(dir.as_path()), options.as_ref(), &handler)
            };
            if let Err(e) = started {
                with(|a| a.engine.starting = false);
                fail_waiting(&describe(Some(e)));
            }
        }
        Some(None) => create_waiting(),
        None => {}
    }
}

/// Every window of one profile shares an engine, and must ask for the same options. During an
/// update an older window may still be open that asked for none; then we go without extensions.
/// The engine needs a moment to forget the refused try, so the next one comes by timer.
fn try_plain(id: u64, e: &windows::core::Error) -> bool {
    if e.code() != ERROR_INVALID_STATE.to_hresult() {
        return false;
    }
    let hwnd = with(|a| {
        if a.engine.tries >= 20 {
            return None;
        }
        a.engine.tries += 1;
        a.engine.plain = true;
        a.engine.env = None;
        a.engine.again.push(id);
        Some(a.hwnd)
    })
    .flatten();
    hwnd.is_some_and(|h| unsafe { SetTimer(Some(h), TRY_AGAIN, 250, None) } != 0)
}

/// The timer that calls `try_again`.
pub const TRY_AGAIN: usize = 2;

pub fn try_again() {
    let ids = with(|a| std::mem::take(&mut a.engine.again));
    ids.unwrap_or_default().into_iter().for_each(|id| spawn(id, None));
}

fn describe(e: Option<windows::core::Error>) -> String {
    let why = e.map(|e| e.message()).unwrap_or_default();
    format!("The WebView2 engine could not start. Check that the Microsoft Edge WebView2 Runtime is installed.\n{why}")
}

fn fail_waiting(why: &str) {
    let waiting = with(|a| {
        a.engine.then.clear();
        std::mem::take(&mut a.engine.waiting)
    });
    for (id, popup) in waiting.unwrap_or_default() {
        fail(id, popup, why);
    }
}

fn fail(id: u64, popup: Option<Popup>, why: &str) {
    if let Some(p) = popup {
        unsafe {
            let _ = p.args.SetHandled(true);
            let _ = p.deferral.Complete();
        }
    }
    with(|a| {
        if let Some(t) = a.tab(id) {
            t.spawning = false;
            t.loading = false;
            t.error = Some(why.to_string());
        }
    });
    redraw();
}

fn create_waiting() {
    let Some(Some((env, hwnd, waiting, then))) = with(|a| {
        let env = a.engine.env.clone()?;
        let e = &mut a.engine;
        Some((env, a.hwnd, std::mem::take(&mut e.waiting), std::mem::take(&mut e.then)))
    }) else {
        return;
    };
    then.into_iter().for_each(|f| f(&env));
    for (id, popup) in waiting {
        let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |result, controller| {
            match (result, controller) {
                (Ok(()), Some(c)) => ready(id, c, popup),
                (Err(e), _) if popup.is_none() && try_plain(id, &e) => {}
                (r, _) => fail(id, popup, &describe(r.err())),
            }
            Ok(())
        }));
        if let Err(e) = unsafe { env.CreateCoreWebView2Controller(hwnd, &handler) } {
            fail(id, None, &describe(Some(e)));
        }
    }
}

fn ready(id: u64, controller: ICoreWebView2Controller, popup: Option<Popup>) {
    let state = with(|a| {
        let page = to_rect(a.layout().page());
        let active = a.active == id;
        let t = a.tab(id)?;
        t.spawning = false;
        t.controller = Some(controller.clone());
        t.loading = popup.is_none();
        let url = t.url.clone();
        a.engine.tries = 0;
        Some((page, active, url))
    })
    .flatten();
    unsafe {
        let Some((page, active, url)) = state else {
            // The tab was closed while its view was starting.
            if let Some(p) = popup {
                let _ = p.args.SetHandled(true);
                let _ = p.deferral.Complete();
            }
            let _ = controller.Close();
            return;
        };
        let _ = controller.SetBounds(page);
        let _ = controller.SetIsVisible(active);
        let webview = match controller.CoreWebView2().and_then(|w| wire(id, &controller, &w).map(|_| w)) {
            Ok(w) => {
                if with(|a| !a.engine.plain && !std::mem::replace(&mut a.engine.synced, true)) == Some(true) {
                    crate::extensions::sync(&w);
                }
                w
            }
            Err(e) => {
                with(|a| a.tab(id).map(|t| t.controller = None));
                let _ = controller.Close();
                return fail(id, popup, &describe(Some(e)));
            }
        };
        match popup {
            Some(p) => {
                let _ = p.args.SetNewWindow(&webview);
                let _ = p.args.SetHandled(true);
                let _ = p.deferral.Complete();
            }
            None => {
                if webview.Navigate(&HSTRING::from(&url)).is_err() {
                    let _ = webview.Navigate(&HSTRING::from(crate::address::search_url(&url)));
                }
                if !active {
                    // Nobody is looking at it any more; let the usual countdown put it to sleep.
                    with(|a| a.tab(id).map(|t| t.left_at = memory::now()));
                }
            }
        }
        if active {
            focus_page();
        }
    }
    redraw();
}

/// Applies a change to the tab and refreshes what is on screen.
fn update(id: u64, f: impl FnOnce(&mut Tab)) {
    let active = with(|a| {
        a.tab(id).map(f);
        a.active == id
    });
    if active == Some(true) {
        sync_title();
        sync_address(false);
    }
    redraw();
}

unsafe fn wire(id: u64, controller: &ICoreWebView2Controller, w: &ICoreWebView2) -> Result<()> {
    let mut token = 0i64;
    let t = &mut token as *mut i64;
    let generation = with(|a| a.engine.generation).unwrap_or(0);

    w.add_NavigationStarting(
        &NavigationStartingEventHandler::create(Box::new(move |_, args| {
            let to = args.map(|a| text(|p| a.Uri(p))).unwrap_or_default();
            update(id, |t| {
                t.loading = true;
                t.came_back &= same_page(&to, &t.url);
                t.heading = to;
                t.blocked = 0;
            });
            Ok(())
        })),
        t,
    )?;
    w.add_ContentLoading(
        &ContentLoadingEventHandler::create(Box::new(move |w, _| {
            if let Some(w) = w {
                let url = source(&w);
                let script = with(|a| if a.settings.block_ads { a.blocker.hiding_script(&url) } else { None });
                if let Some(Some(js)) = script {
                    let _ = w.ExecuteScript(&HSTRING::from(js), None);
                }
            }
            // A new document: nothing typed and no call yet.
            update(id, |t| {
                t.unsaved = 0;
                t.calls = 0;
            });
            Ok(())
        })),
        t,
    )?;
    w.add_NavigationCompleted(
        &NavigationCompletedEventHandler::create(Box::new(move |w, args| {
            let loaded = args.is_some_and(|a| flag(|b| a.IsSuccess(b)));
            with(|a| {
                let Some((url, title)) = a.tab(id).map(|t| (t.url.clone(), t.title.clone())) else { return };
                if loaded && !url.starts_with(internal::ORIGIN) {
                    let _ = a.store.visit(&url, &title);
                }
            });
            let mut after = (None, false);
            update(id, |t| {
                t.loading = false;
                after = (t.scroll.take(), std::mem::take(&mut t.reset_history));
            });
            let Some(w) = w else { return Ok(()) };
            if let Some((x, y)) = after.0.filter(|&(x, y)| x > 0.0 || y > 0.0) {
                // Pages that build themselves need a moment before they are tall enough.
                let js = format!(
                    "(()=>{{let n=0,stop=false;addEventListener('wheel',()=>stop=true,{{once:true}});\
                     const go=()=>{{if(stop)return;scrollTo({x},{y});if(Math.abs(scrollY-{y})>2&&++n<20)setTimeout(go,150)}};go()}})()"
                );
                w.ExecuteScript(&HSTRING::from(js), None)?;
            }
            if after.1 {
                let view = w.clone();
                w.CallDevToolsProtocolMethod(
                    windows::core::w!("Page.resetNavigationHistory"),
                    windows::core::w!("{}"),
                    &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |_, _| {
                        history_changed(id, &view);
                        Ok(())
                    })),
                )?;
            }
            Ok(())
        })),
        t,
    )?;
    w.add_SourceChanged(
        &SourceChangedEventHandler::create(Box::new(move |w, args| {
            let in_page = args.is_some_and(|a| {
                let mut new = BOOL(1);
                a.IsNewDocument(&mut new).is_ok() && !new.as_bool()
            });
            if let Some(w) = w {
                let url = source(&w);
                if in_page && !url.starts_with(internal::ORIGIN) {
                    // Sites like YouTube change page without a full load. The title follows shortly.
                    with(|a| a.store.visit(&url, ""));
                }
                update(id, |t| t.url = url);
            }
            Ok(())
        })),
        t,
    )?;
    w.add_DocumentTitleChanged(
        &DocumentTitleChangedEventHandler::create(Box::new(move |w, _| {
            if let Some(w) = w {
                let title = text(|p| w.DocumentTitle(p));
                let url = source(&w);
                with(|a| a.store.set_title(&url, &title));
                update(id, |t| t.title = title);
            }
            Ok(())
        })),
        t,
    )?;
    w.add_HistoryChanged(
        &HistoryChangedEventHandler::create(Box::new(move |w, _| {
            if let Some(w) = w {
                history_changed(id, &w);

            }
            Ok(())
        })),
        t,
    )?;
    w.add_NewWindowRequested(
        &NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else { return Ok(()) };
            if !flag(|b| args.IsUserInitiated(b)) {
                // Popup blocker: nobody clicked anything.
                return args.SetHandled(true);
            }
            let url = text(|p| args.Uri(p));
            // Ctrl+click that the page script did not see, such as inside nested frames.
            if GetKeyState(VK_CONTROL.0 as i32) < 0 && GetKeyState(VK_SHIFT.0 as i32) >= 0 && url.starts_with("http") {
                add_tab(url, Some(id));
                redraw();
                return args.SetHandled(true);
            }
            let deferral = args.GetDeferral()?;
            let new = add_tab(url, Some(id));
            // Mark it first, so selecting it does not start a second, unlinked view.
            spawn(new, Some(Popup { args, deferral }));
            select_tab(new);
            Ok(())
        })),
        t,
    )?;
    w.add_WindowCloseRequested(
        &WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
            post(Cmd::CloseTabId, id);
            Ok(())
        })),
        t,
    )?;
    w.add_ContainsFullScreenElementChanged(
        &ContainsFullScreenElementChangedEventHandler::create(Box::new(move |w, _| {
            if let Some(w) = w {
                if with(|a| a.active == id) == Some(true) {
                    set_fullscreen(flag(|b| w.ContainsFullScreenElement(b)));
                }
            }
            Ok(())
        })),
        t,
    )?;
    w.add_ProcessFailed(
        &ProcessFailedEventHandler::create(Box::new(move |_, args| {
            let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
            if let Some(args) = args {
                args.ProcessFailedKind(&mut kind)?;
                // A crashed page shows its own error; a crashed engine takes every tab with it.
                if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED {
                    post(Cmd::EngineLost, generation);
                }
            }
            Ok(())
        })),
        t,
    )?;
    controller.add_AcceleratorKeyPressed(
        &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else { return Ok(()) };
            let (mut kind, mut vk) = (COREWEBVIEW2_KEY_EVENT_KIND::default(), 0u32);
            args.KeyEventKind(&mut kind)?;
            args.VirtualKey(&mut vk)?;
            if kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN || kind == COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN {
                if let Some((cmd, arg)) = shortcut(vk) {
                    args.SetHandled(true)?;
                    post(cmd, arg);
                }
            }
            Ok(())
        })),
        t,
    )?;
    let key = random_key();
    w.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(include_str!("page.js").replace("__KEY__", &key)), None)?;
    let frame_key = key.clone();
    w.add_WebMessageReceived(
        &WebMessageReceivedEventHandler::create(Box::new(move |w, args| {
            if let Some(args) = args {
                let msg = text(|p| args.TryGetWebMessageAsString(p));
                if msg.starts_with(&key) {
                    if let (Some(answer), Some(w)) = (page_message(id, &key, &msg), w) {
                        w.PostWebMessageAsJson(&HSTRING::from(answer))?;
                    }
                } else if text(|p| args.Source(p)).starts_with(internal::ORIGIN) {
                    internal::message(id, &msg);
                }
            }
            Ok(())
        })),
        t,
    )?;
    w.AddWebResourceRequestedFilter(
        &HSTRING::from(format!("{}*", internal::ORIGIN)),
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
    )?;
    if let Some(s) = with(|a| a.settings.clone()) {
        configure(w, &s)?;
    }
    w.add_WebResourceRequested(
        &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else { return Ok(()) };
            let url = text(|p| args.Request()?.Uri(p));
            let Some(Some(env)) = with(|a| a.engine.env.clone()) else { return Ok(()) };
            if url.starts_with(internal::ORIGIN) {
                return args.SetResponse(&internal::response(&env, &url)?);
            }
            let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
            args.ResourceContext(&mut context)?;
            let block = with(|a| {
                let t = a.tabs.iter_mut().find(|t| t.id == id)?;
                if !a.settings.block_ads || (context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT && same_page(&url, &t.heading)) {
                    return None;
                }
                let block = a.blocker.blocks(&url, &t.url, request_kind(context));
                t.blocked += block as u32;
                Some(block)
            });
            if block == Some(Some(true)) {
                args.SetResponse(&env.CreateWebResourceResponse(None, 403, windows::core::w!("Blocked"), PCWSTR::null())?)?;
            }
            Ok(())
        })),
        t,
    )?;
    w.cast::<ICoreWebView2_4>()?.add_FrameCreated(
        &FrameCreatedEventHandler::create(Box::new(move |_, args| {
            let key = frame_key.clone();
            let mut token = 0i64;
            args.ok_or(E_FAIL)?.Frame()?.cast::<ICoreWebView2Frame2>()?.add_WebMessageReceived(
                &FrameWebMessageReceivedEventHandler::create(Box::new(move |f, args| {
                    if let Some(args) = args {
                        let answer = page_message(id, &key, &text(|p| args.TryGetWebMessageAsString(p)));
                        if let (Some(answer), Some(f)) = (answer, f) {
                            f.cast::<ICoreWebView2Frame2>()?.PostWebMessageAsJson(&HSTRING::from(answer))?;
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )
        })),
        t,
    )?;
    w.cast::<ICoreWebView2_8>()?.add_IsDocumentPlayingAudioChanged(
        &IsDocumentPlayingAudioChangedEventHandler::create(Box::new(move |w, _| {
            if let Some(w) = w {
                let on = flag(|b| w.cast::<ICoreWebView2_8>()?.IsDocumentPlayingAudio(b));
                update(id, |t| {
                    t.audio = on;
                    // The countdown starts when the sound stops.
                    t.left_at = memory::now();
                });
            }
            Ok(())
        })),
        t,
    )?;
    w.cast::<ICoreWebView2_15>()?.add_FaviconChanged(
        &FaviconChangedEventHandler::create(Box::new(move |w, _| {
            let Some(w) = w else { return Ok(()) };
            let url = source(&w);
            let Some(site) = crate::blocker::site(&url).filter(|_| !url.starts_with(internal::ORIGIN)) else { return Ok(()) };
            let site = site.to_string();
            if text(|p| w.cast::<ICoreWebView2_15>()?.FaviconUri(p)).is_empty() {
                // The engine would hand out a plain globe; keep the logo we have.
                return Ok(());
            }
            let done = GetFaviconCompletedHandler::create(Box::new(move |_, stream| {
                let png = stream.map(|s| read_all(&s)).unwrap_or_default();
                if png.starts_with(b"\x89PNG") {
                    with(|a| {
                        let _ = a.store.save_icon(&site, &png);
                        a.icons.remove(&site);
                    });
                    redraw();
                }
                Ok(())
            }));
            w.cast::<ICoreWebView2_15>()?.GetFavicon(COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG, &done)
        })),
        t,
    )?;
    w.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
        &DownloadStartingEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                watch_download(id, &args.DownloadOperation()?)?;
            }
            Ok(())
        })),
        t,
    )?;
    Ok(())
}

/// Websites and our own pages see this as the preferred colours. Older engines lack it.
pub fn color_scheme(w: &ICoreWebView2, s: &crate::settings::Settings) {
    let scheme = match s.theme.as_str() {
        "light" => COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT,
        "dark" => COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK,
        _ => COREWEBVIEW2_PREFERRED_COLOR_SCHEME_AUTO,
    };
    let _ = unsafe { w.cast::<ICoreWebView2_13>().and_then(|w| w.Profile()?.SetPreferredColorScheme(scheme)) };
}

/// Applies the settings that live inside the engine.
pub fn configure(w: &ICoreWebView2, s: &crate::settings::Settings) -> Result<()> {
    let all = windows::core::w!("*");
    unsafe {
        // Without blocking, requests do not have to pass through us at all.
        let _ = w.RemoveWebResourceRequestedFilter(all, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL);
        if s.block_ads {
            w.AddWebResourceRequestedFilter(all, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?;
        }
        color_scheme(w, s);
        w.Settings()?.cast::<ICoreWebView2Settings4>()?.SetIsPasswordAutosaveEnabled(s.save_passwords)
    }
}

/// Deletes cookies, cache, site data and saved passwords.
pub fn clear_site_data(id: u64) {
    let Some(Some(w)) = with(|a| a.tab(id).and_then(|t| t.webview())) else { return };
    let done = ClearBrowsingDataCompletedHandler::create(Box::new(move |r| {
        let text = if r.is_ok() { "Cookies, cache and saved passwords were deleted." } else { "Could not delete everything. Try again." };
        internal::finished(id, text);
        Ok(())
    }));
    let _ = (|| unsafe { w.cast::<ICoreWebView2_13>()?.Profile()?.cast::<ICoreWebView2Profile2>()?.ClearBrowsingDataAll(&done) })();
}

/// Reads a small stream; anything over 200 KB is no site logo.
fn read_all(s: &windows::Win32::System::Com::IStream) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let mut n = 0u32;
        let r = unsafe { s.Read(buf.as_mut_ptr() as *mut _, buf.len() as u32, Some(&mut n)) };
        if r.is_err() || n == 0 {
            return out;
        }
        out.extend_from_slice(&buf[..n as usize]);
        if out.len() > 200_000 {
            return Vec::new();
        }
    }
}

fn same_page(a: &str, b: &str) -> bool {
    a.split('#').next() == b.split('#').next()
}

fn request_kind(c: COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> &'static str {
    match c {
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT => "sub_frame",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET => "stylesheet",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE => "image",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA => "media",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT => "font",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT => "script",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST
        | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH
        | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_EVENT_SOURCE => "xmlhttprequest",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_WEBSOCKET => "websocket",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_PING => "ping",
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_CSP_VIOLATION_REPORT => "csp_report",
        _ => "other",
    }
}

unsafe fn history_changed(id: u64, w: &ICoreWebView2) {
    let (back, forward) = (flag(|b| w.CanGoBack(b)), flag(|b| w.CanGoForward(b)));
    update(id, |t| {
        t.engine_back = back;
        t.engine_forward = forward;
        if back && !t.reset_history {
            // Went somewhere new, so the old "forward" pages are gone, as in any browser.
            t.forward.clear();
        }
    });
}

fn random_key() -> String {
    use std::hash::{BuildHasher, RandomState};
    // Each RandomState is seeded from the system's secure random source.
    format!("{:016x}{:016x}:", RandomState::new().hash_one(1), RandomState::new().hash_one(2))
}

/// A message from page.js, and the JSON to answer with, if any. Pages can send messages too, but
/// do not know the key. Pages can read the answer, so it must never contain the key.
fn page_message(id: u64, key: &str, msg: &str) -> Option<String> {
    let msg = msg.strip_prefix(key)?;
    match msg.split_at_checked(1) {
        Some(("+", _)) => update(id, |t| t.unsaved += 1),
        Some(("-", _)) => update(id, |t| t.unsaved = (t.unsaved - 1).max(0)),
        Some(("c", _)) => update(id, |t| t.calls += 1),
        Some(("x", _)) => update(id, |t| {
            t.calls = (t.calls - 1).max(0);
            t.left_at = memory::now();
        }),
        Some(("?", ask)) => {
            let (url, dur) = ask.split_once('\n')?;
            let dur = dur.parse().ok()?;
            let (pos, back) = with(|a| (a.store.video(url, dur), a.tab(id).is_some_and(|t| t.came_back)))?;
            return Some(serde_json::json!({ "lbVideo": url, "pos": pos, "back": back }).to_string());
        }
        Some(("v", at)) => {
            let mut parts = at.split('\n');
            let (url, dur, pos) = (parts.next()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
            with(|a| a.store.save_video(url, dur, pos));
        }
        Some(("i", _)) => post(Cmd::InstallFromStore, id),
        Some((">", link)) => {
            let (url, title) = link.split_once('\n').unwrap_or((link, ""));
            if url.starts_with("http://") || url.starts_with("https://") {
                let new = add_tab(url.to_string(), Some(id));
                let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
                update(new, |t| t.title = title);
            }
        }
        _ => {}
    }
    None
}

pub fn set_low_memory(c: &ICoreWebView2Controller, low: bool) {
    let level = if low { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW } else { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL };
    if let Ok(w) = unsafe { c.CoreWebView2() }.and_then(|w| w.cast::<ICoreWebView2_19>()) {
        let _ = unsafe { w.SetMemoryUsageTargetLevel(level) };
    }
}

/// Saves scroll position and history, then asks the engine to pause the page. The engine
/// refuses while a page is in use, and such a tab is never unloaded either.
pub fn freeze(id: u64) {
    let view = with(|a| {
        let t = a.tab(id)?;
        // Also covers a hung page that never answers.
        t.retry_at = memory::now() + 30;
        t.webview()
    })
    .flatten();
    let Some(w) = view else { return };
    let w2 = w.clone();
    let scroll = ExecuteScriptCompletedHandler::create(Box::new(move |_, json| {
        let pos: Option<(f64, f64)> = serde_json::from_str(&json).ok();
        with(|a| a.tab(id).map(|t| t.scroll = pos));
        let w3 = w2.clone();
        let history = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |_, json| {
            save_history(id, &json);
            suspend(id, &w3)
        }));
        unsafe {
            w2.CallDevToolsProtocolMethod(
                windows::core::w!("Page.getNavigationHistory"),
                windows::core::w!("{}"),
                &history,
            )
        }
    }));
    let _ = unsafe { w.ExecuteScript(windows::core::w!("[scrollX,scrollY]"), &scroll) };
}

fn save_history(id: u64, json: &str) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else { return };
    let urls: Vec<String> = v["entries"]
        .as_array()
        .map(|e| e.iter().filter_map(|e| e["url"].as_str().map(String::from)).collect())
        .unwrap_or_default();
    let now = v["currentIndex"].as_u64().unwrap_or(0) as usize;
    with(|a| a.tab(id).map(|t| t.pending_history = Some((urls, now))));
}

/// Thaws a page that stays in the background.
pub fn resume(c: &ICoreWebView2Controller) {
    // Fails harmlessly if the page was not frozen.
    let _ = unsafe { c.CoreWebView2().and_then(|w| w.cast::<ICoreWebView2_3>()?.Resume()) };
    set_low_memory(c, false);
}

fn suspend(id: u64, w: &ICoreWebView2) -> Result<()> {
    // Freezing takes a moment; the user may have come back or chosen "Keep active" meanwhile.
    let kept = move || with(|a| a.tab(id).is_some_and(|t| t.keep)) == Some(true);
    if with(|a| a.active == id) != Some(false) || kept() {
        return Ok(());
    }
    let done = TrySuspendCompletedHandler::create(Box::new(move |r, frozen| {
        let left = with(|a| a.active != id) == Some(true);
        if left && kept() {
            crate::wake(id);
        } else if left && r.is_ok() && frozen {
            update(id, |t| {
                t.stage = sleep::Stage::Frozen;
                t.retry_at = 0;
            });
        }
        Ok(())
    }));
    unsafe { w.cast::<ICoreWebView2_3>()?.TrySuspend(&done) }
}

/// Counts running downloads per tab, so closing one can warn first.
unsafe fn watch_download(id: u64, op: &ICoreWebView2DownloadOperation) -> Result<()> {
    let running = Cell::new(true);
    update(id, |t| t.downloads += 1);
    let mut token = 0i64;
    op.add_StateChanged(
        &StateChangedEventHandler::create(Box::new(move |op, _| {
            let mut state = COREWEBVIEW2_DOWNLOAD_STATE::default();
            op.ok_or(E_FAIL)?.State(&mut state)?;
            let now = state == COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS;
            // Pausing and resuming flips the state back and forth.
            if running.replace(now) != now {
                update(id, |t| t.downloads = if now { t.downloads + 1 } else { t.downloads.saturating_sub(1) });
            }
            Ok(())
        })),
        &mut token,
    )
}

/// After an engine crash: drop the dead views. Tabs reload when selected.
/// Every tab reports the same crash, so only the first report for a `generation` counts.
pub fn reset(generation: u64) -> bool {
    let dead = with(|a| {
        if a.engine.generation != generation {
            return None;
        }
        a.engine.generation += 1;
        let mut dead = Vec::new();
        for t in &mut a.tabs {
            t.came_back |= t.controller.is_some();
            dead.extend(t.controller.take());
            t.loading = false;
            t.downloads = 0;
            t.engine_back = false;
            t.engine_forward = false;
            t.stage = Default::default();
            t.audio = false;
        }
        Some((dead, a.engine.env.take()))
    })
    .flatten();
    let Some((dead, _env)) = dead else { return false };
    for c in dead {
        let _ = unsafe { c.Close() };
    }
    true
}