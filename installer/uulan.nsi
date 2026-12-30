; FastRemote setup for Windows (NSIS 3). Built by tools/package-windows.ps1:
;
;   makensis /INPUTCHARSET UTF8 /DVERSION=0.3.0 /DEXE=C:\abs\FastRemote.exe /DVDD=C:\abs\vdd /DOUTFILE=C:\abs\FastRemote-setup.exe installer\uulan.nsi
;
; VDD: the Virtual Display Driver package (installer/vdd.env), into $INSTDIR\vdd; --install-service
; installs it (the virtual monitor for a PC without one, client/src/host/vdisplay.rs).
;
; ENGINE: a folder with FastPeer's fastp2p.dll and the libwinpthread-1.dll it needs, for remote
; connections; without it the installed FastRemote has none.
;
; Installs to %ProgramFiles%\FastRemote, or a folder chosen on the 安装位置 page (always one of its own,
; named FastRemote; on a local NTFS disk, as the service needs it at boot and the folder gets Program
; Files' permissions: the service runs the exe as SYSTEM, so users must not be able to replace it).
; The service code finds the exe through the uninstall entry's InstallLocation (setup_dir in
; client/src/host/service.rs). Running a newer setup over an installed copy is the update: it keeps
; the choices made last time (HKLM\Software\FastRemote) and the user's settings (%APPDATA%\FastRemote), and
; the folder unless another one is chosen: then FastRemote moves (service, autostart, shortcuts and
; firewall rules point to the new folder) and the old folder is removed. A copy of FastRemote.exe that
; a portable exe's --install-service put in %ProgramFiles%\FastRemote goes when the service moves to
; this one (remove_old_copy in service.rs); the portable exe itself stays, and opens the installed
; one from then on (open_installed in client/src/setup.rs).
;
; The exe does the parts that need to know FastRemote (client/src/setup.rs):
;   --setup-stop            stops the service and every running FastRemote.exe; exit code 2 when a
;                           user's app was among them (started again at the end)
;   --setup-protect DIR     makes DIR, with Program Files' permissions
;   --launch-unelevated     starts the app as the signed-in user, not as this elevated setup
;   --install-service / --uninstall-service --quiet
;
; /S installs without a word. The app's own update adds /UPDATE: then a failure is still shown.

Unicode true
ManifestDPIAware true
SetCompressor /SOLID lzma
; MB: the whole exe in view (8 by default).
SetCompressorDictSize 32
RequestExecutionLevel admin

!ifndef VERSION
  !define VERSION "0.0.0"
!endif
!ifndef EXE
  !define EXE "..\dist\FastRemote.exe"
!endif
!ifndef OUTFILE
  !define OUTFILE "..\dist\FastRemote-setup.exe"
!endif
!define ICON "uulan.ico"
!define REGKEY "Software\FastRemote"
!define UNKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\FastRemote"
!define RUNKEY "Software\Microsoft\Windows\CurrentVersion\Run"
!define FWRULE "FastRemote"

!include MUI2.nsh
!include LogicLib.nsh
!include Sections.nsh
!include x64.nsh
!include FileFunc.nsh

Name "FastRemote"
Caption "FastRemote ${VERSION} 安装"
UninstallCaption "卸载 FastRemote"
BrandingText "FastRemote ${VERSION}"
OutFile "${OUTFILE}"
InstallDir "$PROGRAMFILES64\FastRemote"
ShowInstDetails show
ShowUninstDetails show

VIProductVersion "${VERSION}.0"
VIFileVersion "${VERSION}.0"

