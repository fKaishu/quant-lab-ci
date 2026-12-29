//! OS依存層。Win32の呼び出しはこのファイルに集める。
use serde::Serialize;
use std::{
    path::Path,
    ptr::null_mut,
    sync::atomic::{AtomicIsize, Ordering::SeqCst},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT},
    Graphics::{
        Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
        Gdi::{GetMonitorInfoW, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTOPRIMARY},
    },
    System::{
        SystemInformation::{GetLocalTime, GetTickCount},
        Threading::{GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION},
    },
    UI::{
        Accessibility::{SetWinEventHook, HWINEVENTHOOK},
        HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
        Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
        WindowsAndMessaging::*,
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}
impl From<RECT> for Rect {
    fn from(r: RECT) -> Self {
        Rect { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top }
    }
}

#[derive(Clone, Debug)]
pub struct Foreground {
    pub hwnd: isize,
    /// デスクトップやタスクバーなら None
    pub window: Option<Rect>,
    pub exe: String,
    pub fullscreen: bool,
    /// 画面全体と、そのうちタスクバーなどに覆われない部分
    pub monitor: Rect,
    pub work: Rect,
    pub scale: f64,
    pub ours: bool,
}

fn text(f: impl Fn(*mut u16, i32) -> i32) -> String {
    let mut b = [0u16; 260];
    let n = f(b.as_mut_ptr(), b.len() as i32).max(0) as usize;
    String::from_utf16_lossy(&b[..n.min(b.len())])
}

fn pid(h: HWND) -> u32 {
    let mut p = 0;
    unsafe { GetWindowThreadProcessId(h, &mut p) };
    p
}

fn exe_name(pid: u32) -> String {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if p.is_null() {
            return String::new();
        }
        let mut b = [0u16; 1024];
        let mut n = b.len() as u32;
        let ok = QueryFullProcessImageNameW(p, 0, b.as_mut_ptr(), &mut n);
        CloseHandle(p);
        if ok == 0 {
            return String::new();
        }
        let full = String::from_utf16_lossy(&b[..n as usize]);
        Path::new(&full.replace('\\', "/")).file_name().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default()
    }
}

/// 影を含まない見た目どおりの枠
fn frame(h: HWND) -> Rect {
    unsafe {
        let mut r: RECT = std::mem::zeroed();
        let hr = DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            &mut r as *mut _ as _,
            size_of::<RECT>() as u32,
        );
        if hr != 0 || r.right <= r.left {
            GetWindowRect(h, &mut r);
        }
        r.into()
    }
}

fn monitor(h: HWND) -> (Rect, Rect, f64) {
    unsafe {
        let m: HMONITOR = MonitorFromWindow(h, MONITOR_DEFAULTTOPRIMARY);
        let mut i: MONITORINFO = std::mem::zeroed();
        i.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(m, &mut i);
        let (mut dx, mut dy) = (96, 96);
        GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        (i.rcMonitor.into(), i.rcWork.into(), dx as f64 / 96.0)
    }
}

pub fn foreground() -> Foreground {
    unsafe {
        let h = GetForegroundWindow();
        let (mon, work, scale) = monitor(h);
        let p = if h.is_null() { 0 } else { pid(h) };
        let mut f = Foreground {
            hwnd: h as isize,
            window: None,
            exe: String::new(),
            fullscreen: false,
            monitor: mon,
            work,
            scale,
            ours: p == GetCurrentProcessId(),
        };
        if h.is_null() {
            return f;
        }
        f.exe = exe_name(p);
        let class = text(|b, n| GetClassNameW(h, b, n));
        if matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
            || IsIconic(h) != 0
        {
            return f;
        }
        let r = frame(h);
        f.window = Some(r);
        let covers = r.x <= mon.x && r.y <= mon.y && r.x + r.w >= mon.x + mon.w && r.y + r.h >= mon.y + mon.h;
        // タスクバー自動非表示＋最大化を全画面と誤認しない
        let caption = GetWindowLongW(h, GWL_STYLE) as u32 & WS_CAPTION == WS_CAPTION;
        f.fullscreen = covers && !(IsZoomed(h) != 0 && caption);
        f
    }
}

