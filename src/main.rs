//! 透明な最前面ウィンドウの動作を、本物のWindowsで確かめる。
//! 引数なしか `base` で基本の検査役、`switch` で窓を切り替えた時の検査役、
//! `press` `panel` `ties` `restart` `fight` に重ね方の名前を付けると方式を比べる検査役、
//! `load` に使い方の名前を付けると負荷を測る検査役、`overlay` で検査される側として動く。
#[cfg(not(windows))]
compile_error!("Windows専用です");

mod bar;
mod compare;
mod driver;
mod load;
#[allow(dead_code)] // 使わない関数もlintとテストの対象にする
mod os;
mod overlay;
mod shots;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "overlay") {
        let bar = args.iter().position(|a| a == "bar").and_then(|i| {
            let x = args.get(i + 1)?.parse().ok()?;
            let keep = overlay::Keep::named(args.get(i + 2)?)?;
            Some((x, keep))
        });
        let beat = args.iter().position(|a| a == "frames").and_then(|i| args.get(i + 1)?.parse().ok());
        // 最後の言葉が、押された時にすること
        overlay::run(args.iter().any(|a| a == "bad"), bar, beat, args.last().map_or("", String::as_str));
    } else {
        std::process::exit(driver::run(args.first().map_or("base", String::as_str), args.get(1..).unwrap_or(&[])));
    }
}
