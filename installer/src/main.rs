#![windows_subsystem = "windows"]

//! Installs Light Browser for the current user, without administrator rights, and adds
//! Microsoft's WebView2 Runtime if the PC does not have it. The same program uninstalls.
//!
//! `setup [/silent] [/dir <folder>] [/uninstall]`

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use webview2_com::Microsoft::Web::WebView2::Win32::GetAvailableCoreWebView2BrowserVersionString;
use windows::core::{w, Interface, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{GetStockObject, DEFAULT_GUI_FONT};
use windows::Win32::Security::Cryptography::{CertGetNameStringW, CERT_NAME_ATTR_TYPE};
use windows::Win32::Security::WinTrust::*;
use windows::Win32::System::Com::Urlmon::URLDownloadToFileW;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{FOLDERID_Desktop, IShellLinkW, SHChangeNotify, SHGetKnownFolderPath, KF_FLAG_DEFAULT, ShellLink, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
use windows::Win32::UI::WindowsAndMessaging::*;

const NAME: &str = "Light Browser";
const EXE: &str = "LightBrowser.exe";
const UNINSTALLER: &str = "uninstall.exe";
const REPLACED: &str = "LightBrowser.replaced-";
static ICON: &[u8] = include_bytes!("../../assets/icon.ico");
/// Set by build.ps1.
static BROWSER: &[u8] = include_bytes!(env!("BROWSER_EXE"));
const KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\LightBrowser";
/// Microsoft's permanent link to the small WebView2 installer.
const WEBVIEW2: &str = "https://go.microsoft.com/fwlink/p/?LinkId=2124703";

type Res<T> = Result<T, String>;

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |a: &str| args.iter().any(|x| x.eq_ignore_ascii_case(a));
    let dir = args.iter().position(|a| a.eq_ignore_ascii_case("/dir")).and_then(|i| args.get(i + 1)).map(PathBuf::from);
    let silent = has("/silent");
    let dir_missing = has("/dir") && dir.as_ref().is_none_or(|d| !d.is_absolute());

    let result = if dir_missing {
        Err("/dir needs a full folder path after it.".into())
    } else if has("/uninstall") {
        // Installed next to the browser, so its own folder is the one to clean.
        let here = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
        match dir.or(here) {
            Some(d) => uninstall(&d, silent),
            None => Err("Could not find the installed program.".into()),
        }
    } else {
        let dir = dir.unwrap_or_else(|| env_dir("LOCALAPPDATA").join("Programs").join("LightBrowser"));
        if silent { install(&dir) } else { install_with_window(dir) }
    };
    if let Err(e) = result {
        if !silent {
            message(&e, MB_ICONERROR);
        }
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn env_dir(k: &str) -> PathBuf {
    std::env::var_os(k).map(PathBuf::from).unwrap_or_default()
}

fn message(text: &str, kind: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(NAME), kind) }
}

// ---- install --------------------------------------------------------------------------------

fn install(dir: &Path) -> Res<()> {
    if !has_webview2() {
        add_webview2()?;
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let exe = dir.join(EXE);
    let part = dir.join("LightBrowser.new");
    std::fs::write(&part, BROWSER).map_err(|e| format!("Could not write to {}: {e}", dir.display()))?;
    remove_replaced(dir);
    if std::fs::rename(&part, &exe).is_err() {
        // Open right now, or held by an AI app. Windows allows renaming a running program, so it
        // carries on under another name and the new version starts next time.
        let aside = dir.join(format!("{REPLACED}{}.exe", std::process::id()));
        let moved = std::fs::rename(&exe, &aside).and_then(|_| {
            std::fs::rename(&part, &exe).inspect_err(|_| {
                let _ = std::fs::rename(&aside, &exe);
            })
        });
        if moved.is_err() {
            let _ = std::fs::remove_file(&part);
            return Err(format!("{NAME} could not be replaced. Close it, then run this again."));
        }
    }
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let un = dir.join(UNINSTALLER);
    if me != un {
        std::fs::copy(&me, &un).map_err(|e| format!("Could not add the uninstaller: {e}"))?;
    }
    let icon = place_icon(dir).map_err(|e| format!("Could not write to {}: {e}", dir.display()))?;
    shortcut(&exe, &icon, &start_menu_link()).map_err(|e| format!("Could not add the Start menu shortcut: {}", e.message()))?;
    if let Some(link) = desktop_link() {
        // Some company PCs lock the desktop; the browser works without this one.
        let _ = shortcut(&exe, &icon, &link);
    }
    register(dir, &icon, &un).map_err(|e| format!("Could not register the program: {}", e.message()))?;
    // Windows keeps showing the old icon of a replaced program until told.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    Ok(())
}

fn icons(dir: &Path) -> Vec<PathBuf> {
    let all = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path());
    all.filter(|p| p.extension().is_some_and(|e| e == "ico") && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("logo-"))).collect()
}

