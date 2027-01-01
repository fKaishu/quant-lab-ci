//! 重ね方を比べる検査。どれも観測だけで、本来の戻し方のほかは合否を決めない。
use crate::{bar::*, driver::*, overlay::Keep};
use std::{
    process::Command,
    sync::atomic::{AtomicBool, Ordering::SeqCst},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND},
    System::Threading::{OpenThread, ResumeThread, SuspendThread, THREAD_SUSPEND_RESUME},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

const HANG: u64 = 4000;

/// 知らない範囲なら None。調べられなかった時は false
pub fn run(part: &str, more: &[String]) -> Option<bool> {
    if !["press", "panel", "ties", "restart", "fight", "load"].contains(&part) {
        return None;
    }
    let name = more.first()?.as_str();
    if part != "load" {
        Keep::named(name)?;
    }
    let Some(x) = free_x() else {
        println!("NG: 押せる空いた場所がありません");
        return Some(false);
    };
    println!("--- 比べる: {part} {name}");
    to_back();
    let ran = match part {
        "press" => start(x, name).map(|s| {
            about(&s);
            presses(&s, name, 8);
        }),
        "panel" => start(x, name).map(|s| {
            about(&s);
            panels(&s, name);
            full_screen(&s, name);
            println!("観測 所有者の替わり方={:?} 作り直した回数={}", s.t.all("owner_now "), s.t.count("remade "));
        }),
        "ties" => ties(x, name),
        "fight" => fight(x, name),
        "load" => crate::load::run(x, name, &["told", "order"]),
        _ => restart(x, name),
    };
    println!("{}", if ran.is_some() { "OK: 最後まで調べた" } else { "NG: 途中で調べられなくなった" });
    Some(ran.is_some())
}
fn about(s: &Shown) {
    let owner = class(unsafe { GetWindow(s.hwnd, GW_OWNER) });
    println!(
        "観測 所有者={owner:?} 所有者を付けた={:?} 知らせ={:?} 並び順の知らせ={:?}",
        s.t.last("owned "),
        s.t.last("listening "),
        s.t.last("ordering ")
    );
}
fn thread_of(h: HWND) -> u32 {
    unsafe { GetWindowThreadProcessId(h, std::ptr::null_mut()) }
}
/// 窓のスレッドから見た、操作中の窓。入力の待ち行列がつながっていれば、タスクバーが見える
fn active_of(h: HWND) -> String {
    unsafe {
        let mut i: GUITHREADINFO = std::mem::zeroed();
        i.cbSize = size_of::<GUITHREADINFO>() as u32;
        if GetGUIThreadInfo(thread_of(h), &mut i) == 0 {
            return "読めない".into();
        }
        format!("{:?}", class(i.hwndActive))
    }
}
/// 問い合わせをくり返し、`end` までで最も長くかかった返事をミリ秒で返す
fn slowest(h: isize, end: &AtomicBool) -> u128 {
    let mut worst = 0;
    while !end.load(SeqCst) {
        let (t, mut out) = (Instant::now(), 0);
        unsafe { SendMessageTimeoutW(h as HWND, WM_NULL, 0, 0, SMTO_NORMAL, 6000, &mut out) };
        worst = worst.max(t.elapsed().as_millis());
        pause(20);
    }
    worst
}
fn during(h: HWND, f: impl FnOnce()) -> u128 {
    let (h, end) = (h as isize, AtomicBool::new(false));
    thread::scope(|scope| {
        let t = scope.spawn(|| slowest(h, &end));
        f();
        end.store(true, SeqCst);
        t.join().unwrap_or(0)
    })
}
fn press() {
    for flag in [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP] {
        let mi = MOUSEINPUT { dwFlags: flag, ..unsafe { std::mem::zeroed() } };
        send(INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi } });
        pause(40);
    }
}

/// 円の窓を止めた間に、タスクバーとスタートが使えるか。`circle` なら、止まった円を先に押す
fn ours_hangs(s: &mut Shown, name: &str, hang: bool, circle: bool) {
    let what = format!("{name} 円の窓を止める={hang} 止まった円を先に押す={circle}");
    to_back();
    if circle {
        move_to((s.circle.0 + 8, s.circle.1));
    }
    pause(500);
    let frozen = s.t.count("frozen");
    if hang {
        s.t.tell(&format!("freeze {HANG}"));
        wait(3, || s.t.count("frozen") > frozen);
    }
    let bar = taskbar();
    // 円を押す時は、窓が押下を受けたまま止まるので、窓の外の時計のあたりを押す
    let clear = if circle { (rect(bar).right - 60, s.circle.1) } else { s.clear[0] };
    let mut e = None;
    let slow = during(bar, || {
        e = Some(observe(s, HANG + 2500, || {
            if circle {
                press();
            }
            click(clear);
            key(VK_ESCAPE);
            key(VK_LWIN);
            pause(800);
            key(VK_ESCAPE);
        }))
    });
    if let Some(e) = e {
        tell(&what, &e);
    }
    println!("観測 {what}: タスクバーの返事で最も遅いもの={slow}ミリ秒");
}

