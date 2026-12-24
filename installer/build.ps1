# Rebuilds dist\razer-tray-setup.exe from this folder.
#
#   1. cargo build --release                (the tray app)
#   2. csc /target:winexe helper.cs         (the windowless install helper)
#   3. makensis setup.nsi                   (the wizard, bundles Equalizer APO)
#
# Run:  powershell -ExecutionPolicy Bypass -File installer\build.ps1
$ErrorActionPreference = "Stop"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$repo = Split-Path -Parent $here

# Rust toolchain: cargo shim + the GNU linker bin the toolchain needs.
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:USERPROFILE\.rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained;" + $env:PATH

New-Item -ItemType Directory -Force -Path "$here\assets" | Out-Null
New-Item -ItemType Directory -Force -Path "$repo\dist" | Out-Null

# 1. Tray app.
Push-Location $repo
cargo build --release
if ($LASTEXITCODE -ne 0) { Pop-Location; throw "cargo build failed" }
Pop-Location

# 2. Helper (AnyCPU -> runs 64-bit on x64, so its HKLM writes hit the real
#    SOFTWARE view, not WOW6432Node).
$csc = "$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
if (-not (Test-Path $csc)) { throw "csc.exe not found at $csc" }
& $csc /nologo /target:winexe /out:"$here\assets\helper.exe" "$here\helper.cs"
if ($LASTEXITCODE -ne 0) { throw "helper compile failed" }

# 3. Equalizer APO installer must be staged in assets (copied once from
#    Downloads; kept there so rebuilds work offline).
$apo = "$here\assets\EqualizerAPO-x64-1.4.2.exe"
if (-not (Test-Path $apo)) {
    $src = Join-Path $env:USERPROFILE "Downloads\EqualizerAPO-x64-1.4.2.exe"
    if (Test-Path $src) {
        Copy-Item $src $apo
        Write-Host "Staged Equalizer APO installer from Downloads."
    } else {
        throw "Equalizer APO installer not found. Put EqualizerAPO-x64-1.4.2.exe in $here\assets"
    }
}

# 4. The wizard. File/OutFile paths in setup.nsi are relative to this folder.
$makensis = $null
foreach ($p in @(
        "$env:TEMP\nsis\tools\makensis.exe",
        "${env:ProgramFiles(x86)}\NSIS\makensis.exe",
        "$env:ProgramFiles\NSIS\makensis.exe"
    )) {
    if (Test-Path $p) { $makensis = $p; break }
}
if (-not $makensis) { throw "makensis.exe not found (expected in $env:TEMP\nsis\tools or an NSIS install)" }

Push-Location $here
& $makensis "setup.nsi"
if ($LASTEXITCODE -ne 0) { Pop-Location; throw "makensis failed" }
Pop-Location

$setup = "$repo\dist\razer-tray-setup.exe"
$size = (Get-Item $setup).Length
Write-Host ("Built {0} ({1:N0} bytes)" -f $setup, $size)