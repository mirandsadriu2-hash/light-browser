#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! A small browser: native Win32 window, pages drawn by the WebView2 engine.
//!
//! Everything runs on one thread. State lives in `APP`; WebView2 and Win32 calls can call
//! straight back into us, so never hold a borrow of `APP` across one. Copy what you need out
//! of `with(..)` first, then make the call.

mod address;
mod ai;
mod blocker;
mod engine;
mod extensions;
mod glass;
mod import;
mod internal;
mod layout;
mod mcp;
mod memory;
mod paint;
mod popup;
mod settings;
mod sleep;
mod store;
mod suggest;
mod taskbar;
mod update;

use std::cell::RefCell;
use std::path::PathBuf;

use layout::{Hit, Layout, Rect};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::core::{w, Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    SetWindowTheme, EM_GETMODIFY, EM_GETSEL, EM_SETCUEBANNER, EM_SETMODIFY, EM_SETSEL, TOOLTIPS_CLASSW, TTF_SUBCLASS,
    TTM_ADDTOOLW, TTM_DELTOOLW, TTM_ENUMTOOLSW, TTM_GETTOOLCOUNT, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW, WM_MOUSELEAVE,
};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const APP_NAME: &str = "Light Browser";
pub const DB_FILE: &str = "browser.db";

pub struct Tab {
    pub id: u64,
    pub title: String,
    pub url: String,
    /// `None` until the tab first loads a page, so an unused tab costs almost nothing.
    pub controller: Option<ICoreWebView2Controller>,
    pub spawning: bool,
    pub loading: bool,
    pub engine_back: bool,
    pub engine_forward: bool,
    pub downloads: u32,
    pub error: Option<String>,
    /// The tab whose link or script opened this one.
    pub parent: Option<u64>,
    pub pinned: bool,
    /// "Keep active" is on: it never sleeps.
    pub keep: bool,
    /// AI apps may use this tab.
    pub ai: bool,
    pub ai_used: u64,
    /// Drawn outside the window so AI can work in it.
    pub ai_shown: bool,
    /// Where the current page load is heading; tells it apart from frames.
    pub heading: String,
    pub blocked: u32,
    pub stage: sleep::Stage,
    /// When the user switched away, in seconds.
    pub left_at: u64,
    /// The engine would not freeze it; do not ask again before this time.
    pub retry_at: u64,
    pub audio: bool,
    /// Documents in this tab with a live call, camera or microphone.
    pub calls: i32,
    /// Documents in this tab holding typed text.
    pub unsaved: i32,
    /// Saved when frozen, because unloading drops the engine's own copy.
    pub back: Vec<String>,
    pub forward: Vec<String>,
    pub scroll: Option<(f64, f64)>,
    /// This page was open before: it slept, crashed or was restored.
    pub came_back: bool,
    /// The engine's history at freeze time: addresses and the current position.
    pub pending_history: Option<(Vec<String>, usize)>,
    /// `back`/`forward` were just used, so the engine's own history must be cleared after loading.
    pub reset_history: bool,
}

impl Tab {
    pub fn webview(&self) -> Option<ICoreWebView2> {
        self.controller.as_ref().and_then(|c| unsafe { c.CoreWebView2() }.ok())
    }
    pub fn can_back(&self) -> bool {
        self.engine_back || !self.back.is_empty()
    }
    pub fn can_forward(&self) -> bool {
        self.engine_forward || !self.forward.is_empty()
    }
    /// Has a page to show but is not using RAM for it.
    pub fn asleep(&self) -> bool {
        self.controller.is_none() && !self.spawning && !self.url.is_empty() && self.error.is_none()
    }
    pub fn label(&self) -> &str {
        match (self.title.is_empty(), self.url.is_empty()) {
            (false, _) => &self.title,
            (true, false) => &self.url,
            (true, true) => "New tab",
        }
    }
}

pub struct App {
    pub hwnd: HWND,
    pub edit: HWND,
    pub dpi: i32,
    pub tabs: Vec<Tab>,
    pub active: u64,
    next_id: u64,
    pub hover: Option<Hit>,
    /// Window button held down.
    pressed: Option<Hit>,
    pub fullscreen: Option<(WINDOW_STYLE, WINDOWPLACEMENT)>,
    closed: Vec<String>,
    pub data_dir: PathBuf,
    pub engine: engine::Engine,
    pub fonts: paint::Fonts,
    pub timing: sleep::Timing,
    pub ram_mb: u64,
    pub store: store::Store,
    pub settings: settings::Settings,
    pub blocker: blocker::Blocker,
    /// This window's row of saved tabs, and what it last held.
    pub session: Option<i64>,
    session_key: String,
    /// The active page is bookmarked.
    pub starred: bool,
    /// Widths of the quick access and extension buttons.
    pub quick: Vec<i32>,
    /// Window that shows the names of the symbols.
    tip: HWND,
    pub extensions: Vec<extensions::Extension>,
    /// The extension being fetched from the store.
    pub getting: Option<String>,
    pub updater: update::Updater,
    /// Start again once this window is closed.
    restart: bool,
    /// The tab on screen shows an extension in the store.
    installable: bool,
    pub list: suggest::List,
    pub shortcuts: Vec<store::Shortcut>,
    /// Site logos already decoded; `None` for sites without one.
    pub icons: std::collections::HashMap<String, Option<paint::Icon>>,
    /// What the user typed, before completion added to it.
    typed: String,
    /// Offered completion: text shown and address to open.
    suggestion: Option<(String, String)>,
    /// We are changing the address box ourselves.
    setting_text: bool,
}

impl App {
    pub fn tab(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }
    /// Those with a button.
    pub fn shown_extensions(&self) -> impl Iterator<Item = &extensions::Extension> {
        self.extensions.iter().filter(|e| e.info.on)
    }
    pub fn active_index(&self) -> usize {
        self.tabs.iter().position(|t| t.id == self.active).unwrap_or(0)
    }
    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active_index())
    }
    pub fn layout(&self) -> Layout {
        let mut r = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &mut r) };
        Layout {
            dpi: self.dpi,
            width: r.right,
            height: r.bottom,
            tabs: self.tabs.len(),
            fullscreen: self.fullscreen.is_some(),
            shortcuts: if self.active_tab().is_some_and(|t| t.url.is_empty()) { self.shortcuts.len() } else { 0 },
            install: self.installable,
        }
    }
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Short access to the state. Do not call Win32 or WebView2 functions that can re-enter from `f`.
pub fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.borrow_mut().as_mut().map(f))
}

pub fn to_rect(r: Rect) -> RECT {
    RECT { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h }
}

// ---- commands -------------------------------------------------------------------------------

pub const WM_COMMAND_ID: u32 = WM_APP + 1;
/// An import thread finished: tab id in wparam, boxed String in lparam.
pub const WM_IMPORTED: u32 = WM_APP + 2;
/// Ad lists are ready: boxed Vec<u8> in lparam.
const WM_FILTERS: u32 = WM_APP + 3;
/// An AI request: boxed `ai::Job` in lparam.
pub const WM_AI: u32 = WM_APP + 4;
/// Looks up Windows' own light or dark setting again.
const WM_WINDOWS_THEME: u32 = WM_APP + 5;
/// An extension was unpacked, or not: tab id in wparam, boxed result in lparam.
pub const WM_EXTENSION: u32 = WM_APP + 6;
/// Shows a message: boxed String in lparam.
pub const WM_TELL: u32 = WM_APP + 7;
/// Done looking for a new version: asking tab in wparam, boxed `update::Found` in lparam.
pub const WM_UPDATE: u32 = WM_APP + 8;

/// Keyboard shortcuts and page events are posted as commands, so they run outside any callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Cmd {
    NewTab = 1,
    CloseTab,
    NextTab,
    PrevTab,
    ReopenTab,
    FocusAddress,
    Back,
    Forward,
    Reload,
    Downloads,
    ToggleFullscreen,
    /// The engine crashed; lparam says which run of it.
    EngineLost,
    /// Close the tab whose id is in lparam.
    CloseTabId,
    /// Ctrl+1..9, with the digit in lparam.
    SelectNth,
    /// Put every idle background tab to sleep now.
    SleepAll,
    ToggleBookmark,
    ShowBookmarks,
    ShowHistory,
    ShowImport,
    /// Ask for a bookmarks file; the asking tab is in lparam.
    ImportFile,
    ShowSettings,
    /// Allow or block ads on the current site.
    ToggleSiteAds,
    /// Reopen the saved tabs whose row is in lparam.
    RestoreTabs,
    /// Put the current page on the new tab page.
    AddShortcut,
    ShowExtensions,
    /// Ask for an extension file; the asking tab is in lparam.
    InstallExtension,
    /// Select the tab whose id is in lparam.
    ShowTab,
    /// Install the extension shown by the store tab in lparam.
    InstallFromStore,
    /// Close and open again with the same tabs, to use a new version.
    Restart,
}

