//! Chrome extensions. The engine runs them; we unpack them, ask the user, keep the list and draw
//! their buttons. The engine loads an extension from a folder, so each has one of its own.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::*;
use windows::core::{Interface, HSTRING};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::{engine, internal, paint, with, WM_EXTENSION};

type Res<T> = std::result::Result<T, String>;

/// Unpacked size at which we give up; real extensions are far smaller.
const MAX_BYTES: u64 = 300 << 20;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Info {
    /// Given by the engine.
    pub id: String,
    pub name: String,
    pub version: String,
    /// Folder name inside `folder()`.
    pub dir: String,
    /// Pages inside the extension; empty if it has none.
    pub popup: String,
    pub options: String,
    pub icon: String,
    pub on: bool,
}

pub struct Extension {
    pub info: Info,
    pub icon: Option<paint::Icon>,
}

impl Info {
    fn page(&self, path: &str) -> Option<String> {
        (!path.is_empty()).then(|| format!("chrome-extension://{}/{}", self.id, path.trim_start_matches('/')))
    }
    pub fn popup_url(&self) -> Option<String> {
        self.page(&self.popup)
    }
    pub fn options_url(&self) -> Option<String> {
        self.page(&self.options)
    }
}

/// Unpacked and ready, waiting for the user's yes.
pub struct Ready {
    info: Info,
    path: PathBuf,
    can: Vec<String>,
}

fn folder(data_dir: &Path) -> PathBuf {
    data_dir.join("Extensions")
}

fn with_icon(data_dir: &Path, info: Info) -> Extension {
    let png = inside(&folder(data_dir).join(&info.dir), &info.icon).and_then(|p| std::fs::read(p).ok());
    Extension { icon: png.and_then(|b| paint::Icon::new(&b)), info }
}

pub fn load(store: &crate::store::Store, data_dir: &Path) -> Vec<Extension> {
    let all: Vec<Info> = store.get("extensions").and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    all.into_iter().map(|i| with_icon(data_dir, i)).collect()
}

fn save() {
    with(|a| {
        let all: Vec<&Info> = a.extensions.iter().map(|e| &e.info).collect();
        let _ = a.store.set("extensions", &serde_json::to_string(&all).unwrap_or_default());
    });
    crate::toolbar_changed();
}

// ---- reading an extension ---------------------------------------------------------------------

/// `path` inside `dir`, unless it points out of it.
fn inside(dir: &Path, path: &str) -> Option<PathBuf> {
    let path = path.split(['?', '#']).next()?.trim_start_matches(['/', '\\']);
    let bad = path.is_empty() || path.contains(':') || path.split(['/', '\\']).any(|p| p == "..");
    (!bad).then(|| dir.join(path))
}

fn read_json(path: &Path) -> Option<Value> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_str(String::from_utf8_lossy(&bytes).trim_start_matches('\u{feff}')).ok()
}

/// Replaces `__MSG_name__` with the extension's own text.
fn message(dir: &Path, manifest: &Value, text: &str) -> String {
    let Some(key) = text.strip_prefix("__MSG_").and_then(|t| t.strip_suffix("__")) else { return text.to_string() };
    let locale = manifest["default_locale"].as_str().unwrap_or("en");
    let found = inside(dir, &format!("_locales/{locale}/messages.json")).and_then(|p| read_json(&p)).and_then(|m| {
        let (_, v) = m.as_object()?.iter().find(|(k, _)| k.eq_ignore_ascii_case(key))?;
        Some(v["message"].as_str()?.to_string())
    });
    found.unwrap_or_else(|| key.to_string())
}

/// The smallest picture that is still sharp on the toolbar, or else the largest.
fn best_icon(v: &Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        return Some(s.to_string());
    }
    let mut all: Vec<(u32, &str)> = v.as_object()?.iter().filter_map(|(k, v)| Some((k.parse().ok()?, v.as_str()?))).collect();
    all.sort_unstable();
    all.iter().find(|(n, _)| *n >= 32).or(all.last()).map(|(_, p)| p.to_string())
}

