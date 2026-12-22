//! One uulan app per Windows sign-in.
//!
//! With 「关闭窗口时留在托盘」 the app keeps running after its window closes, so starting it again
//! (Start menu, desktop shortcut, `uulan <host>`) must not open a second app: that one would put
//! a second icon in the tray, and its host could not get the port. Instead the new process hands
//! its command line to the running app, which shows its window (or connects), and exits.
//!
//! The first app holds the mutex `Local\uulan-app` (one per Windows session) and a message-only
//! window of class `uulan-app-instance`; later ones find that window and send it their arguments
//! in a WM_COPYDATA (NUL-separated UTF-8).

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::SeqCst};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    FindWindowExW, GetMessageW, GetWindowThreadProcessId, PostMessageW, PostQuitMessage, RegisterClassW, SendMessageTimeoutW,
    HWND_MESSAGE, MSG, MSGFLT_ALLOW, SMTO_ABORTIFHUNG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COPYDATA, WM_DESTROY,
    WNDCLASSW,
};

const CLASS: PCWSTR = w!("FastRemote-app-instance");
/// COPYDATASTRUCT.dwData of a forwarded command line ("ULN1").
const ARGS_TAG: usize = 0x554C_4E31;

type Handler = Box<dyn Fn(Vec<String>) + Send>;

/// The running app's handler, or the command lines that arrived before it was set.
enum Sink {
    Waiting(Vec<Vec<String>>),
    Ready(Handler),
}

static SINK: Mutex<Sink> = Mutex::new(Sink::Waiting(Vec::new()));
static MUTEX: AtomicIsize = AtomicIsize::new(0);
static LISTENER_HWND: AtomicIsize = AtomicIsize::new(0);
static RELEASED: AtomicBool = AtomicBool::new(false);

/// True: this is the app (it now takes later launches' command lines: see `on_launch`).
/// False: an app already runs in this session and has been handed `args`; exit.
pub fn claim(args: &[String]) -> bool {
    unsafe {
        match CreateMutexW(None, false, w!("Local\\FastRemote-app")) {
            Ok(mutex) => {
                if GetLastError() != ERROR_ALREADY_EXISTS {
                    RELEASED.store(false, SeqCst);
                    MUTEX.store(mutex.0 as isize, SeqCst);
                    listen();
                    return true;
                }
                let _ = CloseHandle(mutex);
            }
            // An elevated instance holds Local\uulan-app: forward our args to it via WM_COPYDATA.
            Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => {}
            Err(_) => return true, // can't tell: run
        }
    }
    !forward(args)
}

/// Releases the single-instance claim before restarting this app (for example after installing
/// the system service) so the newly spawned process does not forward to us and exit.
pub fn release() {
    RELEASED.store(true, SeqCst);
    let h = MUTEX.swap(0, SeqCst);
    if h != 0 {
        unsafe {
            let _ = CloseHandle(HANDLE(h as *mut _));
        }
    }
    let hwnd = LISTENER_HWND.swap(0, SeqCst);
    if hwnd != 0 {
        unsafe {
            let _ = PostMessageW(HWND(hwnd as *mut _), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

/// `handler` gets each later launch's command line (on the listener thread, so it should only
/// pass it on), including those that came while the app was starting.
pub fn on_launch(handler: impl Fn(Vec<String>) + Send + 'static) {
    let mut sink = SINK.lock().unwrap();
    if let Sink::Waiting(queued) = std::mem::replace(&mut *sink, Sink::Waiting(Vec::new())) {
        for args in queued {
            handler(args);
        }
    }
    *sink = Sink::Ready(Box::new(handler));
}

/// Sends `args` to the running app. False if it could not be reached (it is still starting, or
/// hangs): this process then runs as an app of its own, as before.
fn forward(args: &[String]) -> bool {
    let data = args.join("\0").into_bytes();
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(hwnd) = unsafe { FindWindowExW(HWND_MESSAGE, None, CLASS, PCWSTR::null()) } {
            unsafe {
                // The user just started us, so we may give the foreground to the app.
                let mut pid = 0u32;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid != 0 {
                    let _ = AllowSetForegroundWindow(pid);
                }
                let cds = COPYDATASTRUCT { dwData: ARGS_TAG, cbData: data.len() as u32, lpData: data.as_ptr() as *mut _ };
                let mut result = 0usize;
                let sent = SendMessageTimeoutW(
                    hwnd,
                    WM_COPYDATA,
                    WPARAM(0),
                    LPARAM(&cds as *const _ as isize),
                    SMTO_ABORTIFHUNG,
                    5_000,
                    Some(&mut result),
                );
                if sent.0 != 0 && result == 1 {
                    return true;
                }
            }
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The message-only window later launches talk to, on a thread of its own.
fn listen() {
    let _ = std::thread::Builder::new().name("app-instance".into()).spawn(|| unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst.into(), lpszClassName: CLASS, ..Default::default() };
        RegisterClassW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            None,
            hinst,
            None,
        ) else {
            return;
        };
        // An app started as administrator still takes the command line of one that isn't.
        let _ = ChangeWindowMessageFilterEx(hwnd, WM_COPYDATA, MSGFLT_ALLOW, None);
        LISTENER_HWND.store(hwnd.0 as isize, SeqCst);
        if RELEASED.load(SeqCst) {
            LISTENER_HWND.store(0, SeqCst);
            let _ = DestroyWindow(hwnd);
            return;
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    });
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_CLOSE {
        let _ = DestroyWindow(hwnd);
        return LRESULT(0);
    }
    if msg == WM_DESTROY {
        PostQuitMessage(0);
        return LRESULT(0);
    }
    if msg == WM_COPYDATA {
        if RELEASED.load(SeqCst) {
            return LRESULT(0);
        }
        let cds = &*(lp.0 as *const COPYDATASTRUCT);
        if cds.dwData != ARGS_TAG {
            return LRESULT(0);
        }
        let bytes = if cds.cbData == 0 || cds.lpData.is_null() {
            &[][..]
        } else {
            std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize)
        };
        let text = String::from_utf8_lossy(bytes);
        let args: Vec<String> = if text.is_empty() { Vec::new() } else { text.split('\0').map(str::to_string).collect() };
        match &mut *SINK.lock().unwrap() {
            Sink::Ready(handler) => handler(args),
            Sink::Waiting(queued) => queued.push(args),
        }
        return LRESULT(1);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}
