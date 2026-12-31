//! OS依存層。Win32の呼び出しはこのファイルに集める。
use serde::Serialize;
use std::{
    cell::Cell,
    path::Path,
    ptr::{null, null_mut},
    sync::{mpsc, OnceLock},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT},
    Graphics::{
        Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
        Gdi::{GetMonitorInfoW, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTOPRIMARY},
    },
    System::{
        SystemInformation::{GetLocalTime, GetTickCount},
        Threading::{
            GetCurrentProcessId, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
            PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
    UI::{
        Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK},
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

static SWITCHED: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();
unsafe extern "system" fn switched(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    if let Some(f) = SWITCHED.get() {
        f();
    }
}
/// 前面の窓が替わったとOSが知らせるたびに、`f` を呼ぶ。どの窓かは渡さない。
/// 知らせはこのプロセスの中で受け取り、ほかのプロセスには何も送り込まない。
/// 届くのは、呼んだスレッドがメッセージを処理している間だけ
pub fn on_switch(f: impl Fn() + Send + Sync + 'static) -> bool {
    let (only, flags) = (EVENT_SYSTEM_FOREGROUND, WINEVENT_OUTOFCONTEXT);
    SWITCHED.set(Box::new(f)).is_ok()
        && unsafe { !SetWinEventHook(only, only, null_mut(), Some(switched), 0, 0, flags).is_null() }
}

/// 全部の画面のタスクバー。1枚目の画面のものが先。見つからなければ空
fn taskbars() -> Vec<HWND> {
    let mut found = vec![];
    for name in ["Shell_TrayWnd", "Shell_SecondaryTrayWnd"] {
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let mut h: HWND = null_mut();
        // 途中で窓が消えたり並びが替わったりしても、必ず終わるようにする
        for _ in 0..16 {
            h = unsafe { FindWindowExW(null_mut(), h, name.as_ptr(), null()) };
            if h.is_null() || found.contains(&h) {
                break;
            }
            found.push(h);
        }
    }
    found
}
/// どれかのタスクバーが、この窓より手前にあるか。ほかの窓については何も調べない
fn covered(own: HWND) -> bool {
    let bars = taskbars();
    let mut h = own;
    for _ in 0..if bars.is_empty() { 0 } else { 1000 } {
        h = unsafe { GetWindow(h, GW_HWNDPREV) };
        if h.is_null() {
            break;
        }
        if bars.contains(&h) {
            return true;
        }
    }
    false
}

/// 知らせで戻す回数の上限。1秒に4回戻したら、取り合いか、戻しても効かない時とみて、10秒休む
#[derive(Clone, Copy, Default)]
struct Limit {
    /// 数え始めた時と、それからの回数
    since: Option<Instant>,
    times: u32,
}
impl Limit {
    const TIMES: u32 = 4;
    fn allows(&mut self, now: Instant) -> bool {
        let full = self.times >= Self::TIMES;
        let keep = Duration::from_secs(if full { 10 } else { 1 });
        if self.since.is_none_or(|t| now.duration_since(t) >= keep) {
            *self = Limit { since: Some(now), times: 0 };
        }
        self.times += 1;
        self.times <= Self::TIMES
    }
}

thread_local! {
    /// 見張りのスレッドだけが使う。戻す窓と、上限
    static GUARDED: Cell<isize> = const { Cell::new(0) };
    static LIMIT: Cell<Limit> = const { Cell::new(Limit { since: None, times: 0 }) };
}
unsafe extern "system" fn reordered(_: HWINEVENTHOOK, _: u32, h: HWND, _: i32, _: i32, _: u32, _: u32) {
    let own = GUARDED.get();
    // 窓どうしの並びが変わった時は、画面全体の窓の知らせになる。窓の中の部品の並びは見ない
    if h != GetDesktopWindow() || !covered(own as HWND) {
        return;
    }
    let mut limit = LIMIT.get();
    if limit.allows(Instant::now()) {
        raise(own);
    }
    LIMIT.set(limit);
}

/// タスクバーが手前に来たら、すぐ手前へ戻す見張り。並び順が変わったというOSの知らせを、専用のスレッドで受ける。
/// 受けるのは、タスクバーのプロセスが起こした知らせだけ。ほかのアプリの窓が動いても起こされず、自分が戻した分も届かない。
/// 知らせはこのプロセスの中で受け取り、タスクバーの側には何も送り込まない。
/// 受けられない時は何もしないので、ほかの戻し方と一緒に使う
pub struct Guard {
    pub thread: u32,
}
const WATCH: u32 = WM_APP;
impl Guard {
    pub fn start(hwnd: isize) -> Option<Guard> {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || unsafe {
            GUARDED.set(hwnd);
            let mut m: MSG = std::mem::zeroed();
            // 番号を伝える前に、メッセージを受け取れるようにする
            PeekMessageW(&mut m, null_mut(), WATCH, WATCH, PM_NOREMOVE);
            let _ = tx.send(GetCurrentThreadId());
            // 受けている相手のプロセスと、その登録
            let mut now: (u32, HWINEVENTHOOK) = (0, null_mut());
            while GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
                if m.message != WATCH {
                    continue;
                }
                let bar = if m.wParam == 0 { None } else { taskbars().first().copied() };
                let want = bar.map_or(0, pid);
                if want == now.0 {
                    continue;
                }
                if !now.1.is_null() {
                    UnhookWinEvent(now.1);
                }
                now = (0, null_mut());
                if want != 0 {
                    let (only, flags) = (EVENT_OBJECT_REORDER, WINEVENT_OUTOFCONTEXT);
                    let hook = SetWinEventHook(only, only, null_mut(), Some(reordered), want, 0, flags);
                    if !hook.is_null() {
                        now = (want, hook);
                    }
                }
            }
        });
        rx.recv().ok().map(|thread| Guard { thread })
    }
    /// 受け始めるか、やめる。タスクバーが作り直されると相手が替わるので、窓を手前に出すたびに `true` で呼ぶ
    pub fn watch(&self, on: bool) {
        unsafe { PostThreadMessageW(self.thread, WATCH, on as usize, 0) };
    }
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
    fn limit_rests_after_a_fight() {
        let (mut l, zero) = (Limit::default(), Instant::now());
        let mut at = |ms| l.allows(zero + Duration::from_millis(ms));
        // ふだんの押し方では、休まない
        assert!((0..20).all(|i| at(i * 500)));
        // 取り合いでは、休みをはさんで4回ずつになる
        let n = (0..30_000).filter(|i| at(20_000 + i)).count();
        assert!((8..=12).contains(&n), "{n}");
        assert!(at(70_000));
    }
    /// 本物と同じ名前の窓を作り、手前にあるかを見分ける。副画面のタスクバーの代わり
    #[test]
    fn sees_a_taskbar_in_front() {
        let class: Vec<u16> = "Shell_SecondaryTrayWnd\0".encode_utf16().collect();
        unsafe {
            let c =
                WNDCLASSW { lpfnWndProc: Some(DefWindowProcW), lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
            RegisterClassW(&c);
            let make = |class: *const u16| {
                let (ex, style, no) = (WS_EX_TOPMOST | WS_EX_NOACTIVATE, WS_POPUP | WS_VISIBLE, null_mut());
                CreateWindowExW(ex, class, null(), style, 0, 0, 10, 10, no, null_mut(), null_mut(), null())
            };
            let plain: Vec<u16> = "STATIC\0".encode_utf16().collect();
            let own = make(plain.as_ptr());
            let bar = make(class.as_ptr());
            assert!(!own.is_null() && taskbars().contains(&bar));
            raise(bar as isize);
            assert!(covered(own));
            raise(own as isize);
            assert!(!covered(own));
            DestroyWindow(bar);
            assert!(!taskbars().contains(&bar));
            DestroyWindow(own);
        }
        // 見張りは、タスクバーがなくても、続けて切り替えても止まらない
        let g = Guard::start(0).unwrap();
        for on in [true, true, false, true, false] {
            g.watch(on);
        }
    }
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