Var Relaunch   ; 1: a user's FastRemote was running before the update
Var Relaunched ; 1: it was started again
Var OldDir     ; where FastRemote is installed, before this setup ("": not installed)
Var Tell       ; 1: say why it failed although silent (/UPDATE: the app's own update)
Var DirText    ; the 安装位置 page's text

; ---- pages ------------------------------------------------------------------------------

!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_ABORTWARNING

!define MUI_WELCOMEPAGE_TITLE "安装 FastRemote ${VERSION}"
!define MUI_WELCOMEPAGE_TEXT "FastRemote 是低延迟远程桌面，Windows 和 macOS 可以互相控制。$\r$\n$\r$\n\
已经装过时，这一步就是更新：设置和上次的选择都会保留。$\r$\n$\r$\n\
安装时会关闭正在运行的 FastRemote，正在进行的远程会话会断开；原来开着的 FastRemote 装好后会自动重新启动。"
!insertmacro MUI_PAGE_WELCOME
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE DirLeave
!define MUI_DIRECTORYPAGE_TEXT_TOP "$DirText"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_TEXT "运行 FastRemote"
!define MUI_FINISHPAGE_RUN_FUNCTION LaunchApp
!define MUI_PAGE_CUSTOMFUNCTION_SHOW FinishShow
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "SimpChinese"

VIAddVersionKey /LANG=${LANG_SIMPCHINESE} "ProductName" "FastRemote"
VIAddVersionKey /LANG=${LANG_SIMPCHINESE} "FileDescription" "FastRemote 安装程序"
VIAddVersionKey /LANG=${LANG_SIMPCHINESE} "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=${LANG_SIMPCHINESE} "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=${LANG_SIMPCHINESE} "LegalCopyright" "MIT License"

; ---- failing ------------------------------------------------------------------------------

; Nothing of the installed copy was replaced yet: it goes on as before.
!macro GiveUp text
  ${If} $Tell == 1
    MessageBox MB_ICONSTOP|MB_SETFOREGROUND "${text}"
  ${Else}
    MessageBox MB_ICONSTOP "${text}" /SD IDOK
  ${EndIf}
  Abort
!macroend

; ---- sections ---------------------------------------------------------------------------

Section "FastRemote（必需）" SecMain
  SectionIn RO
  ; Again for a silent install (/D=), which shows no 安装位置 page.
  Call NormalizeDir
  Call CheckDir
  ${If} $R9 != ""
    !insertmacro GiveUp "$R9"
  ${EndIf}

  File "/oname=$PLUGINSDIR\FastRemote-new.exe" "${EXE}"
  ; Program Files' permissions also elsewhere (D:\ lets every user change what's in new folders):
  ; SYSTEM and administrators full control, users read and run. Before anything is stopped.
  nsExec::ExecToLog '"$PLUGINSDIR\FastRemote-new.exe" --setup-protect "$INSTDIR"'
  Pop $0
  ${If} $0 != 0
    !insertmacro GiveUp "无法设置 $INSTDIR 的访问权限（$0），没有安装。$\r$\n换一个安装位置后重试。"
  ${EndIf}

  ; Stop everything that runs the old exe, using the new one (it knows --setup-stop).
  DetailPrint "正在关闭正在运行的 FastRemote…"
  nsExec::ExecToLog '"$PLUGINSDIR\FastRemote-new.exe" --setup-stop'
  Pop $0
  ${If} $0 == 2
    StrCpy $Relaunch 1
  ${EndIf}

  SetOutPath "$INSTDIR"
  SetOverwrite try
  StrCpy $1 0
  copy:
    ClearErrors
    File "/oname=FastRemote.exe" "${EXE}"
    ${If} ${Errors}
      IntOp $1 $1 + 1
      ${If} $1 < 10
        DetailPrint "FastRemote.exe 还被占用，1 秒后重试…"
        Sleep 1000
        Goto copy
      ${EndIf}
      ; The old exe is still there: as it was before.
      Call StartOld
      !insertmacro GiveUp "无法写入 $INSTDIR\FastRemote.exe（文件被占用），还是原来的版本。$\r$\n关掉所有 FastRemote 窗口后重新运行安装程序。"
    ${EndIf}
  SetOverwrite on
  File "/oname=FastRemote.ico" "${ICON}"
