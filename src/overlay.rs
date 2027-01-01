//! 検査される側。`bad` では、わざと正しくない設定にして、検査役が異常に気づけるかを試す。
//! `bar` では、画面の下のタスクバーに重ね、重なりの順番の保ち方を比べる。
use crate::{
    load,
    os::{self, Rect},
};
use std::{
    io::BufRead,
    sync::{
        atomic::{AtomicBool, AtomicIsize, Ordering::SeqCst},
        Mutex, OnceLock,
    },
    thread::{self, Thread},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};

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
    /// 隠れそうな時だけ。前面が変わった時と、その後の3秒、タスクバーが前面の間は1秒ごと。ほかは、操作があれば10秒ごと。
    /// 画面いっぱいの窓が前面に見えたら、すぐ隠す
    Needed,
    /// `Needed` に加えて、前面の窓が替わったという知らせから、少し待って戻し、0.15秒後に念のためもう1回だけ戻す。
    /// 画面いっぱいの窓は、少し続いた時だけ隠す
    Told,
    /// `Told` の代わりに、知らせの直後から40ミリ秒の間、1ミリ秒ごとに戻し続ける。比べるだけ
    Burst,
    /// `Told` に加えて、並び順が変わったという知らせのたびに、タスクバーが手前なら戻す
    Order,
    /// タスクバーを所有者にして窓を作り、戻さない。比べるだけ
    Own,
    /// `Own` と `Told` の両方。比べるだけ
    OwnTold,
}
impl Keep {
    /// 本来の戻し方。合否はこれだけで決め、ほかは比べるために見る
    pub const MAIN: &'static str = "order";
    pub const ALL: [(&'static str, Keep); 7] = [
        ("never", Keep::Never),
        ("needed", Keep::Needed),
        ("told", Keep::Told),
        ("burst", Keep::Burst),
        ("order", Keep::Order),
        ("own", Keep::Own),
        ("owntold", Keep::OwnTold),
    ];
    pub fn named(name: &str) -> Option<Keep> {
        Self::ALL.iter().find(|k| k.0 == name).map(|k| k.1)
    }
    /// 前面の窓が替わったという知らせを使うか
    fn hears(self) -> bool {
        matches!(self, Keep::Told | Keep::Burst | Keep::Order | Keep::OwnTold)
    }
    pub fn owned(self) -> bool {
        matches!(self, Keep::Own | Keep::OwnTold)
    }
    fn raises(self) -> bool {
        !matches!(self, Keep::Never | Keep::Own)
    }
    /// 画面いっぱいの窓が少し続くまで、隠すのを待つか
    fn holds(self) -> bool {
        !matches!(self, Keep::Never | Keep::Needed)
    }
}
/// `Told` が、画面いっぱいの窓が前面に見え続けてから隠すまで
const HOLD: Duration = Duration::from_millis(300);
/// 知らせから戻すまで。タスクバーは、前面になった数ミリ秒後に手前へ来る。それより早いと、戻しても隠れる
const SWITCH: Duration = Duration::from_millis(10);
const AGAIN: Duration = Duration::from_millis(150);

/// 確かめるスレッドと、まだ確かめていない知らせの時刻
static LOOPER: OnceLock<Thread> = OnceLock::new();
static TOLD: Mutex<Option<Instant>> = Mutex::new(None);
/// 検査役と時刻を合わせるための、ミリ秒の時計
pub fn clock() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_millis())
}

pub fn taskbar() -> isize {
    let name: Vec<u16> = "Shell_TrayWnd\0".encode_utf16().collect();
    unsafe { FindWindowW(name.as_ptr(), std::ptr::null()) as isize }
}

static LOADED: AtomicBool = AtomicBool::new(false);
static LAST_WINDOW: AtomicIsize = AtomicIsize::new(0);

#[tauri::command]
fn loaded() {
    LOADED.store(true, SeqCst);
}

#[tauri::command]
fn clicked(app: tauri::AppHandle, window: WebviewWindow) {
    if window.label() != "overlay" {
        return;
    }
    // クリックで入力先が移っていたら、元のウィンドウへ返す
    let took = os::foreground().ours;
    println!("clicked {}", took as u8);
    if OPENS.load(SeqCst) {
        open_window(app);
    } else if POPS.load(SeqCst) {
        pop(app);
    } else if took {
        os::focus(LAST_WINDOW.load(SeqCst));
    }
}

