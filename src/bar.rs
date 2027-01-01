//! タスクバーに重ねた時の検査。「観測」は事実の記録、「RESULT」は合否。
//! 検査役だけが、タスクバーの位置や重なりの順番を読む。検査される側は読まない。
use crate::{
    driver::*,
    overlay::{clock, Keep, BAR_HIT, POP},
    shots::{self, Shots},
};
use std::{
    process::Command,
    ptr::null,
    sync::atomic::{AtomicBool, Ordering::SeqCst},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT},
    Graphics::Gdi::*,
    System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
    UI::{HiDpi::GetDpiForWindow, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};

pub fn class(h: HWND) -> String {
    let mut b = [0u16; 128];
    let n = unsafe { GetClassNameW(h, b.as_mut_ptr(), b.len() as i32) }.max(0) as usize;
    String::from_utf16_lossy(&b[..n])
}
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
pub fn taskbar() -> HWND {
    unsafe { FindWindowW(wide("Shell_TrayWnd").as_ptr(), null()) }
}
pub fn rect(h: HWND) -> RECT {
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
pub fn above(a: HWND, b: HWND) -> bool {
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
pub fn key(k: u16) {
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

pub struct Shown {
    pub t: Target,
    pub hwnd: HWND,
    pub circle: (i32, i32),
    pub clear: [(i32, i32); 2],
}
pub fn start(x: i32, name: &str) -> Option<Shown> {
    start_with(x, name, "")
}
fn start_with(x: i32, name: &str, more: &str) -> Option<Shown> {
    let mut s = start_hidden(x, name, more)?;
    s.t.unprotect();
    Some(s)
}
/// 撮影よけを付けたまま始める
pub fn start_hidden(x: i32, name: &str, more: &str) -> Option<Shown> {
    let t = Target::start(&["bar", &x.to_string(), name, more]).ok()?;
    if !wait(40, || t.last("at ").is_some()) {
        println!("透明ウィンドウが表示されない");
        return None;
    }
    pause(1500);
    shown(t)
}
/// いちばん新しい窓の位置を読む
pub fn shown(t: Target) -> Option<Shown> {
    let at: Vec<f64> = t.last("at ")?.split(' ').filter_map(|v| v.parse().ok()).collect();
    let &[hwnd, x, y, _, _, scale] = at.as_slice() else { return None };
    let pt = |lx: f64, ly: f64| ((x + lx * scale) as i32, (y + ly * scale) as i32);
    let clear = [pt(BAR_HIT.0 + 30.0, BAR_HIT.1), pt(BAR_HIT.0 + 38.0, BAR_HIT.1)];
    // カーソルの絵を避けるため、色は円の左寄りで見る
    Some(Shown { t, hwnd: hwnd as isize as HWND, circle: pt(BAR_HIT.0 - 8.0, BAR_HIT.1), clear })
}
pub fn to_back() {
    // ほかの窓に覆われていたら、手前に出してから押す
    let back = BACK_HWND.load(SeqCst) as HWND;
    unsafe {
        SetForegroundWindow(back);
        SetWindowPos(back, HWND_TOP, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
    }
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

pub fn case(x: i32, name: &str, keep: Keep) -> Option<bool> {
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

/// 前面の窓の題
fn title() -> String {
    let mut b = [0u16; 64];
    let n = unsafe { GetWindowTextW(GetForegroundWindow(), b.as_mut_ptr(), b.len() as i32) }.max(0) as usize;
    String::from_utf16_lossy(&b[..n])
}
/// 円を押して開いた普通の窓が、前面に来るか。背後のアプリに戻ってからもう一度押した時も調べる
fn opens(x: i32) -> Option<bool> {
    println!("--- 押すと普通の窓が開く");
    to_back();
    let s = start_with(x, Keep::MAIN, "opens")?;
    let c = (s.circle.0 + 8, s.circle.1);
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

/// 枠のない最前面の窓を、円を押して開き、開いたまま円を押し、もう一度押して閉じる。開き直して、ほかの窓を押して閉じる
fn pops(x: i32) -> Option<bool> {
    println!("--- 押すと枠のない窓が開く");
    to_back();
    let s = start_with(x, Keep::MAIN, "pops")?;
    let c = (s.circle.0 + 8, s.circle.1);
    let find = || unsafe { FindWindowW(null(), wide("third").as_ptr()) };
    let mut ok = true;
    let mut say = |what: &str, good: bool| {
        let n = s.t.count("clicked");
        let head = if good { "OK" } else { "NG" };
        println!("RESULT (q) 枠のない窓 {head} {what} 前面={}「{}」 円に届いた数={n}", front(), title());
        ok &= good;
    };
    for turn in ["1回目", "開き直し"] {
        to_back();
        let back = is_front();
        click(c);
        say(&format!("{turn} 開くと前面に来る"), back && wait(10, || title() == "third"));
        pause(500);
        let (r, top) = (rect(find()), unsafe { GetWindowLongW(find(), GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST != 0);
        let same = (r.left, r.top, r.right - r.left, r.bottom - r.top) == (POP.x, POP.y, POP.w, POP.h);
        say(&format!("{turn} 置いた所={} 最前面={top}", show(r)), same && top);
        let n = s.t.count("clicked");
        click(c);
        say(
            &format!("{turn} 開いたまま円を押しても、前面へ戻り、閉じない"),
            title() == "third" && s.t.count("clicked") == n + 1,
        );
        println!("観測 押した時に前面が移ったか={:?}", s.t.last("moved "));
        if turn == "1回目" {
            click(c);
            say("もう一度押すと閉じ、前の窓へ戻る", wait(5, || find().is_null() && is_front()));
        } else {
            let n = CLICKS.load(SeqCst);
            click((BACK.0 + 20, BACK.1 + 20));
            let got = CLICKS.load(SeqCst) == n + 1;
            say(
                &format!("ほかの窓を押すと閉じる 押下が届いた={got}"),
                got && wait(5, || find().is_null() && is_front()),
            );
        }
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

/// 続いた区間（始まりのミリ秒、長さのミリ秒）を集める
#[derive(Default)]
pub struct Spans {
    open: Option<u64>,
    all: Vec<(u64, u64)>,
}
impl Spans {
    pub fn add(&mut self, on: bool, now: u64) {
        match (on, self.open) {
            (true, None) => self.open = Some(now),
            (false, Some(t)) => {
                self.all.push((t, now - t));
                self.open = None;
            }
            _ => {}
        }
    }
    pub fn longest(&self) -> u64 {
        self.all.iter().map(|s| s.1).max().unwrap_or(0)
    }
    pub fn show(&self) -> String {
        let each: Vec<String> = self.all.iter().map(|(t, n)| format!("{t}+{n}")).collect();
        format!("[{}]", each.join(" "))
    }
}
pub struct Eye {
    /// タスクバーより後ろだったか、窓が隠されていた
    pub under: Spans,
    /// そのうち、窓が隠されていた区間
    pub hidden: Spans,
    /// 円の色が画面に出ていなかった
    pub unseen: Spans,
    /// 画面に出た全部のこまで見た結果。使えない環境なら None
    pub shots: Option<Shots>,
    /// 前面になった窓。始まりのミリ秒、種類、画面いっぱいと判定されたか
    pub fronts: Vec<(u64, String, bool)>,
    /// 前面が替わった知らせが届いた時と、手前へ戻した時
    told: Vec<u128>,
    raised: Vec<u128>,
    /// 最後に見えていたか
    pub back: bool,
}
/// `act` をしながら `ms` ミリ秒見続ける。時刻は、見始めてから
pub fn observe(s: &Shown, ms: u64, act: impl FnOnce() + Send) -> Eye {
    let camera = shots::Camera::new(s.circle);
    let (bar, circle, begin, end) = (taskbar(), s.circle, Instant::now(), AtomicBool::new(false));
    let zero = clock();
    let at = || begin.elapsed().as_millis() as u64;
    let (mut under, mut hidden, mut fronts) = (Spans::default(), Spans::default(), vec![]);
    let mut last = (0, false);
    let (unseen, shots) = thread::scope(|scope| {
        let look = scope.spawn(|| {
            let mut spans = Spans::default();
            while !end.load(SeqCst) {
                let red = near(pixel(circle), RED);
                spans.add(!red, at());
                pause(1);
            }
            spans
        });
        let film = scope.spawn(|| camera.map(|c| c.film(&end, at)));
        scope.spawn(act);
        while at() < ms {
            let gone = unsafe { IsWindowVisible(s.hwnd) } == 0;
            hidden.add(gone, at());
            under.add(gone || !above(s.hwnd, bar), at());
            let f = crate::os::foreground();
            if last != (f.hwnd, f.fullscreen) {
                last = (f.hwnd, f.fullscreen);
                fronts.push((at(), format!("{}/{}", class(f.hwnd as HWND), f.exe), f.fullscreen));
            }
            pause(1);
        }
        end.store(true, SeqCst);
        (look.join().unwrap_or_default(), film.join().ok().flatten())
    });
    let back = under.open.is_none() && unseen.open.is_none();
    let (mut under, mut unseen) = (under, unseen);
    under.add(false, at());
    hidden.add(false, at());
    unseen.add(false, at());
    let times =
        |head: &str| s.t.all(head).iter().filter_map(|v| v.parse::<u128>().ok()?.checked_sub(zero)).collect::<Vec<_>>();
    let (told, raised) = (times("told "), times("raised "));
    Eye { under, hidden, unseen, shots, fronts, told, raised, back }
}
pub fn tell(what: &str, e: &Eye) {
    let fronts: Vec<String> =
        e.fronts.iter().map(|(t, c, full)| format!("{t}:{c}{}", if *full { "(画面いっぱい)" } else { "" })).collect();
    println!(
        "観測 {what}: 後ろか非表示={} 非表示={} 色が出ていない={} こま={} 最後に見える={} 知らせ={:?} 戻した={:?} 前面={}",
        e.under.show(),
        e.hidden.show(),
        e.unseen.show(),
        e.shots.as_ref().map_or("使えない".into(), Shots::show),
        e.back,
        e.told,
        e.raised,
        fronts.join(" ")
    );
}
pub fn chord(keys: &[u16]) {
    let one = |k: u16, flags| {
        let ki = KEYBDINPUT { wVk: k, dwFlags: flags, ..unsafe { std::mem::zeroed() } };
        send(INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } });
        pause(30);
    };
    keys.iter().for_each(|k| one(*k, 0));
    keys.iter().rev().for_each(|k| one(*k, KEYEVENTF_KEYUP));
}
/// 新しい窓を開き、前面に来た窓を返す
pub fn open(cmd: &str, arg: &str) -> Option<isize> {
    to_back();
    let before = unsafe { GetForegroundWindow() } as isize;
    let mut c = Command::new(cmd);
    if !arg.is_empty() {
        c.arg(arg);
    }
    let _ = c.spawn().ok()?;
    let now = || unsafe { GetForegroundWindow() } as isize;
    wait(15, || now() != before && now() != 0).then(now)
}

/// 別の窓を使った後にタスクバーの空いた所を押すことをくり返し、隠れた回数と長さを数える
pub fn presses(s: &Shown, name: &str, times: usize) -> bool {
    println!("--- 別の窓の後にタスクバーを押す: 戻し方={name} 知らせを受ける={:?}", s.t.last("listening "));
    let mut ok = true;
    let (mut presses, mut under, mut unseen, mut shots) = (0, vec![], vec![], vec![]);
    for (what, cmd, arg, big) in [
        ("小さい窓", "notepad.exe", "", false),
        ("最大化した窓", "notepad.exe", "", true),
        ("フォルダーの窓", "explorer.exe", "C:\\Windows\\Web", false),
    ] {
        let Some(w) = open(cmd, arg) else {
            println!("観測 {what}: 開けない");
            ok = false;
            continue;
        };
        pause(1000);
        if big {
            unsafe { ShowWindow(w as HWND, SW_MAXIMIZE) };
            pause(1000);
        }
        for i in 0..times {
            let hid = s.t.count("hid");
            let p = s.clear[i % 2];
            let e = observe(s, 2000, || click(p));
            tell(&format!("{what} {}回目 押す", i + 1), &e);
            let hid = s.t.count("hid") - hid;
            let reached = e.fronts.iter().any(|f| f.1.starts_with("Shell_TrayWnd"));
            presses += reached as usize;
            under.push(e.under.longest());
            unseen.push(e.unseen.longest());
            shots.extend(e.shots.iter().map(|c| (c.lost, c.frames, c.skipped)));
            ok &= reached && e.back && hid == 0;
            let e = observe(s, 1200, || {
                unsafe { SetForegroundWindow(w as HWND) };
            });
            tell(&format!("{what} {}回目 窓へ戻る", i + 1), &e);
            ok &= e.back;
        }
        unsafe { PostMessageW(w as HWND, WM_CLOSE, 0, 0) };
        pause(800);
    }
    let some = |v: &[u64]| v.iter().filter(|n| **n > 0).count();
    println!(
        "観測 まとめ {name}: 押した数={presses} 順番で隠れた回数={} {under:?} 色が消えた回数={} {unseen:?}",
        some(&under),
        some(&unseen)
    );
    println!(
        "観測 まとめ {name}: こまを見た回数={} 円のないこまがあった回数={} 円のないこまの数={:?} 見たこま={} 見落としたこま={}",
        shots.len(),
        shots.iter().filter(|c| c.0 > 0).count(),
        shots.iter().map(|c| c.0).collect::<Vec<_>>(),
        shots.iter().map(|c| c.1).sum::<u32>(),
        shots.iter().map(|c| c.2).sum::<u32>()
    );
    // ほかのプログラムの都合でまれに遅れるので、1回までは許す
    let slow = under.iter().filter(|n| **n > 30).count();
    println!("観測 {name}: 30ミリ秒を越えて隠れた回数={slow}");
    // 並び順の知らせが届かなくなると、前面の知らせだけの時の約10ミリ秒に戻る。届いていれば半分もかからない
    under.sort();
    let usual = under.get(under.len() / 2).copied().unwrap_or(0);
    println!("観測 {name}: 隠れた長さの中央値={usual}ミリ秒");
    ok && slow <= 1 && (name != Keep::MAIN || usual <= 5)
}

/// OSの一覧や検索を開いて閉じた時に、いつ隠れて、いつ戻るか
pub fn panels(s: &Shown, name: &str) {
    println!("--- OSの画面を開いて閉じる: 戻し方={name}");
    let (shift, win, alt) = (VK_SHIFT, VK_LWIN, VK_MENU);
    for (what, keys, close) in [
        ("スタート", vec![win], VK_ESCAPE),
        ("検索", vec![win, b'S' as u16], VK_ESCAPE),
        ("通知", vec![win, b'N' as u16], VK_ESCAPE),
        ("すべての窓の一覧", vec![win, VK_TAB], VK_ESCAPE),
        ("窓の切り替え", vec![alt, VK_TAB], shift),
    ] {
        to_back();
        let hid = s.t.count("hid");
        tell(&format!("{what} 開く"), &observe(s, 2000, || chord(&keys)));
        let e = observe(s, 1500, || key(close));
        tell(&format!("{what} 閉じる"), &e);
        println!("観測 {what}: 隠した回数={}", s.t.count("hid") - hid);
    }
    to_back();
}

/// 背後の窓を画面いっぱいに広げ、隠れるまでと戻るまでの時間を見る。一瞬だけ広げた時も見る
pub fn full_screen(s: &Shown, name: &str) -> bool {
    println!("--- 全画面の窓: 戻し方={name}");
    let (back, mon) = (BACK_HWND.load(SeqCst), monitor().0);
    to_back();
    let size = |r: (i32, i32, i32, i32)| {
        unsafe { SetWindowPos(back as HWND, null_mut(), r.0, r.1, r.2, r.3, SWP_NOZORDER) };
    };
    let all = (mon.left, mon.top, mon.right - mon.left, mon.bottom - mon.top);
    let mut ok = true;
    for i in 1..=3 {
        let e = observe(s, 3000, || {
            click((BACK.0 + 20, BACK.1 + 20));
            size(all);
        });
        tell(&format!("{i}回目 画面いっぱいにする"), &e);
        ok &= !e.back;
        let e = observe(s, 2500, || size(BACK));
        tell(&format!("{i}回目 元に戻す"), &e);
        ok &= e.back;
        let hid = s.t.count("hid");
        let e = observe(s, 2500, || {
            click((BACK.0 + 20, BACK.1 + 20));
            size(all);
            pause(120);
            size(BACK);
        });
        tell(&format!("{i}回目 一瞬だけ広げる"), &e);
        println!("観測 隠した回数={}", s.t.count("hid") - hid);
        // 前面の窓は同じままで、タスクバーが手前に来る。戻るのは次に確かめた時なので、隠したかだけを見る
        ok &= s.t.count("hid") == hid;
    }
    ok
}

/// 合否は、本来の戻し方だけで決める
fn report(id: &str, name: &str, good: bool, ok: &mut bool) {
    let main = name == Keep::MAIN;
    let (head, bad) = if main { ("RESULT", "NG") } else { ("観測 比較", "違う") };
    println!("{head} {id} {} {name}", if good { "OK" } else { bad });
    *ok &= good || !main;
}

/// タスクバーの空いた所に円が重なる位置
pub fn free_x() -> Option<i32> {
    let bar = taskbar();
    if bar.is_null() || unsafe { IsWindowVisible(bar) } == 0 {
        return None;
    }
    let tray = unsafe { FindWindowExW(bar, null_mut(), wide("TrayNotifyWnd").as_ptr(), null()) };
    (!tray.is_null()).then(|| rect(tray).left - 50 - BAR_HIT.0 as i32)
}
/// 窓を切り替えた時の検査。検査できない環境なら、失敗とする
pub fn run_switch() -> bool {
    let Some(x) = free_x() else {
        println!("観測 押せる空いた場所がないので、検査できません");
        return false;
    };
    let mut ok = true;
    for (name, _) in Keep::ALL.iter().filter(|k| matches!(k.1, Keep::Told | Keep::Order)) {
        to_back();
        let Some(s) = start(x, name) else {
            ok = false;
            continue;
        };
        report("(n) 別の窓の後に押しても、長く隠れない", name, presses(&s, name, 6), &mut ok);
        panels(&s, name);
        report("(o) 全画面だけで隠れる", name, full_screen(&s, name), &mut ok);
    }
    ok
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
    let Some(x) = free_x() else {
        println!("観測 何もない場所を見つけられないので、重ねる検査はできません");
        return same;
    };
    let mut ok = same;
    for (name, keep) in Keep::ALL.into_iter().filter(|k| k.1 == Keep::Never || k.0 == Keep::MAIN) {
        let good = case(x, name, keep).unwrap_or(false);
        ok &= good || name != Keep::MAIN;
        pause(500);
    }
    ok &= quick(x).unwrap_or(false);
    ok &= opens(x).unwrap_or(false);
    ok &= pops(x).unwrap_or(false);
    ok &= rivals(x, Keep::MAIN).is_some();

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