const ALL: [Cmd; 29] = [
    Cmd::NewTab, Cmd::CloseTab, Cmd::NextTab, Cmd::PrevTab, Cmd::ReopenTab, Cmd::FocusAddress,
    Cmd::Back, Cmd::Forward, Cmd::Reload, Cmd::Downloads, Cmd::ToggleFullscreen, Cmd::EngineLost,
    Cmd::CloseTabId, Cmd::SelectNth, Cmd::SleepAll, Cmd::ToggleBookmark,
    Cmd::ShowBookmarks, Cmd::ShowHistory, Cmd::ShowImport, Cmd::ImportFile, Cmd::ShowSettings, Cmd::ToggleSiteAds,
    Cmd::RestoreTabs, Cmd::AddShortcut, Cmd::ShowExtensions, Cmd::InstallExtension, Cmd::ShowTab,
    Cmd::InstallFromStore, Cmd::Restart,
];

pub fn post(cmd: Cmd, arg: u64) {
    if let Some(hwnd) = with(|a| a.hwnd) {
        let _ = unsafe { PostMessageW(Some(hwnd), WM_COMMAND_ID, WPARAM(cmd as usize), LPARAM(arg as isize)) };
    }
}

pub fn shortcut(vk: u32) -> Option<(Cmd, u64)> {
    let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
    shortcut_for(vk, down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU))
}

fn shortcut_for(vk: u32, ctrl: bool, shift: bool, alt: bool) -> Option<(Cmd, u64)> {
    // AltGr arrives as Ctrl+Alt and is used to type characters.
    let key = VIRTUAL_KEY(vk as u16);
    let cmd = match (ctrl, alt, shift) {
        (true, false, false) => match key {
            VK_T => Cmd::NewTab,
            VK_W | VK_F4 => Cmd::CloseTab,
            VK_TAB | VK_NEXT => Cmd::NextTab,
            VK_PRIOR => Cmd::PrevTab,
            VK_L => Cmd::FocusAddress,
            VK_R => Cmd::Reload,
            VK_J => Cmd::Downloads,
            VK_D => Cmd::ToggleBookmark,
            VK_H => Cmd::ShowHistory,
            _ if (0x31..=0x39).contains(&vk) => return Some((Cmd::SelectNth, (vk - 0x30) as u64)),
            _ => return None,
        },
        (true, false, true) => match key {
            VK_T => Cmd::ReopenTab,
            VK_TAB => Cmd::PrevTab,
            VK_O => Cmd::ShowBookmarks,
            _ => return None,
        },
        (false, true, false) => match key {
            VK_LEFT => Cmd::Back,
            VK_RIGHT => Cmd::Forward,
            VK_D => Cmd::FocusAddress,
            _ => return None,
        },
        (false, false, false) => match key {
            VK_F5 => Cmd::Reload,
            VK_F6 => Cmd::FocusAddress,
            VK_F11 => Cmd::ToggleFullscreen,
            _ => return None,
        },
        _ => return None,
    };
    Some((cmd, 0))
}

fn run(cmd: Cmd, arg: u64) {
    let webview = with(|a| a.active_tab().and_then(Tab::webview)).flatten();
    match cmd {
        Cmd::NewTab => {
            open_tab(String::new(), true);
        }
        Cmd::CloseTab => {
            if let Some(id) = with(|a| a.active) {
                close_tab(id);
            }
        }
        Cmd::CloseTabId => close_tab(arg),
        Cmd::ShowTab => select_tab(arg),
        Cmd::InstallFromStore => {
            let have = with(|a| {
                let url = a.tab(arg)?.url.clone();
                let ext = extensions::store_id(&url)?;
                Some(a.extensions.iter().any(|e| e.info.id == ext))
            });
            match have.flatten() {
                Some(true) => run(Cmd::ShowExtensions, 0),
                Some(false) => extensions::from_store(arg),
                None => {}
            }
        }
        Cmd::Restart => {
            if let Some(hwnd) = with(|a| {
                a.restart = true;
                a.hwnd
            }) {
                let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
        }
        Cmd::ShowExtensions => open_internal("extensions"),
        Cmd::InstallExtension => extensions::choose_file(arg),
        Cmd::NextTab | Cmd::PrevTab => {
            let next = with(|a| {
                let n = a.tabs.len();
                let step = if cmd == Cmd::NextTab { 1 } else { n - 1 };
                a.tabs[(a.active_index() + step) % n].id
            });
            next.into_iter().for_each(select_tab);
        }
        Cmd::SelectNth => {
            let id = with(|a| {
                let i = if arg == 9 { a.tabs.len() - 1 } else { arg as usize - 1 };
                a.tabs.get(i).map(|t| t.id)
            });
            id.flatten().into_iter().for_each(select_tab);
        }
        Cmd::ReopenTab => {
            if let Some(url) = with(|a| a.closed.pop()).flatten() {
                open_tab(url, true);
            }
        }
        Cmd::FocusAddress => focus_address(),
        Cmd::Back | Cmd::Forward => {
            if let Some(id) = with(|a| a.active) {
                go(id, cmd == Cmd::Back);
            }
        }
        Cmd::SleepAll => {
            with(|a| {
                let active = a.active;
                a.tabs.iter_mut().filter(|t| t.id != active).for_each(|t| t.left_at = 0);
            });
            tick();
        }
        Cmd::Reload => match webview {
            Some(w) => {
                let loading = with(|a| a.active_tab().is_some_and(|t| t.loading)).unwrap_or(false);
                let _ = unsafe { if loading { w.Stop() } else { w.Reload() } };
            }
            // The engine failed to start for this tab: try again.
            None => {
                if let Some(id) = with(|a| a.active) {
                    select_tab(id);
                }
            }
        },
        Cmd::Downloads => match webview.and_then(|w| w.cast::<ICoreWebView2_9>().ok()) {
            Some(w) => unsafe {
                let mut open = windows::core::BOOL(0);
                let _ = w.IsDefaultDownloadDialogOpen(&mut open);
                let _ = if open.as_bool() { w.CloseDefaultDownloadDialog() } else { w.OpenDefaultDownloadDialog() };
            },
            None => unsafe {
                ShellExecuteW(None, w!("open"), w!("shell:Downloads"), None, None, SW_SHOWNORMAL);
            },
        },
        Cmd::ToggleBookmark => {
            with(|a| {
                let Some(t) = a.active_tab().filter(|t| store::is_web(&t.url) && !t.url.starts_with(internal::ORIGIN)) else {
                    return;
                };
                a.starred = a.store.toggle_bookmark(&t.url, &t.title).unwrap_or(a.starred);
            });
            redraw();
        }
        Cmd::ShowBookmarks => open_internal("bookmarks"),
        Cmd::ShowHistory => open_internal("history"),
        Cmd::ShowImport => open_internal("import"),
        Cmd::ShowSettings => open_internal("settings"),
        Cmd::RestoreTabs => restore_tabs(arg as i64),
        Cmd::AddShortcut => {
            with(|a| {
                if let Some(t) = a.active_tab().filter(|t| !t.url.starts_with(internal::ORIGIN)) {
                    let _ = a.store.add_shortcut(&t.url, &t.title);
                }
            });
        }
        Cmd::ToggleSiteAds => {
            let changed = with(|a| {
                let site = blocker::site(&a.active_tab()?.url)?.to_string();
                if !a.blocker.allowed.remove(&site) {
                    a.blocker.allowed.insert(site);
                }
                let list = serde_json::to_string(&a.blocker.allowed).ok()?;
                a.store.set("ads_allowed", &list).ok()
            });
            if let (Some(Some(())), Some(w)) = (changed, webview) {
                let _ = unsafe { w.Reload() };
            }
        }
        Cmd::ImportFile => internal::import_file(arg),
        Cmd::ToggleFullscreen => {            let on = with(|a| a.fullscreen.is_none()).unwrap_or(false);
            set_fullscreen(on);
        }
        Cmd::EngineLost => {
            if engine::reset(arg) {
                with(|a| a.active).into_iter().for_each(select_tab);
            }
        }
    }
}

// ---- tabs -----------------------------------------------------------------------------------

/// Saves changed settings and applies them at once.
pub fn apply_settings(new: settings::Settings) {
    let new = new.checked();
    address::set_engine(&new.search);
    let views = with(|a| {
        new.save(&a.store);
        a.timing = new.timing();
        let start = new.block_ads && !a.blocker.ready() && !a.settings.block_ads;
        if start {
            blocker::start(a.hwnd, a.data_dir.clone(), WM_FILTERS);
        }
        if new.ai_control {
            ai::start(a.hwnd, &a.data_dir);
        }
        let look = |s: &settings::Settings| (s.theme.clone(), s.background.clone());
        let repaint = (look(&a.settings) != look(&new)).then_some(a.hwnd);
        a.settings = new.clone();
        (a.tabs.iter().filter_map(Tab::webview).collect::<Vec<_>>(), repaint)
    });
    let Some((views, repaint)) = views else { return };
    if let Some(hwnd) = repaint {
        paint::set_theme(hwnd, &new.theme, &new.background);
        name_symbols();
    }
    for w in views {
        let _ = engine::configure(&w, &new);
    }
}

/// Reuses a tab already showing one of our own pages, or a blank one.
fn open_internal(page: &str) {
    let url = internal::url(page);
    let id = with(|a| {
        let own = a.tabs.iter().find(|t| t.url.starts_with(internal::ORIGIN));
        own.or(a.active_tab().filter(|t| t.url.is_empty())).map(|t| t.id)
    })
    .flatten();
    match id {
        Some(id) => {
            navigate(id, url);
            select_tab(id);
        }
        None => {
            open_tab(url, true);
        }
    }
}

/// First menu number used for pages; commands are below it.
const FIRST: usize = 1000;

/// Pages collected while filling a menu, and their logos, which must outlive it.
#[derive(Default)]
struct MenuPages {
    urls: Vec<String>,
    logos: Vec<HBITMAP>,
}

impl MenuPages {
    fn add(&mut self, menu: HMENU, title: &str, url: &str) {
        let id = FIRST + self.urls.len();
        let logo = with(|a| paint::menu_logo(a, url)).flatten();
        unsafe {
            let _ = AppendMenuW(menu, MF_STRING, id, &menu_text(title));
            if let Some(logo) = logo {
                let info = MENUITEMINFOW {
                    cbSize: size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_BITMAP,
                    hbmpItem: logo,
                    ..Default::default()
                };
                let _ = SetMenuItemInfoW(menu, id as u32, false, &info);
                self.logos.push(logo);
            }
        }
        self.urls.push(url.to_string());
    }

    fn bookmarks(&mut self, menu: HMENU, parent: i64, all: &[store::Bookmark], depth: u32) {
        for b in all.iter().filter(|b| b.parent == parent) {
            // Windows menus get unusable far below this; the bookmarks page shows everything.
            if self.urls.len() >= 1000 {
                return;
            }
            match &b.url {
                Some(url) => self.add(menu, &b.title, url),
                None if depth < 20 => unsafe {
                    if let Ok(sub) = CreatePopupMenu() {
                        self.bookmarks(sub, b.id, all, depth + 1);
                        let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, &menu_text(&b.title));
                    }
                },
                None => {}
            }
        }
    }

    /// Shows the menu, then opens the chosen page or runs the chosen command.
    fn show(self, menu: HMENU, at: POINT, flags: TRACK_POPUP_MENU_FLAGS) {
        let Some(hwnd) = with(|a| a.hwnd) else { return };
        let chosen = unsafe {
            let r = TrackPopupMenu(menu, TPM_RETURNCMD | flags, at.x, at.y, None, hwnd, None);
            // Also destroys the submenus, but not the logos.
            let _ = DestroyMenu(menu);
            for l in &self.logos {
                let _ = DeleteObject((*l).into());
            }
            r.0 as usize
        };
        if let Some(url) = chosen.checked_sub(FIRST).and_then(|i| self.urls.get(i)) {
            load_and_show(url.clone(), unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0);
        } else if let Some(&cmd) = ALL.iter().find(|&&c| c as usize == chosen) {
            run(cmd, 0);
        }
    }
}