pub fn idle_secs() -> f64 {
    unsafe {
        let mut i = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        if GetLastInputInfo(&mut i) == 0 {
            return 0.0;
        }
        GetTickCount().wrapping_sub(i.dwTime) as f64 / 1000.0
    }
}

pub fn cursor() -> (i32, i32) {
    let mut p = POINT { x: i32::MIN, y: i32::MIN };
    unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

/// フォーカスを奪わずに最前面へ置く
pub fn place(hwnd: isize, r: Rect) {
    unsafe {
        let mut now: RECT = std::mem::zeroed();
        GetWindowRect(hwnd as HWND, &mut now);
        if Rect::from(now) != r {
            SetWindowPos(hwnd as HWND, HWND_TOPMOST, r.x, r.y, r.w, r.h, SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
        }
    }
}

/// 位置と大きさを変えず、フォーカスも移さずに、最前面の中の一番手前へ戻す
pub fn raise(hwnd: isize) {
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
    unsafe { SetWindowPos(hwnd as HWND, HWND_TOPMOST, 0, 0, 0, 0, flags) };
}

static KEPT: AtomicIsize = AtomicIsize::new(0);
unsafe extern "system" fn switched(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    let h = KEPT.load(SeqCst);
    if IsWindowVisible(h as HWND) != 0 {
        raise(h);
    }
}
/// 前面の窓が替わったとOSが知らせるたびに、`hwnd` を手前へ戻す。隠している間は何もしない。
/// 知らせはこのプロセスの中で受け取り、ほかのプロセスには何も送り込まない。
/// 届くのは、呼んだスレッドがメッセージを処理している間だけ。窓を作ったスレッドで呼ぶと、待たずに戻せる
pub fn raise_on_switch(hwnd: isize) -> bool {
    KEPT.store(hwnd, SeqCst);
    let (only, flags) = (EVENT_SYSTEM_FOREGROUND, WINEVENT_OUTOFCONTEXT);
    unsafe { !SetWinEventHook(only, only, null_mut(), Some(switched), 0, 0, flags).is_null() }
}

pub fn focus(hwnd: isize) {
    unsafe {
        if IsWindow(hwnd as HWND) != 0 {
            SetForegroundWindow(hwnd as HWND);
        }
    }
}

/// ("2026-12-24", "14:20:05")
pub fn local_time() -> (String, String) {
    let t = unsafe {
        let mut t = std::mem::zeroed();
        GetLocalTime(&mut t);
        t
    };
    (
        format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay),
        format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond),
    )
}

#[derive(Serialize)]
pub struct OpenApp {
    pub exe: String,
    pub title: String,
}

/// 開いているウィンドウをアプリごとに1件
pub fn open_apps() -> Vec<OpenApp> {
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> i32 {
        let out = &mut *(l as *mut Vec<OpenApp>);
        let mut cloaked = 0u32;
        DwmGetWindowAttribute(h, DWMWA_CLOAKED as u32, &mut cloaked as *mut _ as _, 4);
        let tool = GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0;
        if IsWindowVisible(h) == 0 || cloaked != 0 || tool || pid(h) == GetCurrentProcessId() {
            return 1;
        }
        let title = text(|b, n| GetWindowTextW(h, b, n));
        let exe = exe_name(pid(h));
        if !title.is_empty() && !exe.is_empty() && !out.iter().any(|a| a.exe == exe) {
            out.push(OpenApp { exe, title });
        }
        1
    }
    let mut v: Vec<OpenApp> = vec![];
    unsafe { EnumWindows(Some(each), &mut v as *mut _ as LPARAM) };
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn queries_return_sane_values() {
        let f = foreground();
        assert!(f.work.w > 0 && f.work.h > 0 && f.scale >= 1.0, "{f:?}");
        assert!(f.monitor.w >= f.work.w && f.monitor.h >= f.work.h, "{f:?}");
        assert!(idle_secs() >= 0.0);
        assert_eq!(local_time().0.len(), 10);
        assert!(exe_name(unsafe { GetCurrentProcessId() }).ends_with(".exe"));
        assert!(open_apps().iter().all(|a| a.exe.ends_with(".exe") && !a.title.is_empty()));
    }
}
