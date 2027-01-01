//! 並び順の知らせを受けることで、どれだけ負荷が増えるかを測る。
//! 前半は検査される側で動き、使ったCPUを書く。後半は検査役で、いろいろな使い方をしながら数を読む。
use crate::{bar::*, driver::*};
use std::{
    collections::BTreeMap,
    process::Command,
    ptr::null_mut as null,
    sync::{
        atomic::{AtomicU32, Ordering::SeqCst},
        Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME, HWND},
    System::{Threading::*, WindowsProgramming::*},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

// ---- 検査される側

/// 確かめた回数と、並び順の知らせを受けるスレッド
pub static LOOPS: AtomicU32 = AtomicU32::new(0);
pub static THREAD: AtomicU32 = AtomicU32::new(0);

/// 今までの合計を1行で書く
pub fn say() {
    let (mut all, mut one) = (0, 0);
    unsafe {
        QueryProcessCycleTime(GetCurrentProcess(), &mut all);
        let t = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, THREAD.load(SeqCst));
        if !t.is_null() {
            QueryThreadCycleTime(t, &mut one);
            CloseHandle(t);
        }
    }
    println!("load {all} {one} {}", LOOPS.load(SeqCst));
}

// ---- 検査役

/// 1ミリ秒に進む数。スレッドの使った時間を、数からミリ秒に直すため
fn per_ms() -> f64 {
    let read = || unsafe {
        let mut n = 0;
        QueryThreadCycleTime(GetCurrentThread(), &mut n);
        n
    };
    let one = || {
        let (t, n) = (Instant::now(), read());
        while t.elapsed() < Duration::from_millis(50) {}
        (read() - n) as f64 / 50.0
    };
    // 途中でほかの仕事に譲ると少なく出るので、最も多いものを使う
    (0..10).map(|_| one()).fold(0.0, f64::max)
}
/// 検査機の全部のCPUが、何かをしていた時間の合計（ミリ秒）
fn busy() -> f64 {
    let ms = |t: FILETIME| ((t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64) as f64 / 10_000.0;
    unsafe {
        let (mut idle, mut kernel, mut user) = std::mem::zeroed();
        GetSystemTimes(&mut idle, &mut kernel, &mut user);
        ms(kernel) + ms(user) - ms(idle)
    }
}

const WINDOWS: usize = 8;
static MADE: Mutex<Vec<isize>> = Mutex::new(vec![]);
/// 重なりを替えるための窓。専用のスレッドで作り、メッセージを処理し続ける
fn make_windows() {
    thread::spawn(|| unsafe {
        for i in 0..WINDOWS as i32 {
            let (class, style) = (wide("STATIC"), WS_POPUP | WS_VISIBLE | WS_BORDER);
            let (x, y) = (60 + i * 30, 40 + i * 25);
            let n = std::ptr::null();
            let h = CreateWindowExW(0, class.as_ptr(), n, style, x, y, 400, 300, null(), null(), null(), n as _);
            MADE.lock().unwrap().push(h as isize);
        }
        let mut m: MSG = std::mem::zeroed();
        while GetMessageW(&mut m, null(), 0, 0) > 0 {
            DispatchMessageW(&m);
        }
    });
    wait(5, || MADE.lock().unwrap().len() == WINDOWS);
}
/// 窓を引きずりながら、`every` ミリ秒ごとに重なりを替える。2回に1回は前面の窓も替える
fn shuffle(ms: u64, every: u64) {
    let made = MADE.lock().unwrap().clone();
    let (begin, mut swaps) = (Instant::now(), 0u64);
    let keep = SWP_NOSIZE | SWP_NOACTIVATE;
    while begin.elapsed() < Duration::from_millis(ms) {
        let t = begin.elapsed().as_millis() as u64;
        let step = (t / 16 % 200) as i32;
        let h = made[swaps as usize % WINDOWS] as HWND;
        unsafe { SetWindowPos(h, null(), 60 + step, 40 + step, 0, 0, keep | SWP_NOZORDER) };
        move_to((80 + step, 60 + step));
        while swaps < t / every {
            swaps += 1;
            let h = made[swaps as usize % WINDOWS] as HWND;
            if swaps % 2 == 0 && every >= 50 {
                unsafe { SetForegroundWindow(h) };
            } else {
                unsafe { SetWindowPos(h, HWND_TOP, 0, 0, 0, 0, keep | SWP_NOMOVE) };
            }
        }
        pause(if every < 16 { every } else { 16 });
    }
}
/// `ms` ミリ秒の間、1秒に20回、打つか回す
fn hands(ms: u64, typing: bool) {
    let begin = Instant::now();
    let mut n = 0;
    while begin.elapsed() < Duration::from_millis(ms) {
        n += 1;
        if typing {
            key(if n % 30 == 0 { VK_RETURN } else { b'A' as u16 + n % 26 });
        } else {
            let turn = if n / 40 % 2 == 0 { -120 } else { 120 };
            let mi = MOUSEINPUT { mouseData: turn as _, dwFlags: MOUSEEVENTF_WHEEL, ..unsafe { std::mem::zeroed() } };
            send(INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi } });
            pause(50);
        }
    }
}
/// 打つ窓、回す窓2つ。中身が変わり続けるページも使う
fn apps() -> Vec<(isize, bool)> {
    let mut v: Vec<_> = open("notepad.exe", "").map(|h| (h, true)).into_iter().collect();
    pause(1000);
    v.extend(open("explorer.exe", "C:\\Windows\\System32").map(|h| (h, false)));
    pause(1000);
    let page = std::env::temp_dir().join("page.html");
    let script = "for(let i=0;i<3000;i++)document.body.append(i,document.createElement('br'));\
        setInterval(()=>{const d=document.createElement('p');d.textContent=Date.now();document.body.prepend(d)},100)";
    let _ = std::fs::write(&page, format!("<body><script>{script}</script>"));
    let old = unsafe { GetForegroundWindow() };
    let edge = "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe";
    let at = page.to_string_lossy().into_owned();
    if Command::new(edge).args(["--no-first-run", "--new-window", &at]).spawn().is_ok()
        && wait(20, || unsafe { GetForegroundWindow() } != old)
    {
        pause(3000);
        v.push((unsafe { GetForegroundWindow() } as isize, false));
    }
    println!("観測 使う窓={:?}", v.iter().map(|w| class(w.0 as HWND)).collect::<Vec<_>>());
    v
}