fn menu_text(title: &str) -> HSTRING {
    let mut short: String = title.chars().take(60).collect();
    if short.len() < title.len() {
        short.push('\u{2026}');
    }
    HSTRING::from(short.replace('&', "&&").replace('\t', " "))
}

/// Opens a page in this tab, or in a new one behind it.
pub fn load_and_show(url: String, background: bool) {
    let Some(active) = with(|a| a.active) else { return };
    if background {
        add_tab(url, Some(active));
        suggest::hide();
        redraw();
    } else {
        navigate(active, url);
        sync_address(true);
        focus_page();
    }
}

/// The buttons beside the address field: symbol and name. The extensions' own follow.
pub const QUICK: [(&str, &str); 4] =
    [("\u{E735}", "Bookmarks"), ("\u{E81C}", "History"), ("\u{E774}", "Top sites"), ("\u{EA86}", "Extensions")];
/// Where the extensions start.
pub const EXTENSIONS: usize = 3;

/// Counts and measures them again. Call when the screen scale or the extensions change.
pub fn toolbar_changed() {
    with(|a| {
        let n = QUICK.len() + a.shown_extensions().count();
        a.quick = vec![a.layout().px(32); n];
    });
    name_symbols();
    redraw();
}

/// Tells Windows which name to show over which symbol.
fn name_symbols() {
    let Some((hwnd, tip, names)) = with(|a| {
        let l = a.layout();
        let mut names = Vec::new();
        if !l.fullscreen {
            let own = QUICK.iter().map(|q| q.1.to_string());
            let all = own.chain(a.shown_extensions().map(|e| e.info.name.clone()));
            names.extend(l.quick(&a.quick).into_iter().zip(all));
            names.extend(l.keep().map(|r| (r, "This tab never sleeps while this is on".to_string())));
        }
        (a.hwnd, a.tip, names)
    }) else {
        return;
    };
    if tip.is_invalid() {
        return;
    }
    unsafe {
        let _ = SetWindowTheme(tip, if paint::is_dark() { w!("DarkMode_Explorer") } else { PCWSTR::null() }, None);
        while SendMessageW(tip, TTM_GETTOOLCOUNT, None, None).0 > 0 {
            let mut t = TTTOOLINFOW { cbSize: size_of::<TTTOOLINFOW>() as u32, ..Default::default() };
            if SendMessageW(tip, TTM_ENUMTOOLSW, Some(WPARAM(0)), Some(LPARAM(&mut t as *mut _ as isize))).0 == 0 {
                break;
            }
            SendMessageW(tip, TTM_DELTOOLW, None, Some(LPARAM(&t as *const _ as isize)));
        }
        for (i, (r, name)) in names.into_iter().enumerate() {
            let mut name: Vec<u16> = name.encode_utf16().chain([0]).collect();
            let t = TTTOOLINFOW {
                cbSize: size_of::<TTTOOLINFOW>() as u32,
                uFlags: TTF_SUBCLASS,
                hwnd,
                uId: i + 1,
                rect: to_rect(r),
                lpszText: windows::core::PWSTR(name.as_mut_ptr()),
                ..Default::default()
            };
            SendMessageW(tip, TTM_ADDTOOLW, None, Some(LPARAM(&t as *const _ as isize)));
        }
    }
}

fn quick_click(i: usize) {
    if i < EXTENSIONS {
        return quick_menu(i);
    }
    let Some(Some(r)) = with(|a| a.layout().quick(&a.quick).get(i).copied()) else { return };
    if i == EXTENSIONS {
        return extensions_menu(r);
    }
    let info = with(|a| a.shown_extensions().nth(i - QUICK.len()).map(|e| e.info.clone())).flatten();
    match info.as_ref().and_then(|e| e.popup_url()) {
        Some(url) => popup::open(url, r),
        // Nothing to open: show what else there is.
        None => extension_menu(i),
    }
}

/// Shows a menu under a toolbar button; 0 if nothing was chosen.
fn pick(menu: HMENU, r: Rect) -> usize {
    let Some(hwnd) = with(|a| a.hwnd) else { return 0 };
    let mut at = POINT { x: r.x, y: r.y + r.h + 4 };
    unsafe {
        let _ = ClientToScreen(hwnd, &mut at);
        let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_LEFTALIGN, at.x, at.y, None, hwnd, None).0;
        let _ = DestroyMenu(menu);
        chosen as usize
    }
}

/// All extensions, including those without room for a button.
fn extensions_menu(r: Rect) {
    let all = with(|a| a.shown_extensions().map(|e| e.info.clone()).collect::<Vec<_>>()).unwrap_or_default();
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else { return };
    unsafe {
        for (i, e) in all.iter().enumerate() {
            let state = if e.popup.is_empty() { MF_STRING | MF_GRAYED } else { MF_STRING };
            let _ = AppendMenuW(menu, state, i + 2, &menu_text(&e.name));
        }
        if all.is_empty() {
            let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, w!("(none yet)"));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, 1, w!("Add or manage extensions"));
    }
    match pick(menu, r) {
        0 => {}
        1 => run(Cmd::ShowExtensions, 0),
        n => {
            if let Some(url) = all.get(n - 2).and_then(|e| e.popup_url()) {
                popup::open(url, r);
            }
        }
    }
}

fn extension_menu(i: usize) {
    let Some(at) = i.checked_sub(QUICK.len()) else { return };
    let Some(Some((r, e))) = with(|a| {
        let r = *a.layout().quick(&a.quick).get(i)?;
        let e = a.shown_extensions().nth(at)?.info.clone();
        Some((r, e))
    }) else {
        return;
    };
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else { return };
    unsafe {
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &menu_text(&e.name));
        let state = if e.options.is_empty() { MF_STRING | MF_GRAYED } else { MF_STRING };
        let _ = AppendMenuW(menu, state, 1, w!("Options"));
        let _ = AppendMenuW(menu, MF_STRING, 2, w!("Manage extensions"));
    }
    match pick(menu, r) {
        1 => extensions::open_options(&e.id),
        2 => run(Cmd::ShowExtensions, 0),
        _ => {}
    }
}

