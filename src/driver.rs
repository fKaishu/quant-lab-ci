//! 検査役。緑一色のウィンドウを前面に出し、その上に別プロセスの透明ウィンドウを重ねて調べる。
//! 終了コード: 0 = すべて確認できた、1 = 問題あり、2 = この環境では確認できない
use crate::overlay::{HIT, SIZE};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, Command, Stdio},
    ptr::null,
    sync::{
        atomic::{AtomicIsize, AtomicU32, Ordering::SeqCst},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::{CreateSolidBrush, GetDC, GetPixel, ReleaseDC},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2},
        Input::KeyboardAndMouse::*,
        WindowsAndMessaging::*,
    },
};

/// 背後のウィンドウの位置（物理px）
pub const BACK: (i32, i32, i32, i32) = (80, 60, 700, 500);
const GREEN: [i32; 3] = [0, 255, 0];
pub const RED: [i32; 3] = [255, 0, 0];
const HALF: [i32; 3] = [128, 128, 0];

pub static BACK_HWND: AtomicIsize = AtomicIsize::new(0);
pub static CLICKS: AtomicU32 = AtomicU32::new(0);
pub static CHARS: AtomicU32 = AtomicU32::new(0);
pub static FOCUS_LOST: AtomicU32 = AtomicU32::new(0);
static NOT_FRONT: AtomicU32 = AtomicU32::new(0);

unsafe extern "system" fn back_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_LBUTTONDOWN => {
            CLICKS.fetch_add(1, SeqCst);
        }
        WM_CHAR => {
            CHARS.fetch_add(1, SeqCst);
        }
        WM_KILLFOCUS => {
            FOCUS_LOST.fetch_add(1, SeqCst);
        }
        _ => {}
    }
    DefWindowProcW(h, m, w, l)
}

/// 専用スレッドで背後のウィンドウを作り、メッセージを処理し続ける
fn back_window() {
    unsafe {
        let class: Vec<u16> = "wincheck-back\0".encode_utf16().collect();
        let inst = GetModuleHandleW(null());
        let wc = WNDCLASSW {
            lpfnWndProc: Some(back_proc),
            hInstance: inst,
            hbrBackground: CreateSolidBrush(0x0000FF00),
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
        let (x, y, w, h) = BACK;
        let style = WS_POPUP | WS_VISIBLE;
        let win =
            CreateWindowExW(0, class.as_ptr(), class.as_ptr(), style, x, y, w, h, null_mut(), null_mut(), inst, null());
        BACK_HWND.store(win as isize, SeqCst);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
pub fn null_mut<T>() -> *mut T {
    std::ptr::null_mut()
}

pub fn pause(ms: u64) {
    thread::sleep(Duration::from_millis(ms));
}

pub fn wait(secs: u64, f: impl Fn() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if f() {
            return true;
        }
        pause(50);
    }
    f()
}

pub fn send(i: INPUT) {
    unsafe { SendInput(1, &i, size_of::<INPUT>() as i32) };
}

/// 本物のマウスと同じように、入力としてカーソルを動かす。SetCursorPos は、最後の操作の時刻を変えない
pub fn move_to(p: (i32, i32)) {
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let at = |v: i32, n: i32| ((v as f64 + 0.5) * 65536.0 / n as f64) as i32;
    let flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE;
    let mi = MOUSEINPUT { dx: at(p.0, w), dy: at(p.1, h), dwFlags: flags, ..unsafe { std::mem::zeroed() } };
    send(INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi } });
}

pub fn click(p: (i32, i32)) {
    move_to(p);
    // 位置を見てクリックの受け方を切り替えるのを、人が押すまでの間として待つ
    pause(300);
    for flag in [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP] {
        let mi = MOUSEINPUT { dwFlags: flag, ..unsafe { std::mem::zeroed() } };
        send(INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi } });
        pause(60);
    }
    pause(700);
}

pub fn type_a_letter() {
    for flags in [0, KEYEVENTF_KEYUP] {
        let ki = KEYBDINPUT { wVk: b'X' as u16, dwFlags: flags, ..unsafe { std::mem::zeroed() } };
        send(INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } });
        pause(30);
    }
    pause(300);
}

pub fn pixel(p: (i32, i32)) -> [i32; 3] {
    unsafe {
        let dc = GetDC(null_mut());
        let c = GetPixel(dc, p.0, p.1);
        ReleaseDC(null_mut(), dc);
        [(c & 255) as i32, (c >> 8 & 255) as i32, (c >> 16 & 255) as i32]
    }
}

pub fn near(a: [i32; 3], b: [i32; 3]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() <= 12)
}

