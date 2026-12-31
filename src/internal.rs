//! The browser's own pages (bookmarks, history, import, settings). They are one HTML file,
//! served from a made-up address that never reaches the network, and closed like any tab.

use std::path::PathBuf;

use serde_json::{json, Value};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::core::{Result, HSTRING, PWSTR};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::Controls::Dialogs::*;
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::store::Store;
use crate::{engine, extensions, import, with, WM_IMPORTED};

pub const ORIGIN: &str = "https://browser.internal/";
const HTML: &str = include_str!("internal.html");
const HEADERS: &str = "Content-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\n\
    X-Frame-Options: DENY\r\nContent-Security-Policy: default-src 'none'; img-src 'self'; script-src 'unsafe-inline'; \
    style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

pub fn url(page: &str) -> String {
    format!("{ORIGIN}{page}")
}

pub fn response(env: &ICoreWebView2Environment, url: &str) -> Result<ICoreWebView2WebResourceResponse> {
    let picture = url.strip_prefix(ORIGIN).and_then(|p| p.strip_prefix("background/")).and_then(crate::glass::picture);
    let page;
    let (body, headers) = match picture {
        Some(jpeg) => (jpeg, "Content-Type: image/jpeg\r\nCache-Control: max-age=86400"),
        None => {
            // From the start, so the page does not flash in other colours first.
            let name = with(|a| a.settings.background.clone()).unwrap_or_default();
            page = HTML.replacen("data-bg=\"none\"", &format!("data-bg=\"{name}\""), 1);
            (page.as_bytes(), HEADERS)
        }
    };
    unsafe {
        let body = SHCreateMemStream(Some(body));
        env.CreateWebResourceResponse(body.as_ref(), 200, windows::core::w!("OK"), &HSTRING::from(headers))
    }
}

pub fn sources() -> Vec<import::Source> {
    let dir = |k| std::env::var_os(k).map(PathBuf::from).unwrap_or_default();
    import::find(&dir("LOCALAPPDATA"), &dir("APPDATA"))
}

/// Sends JSON to the tab, but only while it still shows one of our own pages.
pub fn reply(id: u64, v: &Value) {
    let Some(Some(w)) = with(|a| a.tab(id).and_then(|t| t.webview())) else { return };
    if engine::source(&w).starts_with(ORIGIN) {
        let _ = unsafe { w.PostWebMessageAsJson(&HSTRING::from(v.to_string())) };
    }
}

