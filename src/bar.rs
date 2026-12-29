//! タスクバーに重ねた時の検査。「観測」は事実の記録、「RESULT」は合否。
//! 検査役だけが、タスクバーの位置や重なりの順番を読む。検査される側は読まない。
use crate::{
    driver::*,
    overlay::{Keep, BAR_HIT},
};
use std::{
    ptr::null,
    sync::atomic::Ordering::SeqCst,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT},
    Graphics::Gdi::*,
    System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
    UI::{HiDpi::GetDpiForWindow, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};

fn class(h: HWND) -> String {
    let mut b = [0u16; 128];
    let n = unsafe { GetClassNameW(h, b.as_mut_ptr(), b.len() as i32) }.max(0) as usize;
    String::from_utf16_lossy(&b[..n])
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn taskbar() -> HWND {
    unsafe { FindWindowW(wide("Shell_TrayWnd").as_ptr(), null()) }
}
fn rect(h: HWND) -> RECT {
    unsafe {
        let mut r = std::mem::zeroed();
        GetWindowRect(h, &mut r);
        r
    }
}
fn show(r: RECT) -> String {
    format!("({},{})-({},{})", r.left, r.top, r.right, r.bottom)
}
/// 最前面の層の番号。文書のない関数なので、説明の参考にだけ使う
fn band(h: HWND) -> u32 {
    unsafe {
        let Some(f) = GetProcAddress(GetModuleHandleW(wide("user32").as_ptr()), c"GetWindowBand".as_ptr() as _) else {
            return u32::MAX;
        };
        let f: unsafe extern "system" fn(HWND, *mut u32) -> i32 = std::mem::transmute(f);
        let mut b = u32::MAX;
        f(h, &mut b);
        b
    }
}
/// a が b より手前にあるか
fn above(a: HWND, b: HWND) -> bool {
    let mut h = a;
    while !h.is_null() {
        h = unsafe { GetWindow(h, GW_HWNDNEXT) };
        if h == b {
            return true;
        }
    }
    false
}
fn front() -> String {
    class(unsafe { GetForegroundWindow() })
}
fn owner_at(p: (i32, i32)) -> String {
    class(unsafe { GetAncestor(WindowFromPoint(POINT { x: p.0, y: p.1 }), GA_ROOT) })
}
fn monitor() -> (RECT, RECT) {
    unsafe {
        let mut i: MONITORINFO = std::mem::zeroed();
        i.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY), &mut i);
        (i.rcMonitor, i.rcWork)
    }
}
fn key(k: u16) {
    for flags in [0, KEYEVENTF_KEYUP] {
        let ki = KEYBDINPUT { wVk: k, dwFlags: flags, ..unsafe { std::mem::zeroed() } };
        send(INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } });
        pause(40);
    }
}
fn auto_hide(on: Option<bool>) -> bool {
    unsafe {
        let mut d: APPBARDATA = std::mem::zeroed();
        d.cbSize = size_of::<APPBARDATA>() as u32;
        d.hWnd = taskbar();
        if let Some(on) = on {
            d.lParam = if on { ABS_AUTOHIDE } else { ABS_ALWAYSONTOP } as LPARAM;
            SHAppBarMessage(ABM_SETSTATE, &mut d);
        }
        SHAppBarMessage(ABM_GETSTATE, &mut d) as u32 & ABS_AUTOHIDE != 0
    }
}
unsafe extern "system" fn print_child(h: HWND, _: LPARAM) -> i32 {
    println!("観測 子の窓 {} {} 表示中={}", class(h), show(rect(h)), IsWindowVisible(h));
    1
}

