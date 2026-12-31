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
use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
use windows::Win32::System::Com::Urlmon::URLDownloadToFileW;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::{engine, import, internal, paint, with, WM_EXTENSION, WM_TELL};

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

/// Splits one level of a protocol buffer into its byte fields; numbers are skipped.
fn fields(mut b: &[u8]) -> Vec<(u64, &[u8])> {
    fn number(b: &mut &[u8]) -> Option<u64> {
        let mut n = 0u64;
        for shift in (0..64).step_by(7) {
            let (&first, rest) = b.split_first()?;
            *b = rest;
            n |= ((first & 0x7f) as u64) << shift;
            if first < 0x80 {
                return Some(n);
            }
        }
        None
    }
    let mut out = Vec::new();
    while let Some(tag) = number(&mut b) {
        match tag & 7 {
            0 if number(&mut b).is_some() => {}
            2 => {
                let Some(n) = number(&mut b).filter(|n| *n <= b.len() as u64) else { break };
                let (field, rest) = b.split_at(n as usize);
                out.push((tag >> 3, field));
                b = rest;
            }
            _ => break,
        }
    }
    out
}

fn sha256(b: &[u8]) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, b, &mut out) }.is_ok().then_some(out)
}

/// Extension ids are written with the letters a to p.
fn letters(id: &[u8]) -> String {
    id.iter().flat_map(|b| [b >> 4, b & 15]).map(|n| (b'a' + n) as char).collect()
}

/// The id a .crx was signed for and its developer's key. Written into the manifest, the key makes
/// the engine use that same id, which some extensions need for signing in.
fn signer(crx: &[u8]) -> Option<(String, Vec<u8>)> {
    if !crx.starts_with(b"Cr24\x03\0\0\0") {
        return None;
    }
    let size = u32::from_le_bytes(crx.get(8..12)?.try_into().ok()?) as usize;
    let header = fields(crx.get(12..size.checked_add(12)?)?);
    let signed = header.iter().find(|(n, _)| *n == 10000)?.1;
    let id = fields(signed).into_iter().find(|(n, _)| *n == 1)?.1;
    // RSA and elliptic curve proofs. The store adds one of its own.
    let keys = header.iter().filter(|(n, _)| matches!(n, 2 | 3)).filter_map(|(_, p)| Some(fields(p).into_iter().find(|(n, _)| *n == 1)?.1));
    let key = keys.into_iter().find(|k| sha256(k).is_some_and(|h| h[..16] == *id))?;
    Some((letters(id), key.to_vec()))
}