/// A request from one of our own pages. The caller has checked where it came from.
pub fn message(id: u64, text: &str) {
    let Ok(m) = serde_json::from_str::<Value>(text) else { return };
    let int = |k: &str| m[k].as_i64().unwrap_or(-1);
    let s = |k: &str| m[k].as_str().unwrap_or("");
    let store = |f: &dyn Fn(&Store) -> rusqlite::Result<()>| with(|a| f(&a.store));
    let mut list_again = false;
    match s("op") {
        "bookmarks" => list_again = true,
        "folder" => {
            store(&|d| d.add_folder(s("title")));
            list_again = true;
        }
        "rename" => {
            store(&|d| d.rename_bookmark(int("id"), s("title")));
            list_again = true;
        }
        "move" => {
            store(&|d| d.move_bookmark(int("id"), int("parent")));
            list_again = true;
        }
        "unbookmark" => {
            store(&|d| d.delete_bookmark(int("id")));
            list_again = true;
        }
        "history" => {
            let before = m["before"].as_i64().unwrap_or(i64::MAX);
            let items = with(|a| a.store.history(s("q"), before, 200).unwrap_or_default());
            reply(id, &json!({ "op": "history", "items": items, "fresh": m["fresh"] }));
        }
        "forget" => {
            store(&|d| d.forget(s("url")));
        }
        "clearHistory" => {
            // Saved tabs are history too.
            with(|a| {
                for s in a.store.sessions(a.session).unwrap_or_default() {
                    let _ = a.store.delete_session(s.id);
                }
                let _ = a.store.clear_history();
                a.icons.clear();
            });
            message(id, r#"{"op":"sessions"}"#);            reply(id, &json!({ "op": "history", "items": [], "fresh": true }));
        }
        "sessions" => {
            let items = with(|a| a.store.sessions(a.session).unwrap_or_default());
            reply(id, &json!({ "op": "sessions", "items": items }));
        }
        "forgetTabs" => {
            store(&|d| d.delete_session(int("id")));
            message(id, r#"{"op":"sessions"}"#);
        }
        // Opens tabs, so it runs after this callback.
        "restoreTabs" => crate::post(crate::Cmd::RestoreTabs, int("id") as u64),
        "sources" => {
            let names: Vec<String> = sources().into_iter().map(|s| s.name).collect();
            reply(id, &json!({ "op": "sources", "names": names }));
        }
        "import" => {
            // The page only picks from the list; it never supplies a path.
            let source = sources().into_iter().nth(int("index").max(0) as usize).filter(|x| x.name == s("name"));
            match source {
                Some(src) => {
                    let (b, h) = (m["bookmarks"] == true, m["history"] == true);
                    in_background(id, move |store, temp| {
                        let mut found = Vec::new();
                        let logos = |store: &Store| {
                            // Logos are a bonus: without them a letter or globe is shown.
                            let top = store.top_sites(200).unwrap_or_default().into_iter().map(|s| s.site);
                            let marks = store.bookmarks().unwrap_or_default().into_iter().filter_map(|b| Some(crate::blocker::site(&b.url?)?.to_string()));
                            let sites: Vec<String> = top.chain(marks).collect();
                            for (site, png) in import::icons(&src, temp, &sites).unwrap_or_default() {
                                let _ = store.save_icon(&site, &png);
                            }
                        };
                        if b {
                            let n = store.import_bookmarks(&import::bookmarks(&src, temp)?).map_err(|e| e.to_string())?;
                            found.push(count(n, "new bookmark"));
                        }
                        if h {
                            let n = store.import_history(&import::history(&src, temp)?).map_err(|e| e.to_string())?;
                            found.push(count(n, "new history page"));
                        }
                        logos(store);

                        Ok(format!("Done: {} from {}.", found.join(" and "), src.name))
                    });
                }
                None => finished(id, "That browser is no longer there. Reload this page."),
            }
        }
        "settings" => {
            let engines: Vec<_> = crate::address::ENGINES.iter().map(|e| (e.0, e.1)).collect();
            let now = with(|a| (a.settings.clone(), a.blocker.allowed.clone()));
            let exe = std::env::current_exe().unwrap_or_default();
            if let Some((settings, allowed)) = now {
                let version = crate::update::VERSION;
                let pictures = crate::glass::PICTURES.map(|p| (p.0, p.1));
                reply(id, &json!({ "op": "settings", "settings": settings, "engines": engines, "allowed": allowed, "exe": exe, "version": version, "pictures": pictures }));
            }
        }
        "saveSettings" => {
            if let Ok(new) = serde_json::from_value(m["settings"].clone()) {
                crate::apply_settings(new);
            }
            // Show the values as they were accepted.
            message(id, r#"{"op":"settings"}"#);
        }
        "blockAgain" => {
            with(|a| {
                a.blocker.allowed.remove(s("site"));
                let list = serde_json::to_string(&a.blocker.allowed).unwrap_or_default();
                let _ = a.store.set("ads_allowed", &list);
            });
            message(id, r#"{"op":"settings"}"#);
        }
        "clearSiteData" => engine::clear_site_data(id),
        "checkUpdate" => crate::update::check(id),
        // Opens a dialog, which must not happen inside this callback.
        "importFile" => crate::post(crate::Cmd::ImportFile, id),
        "extensions" => extensions::list(id),
        "extensionFile" => crate::post(crate::Cmd::InstallExtension, id),
        "extensionsElsewhere" => extensions::list_elsewhere(id),
        "extensionImport" => extensions::import(id, s("id"), s("from")),
        "extensionStore" => extensions::open_store(s("q")),
        "extensionOn" => extensions::turn(id, s("id"), m["on"] == true),
        "extensionRemove" => extensions::remove(id, s("id")),
        "extensionOptions" => extensions::open_options(s("id")),
        _ => {}
    }
    if list_again {
        let items = with(|a| a.store.bookmarks().unwrap_or_default());
        reply(id, &json!({ "op": "bookmarks", "items": items }));
        crate::redraw();
    }
}

fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

pub fn finished(id: u64, text: &str) {
    with(|a| a.icons.clear());
    reply(id, &json!({ "op": "imported", "text": text }));
    crate::redraw();
}

/// Asks for a file. `filter` is in the form Windows wants: name, NUL, patterns, two NULs.
pub fn choose(filter: &str) -> Option<PathBuf> {
    let hwnd = with(|a| a.hwnd)?;
    let mut path = vec![0u16; 4096];
    let filter: Vec<u16> = filter.encode_utf16().collect();
    let mut o = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: windows::core::PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(path.as_mut_ptr()),
        nMaxFile: path.len() as u32,
        Flags: OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR | OFN_HIDEREADONLY,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut o) }.as_bool() {
        return None;
    }
    let len = path.iter().position(|&c| c == 0).unwrap_or(0);
    Some(PathBuf::from(String::from_utf16_lossy(&path[..len])))
}

pub fn import_file(id: u64) {
    let Some(path) = choose("Bookmarks (*.html)\0*.html;*.htm\0\0") else { return };
    in_background(id, move |store, _| {
        let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
        let nodes = import::html_bookmarks(&String::from_utf8_lossy(&bytes));
        let n = store.import_bookmarks(&nodes).map_err(|e| e.to_string())?;
        Ok(format!("Done: {} from the file.", count(n, "new bookmark")))
    });
}

/// Imports can be large, so they run on their own thread with their own database connection.
fn in_background(id: u64, f: impl FnOnce(&mut Store, &std::path::Path) -> std::result::Result<String, String> + Send + 'static) {
    let Some((hwnd, dir)) = with(|a| (a.hwnd.0 as usize, a.data_dir.clone())) else { return };
    std::thread::spawn(move || {
        let text = Store::open(&dir.join(crate::DB_FILE))
            .map_err(|e| e.to_string())
            .and_then(|mut s| f(&mut s, &dir))
            .unwrap_or_else(|e| format!("Import failed: {e}"));
        let raw = Box::into_raw(Box::new(text));
        let hwnd = windows::Win32::Foundation::HWND(hwnd as *mut _);
        if unsafe { PostMessageW(Some(hwnd), WM_IMPORTED, WPARAM(id as usize), LPARAM(raw as isize)) }.is_err() {
            drop(unsafe { Box::from_raw(raw) });
        }
    });
}