struct Seen {
    samples: u32,
    /// タスクバーより後ろだった回数
    below: u32,
    below_ms: u128,
    /// 前後が入れ替わった回数
    flips: u32,
    last_above: bool,
    red: bool,
}
/// 押しながら見続ける。押した瞬間から約2秒間の、後ろに隠れた時間が分かる
fn click_and_watch(p: (i32, i32), a: HWND, b: HWND, circle: (i32, i32)) -> Seen {
    let t = thread::spawn(move || click(p));
    let s = watch(2500, a, b, circle);
    let _ = t.join();
    s
}
/// 重なりの順番を約2ミリ秒おきに見続け、最後に円の色を見る
fn watch(ms: u64, a: HWND, b: HWND, circle: (i32, i32)) -> Seen {
    let end = Instant::now() + Duration::from_millis(ms);
    let mut s = Seen { samples: 0, below: 0, below_ms: 0, flips: 0, last_above: above(a, b), red: false };
    let mut before = Instant::now();
    while before < end {
        let now = above(a, b);
        let t = Instant::now();
        if !now {
            s.below_ms += (t - before).as_millis();
        }
        before = t;
        s.samples += 1;
        s.below += !now as u32;
        s.flips += (now != s.last_above) as u32;
        s.last_above = now;
        pause(2);
    }
    s.red = near(pixel(circle), RED);
    s
}
fn note(what: &str, s: &Seen) {
    println!(
        "観測 {what}: 手前={} 円が見える={} 後ろだった割合={}/{}（約{}ミリ秒） 入れ替わり={} 前面={}",
        s.last_above,
        s.red,
        s.below,
        s.samples,
        s.below_ms,
        s.flips,
        front()
    );
}

struct Shown {
    t: Target,
    hwnd: HWND,
    circle: (i32, i32),
    clear: [(i32, i32); 2],
}
fn start(x: i32, name: &str) -> Option<Shown> {
    start_with(x, name, "")
}
fn start_with(x: i32, name: &str, more: &str) -> Option<Shown> {
    let mut t = Target::start(&["bar", &x.to_string(), name, more]).ok()?;
    if !wait(40, || t.last("at ").is_some()) {
        println!("透明ウィンドウが表示されない");
        return None;
    }
    pause(1500);
    t.unprotect();
    let at: Vec<f64> = t.last("at ")?.split(' ').filter_map(|v| v.parse().ok()).collect();
    let &[hwnd, x, y, _, _, scale] = at.as_slice() else { return None };
    let pt = |lx: f64, ly: f64| ((x + lx * scale) as i32, (y + ly * scale) as i32);
    let clear = [pt(BAR_HIT.0 + 30.0, BAR_HIT.1), pt(BAR_HIT.0 + 38.0, BAR_HIT.1)];
    // カーソルの絵を避けるため、色は円の左寄りで見る
    Some(Shown { t, hwnd: hwnd as isize as HWND, circle: pt(BAR_HIT.0 - 8.0, BAR_HIT.1), clear })
}
fn to_back() {
    click((BACK.0 + 20, BACK.1 + 20));
}

/// 隠して作った窓を後から出しても、こまが来て、画面の色が変わり続けるか。タスクバーがなくても調べられる
pub fn frames() -> bool {
    println!("--- 出した窓に来るこま");
    to_back();
    let Ok(mut t) = Target::start(&["frames", "200"]) else { return false };
    if !wait(40, || t.last("at ").is_some()) {
        println!("透明ウィンドウが表示されない");
        return false;
    }
    t.unprotect();
    let Some(at) = t.last("at ") else { return false };
    let at: Vec<f64> = at.split(' ').filter_map(|v| v.parse().ok()).collect();
    let &[_, x, y, _, _, scale] = at.as_slice() else { return false };
    let circle = ((x + (BAR_HIT.0 - 8.0) * scale) as i32, (y + BAR_HIT.1 * scale) as i32);
    let mut seen = vec![];
    while seen.len() < 5000 && t.count("frames_end") == 0 {
        seen.push(pixel(circle));
        pause(10);
    }
    let blue = seen.iter().filter(|c| near(**c, [0, 0, 255])).count();
    let red = seen.iter().filter(|c| near(**c, RED)).count();
    println!("観測 画面の色: 赤={red} 青={blue} / {}回の確認", seen.len());
    let mut ok = red > 20 && blue > 20 && t.count("frames_end") == 1;
    println!("RESULT (k) 色が変わる {} 最後まで調べた={}", if ok { "OK" } else { "NG" }, t.count("frames_end") == 1);
    for l in t.all("frames ") {
        let v: Vec<&str> = l.split(' ').collect();
        let &[name, visible, ticks, each] = v.as_slice() else { return false };
        println!("観測 {name}: 見えていると思っている={visible} タイマー={ticks} 輪ごとのこま={each}");
        if matches!(name, "first" | "more" | "again" | "late") {
            // 止めた輪は0のままなので、late は最後の輪だけを見る
            let n: Vec<u32> = each.split(',').filter_map(|n| n.parse().ok()).collect();
            let good = if name == "late" { n.last().is_some_and(|n| *n > 30) } else { n.iter().all(|n| *n > 30) };
            println!("RESULT (k) こま {} {name}", if good { "OK" } else { "NG" });
            ok &= good;
        }
    }
    ok
}