fn base64(b: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { ABC[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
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

/// Returns the developer's key if the file holds one.
fn unzip(file: &Path, to: &Path) -> Res<Option<Vec<u8>>> {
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
        Ok(o) if o.status.success() => Ok(signer(&bytes).map(|(_, key)| key)),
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
        let mut key = None;
        if file.file_name().is_some_and(|n| n.eq_ignore_ascii_case("manifest.json")) {
            let from = file.parent().ok_or("That folder cannot be read.")?;
            copy_dir(from, &temp, &mut MAX_BYTES.clone()).map_err(|e| format!("The folder could not be copied: {e}"))?;
        } else {
            key = unzip(file, &temp)?;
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
        let mut m = read_json(&path.join("manifest.json")).ok_or("Its manifest.json could not be read.")?;
        if let (Some(key), Some(all)) = (key, m.as_object_mut()) {
            all.insert("key".into(), base64(&key).into());
            std::fs::write(path.join("manifest.json"), m.to_string()).map_err(|e| e.to_string())?;
        }
        Ok(Ready { info: describe(&path, &m)?, can: abilities(&m), path: path.clone() })
    })();
    let _ = std::fs::remove_dir_all(&temp);
    if made.is_err() {
        let _ = std::fs::remove_dir_all(&path);
    }
    made
}

// ---- installing -------------------------------------------------------------------------------

/// Asks for a file, then installs it.
pub fn choose_file(id: u64) {
    if let Some(path) = internal::choose("Extensions (*.crx, *.zip, manifest.json)\0*.crx;*.zip;manifest.json\0\0") {
        start(id, move |dir| prepare(&path, dir));
    }
}

/// An extension installed in another browser on this PC.
pub struct Elsewhere {
    pub id: String,
    pub name: String,
    pub version: String,
    /// That browser, and its profile if there are several.
    pub from: String,
    path: PathBuf,
}

fn is_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

/// "1.10.2_0" as numbers, so that 1.10 counts as newer than 1.9.
fn version_of(dir: &Path) -> Vec<u32> {
    let name = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
    name.split(['.', '_']).map(|n| n.parse().unwrap_or(0)).collect()
}

pub fn elsewhere(sources: Vec<import::Source>) -> Vec<Elsewhere> {
    // Part of Chrome itself; its own list hides it too.
    const HIDDEN: &str = "nmmhkkegccagdldgiimedpiccmgmieda";
    let mut out = Vec::new();
    for s in sources.into_iter().filter(|s| s.kind == import::Kind::Chromium) {
        for dir in import::subfolders(&s.path.join("Extensions")) {
            let id = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let newest = import::subfolders(&dir).into_iter().filter(|v| v.join("manifest.json").is_file()).max_by_key(|v| version_of(v));
            let Some(path) = newest.filter(|_| is_id(&id) && id != HIDDEN) else { continue };
            let Some(info) = read_json(&path.join("manifest.json")).and_then(|m| describe(&path, &m).ok()) else { continue };
            out.push(Elsewhere { id, name: info.name, version: info.version, from: s.name.clone(), path });
        }
    }
    out.sort_by_key(|e| (e.name.to_lowercase(), e.from.clone()));
    out
}

/// Copies one over. The page only names it; we look for it again ourselves.
pub fn import(id: u64, ext: &str, from: &str) {
    match elsewhere(internal::sources()).into_iter().find(|e| e.id == ext && e.from == from) {
        Some(e) => start(id, move |dir| prepare(&e.path.join("manifest.json"), dir)),
        None => note(id, "That extension is no longer there. Reload this page."),
    }
}

/// The extension a Chrome Web Store page is about.
pub fn store_id(url: &str) -> Option<&str> {
    let path = url.strip_prefix("https://chromewebstore.google.com/detail/")?;
    path.split(['?', '#']).next()?.split('/').find(|s| is_id(s))
}

/// Installs what the store page in this tab is about.
pub fn from_store(id: u64) {
    let Some(Some((ext, env))) = with(|a| {
        let ext = store_id(&a.tab(id)?.url)?.to_string();
        if a.getting.is_some() {
            return None;
        }
        a.getting = Some(ext.clone());
        Some((ext, a.engine.env.clone()))
    }) else {
        return;
    };
    crate::redraw();
    let version = env.map(|e| engine::text(|p| unsafe { e.BrowserVersionString(p) })).unwrap_or_default();
    // "159.0.1.2 beta": only the number is wanted.
    let version = version.split(' ').next().filter(|v| !v.is_empty()).unwrap_or("140.0.0.0").to_string();
    start(id, move |dir| {
        let file = dir.join(format!("{ext}.crx"));
        let made = download(&ext, &version, &file).and_then(|_| prepare(&file, dir));
        let _ = std::fs::remove_file(&file);
        made
    });
}

fn download(ext: &str, version: &str, to: &Path) -> Res<()> {
    let url = format!(
        "https://clients2.google.com/service/update2/crx?response=redirect&prodversion={version}\
         &acceptformat=crx2,crx3&x=id%3D{ext}%26installsource%3Dondemand%26uc"
    );
    let got = unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let got = URLDownloadToFileW(None, &HSTRING::from(url), &HSTRING::from(to), 0, None);
        if com {
            CoUninitialize();
        }
        got
    };
    got.map_err(|e| format!("It could not be downloaded. {}", e.message()))?;
    let bytes = std::fs::read(to).map_err(|_| "The store did not offer it to this browser.")?;
    match signer(&bytes) {
        Some((id, _)) if id == ext => Ok(()),
        _ => Err("The store did not offer it to this browser.".into()),
    }
}

/// Opens the store, searching for `q` if there is something to search for.
pub fn open_store(q: &str) {
    let q = q.trim();
    let url = match q {
        "" => "https://chromewebstore.google.com/category/extensions".to_string(),
        _ => format!("https://chromewebstore.google.com/search/{}", crate::address::encode(q)),
    };
    crate::post(crate::Cmd::ShowTab, crate::add_tab(url, None));
}

/// Gets an extension ready on another thread, then `prepared` continues.
fn start(id: u64, job: impl FnOnce(&Path) -> Res<Ready> + Send + 'static) {
    let Some((hwnd, dir)) = with(|a| (a.hwnd.0 as usize, a.data_dir.clone())) else { return };
    std::thread::spawn(move || {
        let raw = Box::into_raw(Box::new(job(&dir)));
        let hwnd = windows::Win32::Foundation::HWND(hwnd as *mut _);
        if unsafe { PostMessageW(Some(hwnd), WM_EXTENSION, WPARAM(id as usize), LPARAM(raw as isize)) }.is_err() {
            drop(unsafe { Box::from_raw(raw) });
        }
    });
}

pub fn prepared(id: u64, made: Res<Ready>) {
    with(|a| a.getting = None);
    crate::redraw();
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
        return if on_own_page(id) { note(id, "Not installed.") };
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
        let replaced = with(|a| {
            let new = with_icon(&a.data_dir, info);
            let old = a.extensions.iter().position(|e| e.info.id == new.info.id);
            let base = folder(&a.data_dir);
            match old {
                Some(i) => inside(&base, &std::mem::replace(&mut a.extensions[i], new).info.dir),
                None => {
                    a.extensions.push(new);
                    None
                }
            }
        });
        save();
        if let Some(Some(old)) = replaced {
            let _ = std::fs::remove_dir_all(old);
        }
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

fn on_own_page(id: u64) -> bool {
    with(|a| a.tab(id).is_some_and(|t| t.url.starts_with(internal::ORIGIN))) == Some(true)
}

/// Says what happened: on the extensions page, with the new list, or else in a message.
fn note(id: u64, text: &str) {
    if on_own_page(id) {
        internal::reply(id, &json!({ "op": "imported", "text": text }));
        return list(id);
    }
    // Not from in here, which may be one of the engine's callbacks.
    let Some(hwnd) = with(|a| a.hwnd) else { return };
    let raw = Box::into_raw(Box::new(text.to_string()));
    if unsafe { PostMessageW(Some(hwnd), WM_TELL, WPARAM(0), LPARAM(raw as isize)) }.is_err() {
        drop(unsafe { Box::from_raw(raw) });
    }
}

pub fn list_elsewhere(id: u64) {
    let all: Vec<Value> = elsewhere(internal::sources())
        .into_iter()
        .map(|e| json!({ "id": e.id, "name": e.name, "version": e.version, "from": e.from }))
        .collect();
    internal::reply(id, &json!({ "op": "elsewhere", "items": all }));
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
    fn signed_id_is_found() {
        let part = |n: u64, b: &[u8]| {
            let (mut out, mut tag) = (Vec::new(), n << 3 | 2);
            while tag > 0x7f {
                out.push(tag as u8 | 0x80);
                tag >>= 7;
            }
            out.extend([tag as u8, b.len() as u8]);
            out.extend(b);
            out
        };
        let id = sha256(b"dev").unwrap()[..16].to_vec();
        let header = [part(2, &part(1, b"store")), part(2, &part(1, b"dev")), part(10000, &part(1, &id))].concat();
        let mut crx = b"Cr24\x03\0\0\0".to_vec();
        crx.extend((header.len() as u32).to_le_bytes());
        crx.extend(&header);
        assert_eq!(signer(&crx), Some((letters(&id), b"dev".to_vec())));
        for n in 0..crx.len() {
            assert_eq!(signer(&crx[..n]), None);
        }
        assert_eq!(letters(&[0x0f, 0xa1]), "apkb");
        assert_eq!([base64(b"a"), base64(b"ab"), base64(b"abc"), base64(b"abcd")], ["YQ==", "YWI=", "YWJj", "YWJjZA=="]);
    }

    #[test]
    fn store_pages_are_recognised() {
        let id = "eimadpbcbfnmbkopoojfekhnkhdbieeh";
        for ok in [format!("dark-reader/{id}"), format!("{id}?hl=sq"), format!("dark-reader/{id}/reviews")] {
            assert_eq!(store_id(&format!("https://chromewebstore.google.com/detail/{ok}")), Some(id));
        }
        for bad in [format!("https://evil.com/detail/{id}"), format!("http://chromewebstore.google.com/detail/{id}"), "https://chromewebstore.google.com/detail/x".into()] {
            assert_eq!(store_id(&bad), None);
        }
    }

    #[test]
    fn newest_version_in_another_browser_is_used() {
        let base = std::env::temp_dir().join(format!("lb-else-{}", std::process::id()));
        let id = "eimadpbcbfnmbkopoojfekhnkhdbieeh";
        for v in ["1.9.0", "1.10.0"] {
            let dir = base.join("Extensions").join(id).join(format!("{v}_0"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("manifest.json"), json!({ "manifest_version": 3, "name": "X", "version": v }).to_string()).unwrap();
        }
        let s = import::Source { name: "Chrome".into(), path: base.clone(), kind: import::Kind::Chromium };
        let all = elsewhere(vec![s]);
        assert_eq!((all.len(), all[0].version.as_str(), all[0].from.as_str()), (1, "1.10.0", "Chrome"));
        std::fs::remove_dir_all(&base).unwrap();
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