fn describe(dir: &Path, m: &Value) -> Res<Info> {
    if !matches!(m["manifest_version"].as_u64(), Some(2 | 3)) || !m["name"].is_string() {
        return Err("This is not an extension for this browser.".into());
    }
    if m["theme"].is_object() || m["app"].is_object() {
        return Err("Themes and Chrome apps are not supported, only extensions.".into());
    }
    let action = ["action", "browser_action", "page_action"].iter().map(|k| &m[*k]).find(|v| v.is_object()).unwrap_or(&Value::Null);
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    let options = if m["options_ui"]["page"].is_string() { s(&m["options_ui"]["page"]) } else { s(&m["options_page"]) };
    // One line, and short: it is shown in a question the user has to trust.
    let name: String = message(dir, m, &s(&m["name"])).split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect();
    Ok(Info {
        id: String::new(),
        name,
        version: s(&m["version"]).chars().take(30).collect(),
        dir: dir.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        popup: s(&action["default_popup"]),
        options,
        icon: best_icon(&m["icons"]).or_else(|| best_icon(&action["default_icon"])).unwrap_or_default(),
        on: true,
    })
}

/// What the extension may do, in plain words.
fn abilities(m: &Value) -> Vec<String> {
    let list = |v: &Value| v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect::<Vec<_>>();
    let mut sites = list(&m["host_permissions"]);
    for c in m["content_scripts"].as_array().into_iter().flatten() {
        sites.extend(list(&c["matches"]));
    }
    let mut asked = Vec::new();
    for p in list(&m["permissions"]) {
        if p.contains("://") || p == "<all_urls>" { sites.push(p) } else { asked.push(p) }
    }
    sites.sort();
    sites.dedup();
    let mut out = Vec::new();
    let everywhere = |s: &String| s == "<all_urls>" || s.split_once("://").is_some_and(|(_, r)| r.starts_with("*/") || r == "*");
    if sites.iter().any(everywhere) {
        out.push("Read and change everything on every website, and on this browser's own history and settings pages".to_string());
    } else if !sites.is_empty() {
        let more = if sites.len() > 6 { format!(" and {} more", sites.len() - 6) } else { String::new() };
        out.push(format!("Read and change: {}{more}", sites[..sites.len().min(6)].join(", ")));
    }
    let mut other = Vec::new();
    for p in &asked {
        match p.as_str() {
            "tabs" | "webNavigation" => out.push("See which pages you open".into()),
            "history" => out.push("Read and change browsing history".into()),
            "cookies" => out.push("Read and change cookies, which hold your sign-ins".into()),
            "downloads" => out.push("Manage downloads".into()),
            "clipboardRead" => out.push("Read what you copy".into()),
            "nativeMessaging" => out.push("Talk to other programs on this PC".into()),
            "debugger" => out.push("Control pages completely".into()),
            "proxy" => out.push("Redirect your internet traffic".into()),
            "webRequest" | "webRequestBlocking" | "declarativeNetRequest" | "declarativeNetRequestWithHostAccess" => {
                out.push("Watch, block or change what pages load".into())
            }
            "storage" | "unlimitedStorage" | "alarms" | "activeTab" | "contextMenus" | "offscreen" | "scripting" => {}
            p => other.push(p.chars().take(40).collect::<String>()),
        }
    }
    out.dedup();
    if !other.is_empty() {
        out.push(format!("Also asks for: {}", other[..other.len().min(10)].join(", ")));
    }
    out
}

// ---- unpacking --------------------------------------------------------------------------------

/// A .crx is a .zip behind a signed header.
fn zip_part(b: &[u8]) -> Option<&[u8]> {
    if b.starts_with(b"PK") {
        return Some(b);
    }
    let word = |at: usize| Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize);
    let start = match (b.starts_with(b"Cr24"), word(4)?) {
        (true, 3) => word(8)?.checked_add(12)?,
        (true, 2) => word(8)?.checked_add(word(12)?)?.checked_add(16)?,
        _ => return None,
    };
    b.get(start..).filter(|z| z.starts_with(b"PK"))
}

fn copy_dir(from: &Path, to: &Path, left: &mut u64) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let kind = e.file_type()?;
        // Links are neither, so nothing outside the folder is followed.
        if kind.is_dir() {
            if e.file_name() != ".git" {
                copy_dir(&e.path(), &to.join(e.file_name()), left)?;
            }
        } else if kind.is_file() {
            *left = left.checked_sub(e.metadata()?.len()).ok_or_else(|| std::io::Error::other("the folder is too large"))?;
            std::fs::copy(e.path(), to.join(e.file_name()))?;
        }
    }
    Ok(())
}