!ifdef ENGINE
  File "${ENGINE}\fastp2p.dll"
  File "${ENGINE}\libwinpthread-1.dll"
!else
  Delete "$INSTDIR\fastp2p.dll"
  Delete "$INSTDIR\libwinpthread-1.dll"
!endif
!ifdef VDD
  SetOutPath "$INSTDIR\vdd"
  SetOverwrite try
  StrCpy $1 0
  copy_vdd:
    ClearErrors
    File "${VDD}\MttVDD.inf"
    File "${VDD}\MttVDD.dll"
    File "${VDD}\MttVDD.cat"
    ${If} ${Errors}
      IntOp $1 $1 + 1
      ${If} $1 < 10
        DetailPrint "虚拟显示器驱动文件还被占用，1 秒后重试…"
        Sleep 1000
        Goto copy_vdd
      ${EndIf}
      DetailPrint "虚拟显示器驱动文件仍被占用，保留现有驱动继续安装"
    ${EndIf}
  SetOverwrite on
  SetOutPath "$INSTDIR"
!endif
  WriteUninstaller "$INSTDIR\uninstall.exe"
  ; With uninstall.exe there: where --install-service below and the service find the exe
  ; (setup_dir in service.rs).
  WriteRegStr HKLM "${UNKEY}" "InstallLocation" "$INSTDIR"
SectionEnd

Section "锁屏和 UAC 支持（系统服务）" SecService
SectionEnd

Section "开机启动（托盘）" SecAutostart
SectionEnd

Section "桌面快捷方式" SecDesktop
SectionEnd