fn case(x: i32, name: &str, keep: Keep) -> Option<bool> {
    let main = name == Keep::MAIN;
    println!("--- タスクバーに重ねる: 戻し方={name}{}", if main { "（本来の戻し方）" } else { "（比べるだけ）" });
    let mut ok = true;
    let mut check = |id: &str, good: bool, detail: String| {
        let (head, bad) = if main { ("RESULT", "NG") } else { ("観測 比較", "違う") };
        println!("{head} {id} {} {detail}", if good { "OK" } else { bad });
        ok &= good;
    };
    let bar = taskbar();
    to_back();
    let s = start(x, name)?;
    let (h, c) = (s.hwnd, s.circle);
    let seen = watch(1000, h, bar, c);
    note("表示した直後", &seen);
    check("(e) 重なる", seen.last_above && seen.red && is_front(), format!("背後のアプリが前面のまま={}", is_front()));

    // 円を押す。タスクバーに触る前の、素の状態で見る
    let (own, chars, lost) = (s.t.count("clicked"), CHARS.load(SeqCst), FOCUS_LOST.load(SeqCst));
    click((c.0 + 8, c.1));
    let (own, lost) = (s.t.count("clicked") - own, FOCUS_LOST.load(SeqCst) - lost);
    type_a_letter();
    let typed = CHARS.load(SeqCst) - chars;
    let detail = format!("円に届いた数={own} 入力先を失った回数={lost} 直後の1文字が届いた数={typed}");
    check("(f) 円を押す", own == 1 && lost == 0 && typed == 1 && is_front(), detail);
    note("円を押した後", &watch(500, h, bar, c));

    // 透明な部分を押すと、下のタスクバーに届くか
    for p in s.clear {
        to_back();
        let own = s.t.count("clicked");
        unsafe { SetCursorPos(p.0, p.1) };
        pause(200);
        let under = owner_at(p);
        let seen = click_and_watch(p, h, bar, c);
        let own = s.t.count("clicked") - own;
        let detail = format!("{p:?} その場所の窓={under} 押した後の前面={} 円に届いた数={own}", front());
        check("(g) 透明部分", under == "Shell_TrayWnd" && own == 0 && !is_front(), detail);
        note("タスクバーを押した後", &seen);
        if keep != Keep::Never {
            check("(h) 戻る", seen.last_above && seen.red, "タスクバーを押した後".into());
        }
    }
    // 前面が変わらないまま、もう一度押す
    note("続けてもう一度押した後", &click_and_watch(s.clear[0], h, bar, c));
    let seen = click_and_watch((BACK.0 + 20, BACK.1 + 20), h, bar, c);
    note("アプリへ戻った後", &seen);
    if keep != Keep::Never {
        check("(h) 戻る", seen.last_above && seen.red && is_front(), "アプリへ戻った後".into());
    }

    key(VK_LWIN);
    pause(1500);
    let seen = watch(1500, h, bar, c);
    note("スタートを開いている間", &seen);
    println!("観測 層の番号: 円の窓={} タスクバー={}", band(h), band(bar));
    key(VK_ESCAPE);
    pause(700);
    note("スタートを閉じた後", &watch(1500, h, bar, c));
    to_back();
    let seen = watch(1500, h, bar, c);
    note("スタートの後、アプリへ戻った後", &seen);
    if keep != Keep::Never {
        check("(h) 戻る", seen.last_above && seen.red && is_front(), "スタートを閉じてアプリへ戻った後".into());
    }

    let lost = FOCUS_LOST.load(SeqCst);
    let seen = watch(5000, h, bar, c);
    note("何もしない5秒間", &seen);
    if keep != Keep::Never {
        let lost = FOCUS_LOST.load(SeqCst) - lost;
        check("(i) 点滅しない", seen.below == 0 && lost == 0, format!("入力先を失った回数={lost}"));
    }
    Some(ok)
}