fn unzip(file: &Path, to: &Path) -> Res<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let size = std::fs::metadata(file).map_err(|e| e.to_string())?.len();
    if size > MAX_BYTES {
        return Err("The file is too large.".into());
    }
    let bytes = std::fs::read(file).map_err(|e| e.to_string())?;
    let zip = zip_part(&bytes).ok_or("This file is not a .zip or .crx extension.")?;
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    let temp = to.with_extension("zip");
    std::fs::write(&temp, zip).map_err(|e| e.to_string())?;
    // Part of Windows since 2018. It refuses paths that lead out of the folder.
    let tar = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or("C:\\Windows".into())).join("System32\\tar.exe");
    let done = Command::new(tar).arg("-xf").arg(&temp).arg("-C").arg(to).creation_flags(CREATE_NO_WINDOW).output();
    let _ = std::fs::remove_file(&temp);
    match done {
        Ok(o) if o.status.success() => Ok(()),
        Ok(_) => Err("The file is damaged and could not be unpacked.".into()),
        Err(e) => Err(format!("Windows could not unpack the file: {e}")),
    }
}

/// Copies or unpacks what the user chose into a new folder and reads it.
fn prepare(file: &Path, data_dir: &Path) -> Res<Ready> {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let base = folder(data_dir);
    let (path, temp) = (base.join(format!("{stamp:x}")), base.join(format!("{stamp:x}-new")));
    let made = (|| {
        if file.file_name().is_some_and(|n| n.eq_ignore_ascii_case("manifest.json")) {
            let from = file.parent().ok_or("That folder cannot be read.")?;
            copy_dir(from, &temp, &mut MAX_BYTES.clone()).map_err(|e| format!("The folder could not be copied: {e}"))?;
        } else {
            unzip(file, &temp)?;
        }
        // Many .zip files hold one folder with everything in it.
        let root = if temp.join("manifest.json").is_file() {
            temp.clone()
        } else {
            let dirs = std::fs::read_dir(&temp).map_err(|e| e.to_string())?.flatten().map(|e| e.path());
            dirs.into_iter().find(|p| p.join("manifest.json").is_file()).ok_or("No extension was found in there.")?
        };
        // Store files the engine refuses in an unpacked extension.
        let _ = std::fs::remove_dir_all(root.join("_metadata"));
        std::fs::rename(&root, &path).map_err(|e| e.to_string())?;
        let m = read_json(&path.join("manifest.json")).ok_or("Its manifest.json could not be read.")?;
        Ok(Ready { info: describe(&path, &m)?, can: abilities(&m), path: path.clone() })
    })();
    let _ = std::fs::remove_dir_all(&temp);
    if made.is_err() {
        let _ = std::fs::remove_dir_all(&path);
    }
    made
}

// ---- installing -------------------------------------------------------------------------------

/// Asks for a file, unpacks it on another thread, then `prepared` continues.
pub fn choose_file(id: u64) {
    let Some(path) = internal::choose("Extensions (*.crx, *.zip, manifest.json)\0*.crx;*.zip;manifest.json\0\0") else { return };
    let Some((hwnd, dir)) = with(|a| (a.hwnd.0 as usize, a.data_dir.clone())) else { return };
    std::thread::spawn(move || {
        let raw = Box::into_raw(Box::new(prepare(&path, &dir)));
        let hwnd = windows::Win32::Foundation::HWND(hwnd as *mut _);
        if unsafe { PostMessageW(Some(hwnd), WM_EXTENSION, WPARAM(id as usize), LPARAM(raw as isize)) }.is_err() {
            drop(unsafe { Box::from_raw(raw) });
        }
    });
}

pub fn prepared(id: u64, made: Res<Ready>) {
    let r = match made {
        Ok(r) => r,
        Err(e) => return note(id, &e),
    };
    let mut text = format!("Install \"{}\" {}?\n\n", r.info.name, r.info.version);
    if r.can.is_empty() {
        text += "It asks for no special access.";
    } else {
        text += "It can:\n";
        r.can.iter().for_each(|c| text += &format!("\u{2022} {c}\n"));
    }
    text += "\n\nOnly install extensions you trust.";
    if !crate::confirm(&text) {
        let _ = std::fs::remove_dir_all(&r.path);
        return note(id, "Not installed.");
    }
    let view = with(|a| a.tab(id).and_then(|t| t.webview())).flatten();
    let path = r.path.clone();
    let fail = move |why: &str| {
        let _ = std::fs::remove_dir_all(&path);
        note(id, &format!("Not installed. {why}"));
    };
    let Some(profile) = view.as_ref().and_then(profile) else { return fail(RESTART) };
    let (info, name) = (r.info, HSTRING::from(r.path.as_path()));
    let on_fail = fail.clone();
    let done = ProfileAddBrowserExtensionCompletedHandler::create(Box::new(move |result, ext| {
        let ext = match (result, ext) {
            (Ok(()), Some(e)) => e,
            (r, _) => {
                on_fail(&r.err().map(|e| e.message()).unwrap_or_default());
                return Ok(());
            }
        };
        let info = Info { id: id_of(&ext), ..info };
        let note_text = format!("{} was installed. Reload open pages to use it there.", info.name);
        with(|a| {
            let new = with_icon(&a.data_dir, info);
            a.extensions.retain(|e| e.info.id != new.info.id);
            a.extensions.push(new);
        });
        save();
        note(id, &note_text);
        Ok(())
    }));
    if let Err(e) = unsafe { profile.AddBrowserExtension(&name, &done) } {
        fail(&if with(|a| a.engine.plain) == Some(false) { e.message() } else { RESTART.into() });
    }
}