; Runs after the copy, with the choices above.
Section "-setup"
  ; The app listens for viewers; a firewall prompt never shows for the service, and the user may
  ; miss it for the app. Private and domain networks, like the prompt's default.
  nsExec::Exec '"$SYSDIR\netsh.exe" advfirewall firewall delete rule name="${FWRULE}"'
  Pop $0
  nsExec::Exec '"$SYSDIR\netsh.exe" advfirewall firewall add rule name="${FWRULE}" dir=in action=allow program="$INSTDIR\FastRemote.exe" enable=yes profile=private,domain'
  Pop $0

  ${If} ${SectionIsSelected} ${SecService}
    DetailPrint "正在安装系统服务…"
    nsExec::ExecToLog '"$INSTDIR\FastRemote.exe" --install-service --quiet'
    Pop $0
    ${If} $0 != 0
      MessageBox MB_ICONEXCLAMATION "系统服务没有装好（$0），锁屏和 UAC 弹窗暂时不能远程操作。$\r$\n\
详情见 C:\ProgramData\FastRemote\service.log；也可以稍后在 FastRemote 的「本机」页重试。" /SD IDOK
      WriteRegDWORD HKLM "${REGKEY}" "Service" 0
    ${Else}
      WriteRegDWORD HKLM "${REGKEY}" "Service" 1
    ${EndIf}
  ${Else}
    nsExec::Exec '"$SYSDIR\sc.exe" query FastRemote'
    Pop $0
    ${If} $0 == 0
      DetailPrint "正在卸载系统服务…"
      nsExec::ExecToLog '"$INSTDIR\FastRemote.exe" --uninstall-service --quiet'
      Pop $0
    ${EndIf}
    WriteRegDWORD HKLM "${REGKEY}" "Service" 0
  ${EndIf}

  ${If} ${SectionIsSelected} ${SecAutostart}
    ; One entry: not also this user's from a copy run before it was installed.
    DeleteRegValue HKCU "${RUNKEY}" "FastRemote"
    WriteRegStr HKLM "${RUNKEY}" "FastRemote" '"$INSTDIR\FastRemote.exe" --background'
    WriteRegDWORD HKLM "${REGKEY}" "Autostart" 1
  ${Else}
    DeleteRegValue HKLM "${RUNKEY}" "FastRemote"
    WriteRegDWORD HKLM "${REGKEY}" "Autostart" 0
  ${EndIf}

  SetShellVarContext all
  CreateShortcut "$SMPROGRAMS\FastRemote.lnk" "$INSTDIR\FastRemote.exe" "" "$INSTDIR\FastRemote.ico"
  ${If} ${SectionIsSelected} ${SecDesktop}
    CreateShortcut "$DESKTOP\FastRemote.lnk" "$INSTDIR\FastRemote.exe" "" "$INSTDIR\FastRemote.ico"
    WriteRegDWORD HKLM "${REGKEY}" "Desktop" 1
  ${Else}
    Delete "$DESKTOP\FastRemote.lnk"
    WriteRegDWORD HKLM "${REGKEY}" "Desktop" 0
  ${EndIf}
  WriteRegStr HKLM "${REGKEY}" "Version" "${VERSION}"

  WriteRegStr HKLM "${UNKEY}" "DisplayName" "FastRemote"
  WriteRegStr HKLM "${UNKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKLM "${UNKEY}" "Publisher" "FastRemote"
  WriteRegStr HKLM "${UNKEY}" "URLInfoAbout" "https://github.com/leeechsh/FastRemote"
  WriteRegStr HKLM "${UNKEY}" "DisplayIcon" "$INSTDIR\FastRemote.ico"
  WriteRegStr HKLM "${UNKEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKLM "${UNKEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKLM "${UNKEY}" "NoModify" 1
  WriteRegDWORD HKLM "${UNKEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K /G=0" $0 $1 $2
  WriteRegDWORD HKLM "${UNKEY}" "EstimatedSize" $0

  ; Moved: everything points here now, the old folder goes.
  ${If} $OldDir != ""
  ${AndIf} $OldDir != $INSTDIR
    DetailPrint "正在删除原来位置的 FastRemote：$OldDir"
    Delete /REBOOTOK "$OldDir\FastRemote.exe"
    Delete /REBOOTOK "$OldDir\fastp2p.dll"
    Delete /REBOOTOK "$OldDir\libwinpthread-1.dll"
    Delete "$OldDir\FastRemote.ico"
    Delete "$OldDir\uninstall.exe"
    RMDir /r /REBOOTOK "$OldDir\vdd"
    RMDir /REBOOTOK "$OldDir"
  ${EndIf}

  ${If} $Relaunch == 1
    DetailPrint "正在重新启动 FastRemote…"
    nsExec::Exec '"$INSTDIR\FastRemote.exe" --launch-unelevated --background'
    Pop $0
    ${If} $0 == 0
      StrCpy $Relaunched 1
    ${EndIf}
  ${EndIf}
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecMain} "程序本体，装到 $INSTDIR。"
  !insertmacro MUI_DESCRIPTION_TEXT ${SecService} "装成系统服务后，锁屏、登录界面、UAC 管理员授权弹窗和管理员窗口也能远程看到、远程操作；隐私屏可盖住输入法候选框，并附带虚拟显示器驱动（支持无显示器连接和熄屏）。"
  !insertmacro MUI_DESCRIPTION_TEXT ${SecAutostart} "登录 Windows 后在托盘里启动 FastRemote。"
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} "在桌面上放一个 FastRemote 快捷方式。"
!insertmacro MUI_FUNCTION_DESCRIPTION_END

; ---- functions ----------------------------------------------------------------------------

; nsExec reads FastRemote.exe's output as the ANSI code page unless it is UTF-16LE: this asks
; FastRemote.exe for UTF-16LE (setup::log_line), so its Chinese lines in the details list read right.
!macro Utf16Log
  System::Call 'kernel32::SetEnvironmentVariable(t "UULAN_SETUP_LOG", t "utf16")'
!macroend

!macro Restore value section
  ClearErrors
  ReadRegDWORD $0 HKLM "${REGKEY}" "${value}"
  ${IfNot} ${Errors}
  ${AndIf} $0 == 0
    !insertmacro UnselectSection ${section}
  ${EndIf}