/// 入力として、`ms` ミリ秒かけてカーソルを動かす
fn glide(from: (i32, i32), to: (i32, i32), ms: u64) {
    let begin = Instant::now();
    loop {
        let p = (begin.elapsed().as_millis() as f64 / ms as f64).min(1.0);
        let at = |a: i32, b: i32| (a as f64 + (b - a) as f64 * p).round() as i32;
        move_to((at(from.0, to.0), at(from.1, to.1)));
        if p >= 1.0 {
            return;
        }
        pause(8);
    }
}
fn press() {
    for flag in [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP] {
        let mi = MOUSEINPUT { dwFlags: flag, ..unsafe { std::mem::zeroed() } };
        send(INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi } });
        pause(40);
    }
}

/// カーソルをゆっくり見る間も、すばやく動かして押した1回を取りこぼさず、離れてすぐの1回を奪わないか
fn quick(x: i32) -> Option<bool> {
    println!("--- すばやく動かして押す");
    to_back();
    let s = start(x, Keep::MAIN)?;
    let c = (s.circle.0 + 8, s.circle.1);
    pause(2000);
    unsafe { SetCursorPos(BACK.0 + 30, BACK.1 + 30) };
    pause(50);
    let jumped = crate::os::idle_secs();
    move_to((BACK.0 + 20, BACK.1 + 20));
    pause(50);
    println!("観測 最後の操作からの秒数: SetCursorPos の後={jumped:.1} 入力で動かした後={:.1}", crate::os::idle_secs());
    let mut ok = true;
    // 遠い、中くらい、近い所から。止まっていた時間も変える
    let starts = [(BACK.0 + 20, BACK.1 + 20), (BACK.0 + 500, BACK.1 + 300), (c.0 - 100, c.1 - 240)];
    for (still, times) in [(300, 3), (2500, 3)] {
        let (mut got, mut lost, mut left) = (0, 0, 0);
        for from in starts {
            for _ in 0..times {
                glide(c, from, 100);
                pause(still);
                let own = s.t.count("clicked");
                glide(from, c, 150);
                pause(80);
                press();
                pause(300);
                got += s.t.count("clicked") - own;
                // 円の上で止まってから離れ、背後の窓を押す
                pause(still);
                let (own, back) = (s.t.count("clicked"), CLICKS.load(SeqCst));
                glide(c, starts[1], 150);
                pause(80);
                press();
                pause(300);
                left += CLICKS.load(SeqCst) - back;
                lost += s.t.count("clicked") - own;
            }
        }
        let all = starts.len() * times;
        let good = got == all && left as usize == all && lost == 0;
        let detail =
            format!("止まっていた時間={still}ミリ秒 円に届いた数={got}/{all} 離れて背後に届いた数={left}/{all}");
        println!("RESULT (l) すばやく押す {} {detail}", if good { "OK" } else { "NG" });
        ok &= good;
    }
    Some(ok)
}

/// 円を押して開いた普通の窓が、前面に来るか。背後のアプリに戻ってからもう一度押した時も調べる
fn opens(x: i32) -> Option<bool> {
    println!("--- 押すと普通の窓が開く");
    to_back();
    let s = start_with(x, Keep::MAIN, "opens")?;
    let c = (s.circle.0 + 8, s.circle.1);
    let title = || {
        let mut b = [0u16; 64];
        let n = unsafe { GetWindowTextW(GetForegroundWindow(), b.as_mut_ptr(), b.len() as i32) }.max(0) as usize;
        String::from_utf16_lossy(&b[..n])
    };
    let mut ok = true;
    for what in ["1回目", "開いたまま戻った後"] {
        to_back();
        let back = is_front();
        click(c);
        let good = wait(10, || title() == "second") && back;
        let detail = format!("前面={}「{}」 円に届いた数={}", front(), title(), s.t.count("clicked"));
        println!(
            "RESULT (m) 開いた窓が前面 {} {what} 背後が前面だった={back} {detail}",
            if good { "OK" } else { "NG" }
        );
        println!("観測 作っただけで前面に来たか={:?}", s.t.last("opened "));
        ok &= good;
        pause(1000);
    }
    Some(ok)
}

/// 同じ場所に同じ戻し方の窓を2つ置き、順番の取り合いを数える
fn rivals(x: i32, name: &str) -> Option<()> {
    println!("--- 2つの窓の取り合い: 戻し方={name}");
    to_back();
    let a = start(x, name)?;
    let b = start(x, name)?;
    let s = watch(5000, a.hwnd, b.hwnd, a.circle);
    println!("観測 何もしない5秒間の入れ替わり={} / {}回の確認", s.flips, s.samples);
    Some(())
}