/// Windows remembers icons by file name and does not notice a new picture under an old name, so
/// each logo gets a name of its own.
fn place_icon(dir: &Path) -> std::io::Result<PathBuf> {
    let hash = ICON.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x0100_0000_01b3));
    let icon = dir.join(format!("logo-{hash:016x}.ico"));
    for old in icons(dir).iter().filter(|p| **p != icon) {
        let _ = std::fs::remove_file(old);
    }
    std::fs::write(&icon, ICON)?;
    Ok(icon)
}

/// Deletes versions replaced earlier while they were running. Those still running stay.
fn remove_replaced(dir: &Path) {
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = f.file_name().to_string_lossy().into_owned();
        if name.starts_with(REPLACED) && name.ends_with(".exe") {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

fn has_webview2() -> bool {
    let mut v = PWSTR::null();
    unsafe {
        let ok = GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut v).is_ok();
        let found = ok && !v.is_null() && !v.is_empty();
        CoTaskMemFree(Some(v.0 as *const _));
        found
    }
}

fn add_webview2() -> Res<()> {
    let folder = std::env::temp_dir().join(format!("LightBrowserSetup-{}", std::process::id()));
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let file = folder.join("MicrosoftEdgeWebview2Setup.exe");
    let result = (|| {
        unsafe { URLDownloadToFileW(None, &HSTRING::from(WEBVIEW2), &HSTRING::from(file.as_path()), 0, None) }
            .map_err(|_| "Could not download Microsoft WebView2. Check the internet connection and try again.".to_string())?;
        if !signed_by_microsoft(&file) {
            return Err("The WebView2 download was not signed by Microsoft, so it was not run.".to_string());
        }
        let _ = Command::new(&file).args(["/silent", "/install"]).status().map_err(|e| e.to_string())?;
        // Its exit code also covers "already installed", so look for the result instead.
        if has_webview2() { Ok(()) } else { Err("Microsoft WebView2 could not be installed. Try installing it from Microsoft's website.".to_string()) }
    })();
    let _ = std::fs::remove_file(&file);
    let _ = std::fs::remove_dir(&folder);
    result
}

/// A valid Windows signature whose certificate belongs to Microsoft Corporation.
fn signed_by_microsoft(file: &Path) -> bool {
    let path = HSTRING::from(file);
    unsafe {
        let mut info = WINTRUST_FILE_INFO {
            cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
            pcwszFilePath: PCWSTR(path.as_ptr()),
            ..Default::default()
        };
        let mut data = WINTRUST_DATA {
            cbStruct: size_of::<WINTRUST_DATA>() as u32,
            dwUIChoice: WTD_UI_NONE,
            fdwRevocationChecks: WTD_REVOKE_NONE,
            dwUnionChoice: WTD_CHOICE_FILE,
            Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
            dwStateAction: WTD_STATEACTION_VERIFY,
            ..Default::default()
        };
        let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let none = HWND(INVALID_HANDLE_VALUE.0);
        let valid = WinVerifyTrust(none, &mut action, &mut data as *mut _ as *mut _) == 0;
        let mut signer = String::new();
        if valid {
            let provider = WTHelperProvDataFromStateData(data.hWVTStateData);
            let s = if provider.is_null() { std::ptr::null_mut() } else { WTHelperGetProvSignerFromChain(provider, 0, false, 0) };
            let cert = if s.is_null() { std::ptr::null_mut() } else { WTHelperGetProvCertFromChain(s, 0) };
            if !cert.is_null() {
                // 2.5.4.10 is the certificate's organization.
                let oid = c"2.5.4.10";
                let mut name = [0u16; 256];
                let n = CertGetNameStringW((*cert).pCert, CERT_NAME_ATTR_TYPE, 0, Some(oid.as_ptr() as *const _), Some(&mut name));
                signer = String::from_utf16_lossy(&name[..(n as usize).saturating_sub(1)]);
            }
        }
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(none, &mut action, &mut data as *mut _ as *mut _);
        valid && signer == "Microsoft Corporation"
    }
}

fn desktop_link() -> Option<PathBuf> {
    // Asked from Windows, because OneDrive moves the desktop.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None).ok()?;
        let dir = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        Some(PathBuf::from(dir?).join(format!("{NAME}.lnk")))
    }
}

fn start_menu_link() -> PathBuf {
    env_dir("APPDATA").join("Microsoft\\Windows\\Start Menu\\Programs").join(format!("{NAME}.lnk"))
}