fn quick_menu(i: usize) {
    let Some(Some((hwnd, r))) = with(|a| Some((a.hwnd, *a.layout().quick(&a.quick).get(i)?))) else { return };
    let mut pages = MenuPages::default();
    let mut at = POINT { x: r.x, y: r.y + r.h + 4 };
    unsafe {
        let _ = ClientToScreen(hwnd, &mut at);
        let Ok(menu) = CreatePopupMenu() else { return };
        let commands: &[(Cmd, PCWSTR)] = match i {
            0 => {
                let all = with(|a| a.store.bookmarks().unwrap_or_default()).unwrap_or_default();
                pages.bookmarks(menu, 0, &all, 0);
                &[
                    (Cmd::ToggleBookmark, w!("Bookmark this page\tCtrl+D")),
                    (Cmd::ShowBookmarks, w!("Manage bookmarks\tCtrl+Shift+O")),
                    (Cmd::ShowImport, w!("Import from another browser\u{2026}")),
                ]
            }
            1 => {
                let recent = with(|a| a.store.history("", i64::MAX, 15).unwrap_or_default());
                for v in recent.unwrap_or_default() {
                    pages.add(menu, if v.title.is_empty() { &v.url } else { &v.title }, &v.url);
                }
                &[
                    (Cmd::ReopenTab, w!("Reopen closed tab\tCtrl+Shift+T")),
                    (Cmd::ShowHistory, w!("All history and earlier tabs\tCtrl+H")),
                ]
            }
            _ => {
                let top = with(|a| a.store.top_sites(15).unwrap_or_default());
                for s in top.unwrap_or_default() {
                    pages.add(menu, &s.title, &s.url);
                }
                &[(Cmd::AddShortcut, w!("Add this page to new tab"))]
            }
        };
        if pages.urls.is_empty() {
            let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, w!("(nothing yet)"));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        for (cmd, text) in commands {
            let _ = AppendMenuW(menu, MF_STRING, *cmd as usize, *text);
        }
        pages.show(menu, at, TPM_LEFTALIGN);
    }
}
/// The "..." menu. Bookmarks are shown here as native menus, which cost no RAM while closed.
fn main_menu() {
    let ads = with(|a| {
        let t = a.active_tab()?;
        let site = blocker::site(&t.url).filter(|_| a.settings.block_ads && !t.url.starts_with(internal::ORIGIN))?;
        let state = match a.blocker.ready() {
            true => format!("{} blocked on this page", t.blocked),
            false => "Ad lists are still loading".to_string(),
        };
        Some((state, format!("Allow ads on {site}").replace('&', "&&"), a.blocker.allowed.contains(site)))
    })
    .flatten();
    let Some((hwnd, l, items)) = with(|a| (a.hwnd, a.layout(), a.store.bookmarks().unwrap_or_default())) else { return };
    let mut pages = MenuPages::default();

    let commands = [
        (Cmd::NewTab, w!("New tab\tCtrl+T")),
        (Cmd::ReopenTab, w!("Reopen closed tab\tCtrl+Shift+T")),
        (Cmd::SleepAll, w!("Sleep all background tabs")),
        (Cmd::ToggleBookmark, w!("Bookmark this page\tCtrl+D")),
        (Cmd::AddShortcut, w!("Add this page to new tab")),
        (Cmd::ShowBookmarks, w!("Manage bookmarks\tCtrl+Shift+O")),
        (Cmd::ShowHistory, w!("History\tCtrl+H")),
        (Cmd::ShowImport, w!("Import from another browser\u{2026}")),
        (Cmd::ShowExtensions, w!("Extensions")),
        (Cmd::ShowSettings, w!("Settings")),
    ];
    unsafe {
        let (Ok(menu), Ok(marks)) = (CreatePopupMenu(), CreatePopupMenu()) else { return };
        pages.bookmarks(marks, 0, &items, 0);
        if pages.urls.is_empty() {
            let _ = AppendMenuW(marks, MF_STRING | MF_GRAYED, 0, w!("(none yet)"));
        }
        if let Some(v) = with(|a| a.updater.ready.clone()).flatten() {
            let _ = AppendMenuW(menu, MF_STRING, Cmd::Restart as usize, &HSTRING::from(format!("Restart to use version {v}")));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        }
        if let Some((state, allow, on)) = ads {
            let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &HSTRING::from(state));
            let check = if on { MF_CHECKED } else { MF_UNCHECKED };
            let _ = AppendMenuW(menu, MF_STRING | check, Cmd::ToggleSiteAds as usize, &HSTRING::from(allow));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        }
        for (cmd, text) in commands {
            if cmd == Cmd::ToggleBookmark {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                let _ = AppendMenuW(menu, MF_POPUP, marks.0 as usize, w!("Bookmarks"));
            }
            let _ = AppendMenuW(menu, MF_STRING, cmd as usize, text);
        }
        let r = l.menu();
        let mut p = POINT { x: r.x + r.w, y: r.y + r.h };
        let _ = ClientToScreen(hwnd, &mut p);
        pages.show(menu, p, TPM_RIGHTALIGN);
    }
}
/// Back or forward: the engine's own history first, then what was saved before the tab slept.
pub fn go(id: u64, back: bool) {
    let Some(Some(w)) = with(|a| a.tab(id).and_then(|t| t.webview())) else { return };
    let saved = with(|a| {
        let t = a.tab(id)?;
        if if back { t.engine_back } else { t.engine_forward } {
            return None;
        }
        let (from, to) = if back { (&mut t.back, &mut t.forward) } else { (&mut t.forward, &mut t.back) };
        let url = from.pop()?;
        to.push(t.url.clone());
        t.reset_history = true;
        Some((id, url))
    })
    .flatten();
    match saved {
        Some((id, url)) => navigate(id, url),
        None => {
            let _ = unsafe { if back { w.GoBack() } else { w.GoForward() } };
        }
    }
}

/// Adds a tab without loading it. Loading starts when it is selected.
/// Tabs opened from a page go next to it, in the order they were opened.
pub fn add_tab(url: String, parent: Option<u64>) -> u64 {
    with(|a| {
        a.next_id += 1;
        let id = a.next_id;
        let pinned = a.tabs.iter().filter(|t| t.pinned).count();
        // Links opened from an AI tab stay with the AI.
        let from_ai = parent.and_then(|p| a.tab(p)).is_some_and(|t| t.ai);
        let at = match parent.and_then(|p| a.tabs.iter().position(|t| t.id == p)) {
            Some(i) => i + 1 + a.tabs[i + 1..].iter().take_while(|t| t.parent == parent).count(),
            None => a.tabs.len(),
        };
        a.tabs.insert(at.max(pinned), Tab {
            id,
            title: String::new(),
            url,
            controller: None,
            spawning: false,
            loading: false,
            engine_back: false,
            engine_forward: false,
            downloads: 0,
            error: None,
            parent,
            pinned: false,
            keep: false,
            ai: from_ai,
            ai_used: 0,
            ai_shown: false,
            heading: String::new(),
            blocked: 0,
            stage: Default::default(),
            left_at: memory::now(),
            retry_at: 0,
            audio: false,
            calls: 0,
            unsaved: 0,
            back: Vec::new(),
            forward: Vec::new(),
            scroll: None,
            came_back: false,
            pending_history: None,
            reset_history: false,
        });
        id
    })
    .unwrap_or(0)
}

fn open_tab(url: String, activate: bool) -> u64 {
    let id = add_tab(url, None);
    if activate {
        select_tab(id);
    }
    redraw();
    id
}

pub fn select_tab(id: u64) {
    let Some(Some((hide, show, blank, needs_engine, page))) = with(|a| {
        a.tab(id)?;
        let old = std::mem::replace(&mut a.active, id);
        let page = to_rect(a.layout().page());
        let hide = a.tab(old).filter(|t| t.id != id).and_then(|t| {
            t.left_at = memory::now();
            t.ai_shown = false;
            t.controller.clone()
        });
        let t = a.tab(id)?;
        t.stage = Default::default();
        t.retry_at = 0;
        t.ai_shown = false;
        if t.controller.is_some() {
            t.scroll = None;
            t.pending_history = None;
        }
        let blank = t.url.is_empty();
        let needs_engine = !blank && t.controller.is_none() && !t.spawning;
        Some((hide, t.controller.clone(), blank, needs_engine, page))
    }) else {
        return;
    };
    unsafe {
        if let Some(c) = &show {
            let _ = c.SetBounds(page);
            // Showing a frozen page also thaws it.
            let _ = c.SetIsVisible(true);
            engine::set_low_memory(c, false);
        }
        if let Some(c) = hide {
            let _ = c.SetIsVisible(false);
        }
    }
    sync_address(true);
    sync_title();
    redraw();
    if needs_engine {
        engine::spawn(id, None);
    }
    if blank {
        load_shortcuts();
        focus_address();
    } else {
        focus_page();
    }
}