pub fn is_front() -> bool {
    unsafe { GetForegroundWindow() as isize == BACK_HWND.load(SeqCst) }
}

/// 検査される側のプロセスと、その報告
pub struct Target {
    pub child: Child,
    lines: Arc<Mutex<Vec<String>>>,
}
impl Target {
    pub fn start(args: &[&str]) -> std::io::Result<Target> {
        let mut c = Command::new(std::env::current_exe()?);
        c.arg("overlay").args(args).stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = c.spawn()?;
        let lines = Arc::new(Mutex::new(vec![]));
        if let Some(out) = child.stdout.take() {
            let lines = lines.clone();
            thread::spawn(move || {
                for l in BufReader::new(out).lines().map_while(Result::ok) {
                    lines.lock().unwrap().push(l);
                }
            });
        }
        Ok(Target { child, lines })
    }
    pub fn last(&self, head: &str) -> Option<String> {
        self.lines.lock().unwrap().iter().rev().find_map(|l| l.strip_prefix(head).map(str::to_string))
    }
    pub fn all(&self, head: &str) -> Vec<String> {
        self.lines.lock().unwrap().iter().filter_map(|l| l.strip_prefix(head).map(str::to_string)).collect()
    }
    pub fn count(&self, head: &str) -> usize {
        self.lines.lock().unwrap().iter().filter(|l| l.starts_with(head)).count()
    }
    pub fn tell(&mut self, line: &str) {
        if let Some(i) = self.child.stdin.as_mut() {
            let _ = writeln!(i, "{line}");
        }
    }
    /// 撮影よけを外す
    pub fn unprotect(&mut self) {
        self.tell("unprotect");
        wait(5, || self.count("unprotected") > 0);
    }
}
impl Drop for Target {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Default)]
struct Report {
    rows: Vec<(&'static str, bool)>,
}
impl Report {
    fn add(&mut self, id: &'static str, ok: bool, detail: String) {
        println!("RESULT {id} {} {detail}", if ok { "OK" } else { "NG" });
        self.rows.push((id, ok));
    }
    fn ok(&self, id: &str) -> bool {
        self.rows.iter().filter(|r| r.0 == id).all(|r| r.1)
    }
}

/// 表示が始まらなければ None
fn scenario(bad: bool) -> Option<Report> {
    println!("--- {}", if bad { "わざと正しくない設定（NGになるのが正しい）" } else { "本来の設定" });
    let away = (BACK.0 + 20, BACK.1 + 20);
    unsafe { SetCursorPos(away.0, away.1) };
    click(away);
    if !wait(5, is_front) {
        println!("前面に出せない");
        return None;
    }
    let (lost, not_front) = (FOCUS_LOST.load(SeqCst), NOT_FRONT.load(SeqCst));
    let mut t = Target::start(if bad { &["bad"] } else { &[] }).ok()?;
    if !wait(40, || t.last("at ").is_some()) {
        println!("透明ウィンドウが表示されない");
        return None;
    }
    pause(2000);
    let at: Vec<f64> = t.last("at ")?.split(' ').filter_map(|v| v.parse().ok()).collect();
    let &[hwnd, x, y, w, h, scale] = at.as_slice() else { return None };
    let pt = |lx: f64, ly: f64| ((x + lx * scale) as i32, (y + ly * scale) as i32);
    println!("位置 {x},{y} 大きさ {w}x{h} 倍率 {scale}");
    // clear = 透明、hit = 押せる円の中心、half = 半透明
    let (clear, clear2, hit, half) = (pt(20.0, 20.0), pt(SIZE.0 - 20.0, 30.0), pt(HIT.0, HIT.1), pt(220.0, 180.0));
    let mut r = Report::default();

    let visible = unsafe { IsWindowVisible(hwnd as isize as HWND) } != 0;
    r.add("shown", visible && is_front(), format!("表示中={visible} 表示後も背後が前面={}", is_front()));
    let moved = (FOCUS_LOST.load(SeqCst) - lost, NOT_FRONT.load(SeqCst) - not_front);
    r.add("(d) 表示", moved == (0, 0), format!("入力先を失った回数={} 前面でなかった観測数={}", moved.0, moved.1));
    let hidden = pixel(hit);
    r.add("撮影よけ", near(hidden, GREEN), format!("円の中心の撮影結果={hidden:?}（緑なら映っていない）"));

    for p in [clear, clear2] {
        let (before, own) = (CLICKS.load(SeqCst), t.count("clicked"));
        click(p);
        let (got, own) = (CLICKS.load(SeqCst) - before, t.count("clicked") - own);
        r.add("(b)", got == 1 && own == 0, format!("透明部分{p:?}: 背後に届いた数={got} 円に届いた数={own}"));
    }

    let (before, own, chars) = (CLICKS.load(SeqCst), t.count("clicked"), CHARS.load(SeqCst));
    let (lost, not_front) = (FOCUS_LOST.load(SeqCst), NOT_FRONT.load(SeqCst));
    click(hit);
    let (got, own) = (CLICKS.load(SeqCst) - before, t.count("clicked") - own);
    r.add("(c)", got == 0 && own == 1, format!("円の中心: 背後に届いた数={got} 円に届いた数={own}"));
    let took = t.last("clicked ").is_none_or(|v| v != "0");
    let moved = (FOCUS_LOST.load(SeqCst) - lost, NOT_FRONT.load(SeqCst) - not_front);
    let detail = format!("前面を奪った={took} 入力先を失った回数={} 前面でなかった観測数={}", moved.0, moved.1);
    r.add("(d)", own == 1 && !took && moved == (0, 0) && is_front(), detail);
    type_a_letter();
    let typed = CHARS.load(SeqCst) - chars;
    r.add("(d) 入力", typed == 1, format!("クリック直後に打った1文字が背後に届いた数={typed}"));

    // 同じウィンドウのまま撮影よけだけを外し、画面の色を調べる。円が赤く写ることが、撮影できている証拠になる
    t.unprotect();
    for (name, cursor) in [("クリックを通す間", away), ("クリックを受ける間", hit)] {
        unsafe { SetCursorPos(cursor.0, cursor.1) };
        let circle = pt(HIT.0 + 25.0, HIT.1); // カーソルの絵を避ける
        wait(5, || near(pixel(circle), RED));
        pause(300);
        let seen = [pixel(circle), pixel(clear), pixel(clear2), pixel(half)];
        let ok = [RED, GREEN, GREEN, HALF].iter().zip(seen).all(|(want, got)| near(got, *want));
        r.add("(a)", ok, format!("{name}: 円={:?} 透明={:?},{:?} 半透明={:?}", seen[0], seen[1], seen[2], seen[3]));
    }
    Some(r)
}

/// `part` は調べる範囲。`more` は、範囲ごとの細かい指定
pub fn run(part: &str, more: &[String]) -> i32 {
    // 固まってもジョブを止めない
    thread::spawn(|| {
        pause(540_000);
        println!("NG: 時間切れ");
        std::process::exit(1);
    });
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    thread::spawn(back_window);
    let (cx, cy) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    println!("画面 {cx}x{cy}");
    wait(5, || BACK_HWND.load(SeqCst) != 0);
    pause(500);
    let first = (BACK.0 + BACK.2 / 2, BACK.1 + BACK.3 / 2);
    click(first);
    let (front, clicks, color) = (is_front(), CLICKS.load(SeqCst), pixel(first));
    type_a_letter();
    let chars = CHARS.load(SeqCst);
    println!("前提: 前面={front} クリック={clicks} 文字={chars} 色={color:?}");
    if !front || clicks != 1 || chars != 1 || !near(color, GREEN) {
        println!("確認できない: この環境では、操作の再現か画面の読み取りができません");
        return 2;
    }
    thread::spawn(|| loop {
        if !is_front() {
            NOT_FRONT.fetch_add(1, SeqCst);
        }
        pause(1);
    });

    if let Some(done) = crate::compare::run(part, more) {
        return !done as i32;
    }
    if part == "switch" {
        let ok = crate::bar::run_switch();
        println!(
            "{}",
            if ok {
                "OK: 切り替えの検査は、すべて確認できました"
            } else {
                "NG: 切り替えの検査で問題がありました"
            }
        );
        return !ok as i32;
    }
    let Some(good) = scenario(false) else {
        println!("NG: 本来の設定で検査を始められません");
        return 1;
    };
    pause(1000);
    let Some(bad) = scenario(true) else {
        println!("NG: 正しくない設定で検査を始められません");
        return 1;
    };
    pause(1000);
    let frames_ok = crate::bar::frames();
    pause(1000);
    let bar_ok = crate::bar::run();
    println!("--- まとめ");
    let mut code = 0;
    if !frames_ok {
        println!("NG: 出した窓にこまが来ません");
        code = 1;
    }
    if !bar_ok {
        println!("NG: タスクバーに重ねる検査で問題がありました");
        code = 1;
    }
    if good.rows.iter().any(|r| !r.1) {
        println!("NG: 本来の設定で問題がありました");
        code = 1;
    }
    for id in ["(a)", "(b)", "(d)"] {
        if bad.ok(id) {
            println!("NG: {id} は、正しくない設定でもOKになりました。検査が役に立っていません");
            code = 1;
        }
    }
    if code == 0 {
        println!("OK: すべて確認できました");
    }
    code
}
