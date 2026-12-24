//! 検査される側。`bad` では、わざと正しくない設定にして、検査役が異常に気づけるかを試す。
//! `bar` では、画面の下のタスクバーに重ね、重なりの順番の保ち方を比べる。
use crate::os::{self, Rect};
use std::{
    io::BufRead,
    sync::atomic::{AtomicBool, AtomicIsize, Ordering::SeqCst},
    thread,
    time::{Duration, Instant},
};
use tauri::{WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use windows_sys::Win32::{Foundation::HWND, Graphics::Gdi::*, UI::WindowsAndMessaging::*};

/// 論理px。web/main.css と合わせる
pub const SIZE: (f64, f64) = (240.0, 200.0);
pub const HIT: (f64, f64, f64) = (120.0, 100.0, 50.0);
/// `bar` の時に押せる円。web/bar.css と合わせる。下端が画面の下端に重なる
pub const BAR_HIT: (f64, f64, f64) = (120.0, 180.0, 14.0);

/// いつ最前面へ戻すか
#[derive(Clone, Copy, PartialEq)]
pub enum Keep {
    /// 戻さない
    Never,
    /// 前面のウィンドウが変わった時に1回だけ
    OnChange,
    /// 前面のウィンドウが変わった時と、1秒ごと
    EachSecond,
    /// 33ミリ秒ごと
    Always,
}
impl Keep {
    pub const ALL: [(&'static str, Keep); 4] =
        [("never", Keep::Never), ("change", Keep::OnChange), ("second", Keep::EachSecond), ("always", Keep::Always)];
}

static LOADED: AtomicBool = AtomicBool::new(false);
static LAST_WINDOW: AtomicIsize = AtomicIsize::new(0);

#[tauri::command]
fn loaded() {
    LOADED.store(true, SeqCst);
}

#[tauri::command]
fn clicked() {
    // クリックで入力先が移っていたら、元のウィンドウへ返す
    let took = os::foreground().ours;
    println!("clicked {}", took as u8);
    if took {
        os::focus(LAST_WINDOW.load(SeqCst));
    }
}

fn follow(win: WebviewWindow, bad: bool) {
    let Ok(h) = win.hwnd() else { return };
    let hwnd = h.0 as isize;
    let (mut shown, mut taking_clicks, mut at) = (false, false, None);
    loop {
        thread::sleep(Duration::from_millis(33));
        let fg = os::foreground();
        if !fg.ours && fg.hwnd != 0 {
            LAST_WINDOW.store(fg.hwnd, SeqCst);
        }
        let Some(a) = fg.window.filter(|_| !fg.ours && LOADED.load(SeqCst)) else { continue };
        let (w, h) = ((SIZE.0 * fg.scale).round() as i32, (SIZE.1 * fg.scale).round() as i32);
        let r = Rect { x: a.x + a.w - w, y: a.y + a.h - h, w, h };
        os::place(hwnd, r);
        if !shown {
            let _ = win.show();
            shown = true;
        }
        if at != Some(r) {
            at = Some(r);
            println!("at {hwnd} {} {} {} {} {}", r.x, r.y, r.w, r.h, fg.scale);
        }
        let c = os::cursor();
        let dx = (c.0 as f64 - r.x as f64) / fg.scale - HIT.0;
        let dy = (c.1 as f64 - r.y as f64) / fg.scale - HIT.1;
        let want = bad || dx * dx + dy * dy <= HIT.2 * HIT.2;
        if want != taking_clicks {
            let _ = win.set_ignore_cursor_events(!want);
            taking_clicks = want;
        }
    }
}

/// 位置と大きさを変えず、フォーカスも移さずに、最前面の中の一番上へ戻す
fn raise(hwnd: isize) {
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
    unsafe { SetWindowPos(hwnd as HWND, HWND_TOPMOST, 0, 0, 0, 0, flags) };
}

/// 画面の下端に合わせて置き続ける。x は物理px
fn follow_bar(win: WebviewWindow, x: i32, keep: Keep) {
    let Ok(h) = win.hwnd() else { return };
    let hwnd = h.0 as isize;
    let bottom = unsafe {
        let mut i: MONITORINFO = std::mem::zeroed();
        i.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(MonitorFromWindow(hwnd as HWND, MONITOR_DEFAULTTOPRIMARY), &mut i);
        i.rcMonitor.bottom
    };
    while !LOADED.load(SeqCst) {
        thread::sleep(Duration::from_millis(33));
    }
    let scale = os::foreground().scale;
    let (w, h) = ((SIZE.0 * scale).round() as i32, (SIZE.1 * scale).round() as i32);
    let r = Rect { x, y: bottom - h, w, h };
    os::place(hwnd, r);
    let _ = win.show();
    println!("at {hwnd} {} {} {} {} {scale}", r.x, r.y, r.w, r.h);
    let (mut taking_clicks, mut front, mut raised) = (false, os::foreground().hwnd, Instant::now());
    loop {
        thread::sleep(Duration::from_millis(33));
        let fg = os::foreground();
        if !fg.ours && fg.hwnd != 0 {
            LAST_WINDOW.store(fg.hwnd, SeqCst);
        }
        let changed = fg.hwnd != front;
        front = fg.hwnd;
        let due = match keep {
            Keep::Never => false,
            Keep::OnChange => changed,
            Keep::EachSecond => changed || raised.elapsed() >= Duration::from_secs(1),
            Keep::Always => true,
        };
        if due {
            raise(hwnd);
            raised = Instant::now();
        }
        let c = os::cursor();
        let dx = (c.0 as f64 - r.x as f64) / scale - BAR_HIT.0;
        let dy = (c.1 as f64 - r.y as f64) / scale - BAR_HIT.1;
        let want = dx * dx + dy * dy <= BAR_HIT.2 * BAR_HIT.2;
        if want != taking_clicks {
            let _ = win.set_ignore_cursor_events(!want);
            taking_clicks = want;
        }
    }
}

pub fn run(bad: bool, bar: Option<(i32, Keep)>) {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![loaded, clicked])
        .setup(move |app| {
            let page = if bar.is_some() { "bar.html" } else { "index.html" };
            let win = WebviewWindowBuilder::new(app, "overlay", WebviewUrl::App(page.into()))
                .title("overlay")
                .inner_size(SIZE.0, SIZE.1)
                .transparent(!bad)
                .decorations(false)
                .shadow(false)
                .resizable(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .focusable(bad)
                .focused(false)
                .visible(false)
                .content_protected(true)
                .build()?;
            win.set_ignore_cursor_events(true)?;
            let w = win.clone();
            thread::spawn(move || match bar {
                Some((x, keep)) => follow_bar(w, x, keep),
                None => follow(w, bad),
            });
            // 検査役が標準入力に1行送ったら、撮影から隠す設定を外す
            thread::spawn(move || {
                let mut line = String::new();
                let _ = std::io::stdin().lock().read_line(&mut line);
                let _ = win.set_content_protected(false);
                println!("unprotected");
            });
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("起動に失敗しました");
}