fn close_tab(id: u64) {
    let Some((downloads, last)) = with(|a| {
        let last = a.tabs.len() == 1;
        a.tab(id).map(|t| (t.downloads, last))
    })
    .flatten() else {
        return;
    };
    if last {
        // Closing the last tab closes the window, which asks about downloads itself.
        if let Some(hwnd) = with(|a| a.hwnd) {
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        return;
    }
    if downloads > 0 && !confirm("This tab is still downloading a file. Close it and stop the download?") {
        return;
    }
    let next = with(|a| {
        let i = a.tabs.iter().position(|t| t.id == id)?;
        let tab = a.tabs.remove(i);
        if !tab.url.is_empty() {
            a.closed.push(tab.url);
            if a.closed.len() > 25 {
                a.closed.remove(0);
            }
        }
        let next = (a.active == id).then(|| a.tabs[i.min(a.tabs.len() - 1)].id);
        Some((tab.controller, next))
    })
    .flatten();
    if let Some((controller, next)) = next {
        // Show the next tab before tearing this one down, to avoid a flash of empty window.
        next.into_iter().for_each(select_tab);
        if let Some(c) = controller {
            let _ = unsafe { c.Close() };
        }
    }
    redraw();
}

pub fn navigate(id: u64, url: String) {
    let state = with(|a| {
        // Now, not once it loads: a consent page may come first.
        a.store.note_search(&url);
        let t = a.tab(id)?;
        t.url = url.clone();
        t.error = None;
        t.loading = t.controller.is_some();
        Some((t.webview(), t.spawning))
    })
    .flatten();
    match state {
        Some((Some(w), _)) => {
            if unsafe { w.Navigate(&HSTRING::from(&url)) }.is_err() {
                let _ = unsafe { w.Navigate(&HSTRING::from(address::search_url(&url))) };
            }
        }
        // It opens `tab.url` as soon as it is ready.
        Some((None, true)) | None => {}
        Some((None, false)) => engine::spawn(id, None),
    }
    redraw();
}

/// Remembers the open tabs, so History can bring them back even after a crash.
fn save_tabs(force: bool) {
    with(|a| {
        let active = a.active;
        let tabs: Vec<_> = a
            .tabs
            .iter()
            .filter(|t| store::is_web(&t.url) && !t.url.starts_with(internal::ORIGIN))
            .map(|t| store::SavedTab { url: t.url.clone(), title: t.title.clone(), pinned: t.pinned, keep: t.keep, active: t.id == active })
            .collect();
        // Some pages change their title every second; that alone is not worth writing to disk.
        let key = format!("{:?}", tabs.iter().map(|t| (&t.url, t.pinned, t.keep, t.active, t.title.is_empty())).collect::<Vec<_>>());
        if force || key != a.session_key {
            if let Ok(id) = a.store.save_session(a.session, &tabs) {
                a.session = id;
                a.session_key = key;
            }
        }
    });
}

/// Adds the saved tabs asleep; only the one that was on screen loads.
fn restore_tabs(row: i64) {
    let saved = with(|a| a.store.sessions(a.session).ok()?.into_iter().find(|s| s.id == row)).flatten();
    let Some(saved) = saved else { return };
    let mut show = None;
    for s in saved.tabs {
        let id = add_tab(s.url, None);
        with(|a| {
            a.tab(id).map(|t| {
                t.title = s.title;
                t.came_back = true;
            })
        });
        if s.pinned {
            set_pinned(id, true);
        }
        if s.keep {
            set_keep(id, true);
        }
        if s.active || show.is_none() {
            show = Some(id);
        }
    }
    // They belong to this window now. Save them here before dropping the old copy.
    save_tabs(true);
    with(|a| a.store.delete_session(row));
    show.into_iter().for_each(select_tab);
}

fn set_pinned(id: u64, pinned: bool) {
    with(|a| {
        let Some(i) = a.tabs.iter().position(|t| t.id == id) else { return };
        let mut t = a.tabs.remove(i);
        t.pinned = pinned;
        let at = a.tabs.iter().filter(|t| t.pinned).count();
        a.tabs.insert(at, t);
    });
    redraw();
}

/// Turns "Keep active" on or off. A tab that was already asleep wakes up in the background.
fn set_keep(id: u64, keep: bool) {
    with(|a| {
        a.tab(id).map(|t| {
            t.keep = keep;
            // Once off, the usual countdown starts from here.
            t.left_at = memory::now();
        })
    });
    if keep {
        wake(id);
    }
    redraw();
}

/// Brings a background tab back to full speed without showing it.
pub fn wake(id: u64) {
    let state = with(|a| {
        let active = a.active;
        let t = a.tab(id).filter(|t| t.id != active && !t.url.is_empty())?;
        t.stage = Default::default();
        t.retry_at = 0;
        if t.controller.is_some() {
            t.scroll = None;
            t.pending_history = None;
        }
        Some((t.controller.clone(), t.spawning))
    })
    .flatten();
    match state {
        Some((Some(c), _)) => engine::resume(&c),
        Some((None, false)) => engine::spawn(id, None),
        _ => {}
    }
}

/// Runs every two seconds: saves the open tabs, updates the RAM counter and moves idle tabs along.
fn tick() {
    save_tabs(false);
    ai::rest();
    update::tick();
    let env = with(|a| a.engine.env.clone()).flatten();
    let hidden = with(|a| unsafe { IsIconic(a.hwnd) }.as_bool()).unwrap_or(true);
    if !hidden {
        let mb = memory::used_mb(env.as_ref());
        if with(|a| std::mem::replace(&mut a.ram_mb, mb) != mb) == Some(true) {
            redraw();
        }
    }
    let low = memory::is_low();
    let actions = with(|a| {
        let now = memory::now();
        let opener = a.active_tab().and_then(|t| t.parent);
        let tabs: Vec<_> = a
            .tabs
            .iter()
            .filter(|t| t.controller.is_some())
            .map(|t| {
                let idle = now.saturating_sub(t.left_at);
                sleep::Info {
                    id: t.id,
                    stage: t.stage,
                    idle,
                    // The page that opened the tab on screen may be waiting for it, as in a sign-in popup.
                    busy: t.id == a.active || Some(t.id) == opener || t.pinned || t.keep || t.ai_shown || t.audio || t.calls > 0
                        || t.downloads > 0 || now < t.retry_at || (t.loading && idle < 120),
                    unsaved: t.unsaved > 0,
                }
            })
            .collect();
        sleep::plan(&tabs, a.timing, low)
    });
    for (id, action) in actions.unwrap_or_default() {
        match action {
            sleep::Action::Rest => {
                let c = with(|a| {
                    let t = a.tab(id)?;
                    t.stage = sleep::Stage::Resting;
                    t.controller.clone()
                });
                if let Some(Some(c)) = c {
                    engine::set_low_memory(&c, true);
                }
            }
            sleep::Action::Freeze => engine::freeze(id),
            sleep::Action::Unload => {
                let c = with(|a| {
                    let t = a.tab(id)?;
                    t.stage = Default::default();
                    t.loading = false;
                    t.engine_back = false;
                    t.engine_forward = false;
                    t.came_back = true;
                    if let Some((mut urls, now)) = t.pending_history.take() {
                        let later = urls.split_off((now + 1).min(urls.len()));
                        urls.pop();
                        t.back.extend(urls);
                        if !later.is_empty() {
                            t.forward = later.into_iter().rev().collect();
                        }
                    }
                    t.controller.take()
                });
                if let Some(Some(c)) = c {
                    let _ = unsafe { c.Close() };
                }
                redraw();
            }
        }
    }
}

fn load_shortcuts() {
    with(|a| a.shortcuts = a.store.shortcuts(12).unwrap_or_default());
    redraw();
}

fn open_shortcut(i: usize, background: bool) {
    let Some(Some((url, active))) = with(|a| Some((a.shortcuts.get(i)?.url.clone(), a.active))) else { return };
    if background {
        add_tab(url, None);
        redraw();
    } else {
        navigate(active, url);
        sync_address(true);
        focus_page();
    }
}

fn shortcut_menu(i: usize) {
    let Some(Some((hwnd, site))) = with(|a| Some((a.hwnd, a.shortcuts.get(i)?.site.clone()))) else { return };
    let chosen = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, 1, w!("Open in new tab"));
        let _ = AppendMenuW(menu, MF_STRING, 2, w!("Remove"));
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let r = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, None, hwnd, None);
        let _ = DestroyMenu(menu);
        r.0
    };
    match chosen {
        1 => open_shortcut(i, true),
        2 => {
            with(|a| a.store.hide_shortcut(&site));
            load_shortcuts();
        }
        _ => {}
    }
}

fn tab_menu(id: u64) {
    let Some(Some((hwnd, pinned, keep, asleep, ai))) = with(|a| {
        let (hwnd, on) = (a.hwnd, a.settings.ai_control);
        a.tab(id).map(|t| (hwnd, t.pinned, t.keep, t.controller.is_none(), on.then_some(t.ai)))
    }) else {
        return;
    };
    let chosen = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, 1, if pinned { w!("Unpin") } else { w!("Pin (never sleeps)") });
        let check = if keep { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, MF_STRING | check, 5, w!("Keep active"));
        let sleep = if asleep || pinned || keep { MF_STRING | MF_GRAYED } else { MF_STRING };
        let _ = AppendMenuW(menu, sleep, 2, w!("Sleep now"));
        if let Some(shared) = ai {
            let check = if shared { MF_CHECKED } else { MF_UNCHECKED };
            let _ = AppendMenuW(menu, MF_STRING | check, 4, w!("Let AI use this tab"));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, 3, w!("Close"));
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let r = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, None, hwnd, None);
        let _ = DestroyMenu(menu);
        r.0
    };
    match chosen {
        1 => set_pinned(id, !pinned),

        2 => {
            // The tab on screen cannot sleep, so move off it first.
            if with(|a| a.active) == Some(id) {
                match with(|a| a.tabs.iter().rev().filter(|t| t.id != id).max_by_key(|t| t.left_at).map(|t| t.id)) {
                    Some(Some(other)) => select_tab(other),
                    _ => return,
                }
            }
            with(|a| a.tab(id).map(|t| t.left_at = 0));
            tick();
        }
        3 => close_tab(id),
        5 => set_keep(id, !keep),
        4 => {
            with(|a| a.tab(id).map(|t| t.ai = !t.ai));
            redraw();
        }
        _ => {}
    }
}