!macroend

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "FastRemote 只支持 64 位 Windows。" /SD IDOK
    Abort
  ${EndIf}
  SetRegView 64
  InitPluginsDir
  !insertmacro Utf16Log
  StrCpy $Relaunch 0
  StrCpy $Relaunched 0
  StrCpy $Tell 0
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/UPDATE" $1
  ${IfNot} ${Errors}
    StrCpy $Tell 1
  ${EndIf}
  ; An update offers the installed copy's folder (older setups always used the default one),
  ; unless /D= gave another (NSIS has put it in $INSTDIR already).
  StrCpy $OldDir ""
  ReadRegStr $0 HKLM "${UNKEY}" "InstallLocation"
  ${If} $0 != ""
  ${AndIf} ${FileExists} "$0\uninstall.exe"
    StrCpy $OldDir $0
    ${If} $INSTDIR == "$PROGRAMFILES64\FastRemote"
      StrCpy $INSTDIR $0
    ${EndIf}
  ${EndIf}
  ${If} $OldDir == ""
    StrCpy $DirText "FastRemote 会装到下面的文件夹。要换位置，点「浏览」选一个文件夹，FastRemote 会装在它里面的 FastRemote 文件夹里。"
  ${Else}
    StrCpy $DirText "FastRemote 现在装在下面的文件夹，直接点「下一步」就在原地更新。$\r$\n换一个位置的话，FastRemote 会搬过去（系统服务、开机启动和快捷方式都跟着改），原来的文件夹会删掉；设置和上次的选择都保留。"
  ${EndIf}
  ; An update keeps what was chosen last time.
  !insertmacro Restore "Service" ${SecService}
  !insertmacro Restore "Autostart" ${SecAutostart}
  !insertmacro Restore "Desktop" ${SecDesktop}
FunctionEnd

; After --setup-stop, when the new version can't go in: the service and the app of the installed one.
Function StartOld
  ${If} $OldDir != ""
    nsExec::Exec 'sc.exe start FastRemote' ; (not there without the service)
    Pop $0
    ${If} $Relaunch == 1
      nsExec::Exec '"$OldDir\FastRemote.exe" --launch-unelevated --background'
      Pop $0
    ${EndIf}
  ${EndIf}
FunctionEnd

Function DirLeave
  Call NormalizeDir
  Call CheckDir
  ${If} $R9 != ""
    MessageBox MB_ICONEXCLAMATION "$R9"
    Abort
  ${EndIf}
FunctionEnd

; A folder of its own (the uninstaller removes it): D:\Apps becomes D:\Apps\FastRemote.
Function NormalizeDir
  StrCpy $0 $INSTDIR 1 -1
  ${If} $0 == "\"
    StrCpy $INSTDIR $INSTDIR -1
  ${EndIf}
  ${GetFileName} $INSTDIR $0
  ${If} $0 != "FastRemote"
    StrCpy $INSTDIR "$INSTDIR\FastRemote"
  ${EndIf}
FunctionEnd

