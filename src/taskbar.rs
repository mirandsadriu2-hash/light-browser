//! Tells the taskbar who we are. Windows remembers a program's icon by its path and keeps
//! showing it after an update, so the window names the icon file itself; the installer gives
//! every new logo a new file name.

use std::path::Path;

use windows::core::{Result, GUID};
use windows::Win32::Foundation::{HWND, PROPERTYKEY};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};

/// The installer gives its shortcuts the same name, so a pinned one and the window share a button.
const ID: &str = "LightBrowser.App";

pub fn identify(hwnd: HWND, data_dir: &Path, main_profile: bool) -> Result<()> {
    let store: IPropertyStore = unsafe { SHGetPropertyStoreForWindow(hwnd)? };
    let set = |pid: u32, value: &str| {
        let key = PROPERTYKEY { fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid };
        unsafe { store.SetValue(&key, &PROPVARIANT::from(value)) }
    };
    let exe = std::env::current_exe().unwrap_or_default();
    let icon = std::fs::read_dir(exe.parent().unwrap_or(Path::new(""))).into_iter().flatten().flatten().find(|f| {
        let n = f.file_name().to_string_lossy().into_owned();
        n.starts_with("logo-") && n.ends_with(".ico")
    });
    if let Some(icon) = icon {
        // Command, name and icon count only together, and only if set before the id.
        let command = if main_profile {
            format!("\"{}\"", exe.display())
        } else {
            format!("\"{}\" --data-dir \"{}\"", exe.display(), data_dir.display())
        };
        set(2, &command)?;
        set(4, crate::APP_NAME)?;
        set(3, &format!("{},0", icon.path().display()))?;
    }
    if main_profile {
        set(5, ID)
    } else {
        // Another profile is another button.
        let name = crate::mcp::pipe_name(data_dir);
        set(5, &format!("{ID}.{}", name.rsplit('-').next().unwrap_or("")))
    }
}