/// タスクバーのスレッドだけを止めた間に、円の窓が使えるか。検査機の中だけで行う
fn bar_hangs(s: &Shown, name: &str, hang: bool) {
    let what = format!("{name} タスクバーを止める={hang}");
    to_back();
    pause(500);
    let handle = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, thread_of(taskbar())) };
    if handle.is_null() {
        println!("観測 {what}: 止められない");
        return;
    }
    if hang {
        unsafe { SuspendThread(handle) };
    }
    let begin = Instant::now();
    let (own, chars, lost) = (s.t.count("clicked"), CHARS.load(SeqCst), FOCUS_LOST.load(SeqCst));
    let (mut reached, at) = (None, (s.circle.0 + 8, s.circle.1));
    let slow = during(s.hwnd, || {
        thread::scope(|scope| {
            scope.spawn(move || {
                click(at);
                type_a_letter();
            });
            while begin.elapsed() < Duration::from_millis(HANG) {
                if reached.is_none() && s.t.count("clicked") > own {
                    reached = Some(begin.elapsed().as_millis());
                }
                pause(5);
            }
        });
        if hang {
            unsafe { ResumeThread(handle) };
        }
        pause(1500);
    });
    unsafe { CloseHandle(handle) };
    println!(
        "観測 {what}: 円に届くまで={reached:?}ミリ秒 最後までに届いた数={} 背後に届いた文字={} 入力先を失った回数={} 円の窓の返事で最も遅いもの={slow}ミリ秒",
        s.t.count("clicked") - own,
        CHARS.load(SeqCst) - chars,
        FOCUS_LOST.load(SeqCst) - lost
    );
}

/// 円の窓の終了後も、タスクバーとスタートが使えるか
fn usable(clear: (i32, i32), what: &str) {
    to_back();
    click(clear);
    let bar = class(unsafe { GetForegroundWindow() });
    to_back();
    key(VK_LWIN);
    pause(1200);
    let start = class(unsafe { GetForegroundWindow() });
    key(VK_ESCAPE);
    pause(500);
    to_back();
    println!("観測 {what}: 空いた所を押した後の前面={bar} スタートの後の前面={start} 背後へ戻れた={}", is_front());
}

fn ties(x: i32, name: &str) -> Option<()> {
    let mut s = start_hidden(x, name, "")?;
    about(&s);
    let color = pixel(s.circle);
    println!("観測 {name} 撮影よけ: 円の場所の撮影結果={color:?} 映っていない={}", !near(color, RED));
    s.t.unprotect();
    pause(500);
    println!("観測 {name} 撮影よけを外した後: 円が見える={}", near(pixel(s.circle), RED));
    to_back();
    let before = active_of(s.hwnd);
    click(s.clear[0]);
    println!(
        "観測 {name} 円の窓のスレッドから見た操作中の窓: 背後が前面={before} タスクバーが前面={}",
        active_of(s.hwnd)
    );
    for (hang, circle) in [(false, false), (true, false), (false, true), (true, true), (true, true), (true, true)] {
        ours_hangs(&mut s, name, hang, circle);
    }
    for hang in [false, true] {
        bar_hangs(&s, name, hang);
    }
    println!("観測 所有者の替わり方={:?} 作り直した回数={}", s.t.all("owner_now "), s.t.count("remade "));
    let clear = s.clear[0];
    drop(s);
    pause(1000);
    usable(clear, &format!("{name} 円の窓の終了後"));
    if name != Keep::MAIN {
        case(x, name, Keep::named(name)?);
    }
    Some(())
}