/// 背後の窓を画面いっぱいに広げ、タスクバーと円の窓がどうなるかを見る
fn full_screen(x: i32, mon: RECT) -> Option<()> {
    println!("--- 全画面の窓");
    let back = BACK_HWND.load(SeqCst) as HWND;
    to_back();
    let s = start(x, Keep::MAIN)?;
    let size = |r: (i32, i32, i32, i32)| {
        unsafe { SetWindowPos(back, null_mut(), r.0, r.1, r.2, r.3, SWP_NOZORDER) };
        click((BACK.0 + 20, BACK.1 + 20));
        pause(2000);
    };
    size((mon.left, mon.top, mon.right - mon.left, mon.bottom - mon.top));
    println!(
        "観測 全画面の間: タスクバーが全画面の窓より手前={} 円が見える={} 全画面と判定できる={}",
        above(taskbar(), back),
        near(pixel(s.circle), RED),
        crate::os::foreground().fullscreen
    );
    size(BACK);
    println!(
        "観測 元の大きさに戻した後: タスクバーが手前={} 円が見える={}",
        above(taskbar(), back),
        near(pixel(s.circle), RED)
    );
    Some(())
}

/// 検査できない環境なら、その事実を書いて true を返す
pub fn run() -> bool {
    println!("--- タスクバーの状態");
    let bar = taskbar();
    if bar.is_null() || unsafe { IsWindowVisible(bar) } == 0 {
        println!("観測 タスクバーがないので、重ねる検査はできません");
        return true;
    }
    let (r, (mon, work)) = (rect(bar), monitor());
    let top = unsafe { GetWindowLongW(bar, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST != 0;
    println!("観測 タスクバー={} 画面={} 作業領域={}", show(r), show(mon), show(work));
    println!(
        "観測 最前面の設定={top} 層の番号={} DPI={} 自動で隠す={}",
        band(bar),
        unsafe { GetDpiForWindow(bar) },
        auto_hide(None)
    );
    unsafe { EnumChildWindows(bar, Some(print_child), 0) };
    let same = (work.left, work.bottom, work.right, mon.bottom) == (r.left, r.top, r.right, r.bottom);
    println!("RESULT (j) 位置 {} 画面と作業領域の差が、実際のタスクバーと同じ={same}", if same { "OK" } else { "NG" });

    // 通知領域のすぐ左の、何もない場所を押す。ボタンの範囲は、子の窓の座標からは正しく分からない
    let tray = unsafe { FindWindowExW(bar, null_mut(), wide("TrayNotifyWnd").as_ptr(), null()) };
    if tray.is_null() {
        println!("観測 何もない場所を見つけられないので、重ねる検査はできません");
        return same;
    }
    let x = rect(tray).left - 50 - BAR_HIT.0 as i32;
    let mut ok = same;
    for (name, keep) in Keep::ALL {
        let good = case(x, name, keep).unwrap_or(false);
        ok &= good || name != Keep::MAIN;
        pause(500);
    }
    ok &= quick(x).unwrap_or(false);
    ok &= opens(x).unwrap_or(false);
    for (name, _) in Keep::ALL {
        ok &= rivals(x, name).is_some() || name != Keep::MAIN;
    }

    ok &= full_screen(x, mon).is_some();

    println!("--- 自動で隠す設定");
    to_back();
    let on = auto_hide(Some(true));
    pause(3000);
    println!("観測 設定できた={on} 離れている時: タスクバー={} 作業領域={}", show(rect(bar)), show(monitor().1));
    // 触れたことが伝わるよう、入力として動かす
    unsafe { SetCursorPos(mon.left + 40, mon.bottom - 60) };
    for _ in 0..40 {
        let mi = MOUSEINPUT { dy: 3, dwFlags: MOUSEEVENTF_MOVE, ..unsafe { std::mem::zeroed() } };
        send(INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi } });
        pause(15);
    }
    pause(2000);
    println!("観測 下端に触れた時: タスクバー={} 作業領域={}", show(rect(bar)), show(monitor().1));
    unsafe { SetCursorPos(BACK.0 + 20, BACK.1 + 20) };
    auto_hide(Some(false));
    pause(2000);
    println!("観測 元に戻した後: タスクバー={} 作業領域={}", show(rect(bar)), show(monitor().1));
    ok
}