/// 数える輪ごとのこまの数、タイマーの数、ページが自分を見えていると思っているか
static COUNTED: Mutex<(Vec<u32>, u32, bool)> = Mutex::new((vec![], 0, false));

#[tauri::command]
fn counted(counts: Vec<u32>, ticks: u32, visible: bool) {
    *COUNTED.lock().unwrap() = (counts, ticks, visible);
}

/// 隠して作った窓を後から出した時と、隠してまた出した時に、こまが来るか。区切りごとの増え方を書く
fn frames(win: WebviewWindow, x: i32) {
    let Ok(h) = win.hwnd() else { return };
    let hwnd = h.0 as isize;
    while !LOADED.load(SeqCst) {
        thread::sleep(Duration::from_millis(33));
    }
    let count = |name: &str, secs: u64| {
        // 前の区切りの報告が届き終わるまで待つ
        thread::sleep(Duration::from_millis(400));
        let before = COUNTED.lock().unwrap().clone();
        thread::sleep(Duration::from_secs(secs));
        let now = COUNTED.lock().unwrap().clone();
        let each = now.0.iter().enumerate().map(|(i, n)| n - before.0.get(i).unwrap_or(&0));
        let each: Vec<String> = each.map(|n| n.to_string()).collect();
        println!("frames {name} {} {} {}", now.2 as u8, now.1 - before.1, each.join(","));
    };
    let signal = |name: &str| {
        let _ = win.emit(name, ());
    };
    // 出す前に頼んだこま
    signal("add");
    count("hidden", 2);
    let fg = os::foreground();
    let (w, h) = ((SIZE.0 * fg.scale).round() as i32, (SIZE.1 * fg.scale).round() as i32);
    let r = Rect { x, y: fg.monitor.y + fg.monitor.h - h, w, h };
    os::place(hwnd, r);
    let _ = win.show();
    os::raise(hwnd);
    println!("at {hwnd} {} {} {} {} {}", r.x, r.y, r.w, r.h, fg.scale);
    count("first", 3);
    // 出した後に頼んだこま
    signal("add");
    count("more", 3);
    let _ = win.hide();
    signal("add");
    count("hidden", 3);
    let _ = win.show();
    os::raise(hwnd);
    count("again", 3);
    // しばらく何も頼まなかった後
    signal("stop");
    count("quiet", 5);
    signal("add");
    count("late", 3);
    println!("frames_end");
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

/// 次にカーソルを見るまで休む。近いほど短く、操作がない間は、始まったかだけを見る
fn rest(away: f64, idle: f64) {
    let near = away / 4.0;
    let (wait, peek) = match idle {
        i if i < 1.5 => (near.clamp(33.0, 150.0), near.clamp(33.0, 150.0)),
        i if i >= 60.0 => (1000.0, 300.0),
        _ => (1000.0, near.clamp(100.0, 150.0)),
    };
    let since = Instant::now();
    while since.elapsed() < Duration::from_millis(wait as u64) {
        thread::park_timeout(Duration::from_millis(peek as u64));
        if TOLD.lock().unwrap().is_some() || os::idle_secs() < idle {
            break;
        }
    }
}

/// 押すと、普通の窓を開く。もう開いていれば、手前に出す
static OPENS: AtomicBool = AtomicBool::new(false);
fn open_window(app: tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("second") {
        let _ = w.unminimize();
        let _ = w.set_focus();
        return;
    }
    // 処理中に同期で窓を作ると固まるため、別スレッドから作る
    thread::spawn(move || {
        let made = WebviewWindowBuilder::new(&app, "second", WebviewUrl::App("index.html".into()))
            .title("second")
            .inner_size(300.0, 200.0)
            .position(400.0, 200.0)
            .build();
        let Ok(w) = made else { return };
        println!("opened {}", os::foreground().ours as u8);
        // 作っただけで前面に来たかを書いてから、前面に出す
        let _ = w.set_focus();
    });
}

/// 押すたびに、枠のない最前面の窓を、開く、開いたまま前面へ返す、閉じる、をくり返す。
/// 同じアプリの窓が前面の時は、前面にならない設定の窓でも、押すと前面が移る。
/// 隠して作り、置いてから見せ、前面に出す。ほかのアプリの窓が前面になったら、自分で閉じる
static POPS: AtomicBool = AtomicBool::new(false);
/// 枠のない窓の置き場所（物理px）
pub const POP: Rect = Rect { x: 400, y: 120, w: 231, h: 223 };
/// 開いている枠のない窓の番号
static POPPED_HWND: AtomicIsize = AtomicIsize::new(0);
/// 開いている枠のない窓の名前と、開いてから押されたか
static POPPED: Mutex<Option<(String, bool)>> = Mutex::new(None);
fn pop(app: tauri::AppHandle) {
    let mut p = POPPED.lock().unwrap();
    match p.clone() {
        Some((name, false)) => {
            *p = Some((name, true));
            drop(p);
            let (open, front) = (POPPED_HWND.load(SeqCst), os::foreground());
            println!("moved {}", front.hwnd != open);
            if front.ours && front.hwnd != open {
                os::focus(open);
            }
        }
        Some((name, true)) => {
            *p = None;
            drop(p);
            os::focus(LAST_WINDOW.load(SeqCst));
            if let Some(w) = app.get_webview_window(&name) {
                println!("closed_by_press {:?}", w.destroy());
            }
        }
        None => {
            static COUNT: AtomicIsize = AtomicIsize::new(0);
            let name = format!("third-{}", COUNT.fetch_add(1, SeqCst));
            *p = Some((name.clone(), false));
            drop(p);
            thread::spawn(move || {
                let made = WebviewWindowBuilder::new(&app, &name, WebviewUrl::App("index.html".into()))
                    .title("third")
                    .inner_size(200.0, 200.0)
                    .decorations(false)
                    .shadow(false)
                    .resizable(false)
                    .always_on_top(true)
                    .skip_taskbar(true)
                    .focused(false)
                    .visible(false)
                    .content_protected(true)
                    .build();
                let Some((w, h)) = made.ok().and_then(|w| w.hwnd().ok().map(|h| (w, h.0 as isize))) else { return };
                POPPED_HWND.store(h, SeqCst);
                os::place(h, POP);
                // 中身ができるのを待つ代わり
                thread::sleep(Duration::from_millis(500));
                let _ = w.show();
                let _ = w.set_focus();
                let mut been = false;
                loop {
                    thread::sleep(Duration::from_millis(100));
                    os::place(h, POP);
                    let fg = os::foreground();
                    let mut p = POPPED.lock().unwrap();
                    if p.as_ref().is_none_or(|o| o.0 != name) {
                        return;
                    }
                    been |= fg.hwnd == h;
                    if been && fg.hwnd != 0 && !fg.ours {
                        *p = None;
                        drop(p);
                        println!("closed_by_other {:?}", w.destroy());
                        return;
                    }
                }
            });
        }
    }
}

/// 画面の下端に合わせて置き続ける。x は物理px。窓が外から消されたら戻る
fn follow_bar(win: &WebviewWindow, x: i32, keep: Keep) {
    let Ok(h) = win.hwnd() else { return };
    let hwnd = h.0 as isize;
    while !LOADED.load(SeqCst) {
        thread::sleep(Duration::from_millis(33));
    }
    let fg = os::foreground();
    let (scale, bottom) = (fg.scale, fg.monitor.y + fg.monitor.h);
    let (w, h) = ((SIZE.0 * scale).round() as i32, (SIZE.1 * scale).round() as i32);
    let r = Rect { x, y: bottom - h, w, h };
    os::place(hwnd, r);
    let _ = win.show();
    println!("at {hwnd} {} {} {} {} {scale}", r.x, r.y, r.w, r.h);
    let (mut taking_clicks, mut front, mut raised) = (false, os::foreground().hwnd, Instant::now());
    let (mut switched, mut looked, mut fg) = (Instant::now(), Instant::now(), os::foreground());
    // 画面いっぱいの窓が見え始めた時と、隠しているか
    let (mut full, mut hidden) = (None::<Instant>, false);
    // 円までの距離（論理px）と、最後の操作からの秒数
    let (mut away, mut idle) = (0.0, 0.0);
    // 前面が替わった後の、念のための1回が残っているか
    let mut again = false;
    let mut said = OWNER.load(SeqCst);
    let _ = LOOPER.set(thread::current());
    let guard = if keep == Keep::Order { os::Guard::start(hwnd) } else { None };
    if let Some(g) = &guard {
        load::THREAD.store(g.thread, SeqCst);
        println!("ordering true");
    }
    let watch = |on| guard.iter().for_each(|g| g.watch(on));
    loop {
        load::LOOPS.fetch_add(1, SeqCst);
        // 所有者が消えた時、窓も消えるとは限らないので、両方を見る。
        // OSに聞いた所有者は、スタートを開いた時などに替わって見えるので、記録するだけで判定には使わない
        let first = OWNER.load(SeqCst);
        let (alive, owner, says) = unsafe {
            (IsWindow(hwnd as HWND) != 0, IsWindow(first as HWND) != 0, GetWindow(hwnd as HWND, GW_OWNER) as isize)
        };
        if says != said {
            said = says;
            println!("owner_now {} 同じ={} なし={}", clock(), says == first, says == 0);
        }
        if !alive || keep.owned() && !owner {
            println!("gone {} 窓がある={alive} 所有者がある={owner}", clock());
            return;
        }
        // 隠すかをまだ決めていない間は、細かく見る
        let unsure = keep.holds() && full.is_some() && !hidden;
        if unsure {
            rest(0.0, 0.0);
        } else {
            rest(away, idle);
        }
        idle = os::idle_secs();
        let told = TOLD.lock().unwrap().take();
        if let Some(at) = told {
            while keep == Keep::Burst && !hidden && at.elapsed() < Duration::from_millis(40) {
                os::raise(hwnd);
                thread::sleep(Duration::from_millis(1));
            }
            thread::sleep(SWITCH.saturating_sub(at.elapsed()));
        }
        if told.is_some() || unsure || looked.elapsed() >= Duration::from_millis(150) {
            (looked, fg) = (Instant::now(), os::foreground());
        }
        if !fg.ours && fg.hwnd != 0 {
            LAST_WINDOW.store(fg.hwnd, SeqCst);
        }
        let was_full = full.is_some();
        full = fg.fullscreen.then(|| full.unwrap_or_else(Instant::now));
        let hold = if keep.holds() { HOLD } else { Duration::ZERO };
        let hide = keep != Keep::Never && full.is_some_and(|t| t.elapsed() >= hold);
        if hide != hidden {
            println!("{}", if hide { "hid" } else { "back" });
            if hide {
                watch(false);
            }
            let _ = if hide { win.hide() } else { win.show() };
        }
        // 知らせより先に気づいて戻していても、早すぎたかもしれないので、もう一度戻す
        let changed = told.is_some() || fg.hwnd != front || hidden && !hide || was_full && full.is_none();
        (front, hidden) = (fg.hwnd, hide);
        if hidden {
            continue;
        }
        if changed {
            (switched, again) = (Instant::now(), keep.hears());
        }
        let late = again && switched.elapsed() >= AGAIN;
        if late {
            again = false;
        }
        let settling = switched.elapsed() < Duration::from_secs(3);
        let touched = os::idle_secs() < raised.elapsed().as_secs_f64();
        let wait = if settling || fg.window.is_none() { 1 } else { 10 };
        let due = changed || late || (settling || touched) && raised.elapsed() >= Duration::from_secs(wait);
        if due && keep.raises() {
            os::raise(hwnd);
            watch(true);
            raised = Instant::now();
            println!("raised {}", clock());
        }
        let c = os::cursor();
        let dx = (c.0 as f64 - r.x as f64) / scale - BAR_HIT.0;
        let dy = (c.1 as f64 - r.y as f64) / scale - BAR_HIT.1;
        away = (dx.hypot(dy) - BAR_HIT.2).max(0.0);
        let want = dx * dx + dy * dy <= BAR_HIT.2 * BAR_HIT.2;
        if want != taking_clicks {
            let _ = win.set_ignore_cursor_events(!want);
            taking_clicks = want;
        }
    }
}

/// 窓を作った時の所有者。なければ0
static OWNER: AtomicIsize = AtomicIsize::new(0);
static UNPROTECTED: AtomicBool = AtomicBool::new(false);
fn build(app: &tauri::AppHandle, page: &str, bad: bool, owner: isize) -> tauri::Result<WebviewWindow> {
    let mut b = WebviewWindowBuilder::new(app, "overlay", WebviewUrl::App(page.into()))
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
        .content_protected(!UNPROTECTED.load(SeqCst));
    if owner != 0 {
        b = b.owner_raw(windows::Win32::Foundation::HWND(owner as _));
    }
    let win = b.build()?;
    win.set_ignore_cursor_events(true)?;
    if owner != 0 {
        let now = unsafe { GetWindow(win.hwnd()?.0 as HWND, GW_OWNER) } as isize;
        OWNER.store(owner, SeqCst);
        println!("owned {}", (now == owner) as u8);
    }
    Ok(win)
}

/// 所有者が消えて窓も消えたら、新しいタスクバーを待って作り直す
fn keep_owned(app: tauri::AppHandle, mut win: WebviewWindow, x: i32, keep: Keep) {
    loop {
        follow_bar(&win, x, keep);
        // 残っていれば片付ける
        println!("destroyed {:?}", win.destroy());
        win = loop {
            thread::sleep(Duration::from_millis(500));
            let bar = taskbar();
            if bar == 0 || unsafe { IsWindowVisible(bar as HWND) } == 0 {
                continue;
            }
            LOADED.store(false, SeqCst);
            match build(&app, "bar.html", false, bar) {
                Ok(w) => break w,
                Err(e) => println!("remake_failed {e}"),
            }
        };
        println!("remade {}", clock());
    }
}

/// 検査役から1行ずつ受け取る。`unprotect` は撮影から隠す設定を外す。`freeze` は、窓のスレッドを指定のミリ秒だけ止める
fn orders(app: tauri::AppHandle) {
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        if line == "unprotect" {
            UNPROTECTED.store(true, SeqCst);
            if let Some(w) = app.get_webview_window("overlay") {
                let _ = w.set_content_protected(false);
            }
            println!("unprotected");
        } else if line == "load" {
            load::say();
        } else if let Some(ms) = line.strip_prefix("freeze ").and_then(|v| v.parse().ok()) {
            let _ = app.run_on_main_thread(move || {
                println!("frozen");
                thread::sleep(Duration::from_millis(ms));
                println!("melted");
            });
        }
    }
}

