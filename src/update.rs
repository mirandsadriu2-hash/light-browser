//! Keeps an installed copy up to date with the releases on GitHub. The installer replaces the
//! program while it runs; the new version starts the next time, or when the user restarts it.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use windows::core::HSTRING;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::Urlmon::URLDownloadToFileW;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::{extensions, memory, with, WM_UPDATE};

type Res<T> = Result<T, String>;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST: &str = "https://api.github.com/repos/mirandsadriu2-hash/light-browser/releases/latest";
const FILES: &str = "https://github.com/mirandsadriu2-hash/light-browser/releases/download/";
const SETUP: &str = "LightBrowserSetup.exe";
/// Seconds between looks. The first comes a little after the start, to not slow it down.
const EVERY: u64 = 6 * 3600;
const FIRST: u64 = 20;

/// What came out of a look: the version now installed, or `None` if there is nothing newer.
pub type Found = Res<Option<String>>;

#[derive(Default)]
pub struct Updater {
    /// Installed and waiting for a restart.
    pub ready: Option<String>,
    busy: bool,
    next: u64,
}

#[derive(Debug, PartialEq)]
struct Release {
    version: String,
    url: String,
    sha256: String,
}

fn numbers(v: &str) -> Option<Vec<u32>> {
    v.split('.').map(|n| n.parse().ok()).collect::<Option<Vec<u32>>>().filter(|n| n.len() == 3)
}

fn newer(a: &str, b: &str) -> bool {
    matches!((numbers(a), numbers(b)), (Some(a), Some(b)) if a > b)
}

fn read(release: &Value) -> Option<Release> {
    let version = release["tag_name"].as_str()?.strip_prefix('v')?.to_string();
    numbers(&version)?;
    let file = release["assets"].as_array()?.iter().find(|f| f["name"] == SETUP)?;
    let url = file["browser_download_url"].as_str()?.to_string();
    let sha256 = file["digest"].as_str()?.strip_prefix("sha256:")?.to_ascii_lowercase();
    (url == format!("{FILES}v{version}/{SETUP}") && sha256.len() == 64).then_some(Release { version, url, sha256 })
}

/// Downloads a file. Call it on a thread of its own.
pub fn fetch(url: &str, to: &Path) -> Res<()> {
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let got = URLDownloadToFileW(None, &HSTRING::from(url), &HSTRING::from(to), 0, None);
        if com {
            CoUninitialize();
        }
        got.map_err(|e| e.message())
    }
}

/// The folder this copy was installed in; `None` for one that was only built or copied.
fn installed_in() -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    dir.join("uninstall.exe").is_file().then_some(dir)
}

fn work(dir: &Path, program: &Path) -> Found {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    // Another window may be at it already.
    let lock = std::fs::File::create(dir.join("lock")).map_err(|e| e.to_string())?;
    lock.try_lock().map_err(|_| "Another window is updating.")?;

    let list = dir.join("latest.json");
    // The changing part keeps Windows from answering with an old copy.
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    fetch(&format!("{LATEST}?{stamp}"), &list).map_err(|e| format!("GitHub could not be reached. {e}"))?;
    let text = std::fs::read(&list).unwrap_or_default();
    let _ = std::fs::remove_file(&list);
    let release = serde_json::from_slice(&text).ok().and_then(|v| read(&v)).ok_or("The answer from GitHub was not understood.")?;
    if !newer(&release.version, VERSION) {
        return Ok(None);
    }
    let done = dir.join("installed.txt");
    if std::fs::read_to_string(&done).is_ok_and(|v| v.trim() == release.version) {
        // By another window, which leaves this one running the old version.
        return Ok(Some(release.version));
    }
    let setup = dir.join(SETUP);
    let made = (|| {
        fetch(&release.url, &setup).map_err(|e| format!("The new version could not be downloaded. {e}"))?;
        let bytes = std::fs::read(&setup).map_err(|e| e.to_string())?;
        let sum: String = extensions::sha256(&bytes).unwrap_or_default().iter().map(|b| format!("{b:02x}")).collect();
        if sum != release.sha256 {
            return Err("The download was damaged.".to_string());
        }
        let run = Command::new(&setup).args(["/silent", "/dir"]).arg(program).creation_flags(CREATE_NO_WINDOW).status();
        match run {
            Ok(s) if s.success() => Ok(()),
            _ => Err("The new version could not be installed.".to_string()),
        }
    })();
    let _ = std::fs::remove_file(&setup);
    made?;
    let _ = std::fs::write(&done, &release.version);
    Ok(Some(release.version))
}

/// Called every few seconds.
pub fn tick() {
    let now = memory::now();
    let due = with(|a| {
        let u = &mut a.updater;
        if u.next == 0 {
            u.next = now + FIRST;
        }
        a.settings.auto_update && u.ready.is_none() && now >= u.next
    });
    if due == Some(true) {
        check(0);
    }
}

/// Looks for a new version and installs it. `asked` is the settings tab that wants to know, or 0.
pub fn check(asked: u64) {
    let Some(program) = installed_in() else {
        return finished(asked, Err("This copy was not installed, so it does not update itself.".into()));
    };
    let start = with(|a| {
        a.updater.next = memory::now() + EVERY;
        let free = !std::mem::replace(&mut a.updater.busy, true);
        free.then(|| (a.hwnd.0 as usize, a.data_dir.join("Update")))
    });
    let Some(Some((hwnd, dir))) = start else { return };
    std::thread::spawn(move || {
        let raw = Box::into_raw(Box::new(work(&dir, &program)));
        if unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), WM_UPDATE, WPARAM(asked as usize), LPARAM(raw as isize)) }.is_err() {
            drop(unsafe { Box::from_raw(raw) });
        }
    });
}

pub fn finished(asked: u64, found: Found) {
    with(|a| {
        a.updater.busy = false;
        a.updater.next = memory::now() + EVERY;
        if let Ok(Some(v)) = &found {
            a.updater.ready = Some(v.clone());
        }
    });
    crate::redraw();
    let text = match found {
        Ok(Some(v)) => format!("Version {v} is installed. It starts the next time you open the browser."),
        Ok(None) => "You have the newest version.".into(),
        Err(e) => e,
    };
    crate::internal::reply(asked, &serde_json::json!({ "op": "imported", "text": text }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn versions_compare_as_numbers() {
        assert!(newer("0.1.10", "0.1.9") && newer("1.0.0", "0.9.9"));
        for (a, b) in [("0.1.2", "0.1.2"), ("0.1.1", "0.1.2"), ("x", "0.1.2"), ("0.2", "0.1.2"), ("", "0.1.2")] {
            assert!(!newer(a, b), "{a}");
        }
    }

    #[test]
    fn only_our_own_installer_is_taken() {
        let release = |url: &str, digest: &str| {
            json!({ "tag_name": "v9.9.9", "assets": [{ "name": "other" }, { "name": SETUP, "browser_download_url": url, "digest": digest }] })
        };
        let (url, sum) = (format!("{FILES}v9.9.9/{SETUP}"), "ab".repeat(32));
        let r = read(&release(&url, &format!("sha256:{sum}"))).unwrap();
        assert_eq!((r.version.as_str(), r.url, r.sha256), ("9.9.9", url.clone(), sum.clone()));
        assert_eq!(read(&release("https://evil.com/x.exe", &format!("sha256:{sum}"))), None);
        assert_eq!(read(&release(&url, "")), None);
        assert_eq!(read(&json!({ "message": "rate limit" })), None);
    }
}