fn shortcut(exe: &Path, icon: &Path, path: &Path) -> windows::core::Result<()> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe))?;
        link.SetIconLocation(&HSTRING::from(icon), 0)?;
        link.SetDescription(w!("A small browser that puts unused tabs to sleep"))?;
        // Same name as the browser gives itself, so its window and a pinned shortcut are one button.
        let id = PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 5 };
        let store: IPropertyStore = link.cast()?;
        store.SetValue(&id, &PROPVARIANT::from("LightBrowser.App"))?;
        store.Commit()?;
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(path), true)
    }
}

/// The entry in Windows Settings > Installed apps.
fn register(dir: &Path, icon: &Path, un: &Path) -> windows::core::Result<()> {
    unsafe {
        let mut key = HKEY::default();
        RegCreateKeyW(HKEY_CURRENT_USER, &HSTRING::from(KEY), &mut key).ok()?;
        let text = |name: &str, value: String| {
            let v: Vec<u8> = value.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
            RegSetValueExW(key, &HSTRING::from(name), None, REG_SZ, Some(&v)).ok()
        };
        let number = |name: &str, v: u32| RegSetValueExW(key, &HSTRING::from(name), None, REG_DWORD, Some(&v.to_le_bytes())).ok();
        let r = text("DisplayName", NAME.into())
            .and_then(|_| text("DisplayVersion", env!("CARGO_PKG_VERSION").into()))
            .and_then(|_| text("DisplayIcon", icon.display().to_string()))
            .and_then(|_| text("InstallLocation", dir.display().to_string()))
            .and_then(|_| text("UninstallString", format!("\"{}\" /uninstall", un.display())))
            .and_then(|_| text("QuietUninstallString", format!("\"{}\" /uninstall /silent", un.display())))
            .and_then(|_| number("EstimatedSize", (BROWSER.len() * 2 / 1024) as u32))
            .and_then(|_| number("NoModify", 1))
            .and_then(|_| number("NoRepair", 1));
        let _ = RegCloseKey(key);
        r
    }
}

// ---- uninstall ------------------------------------------------------------------------------

fn uninstall(dir: &Path, silent: bool) -> Res<()> {
    let exe = dir.join(EXE);
    if !exe.is_file() {
        return Err(format!("{NAME} is not installed in {}.", dir.display()));
    }
    if !silent && message(&format!("Remove {NAME} from this PC?"), MB_OKCANCEL | MB_ICONQUESTION) != IDOK {
        return Ok(());
    }
    std::fs::remove_file(&exe).map_err(|_| format!("{NAME} is open. Close it, then try again."))?;
    remove_replaced(dir);
    for f in icons(dir).into_iter().chain([start_menu_link()]).chain(desktop_link()) {
        let _ = std::fs::remove_file(f);
    }
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(KEY));
    }
    // Personal data is kept unless the user says otherwise.
    let data = env_dir("LOCALAPPDATA").join("LightBrowser");
    if !silent
        && data.join("browser.db").is_file()
        && message("Also delete your bookmarks, history and sign-ins? This cannot be undone.", MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING) == IDYES
    {
        std::fs::remove_dir_all(&data).map_err(|e| format!("Some personal data could not be deleted: {e}"))?;
    }
    // A running program cannot delete itself: a hidden command does it a moment later. rmdir
    // without /s only removes the folder if nothing else is in it.
    let un = dir.join(UNINSTALLER);
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = Command::new("cmd.exe")
        .raw_arg(format!("/d /c \"ping -n 3 127.0.0.1 >nul & del \"{}\" & rmdir \"{}\"\"", un.display(), dir.display()))
        .current_dir(std::env::temp_dir())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
    if !silent {
        message(&format!("{NAME} was removed."), MB_ICONINFORMATION);
    }
    Ok(())
}

// ---- window ---------------------------------------------------------------------------------

const WM_DONE: u32 = WM_APP + 1;
const INSTALL: usize = 1;
const CANCEL: usize = 2;