const RESTART: &str = "Close every Light Browser window, open it again and retry.";

fn id_of(e: &ICoreWebView2BrowserExtension) -> String {
    engine::text(|p| unsafe { e.Id(p) })
}

fn profile(w: &ICoreWebView2) -> Option<ICoreWebView2Profile7> {
    unsafe { w.cast::<ICoreWebView2_13>().ok()?.Profile().ok()?.cast().ok() }
}

/// Shows the list again on the extensions page, with a line about what happened.
fn note(id: u64, text: &str) {
    internal::reply(id, &json!({ "op": "imported", "text": text }));
    list(id);
}

pub fn list(id: u64) {
    let all = with(|a| a.extensions.iter().map(|e| e.info.clone()).collect::<Vec<_>>());
    internal::reply(id, &json!({ "op": "extensions", "items": all }));
}

/// Finds an installed extension in the engine.
fn find(w: &ICoreWebView2, ext: String, f: impl FnOnce(Option<ICoreWebView2BrowserExtension>) + 'static) {
    let Some(p) = profile(w) else { return f(None) };
    let f = std::cell::Cell::new(Some(f));
    let done = ProfileGetBrowserExtensionsCompletedHandler::create(Box::new(move |_, all| {
        let found = all.and_then(|l| unsafe {
            let mut n = 0;
            let _ = l.Count(&mut n);
            (0..n).filter_map(|i| l.GetValueAtIndex(i).ok()).find(|e| id_of(e) == ext)
        });
        if let Some(f) = f.take() {
            f(found);
        }
        Ok(())
    }));
    let _ = unsafe { p.GetBrowserExtensions(&done) };
}

/// Its open pages stop working without it; the engine would leave a strange blank page there.
fn close_pages(ext: &str) {
    let start = format!("chrome-extension://{ext}/");
    let open = with(|a| a.tabs.iter().filter(|t| t.url.starts_with(&start)).map(|t| t.id).collect::<Vec<_>>());
    open.unwrap_or_default().into_iter().for_each(|t| crate::post(crate::Cmd::CloseTabId, t));
}

pub fn turn(id: u64, ext: &str, on: bool) {
    let Some(Some(w)) = with(|a| a.tab(id).and_then(|t| t.webview())) else { return };
    if !on {
        close_pages(ext);
    }
    let key = ext.to_string();
    find(&w, ext.to_string(), move |found| {
        let Some(e) = found else { return note(id, RESTART) };
        let done = BrowserExtensionEnableCompletedHandler::create(Box::new(move |r| {
            if r.is_ok() {
                with(|a| a.extensions.iter_mut().filter(|e| e.info.id == key).for_each(|e| e.info.on = on));
                save();
            }
            list(id);
            Ok(())
        }));
        let _ = unsafe { e.Enable(on, &done) };
    });
}

pub fn remove(id: u64, ext: &str) {
    let Some(Some(w)) = with(|a| a.tab(id).and_then(|t| t.webview())) else { return };
    close_pages(ext);
    let key = ext.to_string();
    let forget = move || {
        let gone = with(|a| {
            let i = a.extensions.iter().position(|e| e.info.id == key)?;
            let e = a.extensions.remove(i);
            Some((inside(&folder(&a.data_dir), &e.info.dir), e.info.name))
        });
        save();
        if let Some(Some((dir, name))) = gone {
            if let Some(d) = dir {
                let _ = std::fs::remove_dir_all(d);
            }
            note(id, &format!("{name} was removed."));
        }
    };
    find(&w, ext.to_string(), move |found| match found {
        Some(e) => {
            let done = BrowserExtensionRemoveCompletedHandler::create(Box::new(move |r| {
                if r.is_ok() { forget() } else { note(id, "It could not be removed.") }
                Ok(())
            }));
            let _ = unsafe { e.Remove(&done) };
        }
        None => forget(),
    });
}

