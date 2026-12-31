//! Ad and tracker blocking with Brave's engine and the EasyList and EasyPrivacy filter lists.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, SystemTime};

use adblock::lists::{FilterSet, ParseOptions};
use adblock::request::Request;
use adblock::Engine;
use windows::core::HSTRING;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::Urlmon::URLDownloadToFileW;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

const LISTS: [&str; 2] =
    ["https://easylist.to/easylist/easylist.txt", "https://easylist.to/easylist/easyprivacy.txt"];
const CACHE: &str = "filters.bin";
const MAX_AGE: Duration = Duration::from_secs(4 * 24 * 3600);

#[derive(Default)]
pub struct Blocker {
    engine: Option<Engine>,
    /// Sites where the user allows ads, without "www.".
    pub allowed: BTreeSet<String>,
}

/// "https://www.example.com/x" -> "example.com"
pub fn site(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next()?.rsplit('@').next()?;
    let host = host.split(':').next()?;
    Some(host.strip_prefix("www.").unwrap_or(host)).filter(|h| !h.is_empty())
}

impl Blocker {
    pub fn new(allowed: BTreeSet<String>) -> Self {
        Blocker { engine: None, allowed }
    }

    /// Takes the compiled lists prepared by `start`. False if they are unusable.
    pub fn load(&mut self, bytes: &[u8]) -> bool {
        let mut e = Engine::new_with_list_text("");
        let ok = e.deserialize(bytes).is_ok();
        if ok {
            self.engine = Some(e);
        }
        ok
    }

    pub fn ready(&self) -> bool {
        self.engine.is_some()
    }

    fn engine_for(&self, page: &str) -> Option<&Engine> {
        let site = site(page)?;
        if self.allowed.contains(site) { None } else { self.engine.as_ref() }
    }

    pub fn blocks(&self, url: &str, page: &str, kind: &str) -> bool {
        let Some(engine) = self.engine_for(page) else { return false };
        Request::new(url, page, kind, "get").is_ok_and(|r| engine.check_network_request(&r).should_block())
    }

    /// A script that hides leftover ad boxes on this page.
    pub fn hiding_script(&self, page: &str) -> Option<String> {
        let found = self.engine_for(page)?.url_cosmetic_resources(page);
        if found.hide_selectors.is_empty() {
            return None;
        }
        // One rule each, so a selector the engine does not know spoils only itself.
        let css: String = found.hide_selectors.iter().map(|s| format!("{s}{{display:none!important}}\n")).collect();
        let css = serde_json::to_string(&css).ok()?;
        Some(format!(
            "(()=>{{const s=new CSSStyleSheet();s.replaceSync({css});document.adoptedStyleSheets=[...document.adoptedStyleSheets,s]}})()"
        ))
    }
}

/// Loads the saved lists, then refreshes them if they are missing or old. Each result is posted
/// to the window as a boxed `Vec<u8>`.
pub fn start(hwnd: HWND, dir: std::path::PathBuf, message: u32) {
    let hwnd = hwnd.0 as usize;
    std::thread::spawn(move || {
        let send = |bytes: Vec<u8>| {
            let raw = Box::into_raw(Box::new(bytes));
            let hwnd = HWND(hwnd as *mut _);
            if unsafe { PostMessageW(Some(hwnd), message, WPARAM(0), LPARAM(raw as isize)) }.is_err() {
                drop(unsafe { Box::from_raw(raw) });
            }
        };
        let cache = dir.join(CACHE);
        let mut fresh = false;
        if let Ok(bytes) = std::fs::read(&cache) {
            // A newer version of this program may not read an older cache.
            if Blocker::default().load(&bytes) {
                fresh = std::fs::metadata(&cache)
                    .and_then(|m| m.modified())
                    .is_ok_and(|t| SystemTime::now().duration_since(t).is_ok_and(|age| age < MAX_AGE));
                send(bytes);
            }
        }
        if fresh {
            return;
        }
        // On failure the old lists stay in use, and the next start tries again.
        if let Some(bytes) = download(&dir) {
            let part = dir.join("filters.tmp");
            if std::fs::write(&part, &bytes).is_ok() {
                let _ = std::fs::rename(&part, &cache);
            }
            send(bytes);
        }
    });
}

fn download(dir: &Path) -> Option<Vec<u8>> {
    let mut set = FilterSet::new(false);
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let mut ok = true;
        for (i, url) in LISTS.iter().enumerate() {
            let file = dir.join(format!("list{i}.tmp"));
            let got = URLDownloadToFileW(None, &HSTRING::from(*url), &HSTRING::from(file.as_path()), 0, None).is_ok();
            let text = if got { std::fs::read_to_string(&file).unwrap_or_default() } else { String::new() };
            let _ = std::fs::remove_file(&file);
            // Not a sign-in page from a hotel Wi-Fi, for example.
            if text.starts_with("[Adblock") && text.len() > 100_000 {
                set.add_filter_list(text, ParseOptions::default());
            } else {
                ok = false;
            }
        }
        if com {
            CoUninitialize();
        }
        if !ok {
            return None;
        }
    }
    Some(Engine::new_with_filter_set(set).serialize())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocker() -> Blocker {
        let mut b = Blocker::default();
        assert!(!b.blocks("https://ads.test/x.js", "https://a.com/", "script"), "nothing is blocked before loading");
        let e = Engine::new_with_list_text("[Adblock Plus 2.0]\n||ads.test^$third-party\na.com##.promo\n");
        assert!(b.load(&e.serialize()));
        b
    }

    #[test]
    fn blocks_listed_requests_only() {
        let b = blocker();
        assert!(b.blocks("https://cdn.ads.test/x.js", "https://a.com/", "script"));
        assert!(!b.blocks("https://a.com/x.js", "https://a.com/", "script"));
        assert!(!b.blocks("https://cdn.ads.test/x.js", "https://www.ads.test/", "script"));
    }

    #[test]
    fn allowed_sites_are_left_alone() {
        let mut b = blocker();
        assert!(b.hiding_script("https://www.a.com/p").unwrap().contains(".promo"));
        b.allowed.insert("a.com".into());
        assert!(!b.blocks("https://ads.test/x.js", "https://www.a.com/p", "script"));
        assert!(b.hiding_script("https://www.a.com/p").is_none());
        assert!(b.blocks("https://ads.test/x.js", "https://b.com/", "script"));
    }

    #[test]
    fn damaged_cache_is_refused() {
        assert!(!Blocker::default().load(b"not a cache"));
    }

    #[test]
    fn site_names() {
        assert_eq!(site("https://www.example.com:8080/x"), Some("example.com"));
        assert_eq!(site("http://u:p@b.example.com?x"), Some("b.example.com"));
        assert_eq!(site("about:blank"), None);
    }
}