// ---- window helpers -------------------------------------------------------------------------

fn confirm(text: &str) -> bool {
    let hwnd = with(|a| a.hwnd);
    let r = unsafe {
        MessageBoxW(hwnd, &HSTRING::from(text), &HSTRING::from(APP_NAME), MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2)
    };
    r == IDYES
}

pub fn redraw() {
    if let Some(hwnd) = with(|a| a.hwnd) {
        let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
    }
}

pub fn sync_title() {
    if let Some((hwnd, title)) = with(|a| (a.hwnd, a.active_tab().map(|t| t.label().to_string()).unwrap_or_default())) {
        let _ = unsafe { SetWindowTextW(hwnd, &HSTRING::from(format!("{title} - {APP_NAME}"))) };
    }
}

/// Shows the active tab's URL. Unless forced, leaves the box alone while the user is typing in it.
pub fn sync_address(force: bool) {
    if force {
        suggest::hide();
    }
    let Some((edit, url, moved)) = with(|a| {
        let url = a.active_tab().map(|t| t.url.clone()).unwrap_or_default();
        a.starred = a.store.is_bookmarked(&url);
        let store = extensions::store_id(&url).is_some();
        let moved = std::mem::replace(&mut a.installable, store) != store;
        (a.edit, url, moved)
    }) else {
        return;
    };
    if moved {
        relayout();
    }
    unsafe {
        let typing = GetFocus() == edit && SendMessageW(edit, EM_GETMODIFY, None, None).0 != 0;
        if force || !typing {
            set_address_text(edit, &url);
            SendMessageW(edit, EM_SETMODIFY, Some(WPARAM(0)), None);
        }
    }
}

pub fn set_address_text(edit: HWND, text: &str) {
    with(|a| a.setting_text = true);
    let _ = unsafe { SetWindowTextW(edit, &HSTRING::from(text)) };
    with(|a| {
        a.setting_text = false;
        a.typed.clear();
        a.suggestion = None;
    });
}

fn address_text(edit: HWND) -> String {
    unsafe {
        let mut buf = vec![0u16; GetWindowTextLengthW(edit) as usize + 1];
        let n = GetWindowTextW(edit, &mut buf) as usize;
        String::from_utf16_lossy(&buf[..n])
    }
}

/// The address box changed: finish what is being typed from history, with the rest selected so
/// that typing on replaces it.
fn complete_address() {
    let Some(edit) = with(|a| (!a.setting_text).then_some(a.edit)).flatten() else { return };
    let text = address_text(edit);
    let len = text.encode_utf16().count();
    let (mut from, mut to) = (0u32, 0u32);
    unsafe {
        SendMessageW(edit, EM_GETSEL, Some(WPARAM(&mut from as *mut _ as usize)), Some(LPARAM(&mut to as *mut _ as isize)));
    }
    let offer = with(|a| {
        // Only while adding text at the end; deleting must not bring the suggestion back.
        let adding = text.len() > a.typed.len() && to as usize == len;
        a.typed = text.clone();
        a.suggestion = None;
        if adding { a.store.complete(&text) } else { None }
    })
    .flatten();
    suggest::update(&text);
    if let Some((shown, url)) = offer {
        set_address_text(edit, &shown);
        with(|a| {
            a.typed = text;
            a.suggestion = Some((shown, url));
        });
        unsafe {
            SendMessageW(edit, EM_SETSEL, Some(WPARAM(i32::MAX as usize)), Some(LPARAM(len as isize)));
            SendMessageW(edit, EM_SETMODIFY, Some(WPARAM(1)), None);
        }
    }
}

fn focus_address() {
    if with(|a| a.fullscreen.is_some()).unwrap_or(false) {
        set_fullscreen(false);
    }
    if let Some(edit) = with(|a| a.edit) {
        unsafe {
            let _ = SetFocus(Some(edit));
            SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
    }
}

pub fn focus_page() {
    match with(|a| (a.hwnd, a.active_tab().and_then(|t| t.controller.clone()))) {
        Some((_, Some(c))) => {
            let _ = unsafe { c.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC) };
        }
        Some((hwnd, None)) => {
            let _ = unsafe { SetFocus(Some(hwnd)) };
        }
        None => {}
    }
}

fn relayout() {
    suggest::hide();
    let Some((l, edit, controller)) =
        with(|a| (a.layout(), a.edit, a.active_tab().and_then(|t| t.controller.clone())))
    else {
        return;
    };
    let e = l.address_text();
    unsafe {
        let _ = ShowWindow(edit, if l.fullscreen { SW_HIDE } else { SW_SHOWNA });
        let _ = MoveWindow(edit, e.x, e.y, e.w, e.h, true);
        if let Some(c) = controller {
            let _ = c.SetBounds(to_rect(l.page()));
        }
    }
    name_symbols();
    redraw();
}

pub fn set_fullscreen(on: bool) {
    let Some((hwnd, saved)) = with(|a| (a.hwnd, a.fullscreen)) else { return };
    unsafe {
        match (on, saved) {
            (true, None) => {
                let style = WINDOW_STYLE(GetWindowLongPtrW(hwnd, GWL_STYLE) as u32);
                let mut place = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                let _ = GetWindowPlacement(hwnd, &mut place);
                let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                let _ = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi);
                with(|a| a.fullscreen = Some((style, place)));
                SetWindowLongPtrW(hwnd, GWL_STYLE, (style.0 & !WS_OVERLAPPEDWINDOW.0) as isize);
                let m = mi.rcMonitor;
                let _ = SetWindowPos(hwnd, Some(HWND_TOP), m.left, m.top, m.right - m.left, m.bottom - m.top,
                    SWP_FRAMECHANGED | SWP_NOOWNERZORDER);
            }
            (false, Some((style, place))) => {
                with(|a| a.fullscreen = None);
                SetWindowLongPtrW(hwnd, GWL_STYLE, style.0 as isize);
                let _ = SetWindowPlacement(hwnd, &place);
                let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOOWNERZORDER);
            }
            _ => return,
        }
    }
    relayout();
}

fn apply_fonts() {
    if let Some((edit, font)) = with(|a| {
        a.fonts = paint::Fonts::new(a.dpi);
        (a.edit, a.fonts.text)
    }) {
        unsafe { SendMessageW(edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1))) };
    }
    toolbar_changed();
}

// ---- input ----------------------------------------------------------------------------------

pub fn point(l: LPARAM) -> (i32, i32) {
    ((l.0 & 0xffff) as i16 as i32, ((l.0 >> 16) & 0xffff) as i16 as i32)
}

fn hit_at(l: LPARAM) -> Option<(Hit, Option<u64>)> {
    let (x, y) = point(l);
    with(|a| {
        let hit = a.layout().hit(x, y, a.active_index(), &a.quick)?;
        let id = match hit {
            Hit::Tab(i) | Hit::TabClose(i) => a.tabs.get(i).map(|t| t.id),
            _ => None,
        };
        Some((hit, id))
    })
    .flatten()
}

/// Tabs sit where the title bar would be, so we say which parts act like one. Answering
/// "maximize button" also gives Windows 11 its snap layouts.
fn frame_hit(hwnd: HWND, lp: LPARAM) -> u32 {
    let (x, y) = point(lp);
    let mut p = POINT { x, y };
    unsafe {
        let _ = ScreenToClient(hwnd, &mut p);
    }
    let zoomed = unsafe { IsZoomed(hwnd) }.as_bool();
    with(|a| {
        let l = a.layout();
        match l.hit(p.x, p.y, a.active_index(), &a.quick) {
            _ if l.fullscreen => HTCLIENT,
            _ if !zoomed && p.y < l.px(5) => HTTOP,
            Some(Hit::Minimize) => HTMINBUTTON,
            Some(Hit::Maximize) => HTMAXBUTTON,
            Some(Hit::Close) => HTCLOSE,
            // Empty space in either row moves the window.
            None if p.y < l.chrome_h() => HTCAPTION,
            _ => HTCLIENT,
        }
    })
    .unwrap_or(HTCLIENT)
}

fn window_button(wp: WPARAM) -> Option<Hit> {
    match wp.0 as u32 {
        HTMINBUTTON => Some(Hit::Minimize),
        HTMAXBUTTON => Some(Hit::Maximize),
        HTCLOSE => Some(Hit::Close),
        _ => None,
    }
}

fn set_hover(hwnd: HWND, hit: Option<Hit>, track: Option<TRACKMOUSEEVENT_FLAGS>) {
    if with(|a| std::mem::replace(&mut a.hover, hit) != hit) == Some(true) {
        redraw();
    }
    if let Some(flags) = track {
        let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: flags, hwndTrack: hwnd, dwHoverTime: 0 };
        let _ = unsafe { TrackMouseEvent(&mut t) };
    }
}