/// 1秒あたりの値。検査される側のCPU、知らせを受けるスレッドのCPU、確かめた回数、検査機全体のCPU。CPUはミリ秒
const NAMES: [&str; 4] = ["CPU", "受けるCPU", "確かめ", "全体CPU"];
type Row = [f64; 4];

fn read(t: &mut Target) -> Option<Vec<f64>> {
    let n = t.count("load ");
    t.tell("load");
    wait(5, || t.count("load ") > n).then_some(())?;
    Some(t.last("load ")?.split(' ').filter_map(|v| v.parse().ok()).collect())
}
fn measure(x: i32, name: &str, rate: f64, act: impl FnOnce()) -> Option<Row> {
    to_back();
    let mut s = start_hidden(x, name, "")?;
    pause(3500);
    let (a, whole, begin) = (read(&mut s.t)?, busy(), Instant::now());
    act();
    let (secs, whole) = (begin.elapsed().as_secs_f64(), busy() - whole);
    let b = read(&mut s.t)?;
    let d: Vec<f64> = a.iter().zip(&b).map(|(a, b)| (b - a) / secs).collect();
    let &[all, one, loops] = d.as_slice() else { return None };
    Some([all / rate, one / rate, loops, whole / secs])
}
fn line(r: &Row) -> String {
    NAMES.iter().zip(r).map(|(n, v)| format!("{n}={v:.3}")).collect::<Vec<_>>().join(" ")
}

/// フォルダーの窓を、1秒に10回、順番に前面へ出す。替えるのはタスクバーと同じプロセスなので、知らせが届くはず。
/// 届いたかは、受けるスレッドのCPUが増えることで分かる
fn folders(ms: u64, made: &[isize]) {
    let mut moved = 0;
    for i in 0..(ms / 100) as usize {
        let h = made[i % made.len()] as HWND;
        unsafe { SetForegroundWindow(h) };
        pause(100);
        moved += (unsafe { GetForegroundWindow() } == h) as u32;
    }
    println!("観測 フォルダーの窓が前面に出た回数={moved}/{}", ms / 100);
}

/// 何もしない時、窓をよく替える時、極端に替える時、フォルダーの窓を替える時、打つか回す時のどれかを、方式ごとに順番に何度か測る
pub fn run(x: i32, what: &str, names: &[&str]) -> Option<()> {
    let rate = per_ms();
    println!("観測 1ミリ秒に進む数={rate:.0} CPUの数={:?}", thread::available_parallelism());
    let windows = match what {
        "input" => apps(),
        "folders" => ["C:\\Windows", "C:\\Users", "C:\\Windows\\Web"]
            .iter()
            .filter_map(|p| open("explorer.exe", p).map(|h| (h, false)))
            .collect(),
        _ => vec![],
    };
    if what == "folders" && windows.len() < 2 {
        println!("観測 フォルダーの窓が足りない");
        return None;
    }
    if matches!(what, "windows" | "storm") {
        make_windows();
    }
    let mut rows: BTreeMap<&str, Vec<Row>> = BTreeMap::new();
    for i in 1..=4 {
        for name in names {
            let row = measure(x, name, rate, || match what {
                "windows" => shuffle(12_000, 100),
                "storm" => shuffle(8_000, 5),
                "folders" => folders(10_000, &windows.iter().map(|w| w.0).collect::<Vec<_>>()),
                "input" => windows.iter().for_each(|(h, typing)| {
                    unsafe { SetForegroundWindow(*h as HWND) };
                    move_to((300, 300));
                    hands(4000, *typing);
                }),
                _ => pause(15_000),
            })?;
            println!("観測 負荷 {what} {name} {i}回目 1秒あたり: {}", line(&row));
            rows.entry(name).or_default().push(row);
        }
    }
    for (name, r) in &rows {
        let mid = std::array::from_fn(|i| {
            let mut v: Vec<f64> = r.iter().map(|r| r[i]).collect();
            v.sort_by(f64::total_cmp);
            (v[(v.len() - 1) / 2] + v[v.len() / 2]) / 2.0
        });
        println!("観測 負荷まとめ {what} {name} 1秒あたりの中央値: {}", line(&mid));
    }
    for (h, _) in windows {
        unsafe { PostMessageW(h as HWND, WM_CLOSE, 0, 0) };
    }
    Some(())
}