fn install_with_window(dir: PathBuf) -> Res<()> {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).map_err(|e| e.message())?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(16 as *mut _),
            lpszClassName: w!("LightBrowserSetup"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let dpi = GetDpiForSystem() as i32;
        let px = |v: i32| v * dpi / 96;
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
        let mut r = RECT { left: 0, top: 0, right: px(420), bottom: px(150) };
        let _ = AdjustWindowRectExForDpi(&mut r, style, false, WINDOW_EX_STYLE(0), dpi as u32);
        let (w_, h_) = (r.right - r.left, r.bottom - r.top);
        let (x, y) = ((GetSystemMetrics(SM_CXSCREEN) - w_) / 2, (GetSystemMetrics(SM_CYSCREEN) - h_) / 2);
        let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), class.lpszClassName, &HSTRING::from(format!("{NAME} setup")), style, x, y, w_, h_, None, None, Some(instance), None)
            .map_err(|e| e.message())?;
        let mut m = NONCLIENTMETRICSW { cbSize: size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
        let got = SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS.0, m.cbSize, Some(&mut m as *mut _ as *mut _), 0, dpi as u32).is_ok();
        let font = if got { windows::Win32::Graphics::Gdi::CreateFontIndirectW(&m.lfMessageFont).0 } else { GetStockObject(DEFAULT_GUI_FONT).0 };
        let add = |class: PCWSTR, text: &str, style: u32, id: usize, x, y, w, h| {
            let c = CreateWindowExW(WINDOW_EX_STYLE(0), class, &HSTRING::from(text), WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                px(x), px(y), px(w), px(h), Some(hwnd), Some(HMENU(id as *mut _)), Some(instance), None);
            if let Ok(c) = c {
                SendMessageW(c, WM_SETFONT, Some(WPARAM(font as usize)), Some(LPARAM(1)));
            }
        };
        let extra = if has_webview2() { "" } else { "\nMicrosoft WebView2, which it needs to show pages, will be downloaded and installed too." };
        add(w!("STATIC"), &format!("Install {NAME} for your Windows account?{extra}"), 0, TEXT, 20, 20, 380, 70);
        add(w!("BUTTON"), "Install", WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32, INSTALL, 200, 104, 96, 28);
        add(w!("BUTTON"), "Cancel", WS_TABSTOP.0, CANCEL, 304, 104, 96, 28);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(Box::new(dir)) as isize);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if !IsDialogMessageW(hwnd, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    Ok(())
}

const TEXT: usize = 10;

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let control = |id: usize| GetDlgItem(Some(hwnd), id as i32).unwrap_or_default();
        let enable = |on: bool| {
            for id in [INSTALL, CANCEL] {
                let _ = ShowWindow(control(id), if on { SW_SHOW } else { SW_HIDE });
            }
        };
        let say = |t: &str| {
            let _ = SetWindowTextW(control(TEXT), &HSTRING::from(t));
        };
        match msg {
            WM_COMMAND if wp.0 & 0xffff == INSTALL => {
                enable(false);
                say(if has_webview2() { "Installing\u{2026}" } else { "Downloading and installing Microsoft WebView2. This can take a few minutes\u{2026}" });
                let dir = (*(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const PathBuf)).clone();
                let target = hwnd.0 as usize;
                std::thread::spawn(move || {
                    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                    let raw = Box::into_raw(Box::new(install(&dir)));
                    let _ = PostMessageW(Some(HWND(target as *mut _)), WM_DONE, WPARAM(0), LPARAM(raw as isize));
                });
                LRESULT(0)
            }
            WM_COMMAND if wp.0 & 0xffff == CANCEL => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DONE => {
                match *Box::from_raw(lp.0 as *mut Res<()>) {
                    Ok(()) => {
                        let dir = (*(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const PathBuf)).clone();
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        if message(&format!("{NAME} is installed, with shortcuts in the Start menu and on the desktop. If it was already open, close it and open it again to get this version.\n\nOpen it now?"), MB_YESNO | MB_ICONINFORMATION) == IDYES {
                            let _ = Command::new(dir.join(EXE)).spawn();
                        }
                        let _ = DestroyWindow(hwnd);
                    }
                    Err(e) => {
                        say(&e);
                        enable(true);
                    }
                }
                LRESULT(0)
            }
            // Not while files are being written.
            WM_CLOSE if !IsWindowVisible(control(CANCEL)).as_bool() => LRESULT(0),
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_microsoft_files_are_trusted() {
        // This test program itself is unsigned.
        assert!(!signed_by_microsoft(&std::env::current_exe().unwrap()));
        assert!(!signed_by_microsoft(Path::new("C:\\does-not-exist.exe")));
        // Signed, but by somebody else.
        let chrome = Path::new("C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe");
        if chrome.is_file() {
            assert!(!signed_by_microsoft(chrome));
        }
    }

    #[test]
    fn webview2_download_is_genuine() {
        let file = std::env::temp_dir().join(format!("lb-wv2-{}.exe", std::process::id()));
        unsafe { URLDownloadToFileW(None, &HSTRING::from(WEBVIEW2), &HSTRING::from(file.as_path()), 0, None) }.unwrap();
        let ok = signed_by_microsoft(&file);
        std::fs::remove_file(&file).unwrap();
        assert!(ok);
    }
}