fn click(l: LPARAM) {
    match hit_at(l) {
        Some((Hit::Tab(_), Some(id))) => select_tab(id),
        Some((Hit::Keep, _)) => {
            if let Some((id, keep)) = with(|a| a.active_tab().map(|t| (t.id, t.keep))).flatten() {
                set_keep(id, !keep);
            }
        }
        Some((Hit::NewTab, _)) => run(Cmd::NewTab, 0),
        Some((Hit::Back, _)) => run(Cmd::Back, 0),
        Some((Hit::Forward, _)) => run(Cmd::Forward, 0),
        Some((Hit::Reload, _)) => run(Cmd::Reload, 0),
        Some((Hit::Address, _)) => focus_address(),
        Some((Hit::Downloads, _)) => run(Cmd::Downloads, 0),
        Some((Hit::Ram, _)) => run(Cmd::SleepAll, 0),
        Some((Hit::Star, _)) => run(Cmd::ToggleBookmark, 0),
        Some((Hit::Install, _)) => {
            if let Some(id) = with(|a| a.active) {
                run(Cmd::InstallFromStore, id);
            }
        }
        Some((Hit::Menu, _)) => main_menu(),
        Some((Hit::Quick(i), _)) => quick_click(i),
        Some((Hit::Shortcut(i), _)) => open_shortcut(i, unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0),
        _ => {}
    }
}

