//! Remote connections from a terminal: `--remote …`, and the questions of `--host --remote`.

use std::io::Write;
use std::time::Duration;
use uulan_core::remote::{self, PairStep};

pub fn run(args: &[String]) -> Result<(), String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["login", file] | ["login", file, _] => {
            if let Some(name) = args.get(2) {
                let name = remote::check_node(name)?.to_string();
                remote::update_book(|b| b.node = name)?;
            }
            remote::import_login(file.as_ref())?;
            remote::engine()?.online(Duration::from_secs(20))?;
            println!("已登录，本机的设备名是 {}", remote::own_node());
        }
        ["pair", node] => {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                for line in std::io::stdin().lines().map_while(Result::ok) {
                    let _ = tx.send(line);
                }
                // The end of the input is no answer.
                std::thread::park();
            });
            let step = |s| match s {
                PairStep::Calling => println!("正在联系「{node}」…"),
                PairStep::TypeCode(wrong) => {
                    print!("{}输入「{node}」屏幕上显示的 6 位配对码：", if wrong > 0 { "配对码不对。" } else { "" });
                    let _ = std::io::stdout().flush();
                }
                PairStep::Waiting => println!("配对码一致。请在那台电脑上点「允许」。"),
            };
            remote::pair(node, step, rx)?;
            println!("已配对，地址是 {}{node}", remote::SCHEME);
        }
        ["list"] => {
            let b = remote::book();
            println!("本机：{}{}，网关：{}", remote::SCHEME, b.node, remote::gateway().as_deref().unwrap_or("没有登录"));
            for p in &b.hosts {
                println!("可以控制 {}{}", remote::SCHEME, p.node);
            }
            for p in &b.viewers {
                println!("可以控制本机的设备 {}（{}）", p.name, p.node);
            }
        }
        _ => return Err("--remote login CLIENT_JSON [NAME] | pair NODE | list".into()),
    }
    Ok(())
}

/// Asks at the terminal about each device that wants to be paired.
#[cfg(any(windows, target_os = "macos"))]
pub fn host() {
    std::thread::spawn(|| {
        eprintln!("remote: this computer is {}{}", remote::SCHEME, remote::own_node());
        let mut asked = 0;
        loop {
            std::thread::sleep(Duration::from_millis(300));
            let Some(r) = remote::pair_request().filter(|r| r.id != asked) else { continue };
            asked = r.id;
            eprint!(
                "「{}」（{}）想配对，以便控制这台电脑。配对码 {}\n先在那台设备上输入配对码，那边说一致后，这里输入 y 允许：",
                r.name, r.node, r.code
            );
            let mut answer = String::new();
            let _ = std::io::stdin().read_line(&mut answer);
            remote::answer_pairing(r.id, answer.trim().eq_ignore_ascii_case("y"));
        }
    });
}