/// 円の窓が手前に戻るたびに、すぐタスクバーを前面に出し直す相手と、25秒取り合う。
/// 後ろにいた長さが短い回は、並び順の知らせで戻した分とみなす
fn fight(x: i32, name: &str) -> Option<()> {
    to_back();
    let s = start(x, name)?;
    pause(3500);
    let (bar, back) = (taskbar(), BACK_HWND.load(SeqCst) as HWND);
    let (begin, mut under) = (Instant::now(), Spans::default());
    let now = || begin.elapsed().as_millis() as u64;
    let (mut tries, mut quick) = (0, vec![]);
    while now() < 25_000 {
        unsafe { SetForegroundWindow(back) };
        pause(5);
        // 前の回で隠れたままなら、戻るまで待たずに続ける
        let was = above(s.hwnd, bar);
        unsafe { SetForegroundWindow(bar) };
        tries += 1;
        let (t, mut fell) = (now(), false);
        while now() < t + 40 {
            let up = above(s.hwnd, bar);
            under.add(!up, now());
            if was && fell && up {
                quick.push(now() - t);
                break;
            }
            fell |= !up;
            pause(1);
        }
    }
    under.add(false, now());
    let soon = quick.iter().filter(|n| **n <= 6).count();
    println!("観測 {name} 取り合い: 25秒で仕掛けた回数={tries} 戻った回数={} うち6ミリ秒以内={soon}", quick.len());
    println!("観測 {name} 取り合い: 後ろにいた区間={}", under.show());
    // 相手がやめたら、また戻るか
    pause(11_000);
    for i in 0..3 {
        to_back();
        let e = observe(&s, 1500, || click(s.clear[i % 2]));
        tell(&format!("{name} 取り合いの後 {}回目 押す", i + 1), &e);
    }
    Some(())
}

/// エクスプローラーを終わらせ、円の窓がどうなるか、作り直した窓が使えるかを見る。検査機の中だけで行う
fn restart(x: i32, name: &str) -> Option<()> {
    let mut s = start(x, name)?;
    about(&s);
    let (old, at) = (taskbar(), s.t.count("at "));
    let begin = Instant::now();
    let ms = || begin.elapsed().as_millis();
    Command::new("taskkill").args(["/f", "/im", "explorer.exe"]).status().ok()?;
    let (mut bar_gone, mut own_gone, mut ended, mut new) = (None, None, None, None);
    let mut by_hand = false;
    while ms() < 40_000 && new.is_none() {
        unsafe {
            if bar_gone.is_none() && IsWindow(old) == 0 {
                bar_gone = Some(ms());
            }
            if own_gone.is_none() && IsWindow(s.hwnd) == 0 {
                own_gone = Some(ms());
            }
            if ended.is_none() && s.t.child.try_wait().ok().flatten().is_some() {
                ended = Some(ms());
            }
            let bar = taskbar();
            if bar_gone.is_some() && !bar.is_null() && bar != old && IsWindowVisible(bar) != 0 {
                new = Some(ms());
            }
        }
        if !by_hand && ms() > 12_000 && taskbar().is_null() {
            by_hand = Command::new("explorer.exe").spawn().is_ok();
        }
        pause(2);
    }
    println!(
        "観測 {name} エクスプローラーの終了から（ミリ秒）: タスクバーが消えた={bar_gone:?} 円の窓が消えた={own_gone:?} プロセスが終わった={ended:?} 新しいタスクバー={new:?} 手で起動した={by_hand}"
    );
    new?;
    if Keep::named(name)?.owned() {
        let back = wait(30, || s.t.count("at ") > at);
        println!(
            "観測 {name} 作り直せた={back} 終了から{}ミリ秒 消えた時={:?} 片付け={:?} 失敗={:?}",
            ms(),
            s.t.all("gone "),
            s.t.all("destroyed "),
            s.t.all("remake_failed ")
        );
        println!("観測 {name} 終了を求められた回数={}", s.t.count("exit_asked"));
        if !back {
            return Some(());
        }
    }
    pause(6000);
    let s = shown(s.t)?;
    about(&s);
    to_back();
    tell(&format!("{name} 再起動の後 何もしない"), &observe(&s, 1500, || {}));
    for i in 0..4 {
        let e = observe(&s, 1500, || click(s.clear[i % 2]));
        tell(&format!("{name} 再起動の後 {}回目 押す", i + 1), &e);
        to_back();
    }
    let own = s.t.count("clicked");
    click((s.circle.0 + 8, s.circle.1));
    println!("観測 {name} 再起動の後 円に届いた数={} 背後が前面のまま={}", s.t.count("clicked") - own, is_front());
    let clear = s.clear[0];
    drop(s);
    usable(clear, &format!("{name} 再起動と終了の後"));
    Some(())
}