pub fn run(bad: bool, bar: Option<(i32, Keep)>, beat: Option<i32>, press: &str) {
    OPENS.store(press == "opens", SeqCst);
    POPS.store(press == "pops", SeqCst);
    let keep = bar.map(|b| b.1);
    let made = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![loaded, clicked, counted])
        .setup(move |app| {
            let page = if bar.is_some() || beat.is_some() { "bar.html" } else { "index.html" };
            let owner = if keep.is_some_and(Keep::owned) { taskbar() } else { 0 };
            let win = build(app.handle(), page, bad, owner)?;
            if keep.is_some_and(Keep::hears) {
                let heard = os::on_switch(|| {
                    TOLD.lock().unwrap().get_or_insert_with(Instant::now);
                    if let Some(t) = LOOPER.get() {
                        t.unpark();
                    }
                    println!("told {}", clock());
                });
                println!("listening {heard}");
            }
            let handle = app.handle().clone();
            thread::spawn(move || match (beat, bar) {
                (Some(x), _) => frames(win, x),
                (_, Some((x, keep))) if keep.owned() => keep_owned(handle, win, x, keep),
                (_, Some((x, keep))) => follow_bar(&win, x, keep),
                _ => follow(win, bad),
            });
            let handle = app.handle().clone();
            thread::spawn(move || orders(handle));
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("起動に失敗しました");
    made.run(move |_, e| {
        // 窓が外から消されても終わらず、作り直せるようにする
        if let (true, tauri::RunEvent::ExitRequested { api, .. }) = (keep.is_some_and(Keep::owned), e) {
            println!("exit_asked");
            api.prevent_exit();
        }
    });
}
