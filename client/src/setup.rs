//! Helpers for the Windows setup program (installer/uulan.nsi), which runs elevated:
//!
//!   uulan.exe --setup-stop                 stops the service and every other uulan.exe (all
//!                                          sessions) so the files can be replaced. Exit code 2
//!                                          when one of them was the app of a signed-in user:
//!                                          the setup program starts it again afterwards.
//!   uulan.exe --setup-protect DIR          makes DIR and gives it Program Files' permissions
//!   uulan.exe --launch-unelevated [ARGS]   starts this exe as the signed-in user, not elevated
//!                                          (the way Explorer would), with ARGS.

use anyhow::{bail, Context, Result};
use std::time::Duration;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    DuplicateTokenEx, GetTokenInformation, IsWellKnownSid, SecurityImpersonation, TokenPrimary, TokenUser,
    WinLocalSystemSid, TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
    TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    CreateProcessWithTokenW, GetCurrentProcessId, OpenProcess, OpenProcessToken, TerminateProcess,
    WaitForSingleObject, CREATE_PROCESS_LOGON_FLAGS, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, STARTUPINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};

/// One line of output for the setup program's details list (nsExec::ExecToLog in
/// installer/uulan.nsi). nsExec decodes a child's output as the ANSI code page unless it starts as
/// UTF-16LE, so UTF-8 Chinese came out garbled. The setup program sets UULAN_SETUP_LOG: then the
/// line goes out as UTF-16LE, after a BOM on the first one. Otherwise (a console, SSH) as usual.
pub fn log_line(err: bool, text: &str) {
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};
    static BOM_SENT: AtomicBool = AtomicBool::new(false);
    if std::env::var_os("UULAN_SETUP_LOG").is_some() {
        let mut buf = Vec::new();
        if !BOM_SENT.swap(true, Ordering::Relaxed) {
            buf.extend([0xFF, 0xFE]);
        }
        for u in text.encode_utf16().chain("\r\n".encode_utf16()) {
            buf.extend(u.to_le_bytes());
        }
        // A console refuses bytes that are not UTF-8: fall back to the usual output.
        let sent = if err {
            std::io::stderr().lock().write_all(&buf).is_ok()
        } else {
            let mut out = std::io::stdout().lock();
            out.write_all(&buf).and_then(|()| out.flush()).is_ok()
        };
        if sent {
            return;
        }
    }
    if err {
        eprintln!("{text}");
    } else {
        println!("{text}");
    }
}

