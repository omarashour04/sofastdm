# Builds dist\sofastdm-Setup-<version>.exe. Needs Rust and Inno Setup 6.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$cargo = "$env:USERPROFILE\.cargo\bin\cargo.exe"
$iscc = "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe", "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe" | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw 'Inno Setup 6 is not installed.' }
$version = (Get-Content "$root\app\tauri.conf.json" -Raw | ConvertFrom-Json).version

# Keeps this PC's folder names out of the program. A separate target folder leaves the everyday build cache alone.
$sep = [char]0x1f
$env:CARGO_ENCODED_RUSTFLAGS = "--remap-path-prefix=$root=sofastdm${sep}--remap-path-prefix=$env:USERPROFILE=user"
$env:CARGO_TARGET_DIR = "$root\target\setup"
& $cargo build --release -p sofastdm --manifest-path "$root\Cargo.toml"
if ($LASTEXITCODE) { throw 'The build failed.' }
$exe = "$root\target\setup\release\sofastdm.exe"

$text = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes($exe))
foreach ($private in $env:USERPROFILE, $env:USERPROFILE.Replace('\', '/'), $root, $root.Replace('\', '/')) {
    if ($text.IndexOf($private, [StringComparison]::OrdinalIgnoreCase) -ge 0) { throw "The program contains a private path: $private" }
}
& $iscc /Qp "/DAppVersion=$version" "/DExe=$exe" "$PSScriptRoot\sofastdm.iss"
if ($LASTEXITCODE) { throw 'Inno Setup failed.' }
Get-Item "$root\dist\sofastdm-Setup-$version.exe" | Select-Object FullName, Length