; $R9: why FastRemote can't go to $INSTDIR, or "".
Function CheckDir
  StrCpy $R9 ""
  StrCpy $0 $INSTDIR 2
  StrCpy $1 $INSTDIR 1 1
  ${If} $0 == "\\"
  ${OrIf} $1 != ":"
    StrCpy $R9 "要装在这台电脑的硬盘上，比如 D:\FastRemote：系统服务开机时就要用到 FastRemote，那时网络位置还连不上。"
    Return
  ${EndIf}
  StrCpy $1 $INSTDIR 3
  System::Call 'kernel32::GetDriveType(t r1) i .r2'
  ${If} $2 != 3 ; DRIVE_FIXED
    StrCpy $R9 "要装在这台电脑的硬盘上：$1 是网络位置、U 盘、光盘或不存在的磁盘，系统服务开机时可能用不到它。"
    Return
  ${EndIf}
  System::Call 'kernel32::GetVolumeInformation(t r1, t .r3, i ${NSIS_MAX_STRLEN}, *i .r4, *i .r5, *i .r6, t .r7, i ${NSIS_MAX_STRLEN}) i .r8'
  ${If} $8 == 0
    StrCpy $R9 "读不到磁盘 $1 的信息，换一个位置。"
    Return
  ${EndIf}
  ${If} $7 != "NTFS"
  ${AndIf} $7 != "ReFS"
    StrCpy $R9 "要装在 NTFS 格式的磁盘上（FastRemote 要给安装文件夹设访问权限），$1 是 $7 格式。"
    Return
  ${EndIf}
  ; Folders whose permissions must stay as they are.
  SetShellVarContext current
  ${If} $INSTDIR == "$APPDATA\FastRemote"
    StrCpy $R9 "这是 FastRemote 存设置的文件夹，换一个位置。"
  ${EndIf}
  SetShellVarContext all
  ${If} $INSTDIR == "$APPDATA\FastRemote"
    StrCpy $R9 "这是 FastRemote 系统服务存数据的文件夹，换一个位置。"
  ${EndIf}
  SetShellVarContext current
FunctionEnd

; Already running again after the update: nothing to offer.
Function FinishShow
  ${If} $Relaunched == 1
    SendMessage $mui.FinishPage.Run ${BM_SETCHECK} ${BST_UNCHECKED} 0
    ShowWindow $mui.FinishPage.Run ${SW_HIDE}
  ${EndIf}
FunctionEnd

Function LaunchApp
  nsExec::Exec '"$INSTDIR\FastRemote.exe" --launch-unelevated'
  Pop $0
FunctionEnd

; ---- uninstaller --------------------------------------------------------------------------

Function un.onInit
  SetRegView 64
  !insertmacro Utf16Log
FunctionEnd

Section "Uninstall"
  nsExec::Exec '"$SYSDIR\sc.exe" query FastRemote'
  Pop $0
  ${If} $0 == 0
    DetailPrint "正在卸载系统服务…"
    nsExec::ExecToLog '"$INSTDIR\FastRemote.exe" --uninstall-service --quiet'
    Pop $0
  ${EndIf}
  DetailPrint "正在关闭正在运行的 FastRemote…"
  nsExec::ExecToLog '"$INSTDIR\FastRemote.exe" --setup-stop'
  Pop $0
  nsExec::Exec '"$SYSDIR\netsh.exe" advfirewall firewall delete rule name="${FWRULE}"'
  Pop $0

  Delete /REBOOTOK "$INSTDIR\FastRemote.exe"
  Delete /REBOOTOK "$INSTDIR\fastp2p.dll"
  Delete /REBOOTOK "$INSTDIR\libwinpthread-1.dll"
  Delete "$INSTDIR\FastRemote.ico"
  RMDir /r "$INSTDIR\vdd"
  Delete "$INSTDIR\uninstall.exe"
  RMDir /REBOOTOK "$INSTDIR"

  SetShellVarContext all
  Delete "$SMPROGRAMS\FastRemote.lnk"
  Delete "$DESKTOP\FastRemote.lnk"
  ; %ProgramData%\FastRemote: the service's logs and its copy of the host settings (with the
  ; password). The user's own settings in %APPDATA%\FastRemote stay.
  ${If} $APPDATA != ""
    RMDir /r "$APPDATA\FastRemote"
  ${EndIf}

  DeleteRegValue HKLM "${RUNKEY}" "FastRemote"
  ; A copy run before it was installed may have turned 开机启动 on for this user only.
  DeleteRegValue HKCU "${RUNKEY}" "FastRemote"
  DeleteRegKey HKLM "${UNKEY}"
  DeleteRegKey HKLM "${REGKEY}"
SectionEnd
