# Builds the Windows exe and wraps it in the setup program (installer/uulan.nsi):
#   dist\FastRemote.exe          the portable exe
#   dist\FastRemote-setup.exe    the installer: installs to Program Files (or a chosen folder), can install the system
#                           service (with the virtual monitor driver, installer\vdd.env),
#                           updates an installed copy
#
# Needs Rust (MSVC toolchain), the Windows SDK (GPUI compiles its shaders with its fxc.exe; it
# comes with the Visual Studio C++ build tools) and NSIS 3 (https://nsis.sourceforge.io).
# $env:FASTREMOTE_ENGINE_DIR: a folder with FastPeer's fastp2p.dll and libwinpthread-1.dll, for
# remote connections. Without it the installed app has none, and shows nothing of them.
#   -SkipBuild   package the last build in target\release as it is
param([switch]$SkipBuild)
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $PSScriptRoot)

$m = Select-String -Path client\Cargo.toml -Pattern '^version = "(.+)"' | Select-Object -First 1
$version = $m.Matches[0].Groups[1].Value
if ($version -notmatch '^\d+\.\d+\.\d+$') { throw "unexpected version '$version' in client\Cargo.toml" }

if (-not $SkipBuild) {
  cargo build --release -p uulan
  if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
}
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target\release\uulan.exe dist\FastRemote.exe

# The virtual monitor driver, pinned in installer\vdd.env.
$pin = @{}
Get-Content installer\vdd.env | Where-Object { $_ -match '^(\w+)=(.+)$' } | ForEach-Object { $pin[$Matches[1]] = $Matches[2] }
$zip = "$PWD\dist\vdd.zip"
$want = $pin.VDD_SHA256.ToUpper()
if (-not (Test-Path $zip) -or (Get-FileHash $zip -Algorithm SHA256).Hash -ne $want) {
  Invoke-WebRequest -Uri $pin.VDD_URL -OutFile $zip -UseBasicParsing
}
if ((Get-FileHash $zip -Algorithm SHA256).Hash -ne $want) { throw 'Virtual Display Driver download: SHA-256 mismatch' }
$vdd = "$PWD\dist\vdd"
if (Test-Path $vdd) { Remove-Item -Recurse -Force $vdd }
Expand-Archive $zip -DestinationPath $vdd

$makensis = (Get-Command makensis -ErrorAction SilentlyContinue).Source
if (-not $makensis) {
  $makensis = Join-Path ${env:ProgramFiles(x86)} 'NSIS\makensis.exe'
  if (-not (Test-Path $makensis)) { throw 'makensis not found: install NSIS 3 (https://nsis.sourceforge.io)' }
}
$engine = @()
if ($env:FASTREMOTE_ENGINE_DIR) {
  foreach ($f in 'fastp2p.dll', 'libwinpthread-1.dll') {
    if (-not (Test-Path (Join-Path $env:FASTREMOTE_ENGINE_DIR $f))) { throw "no $f in $env:FASTREMOTE_ENGINE_DIR" }
  }
  $engine = @("/DENGINE=$((Resolve-Path $env:FASTREMOTE_ENGINE_DIR).Path)")
}
& $makensis /V2 /WX /INPUTCHARSET UTF8 @engine "/DVERSION=$version" "/DEXE=$PWD\dist\FastRemote.exe" "/DVDD=$vdd" "/DOUTFILE=$PWD\dist\FastRemote-setup.exe" installer\uulan.nsi
if ($LASTEXITCODE -ne 0) { throw 'makensis failed' }
"dist\FastRemote.exe, dist\FastRemote-setup.exe $version"