/// The engine remembers extensions itself. After its data was lost, this puts them back.
pub fn sync(w: &ICoreWebView2) {
    let all = with(|a| {
        let base = folder(&a.data_dir);
        a.extensions.iter().map(|e| (e.info.clone(), base.join(&e.info.dir))).collect::<Vec<_>>()
    });
    for (info, path) in all.unwrap_or_default() {
        let Some(p) = profile(w) else { return };
        find(w, info.id.clone(), move |found| {
            if found.is_some() || !path.is_dir() {
                return;
            }
            let done = ProfileAddBrowserExtensionCompletedHandler::create(Box::new(move |_, ext| {
                if let Some(e) = ext.filter(|_| !info.on) {
                    let _ = unsafe { e.Enable(false, None::<&ICoreWebView2BrowserExtensionEnableCompletedHandler>) };
                }
                Ok(())
            }));
            let _ = unsafe { p.AddBrowserExtension(&HSTRING::from(path.as_path()), &done) };
        });
    }
}

pub fn open_options(ext: &str) {
    let url = with(|a| a.extensions.iter().find(|e| e.info.id == ext).and_then(|e| e.info.options_url())).flatten();
    if let Some(url) = url {
        crate::load_and_show(url, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_inside() {
        let d = Path::new("C:\\x");
        assert_eq!(inside(d, "/img/a.png"), Some(d.join("img/a.png")));
        for bad in ["", "../a", "a/../../b", "C:\\b", "a\\..\\b"] {
            assert_eq!(inside(d, bad), None, "{bad}");
        }
    }

    #[test]
    fn crx_header_is_skipped() {
        let mut crx = b"Cr24\x03\0\0\0\x02\0\0\0hh".to_vec();
        crx.extend(b"PK34");
        assert_eq!(zip_part(&crx), Some(&b"PK34"[..]));
        assert_eq!(zip_part(b"PK34"), Some(&b"PK34"[..]));
        for bad in [&b"MZ"[..], b"Cr24", b"Cr24\x03\0\0\0\xff\xff\xff\xffPK", b""] {
            assert_eq!(zip_part(bad), None);
        }
    }

    #[test]
    fn access_is_explained() {
        let can = |v| abilities(&v).join("|");
        assert_eq!(can(json!({ "permissions": ["storage"] })), "");
        assert!(can(json!({ "content_scripts": [{ "matches": ["*://*/*"] }] })).contains("every website"));
        assert!(can(json!({ "permissions": ["<all_urls>"] })).contains("every website"));
        assert_eq!(can(json!({ "host_permissions": ["https://a.com/*"] })), "Read and change: https://a.com/*");
        assert!(can(json!({ "permissions": ["cookies", "strange"] })).contains("Also asks for: strange"));
    }

    #[test]
    fn folder_end_to_end() {
        let base = std::env::temp_dir().join(format!("lb-ext-{}", std::process::id()));
        let src = base.join("src");
        std::fs::create_dir_all(src.join("_locales/en")).unwrap();
        std::fs::create_dir_all(src.join("_metadata")).unwrap();
        std::fs::write(src.join("_locales/en/messages.json"), r#"{"Name":{"message":"My  tool"}}"#).unwrap();
        let m = json!({ "manifest_version": 3, "name": "__MSG_name__", "version": "1.2", "default_locale": "en",
            "action": { "default_popup": "p.html" }, "icons": { "16": "a.png", "48": "b.png", "128": "c.png" } });
        std::fs::write(src.join("manifest.json"), format!("\u{feff}{m}")).unwrap();
        let r = prepare(&src.join("manifest.json"), &base).unwrap();
        assert_eq!((r.info.name.as_str(), r.info.popup.as_str(), r.info.icon.as_str()), ("My tool", "p.html", "b.png"));
        assert!(r.path.join("manifest.json").is_file() && !r.path.join("_metadata").exists());
        std::fs::write(src.join("manifest.json"), "{}").unwrap();
        assert!(prepare(&src.join("manifest.json"), &base).is_err());
        assert_eq!(std::fs::read_dir(folder(&base)).unwrap().count(), 1, "a failed try leaves nothing behind");
        std::fs::remove_dir_all(&base).unwrap();
    }
}
