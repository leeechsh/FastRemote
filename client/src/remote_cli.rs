//! Remote connections from a terminal: `--remote …`, and the questions of `--host --remote`.

use std::io::Write;
use std::time::Duration;
use uulan_core::remote::{self, PairStep};

pub fn run(args: &[String]) -> Result<(), String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["login", file] | ["login", file, _] => {
            let name = args.get(2).map(|n| remote::check_node(n).map(str::to_string)).transpose()?;
            remote::import_login(file.as_ref())?;
            if let Some(name) = name {
                remote::update_book(|b| b.node = name)?;
            }
            remote::engine()?.online(Duration::from_secs(20))?;
            println!("已登录，本机的设备名是 {}", remote::own_node());
        }
        ["signin", ref more @ ..] => {
            let by_code = more.contains(&"--code");
            let no_browser = by_code || more.contains(&"--no-browser");
            let provider = match more.iter().find(|a| !a.starts_with("--")) {
                Some(&"choose") => "",
                Some(p) => p,
                None => uulan_core::account::DEFAULT_PROVIDER,
            };
            let open = |address: &str| {
                eprintln!("{}", if by_code { "在任何一台有浏览器的设备上打开这个网址登录：" } else { "在浏览器中登录：" });
                eprintln!("{address}");
                if !no_browser && uulan_core::account::open_browser(address).is_err() {
                    eprintln!("没能打开浏览器，请自己打开上面的网址");
                }
                Ok(())
            };
            let paste = || {
                eprint!("粘贴网页上的代码，按回车：");
                let mut line = String::new();
                match std::io::stdin().read_line(&mut line) {
                    Ok(n) if n > 0 => Ok(line),
                    _ => Err("没有读到代码，登录已取消".to_string()),
                }
            };
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let host = host_signer();
            let a = remote::sign_in(provider, &open, by_code.then_some(&paste as &dyn Fn() -> Result<String, String>), &cancel, host.as_deref())?;
            println!("已登录 {}，本机的设备名是 {}", a.who(), remote::book().node);
            remote::engine()?.online(Duration::from_secs(20))?;
            println!("已登录网关");
        }
        ["signout"] => {
            let host = host_signer();
            remote::sign_out(host.as_deref())?;
            println!("已退出登录");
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
        ["check"] => {
            uulan_core::engine::available()?;
            println!("远程连接组件已加载");
        }
        ["list"] => {
            let b = remote::book();
            println!("本机：{}{}，网关：{}", remote::SCHEME, b.node, remote::gateway().as_deref().unwrap_or("没有登录"));
            if let Some(a) = remote::account_info() {
                println!("账号：{}", a.who());
            }
            for p in &b.hosts {
                println!("可以控制 {}{}", remote::SCHEME, p.node);
            }
            for p in &b.viewers {
                println!("可以控制本机的设备 {}（{}）", p.name, p.node);
            }
        }
        _ => return Err("--remote signin [microsoft|choose] [--code|--no-browser] | signout | login CLIENT_JSON [NAME] | pair NODE | list | check".into()),
    }
    Ok(())
}

/// The system host's key, where that host runs (the Windows service): it is the one signed in.
fn host_signer() -> Option<Box<dyn uulan_core::account::Signer + Send>> {
    #[cfg(windows)]
    if crate::host::service::running() {
        return uulan_core::config::data_dir().map(|d| Box::new(crate::host::service::HostSigner(d)) as _);
    }
    None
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