/// Keys and clicks for the address box, handled before Windows sees them. True if consumed.
fn address_input(msg: &MSG, edit: HWND) -> bool {
    if msg.hwnd != edit {
        return false;
    }
    unsafe {
        match msg.message {
            WM_LBUTTONDOWN if GetFocus() != edit => {
                focus_address();
                true
            }
            WM_KEYDOWN if suggest::key(edit, VIRTUAL_KEY(msg.wParam.0 as u16)) => true,
            WM_KEYDOWN => match VIRTUAL_KEY(msg.wParam.0 as u16) {
                VK_RETURN => {
                    let text = address_text(edit);
                    let offered = with(|a| a.suggestion.take()).flatten().filter(|(shown, _)| *shown == text);
                    let url = offered.map(|(_, url)| url).or_else(|| address::resolve(&text));
                    if let (Some(url), Some(id)) = (url, with(|a| a.active)) {
                        navigate(id, url);
                        sync_address(true);
                        focus_page();
                    }
                    true
                }
                VK_ESCAPE => {
                    sync_address(true);
                    focus_page();
                    true
                }
                VK_A if GetKeyState(VK_CONTROL.0 as i32) < 0 => {
                    SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COMMAND_ID => {
                if let Some(&cmd) = ALL.iter().find(|&&c| c as usize == wp.0) {
                    run(cmd, lp.0 as u64);
                }
                LRESULT(0)
            }
            WM_IMPORTED => {
                let text = Box::from_raw(lp.0 as *mut String);
                internal::finished(wp.0 as u64, &text);
                LRESULT(0)
            }
            WM_EXTENSION => {
                extensions::prepared(wp.0 as u64, *Box::from_raw(lp.0 as *mut Result<extensions::Ready, String>));
                LRESULT(0)
            }
            WM_UPDATE => {
                update::finished(wp.0 as u64, *Box::from_raw(lp.0 as *mut update::Found));
                LRESULT(0)
            }
            WM_TELL => {
                let text = Box::from_raw(lp.0 as *mut String);
                MessageBoxW(Some(hwnd), &HSTRING::from(text.as_str()), &HSTRING::from(APP_NAME), MB_OK | MB_ICONINFORMATION);
                LRESULT(0)
            }
            WM_AI => {
                ai::run(*Box::from_raw(lp.0 as *mut ai::Job));
                LRESULT(0)
            }
            WM_FILTERS => {
                let bytes = Box::from_raw(lp.0 as *mut Vec<u8>);
                with(|a| a.blocker.load(&bytes));
                LRESULT(0)
            }
            WM_COMMAND if (wp.0 >> 16) as u32 == EN_CHANGE => {
                complete_address();
                LRESULT(0)
            }
            WM_COMMAND if matches!((wp.0 >> 16) as u32, EN_SETFOCUS | EN_KILLFOCUS) => {
                if (wp.0 >> 16) as u32 == EN_KILLFOCUS {
                    suggest::hide();
                }
                redraw();
                LRESULT(0)
            }
            WM_PAINT => {
                paint::paint(hwnd);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_CTLCOLOREDIT => paint::color_edit(HDC(wp.0 as *mut _)),
            WM_ENTERSIZEMOVE | WM_EXITSIZEMOVE => {
                paint::resizing(hwnd, msg == WM_ENTERSIZEMOVE);
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_SIZE => {
                // A minimized page should not keep drawing.
                let minimized = wp.0 as u32 == SIZE_MINIMIZED;
                if let Some(Some(c)) = with(|a| a.active_tab().and_then(|t| t.controller.clone())) {
                    let _ = c.SetIsVisible(!minimized);
                }
                if !minimized {
                    relayout();
                }
                LRESULT(0)
            }
            // Windows may have switched between light and dark. This can arrive in the middle of
            // other work, so the change waits its turn.
            WM_SETTINGCHANGE => {
                let _ = PostMessageW(Some(hwnd), WM_WINDOWS_THEME, WPARAM(0), LPARAM(0));
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_WINDOWS_THEME => {
                if let Some(Some(background)) = with(|a| (a.settings.theme == "system").then(|| a.settings.background.clone())) {
                    paint::set_theme(hwnd, "system", &background);
                }
                LRESULT(0)
            }
            WM_TIMER if wp.0 == engine::TRY_AGAIN => {
                let _ = KillTimer(Some(hwnd), engine::TRY_AGAIN);
                engine::try_again();
                LRESULT(0)
            }
            WM_TIMER => {
                tick();
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                match hit_at(lp) {
                    Some((Hit::Tab(_) | Hit::TabClose(_), Some(id))) => tab_menu(id),
                    Some((Hit::Shortcut(i), _)) => shortcut_menu(i),
                    Some((Hit::Quick(i), _)) => extension_menu(i),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_MOVE => {
                suggest::hide();
                if let Some(Some(c)) = with(|a| a.active_tab().and_then(|t| t.controller.clone())) {
                    let _ = c.NotifyParentWindowPositionChanged();
                }
                LRESULT(0)
            }
            WM_GETMINMAXINFO => {
                let info = &mut *(lp.0 as *mut MINMAXINFO);
                let dpi = GetDpiForWindow(hwnd) as i32;
                info.ptMinTrackSize = POINT { x: 420 * dpi / 96, y: 240 * dpi / 96 };
                LRESULT(0)
            }
            WM_DPICHANGED => {
                with(|a| a.dpi = (wp.0 & 0xffff) as i32);
                apply_fonts();
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE);
                relayout();
                LRESULT(0)
            }
            WM_SETFOCUS => {
                let blank = with(|a| a.active_tab().is_some_and(|t| t.url.is_empty()));
                match blank {
                    Some(true) => focus_address(),
                    Some(false) if with(|a| a.active_tab().is_some_and(|t| t.controller.is_some())) == Some(true) => {
                        focus_page()
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                click(lp);
                LRESULT(0)
            }
            // Close on release, so the tab that slides under the pointer does not get the click.
            WM_LBUTTONUP => {
                if let Some((Hit::TabClose(_), Some(id))) = hit_at(lp) {
                    close_tab(id);
                }
                LRESULT(0)
            }
            WM_MBUTTONUP => {
                match hit_at(lp) {
                    Some((Hit::Tab(_) | Hit::TabClose(_), Some(id))) => close_tab(id),
                    Some((Hit::Shortcut(i), _)) => open_shortcut(i, true),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE | WM_MOUSELEAVE => {
                let inside = msg == WM_MOUSEMOVE;
                set_hover(hwnd, if inside { hit_at(lp).map(|h| h.0) } else { None }, inside.then_some(TME_LEAVE));
                LRESULT(0)
            }
            // The tab strip replaces the title bar: keep the side and bottom borders, drop the top.
            WM_NCCALCSIZE if wp.0 != 0 && GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_CAPTION.0 == WS_CAPTION.0 => {
                let r = lp.0 as *mut RECT;
                let top = (*r).top;
                let result = DefWindowProcW(hwnd, msg, wp, lp);
                (*r).top = top;
                if IsZoomed(hwnd).as_bool() {
                    // A maximized window hangs over the screen edge by the width of its border.
                    let dpi = GetDpiForWindow(hwnd);
                    (*r).top += GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                }
                result
            }
            WM_NCHITTEST => {
                let border = DefWindowProcW(hwnd, msg, wp, lp);
                if border.0 as u32 != HTCLIENT { border } else { LRESULT(frame_hit(hwnd, lp) as isize) }
            }
            WM_NCMOUSEMOVE => {
                set_hover(hwnd, window_button(wp), Some(TME_LEAVE | TME_NONCLIENT));
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_NCMOUSELEAVE => {
                with(|a| a.pressed = None);
                set_hover(hwnd, None, None);
                LRESULT(0)
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if window_button(wp).is_some() => {
                with(|a| a.pressed = window_button(wp));
                LRESULT(0)
            }
            WM_NCLBUTTONUP if window_button(wp).is_some() => {
                let button = window_button(wp);
                if with(|a| a.pressed.take() == button) == Some(true) {
                    match button {
                        Some(Hit::Minimize) => drop(ShowWindow(hwnd, SW_MINIMIZE)),
                        Some(Hit::Maximize) => drop(ShowWindow(hwnd, if IsZoomed(hwnd).as_bool() { SW_RESTORE } else { SW_MAXIMIZE })),
                        _ => drop(PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0))),
                    }
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                let busy = with(|a| a.tabs.iter().any(|t| t.downloads > 0)).unwrap_or(false);
                if !busy || confirm("A download is still running. Close the browser and stop it?") {
                    save_tabs(true);
                    let _ = DestroyWindow(hwnd);
                } else {
                    with(|a| a.restart = false);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                let open: Vec<_> =
                    with(|a| a.tabs.iter_mut().filter_map(|t| t.controller.take()).collect()).unwrap_or_default();
                for c in open {
                    let _ = c.Close();
                }
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

// ---- startup --------------------------------------------------------------------------------

fn default_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("LightBrowser")
}

/// `--mcp` runs the helper that AI apps start (see mcp.rs) instead of a window.
/// `browser [--data-dir <folder>] [--restore <saved tabs>] [--timing <rest,freeze,sleep,max loaded>] [address ...]`
/// `--timing` is for tests, `--restore` for restarting (see `restore_arg`).
fn parse_args(args: impl Iterator<Item = String>) -> (PathBuf, Vec<String>, Option<sleep::Timing>) {
    let mut dir = None;
    let mut timing = None;
    let mut urls = Vec::new();
    let mut args = args;
    while let Some(a) = args.next() {
        if a == "--mcp" {
            continue;
        } else if a == "--data-dir" {
            dir = args.next().map(PathBuf::from);
        } else if a == "--restore" {
            args.next();
        } else if a == "--timing" {
            let v: Vec<u64> = args.next().unwrap_or_default().split(',').filter_map(|n| n.parse().ok()).collect();
            if let [rest, freeze, sleep, max] = v[..] {
                timing = Some(sleep::Timing { rest, freeze, sleep, max_loaded: max as usize });
            }
        } else if let Some(url) = address::resolve(&a) {
            urls.push(url);
        }
    }
    let dir = dir.unwrap_or_else(default_dir);
    (dir, urls, timing)
}

/// The row of saved tabs to open again.
fn restore_arg(args: impl Iterator<Item = String>) -> Option<i64> {
    args.skip_while(|a| a != "--restore").nth(1)?.parse().ok()
}

/// Starts this program again, which after an update is the new version.
fn start_again(data_dir: &std::path::Path, session: Option<i64>) {
    let Ok(exe) = std::env::current_exe() else { return };
    let mut c = std::process::Command::new(exe);
    if data_dir != default_dir() {
        c.arg("--data-dir").arg(data_dir);
    }
    if let Some(row) = session {
        c.args(["--restore", &row.to_string()]);
    }
    let _ = c.spawn();
}

fn main() -> windows::core::Result<()> {
    let (data_dir, urls, timing) = parse_args(std::env::args().skip(1));
    if std::env::args().any(|a| a == "--mcp") {
        mcp::serve(&data_dir);
        return Ok(());
    }
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;

        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            // The icon put in by build.rs.
            hIcon: LoadIconW(Some(instance), PCWSTR(1 as *const u16))?,
            lpszClassName: w!("LightBrowserWindow"),
            ..Default::default()
        };
        RegisterClassW(&class);

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0), class.lpszClassName, &HSTRING::from(APP_NAME),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT, CW_USEDEFAULT, 1280, 860, None, None, Some(instance), None,
        )?;
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("EDIT"), PCWSTR::null(),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            0, 0, 0, 0, Some(hwnd), None, Some(instance), None,
        )?;
        let _ = taskbar::identify(hwnd, &data_dir, data_dir == default_dir());
        // The taskbar picks from these; without them it stretches one size.
        for (kind, size) in [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)] {
            let n = GetSystemMetricsForDpi(size, GetDpiForWindow(hwnd));
            if let Ok(icon) = LoadImageW(Some(instance), PCWSTR(1 as *const u16), IMAGE_ICON, n, n, LR_SHARED) {
                SendMessageW(hwnd, WM_SETICON, Some(WPARAM(kind as usize)), Some(LPARAM(icon.0 as isize)));
            }
        }
        // Applies our frame from the first moment, not only after the first resize.
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);

        let store = store::Store::open(&data_dir.join(DB_FILE)).or_else(|_| store::Store::in_memory());
        let store = store.map_err(|e| windows::core::Error::new(E_FAIL, e.to_string()))?;
        let settings = settings::Settings::load(&store);
        address::set_engine(&settings.search);
        paint::set_theme(hwnd, &settings.theme, &settings.background);
        let allowed = store.get("ads_allowed").and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        if settings.block_ads {
            blocker::start(hwnd, data_dir.clone(), WM_FILTERS);
        }
        let dpi = GetDpiForWindow(hwnd) as i32;
        let tip = CreateWindowExW(
            WS_EX_TOPMOST, TOOLTIPS_CLASSW, None, WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
            0, 0, 0, 0, Some(hwnd), None, Some(instance), None,
        );
        let extensions = extensions::load(&store, &data_dir);
        APP.with(|a| {
            *a.borrow_mut() = Some(App {
                hwnd,
                edit,
                dpi,
                tabs: Vec::new(),
                active: 0,
                next_id: 0,
                hover: None,
                pressed: None,
                fullscreen: None,
                closed: Vec::new(),
                data_dir,
                engine: Default::default(),
                fonts: Default::default(),
                timing: timing.unwrap_or(settings.timing()),
                ram_mb: 0,
                store,
                settings,
                blocker: blocker::Blocker::new(allowed),
                session: None,
                session_key: String::new(),
                starred: false,
                quick: Vec::new(),
                tip: tip.unwrap_or_default(),
                extensions,
                getting: None,
                updater: Default::default(),
                restart: false,
                installable: false,
                list: Default::default(),
                shortcuts: Vec::new(),
                icons: Default::default(),
                typed: String::new(),
                suggestion: None,
                setting_text: false,
            })
        });
        apply_fonts();
        suggest::create(hwnd, instance);
        if dpi != 96 {
            let _ = SetWindowPos(hwnd, None, 0, 0, 1280 * dpi / 96, 860 * dpi / 96, SWP_NOMOVE | SWP_NOZORDER);
        }

        let mut first = None;
        if with(|a| a.settings.ai_control) == Some(true) {
            with(|a| ai::start(a.hwnd, &a.data_dir));
        }
        for url in urls {
            let id = add_tab(url, None);
            first.get_or_insert(id);
        }
        let first = first.unwrap_or_else(|| add_tab(String::new(), None));
        let hint = w!("Search or type an address");
        let shown = SendMessageW(edit, EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(hint.0 as isize))).0;
        debug_assert!(shown != 0, "the address hint needs the common controls manifest");
        SetTimer(Some(hwnd), 1, 2000, None);
        with(|a| a.ram_mb = memory::used_mb(None));
        let _ = ShowWindow(hwnd, SW_SHOWDEFAULT);
        relayout();
        select_tab(first);

        if let Some(row) = restore_arg(std::env::args()) {
            restore_tabs(row);
            // The blank tab the window opened with is no longer needed.
            if with(|a| a.active != first && a.tab(first).is_some_and(|t| t.url.is_empty())) == Some(true) {
                close_tab(first);
            }
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if msg.hwnd == hwnd || msg.hwnd == edit {
                if matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN) {
                    if let Some((cmd, arg)) = shortcut(msg.wParam.0 as u32) {
                        run(cmd, arg);
                        continue;
                    }
                }
                if address_input(&msg, edit) {
                    continue;
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        // Everything is closed and saved before the new one starts.
        let old = APP.with(|a| a.borrow_mut().take());
        let again = old.as_ref().filter(|a| a.restart).map(|a| (a.data_dir.clone(), a.session));
        drop(old);
        if let Some((dir, session)) = again {
            start_again(&dir, session);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts() {
        let s = |vk: VIRTUAL_KEY, c, sh, a| shortcut_for(vk.0 as u32, c, sh, a);
        assert_eq!(s(VK_T, true, false, false), Some((Cmd::NewTab, 0)));
        assert_eq!(s(VK_T, true, true, false), Some((Cmd::ReopenTab, 0)));
        assert_eq!(s(VK_3, true, false, false), Some((Cmd::SelectNth, 3)));
        assert_eq!(s(VK_LEFT, false, false, true), Some((Cmd::Back, 0)));
        assert_eq!(s(VK_T, false, false, false), None);
        // AltGr must keep typing characters.
        assert_eq!(s(VK_L, true, false, true), None);
        assert_eq!(s(VK_2, true, false, true), None);
    }

    #[test]
    fn every_command_can_be_posted() {
        for (i, c) in ALL.iter().enumerate() {
            assert_eq!(*c as usize, i + 1);
        }
    }

    #[test]
    fn arguments() {
        let (dir, urls, timing) = parse_args(["--data-dir", "D:\\x", "--timing", "1,2,3,4", "example.com"].map(String::from).into_iter());
        assert_eq!(dir, PathBuf::from("D:\\x"));
        assert_eq!(urls, ["https://example.com"]);
        assert_eq!(timing, Some(sleep::Timing { rest: 1, freeze: 2, sleep: 3, max_loaded: 4 }));
        let args = || ["x.exe", "--restore", "7", "example.com"].map(String::from).into_iter();
        assert_eq!(restore_arg(args()), Some(7));
        assert_eq!(parse_args(args().skip(1)).1, ["https://example.com"]);
        assert_eq!(restore_arg(["x.exe".to_string()].into_iter()), None);
    }
}