/// A portable uulan.exe (an older one: releases have only the setup since 0.5.0) opened while
/// the setup program has installed uulan: opens the installed copy instead, so old copies and
/// their shortcuts don't run an old version next to it. True when it did.
pub fn open_installed(args: &[String]) -> bool {
    if cfg!(debug_assertions) {
        return false;
    }
    let Some(dir) = super::host::service::setup_dir() else { return false };
    let installed = dir.join("FastRemote.exe");
    let Ok(me) = std::env::current_exe() else { return false };
    if !installed.exists() || me.canonicalize().ok() == installed.canonicalize().ok() {
        return false;
    }
    std::process::Command::new(&installed).args(args).spawn().is_ok()
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The other uulan.exe processes (any folder, any session).
fn others() -> Vec<u32> {
    let me = unsafe { GetCurrentProcessId() };
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            let name = String::from_utf16_lossy(&e.szExeFile[..n]);
            if name.eq_ignore_ascii_case("FastRemote.exe") && e.th32ProcessID != me {
                out.push(e.th32ProcessID);
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// Runs as SYSTEM (the service or its system host), not as somebody's app.
fn is_system(p: HANDLE) -> bool {
    unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(p, TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let mut buf = [0u8; 256];
        let mut len = 0u32;
        let ok = GetTokenInformation(tok, TokenUser, Some(buf.as_mut_ptr() as *mut _), buf.len() as u32, &mut len).is_ok();
        let _ = CloseHandle(tok);
        ok && IsWellKnownSid((*(buf.as_ptr() as *const TOKEN_USER)).User.Sid, WinLocalSystemSid).as_bool()
    }
}

/// --setup-stop. True when an app instance was running (and was ended).
pub fn stop_all() -> bool {
    super::host::service::stop();
    let mut app = false;
    // A second pass for a system host the service is still taking down.
    for _ in 0..2 {
        for pid in others() {
            unsafe {
                let Ok(p) = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
                else {
                    continue;
                };
                app |= !is_system(p);
                let _ = TerminateProcess(p, 0);
                WaitForSingleObject(p, 5000);
                let _ = CloseHandle(p);
            }
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    // What a killed host left: the virtual monitor (its driver locks MttVDD.dll, which the installer
    // overwrites), the real ones dark, the pointer hidden.
    super::host::vdisplay::cleanup();
    super::host::display_off::recover();
    super::host::privacy::show_pointer();
    app
}

/// Everything for SYSTEM and administrators, inherited by what is in the folder; not from above it.
const ADMINS: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// Makes `dir` and lets only SYSTEM and administrators into it; with `users_read`, everybody may
/// read and run what is there, as in Program Files. Not through icacls: there are Windows builds
/// (26300.10253) where that exits with -1 whatever it is asked, and no update went in.
pub fn protect(dir: &std::path::Path, users_read: bool) -> Result<()> {
    use windows::Win32::Foundation::{LocalFree, BOOL, HLOCAL};
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows::Win32::Security::{
        GetSecurityDescriptorDacl, ACL, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR,
    };
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let sddl = wide(&format!("{ADMINS}{}", if users_read { "(A;OICI;0x1200a9;;;BU)" } else { "" }));
    let name = wide(&dir.display().to_string());
    unsafe {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), SDDL_REVISION_1, &mut sd, None)?;
        let (mut there, mut default) = (BOOL(0), BOOL(0));
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let r = GetSecurityDescriptorDacl(sd, &mut there, &mut dacl, &mut default).and_then(|()| {
            // Also passes it on to what is in the folder already.
            SetNamedSecurityInfoW(
                PCWSTR(name.as_ptr()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(dacl),
                None,
            )
            .ok()
        });
        let _ = LocalFree(HLOCAL(sd.0));
        r.with_context(|| format!("setting the permissions of {}", dir.display()))
    }
}

fn quote(a: &str) -> String {
    if a.is_empty() || a.contains([' ', '\t', '"']) {
        format!("\"{}\"", a.replace('"', "\\\""))
    } else {
        a.to_string()
    }
}

/// --launch-unelevated: this exe with `args`, as the user whose desktop shell runs (an elevated
/// process would start it elevated too). Fails when nobody is signed in at this session.
pub fn launch_unelevated(args: &[String]) -> Result<()> {
    let exe = std::env::current_exe()?;
    let mut cmd = quote(&exe.display().to_string());
    for a in args {
        cmd.push(' ');
        cmd.push_str(&quote(a));
    }
    unsafe {
        let shell = GetShellWindow();
        if shell.0.is_null() {
            bail!("no desktop shell in this session");
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(shell, Some(&mut pid));
        let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).context("opening the shell process")?;
        let mut tok = HANDLE::default();
        let r = OpenProcessToken(proc, TOKEN_DUPLICATE, &mut tok);
        let _ = CloseHandle(proc);
        r.context("the shell's token")?;
        let mut primary = HANDLE::default();
        let r = DuplicateTokenEx(
            tok,
            TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT | TOKEN_ADJUST_SESSIONID,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut primary,
        );
        let _ = CloseHandle(tok);
        r.context("duplicating the shell's token")?;
        let app = wide(&exe.display().to_string());
        let mut cmdw = wide(&cmd);
        let dir = exe.parent().map(|d| wide(&d.display().to_string()));
        let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, ..Default::default() };
        let mut pi = PROCESS_INFORMATION::default();
        let r = CreateProcessWithTokenW(
            primary,
            CREATE_PROCESS_LOGON_FLAGS(0),
            PCWSTR(app.as_ptr()),
            PWSTR(cmdw.as_mut_ptr()),
            PROCESS_CREATION_FLAGS(0),
            None, // the environment of the token's user
            dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
            &si,
            &mut pi,
        );
        let _ = CloseHandle(primary);
        r.context("starting FastRemote as the signed-in user")?;
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The folder's permissions as Windows writes them down.
    fn sddl(path: &std::path::Path) -> String {
        use windows::Win32::Foundation::{LocalFree, HLOCAL};
        use windows::Win32::Security::Authorization::{
            ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
        };
        use windows::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
        let name = wide(&path.display().to_string());
        unsafe {
            let mut sd = PSECURITY_DESCRIPTOR::default();
            GetNamedSecurityInfoW(PCWSTR(name.as_ptr()), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, None, None, None, None, &mut sd)
                .ok()
                .unwrap();
            let mut text = PWSTR::null();
            ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut text, None)
                .unwrap();
            let s = text.to_string().unwrap();
            let _ = LocalFree(HLOCAL(text.0.cast()));
            let _ = LocalFree(HLOCAL(sd.0));
            s
        }
    }

    #[test]
    fn a_folder_only_administrators_may_change() {
        let dir = std::env::temp_dir().join(format!("FastRemote-protect-{}", std::process::id())).join("有 空格");
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("old.txt");
        std::fs::write(&old, "x").unwrap();

        protect(&dir, true).unwrap();
        let d = sddl(&dir);
        assert!(d.starts_with("D:P"), "{d}");
        for ace in ["(A;OICI;FA;;;SY)", "(A;OICI;FA;;;BA)", "(A;OICI;0x1200a9;;;BU)"] {
            assert!(d.contains(ace), "{d}");
        }
        assert_eq!(d.matches("(A;").count(), 3, "{d}");
        // What was there before follows.
        let f = sddl(&old);
        assert!(f.contains("(A;ID;0x1200a9;;;BU)") && f.matches("(A;").count() == 3, "{f}");

        // Its owner can still change the permissions, also when no administrator.
        protect(&dir, false).unwrap();
        let d = sddl(&dir);
        assert!(!d.contains(";BU)") && d.matches("(A;").count() == 2, "{d}");

        // Not one to be made.
        assert!(protect(std::path::Path::new("Q:\\none\\FastRemote"), true).is_err());
        // (Only administrators may delete it now: elsewhere it stays in the temporary folder, empty of sense.)
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }
}
