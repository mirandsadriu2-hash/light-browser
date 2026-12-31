//! How much RAM the browser uses, engine included.

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::core::Interface;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX2};
use windows::Win32::System::SystemInformation::{GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{GetCurrentProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

pub fn now() -> u64 {
    unsafe { GetTickCount64() / 1000 }
}

/// True when under 10% of the PC's RAM is free.
pub fn is_low() -> bool {
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe { GlobalMemoryStatusEx(&mut m) }.is_ok() && m.dwMemoryLoad > 90
}

/// Megabytes in use by this program and every engine process: Task Manager's "Memory" figure.
pub fn used_mb(env: Option<&ICoreWebView2Environment>) -> u64 {
    let mut pids = vec![unsafe { GetCurrentProcessId() }];
    if let Some(Ok(env)) = env.map(|e| e.cast::<ICoreWebView2Environment8>()) {
        unsafe {
            if let Ok(list) = env.GetProcessInfos() {
                let mut n = 0;
                let _ = list.Count(&mut n);
                for i in 0..n {
                    let mut pid = 0;
                    if list.GetValueAtIndex(i).and_then(|p| p.ProcessId(&mut pid)).is_ok() {
                        pids.push(pid as u32);
                    }
                }
            }
        }
    }
    pids.into_iter().map(private_bytes).sum::<usize>() as u64 / (1024 * 1024)
}

fn private_bytes(pid: u32) -> usize {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return 0 };
        let mut c = PROCESS_MEMORY_COUNTERS_EX2::default();
        let size = size_of_val(&c) as u32;
        let ok = GetProcessMemoryInfo(h, &mut c as *mut _ as *mut _, size).is_ok();
        let _ = CloseHandle(h);
        if ok {
            c.PrivateWorkingSetSize
        } else {
            0
        }
    }
}
