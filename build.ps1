# Builds dist\LightBrowser.exe and dist\LightBrowserSetup.exe.
# -Target is where temporary build files go. Keep it short: Microsoft's linker cannot write to
# paths over 260 characters.
param([string]$Target = "$env:TEMP\lb")
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"
$env:CARGO_TARGET_DIR = $Target

cargo build --release --manifest-path "$PSScriptRoot\Cargo.toml"
if ($LASTEXITCODE) { throw 'The browser did not build.' }
$env:BROWSER_EXE = "$Target\release\browser.exe"
cargo build --release --manifest-path "$PSScriptRoot\installer\Cargo.toml"
if ($LASTEXITCODE) { throw 'The installer did not build.' }

$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force "$PSScriptRoot\dist" | Out-Null
Copy-Item $env:BROWSER_EXE "$PSScriptRoot\dist\LightBrowser.exe" -Force
Copy-Item "$Target\release\setup.exe" "$PSScriptRoot\dist\LightBrowserSetup.exe" -Force
Get-Item "$PSScriptRoot\dist\*.exe" | Select-Object Name, Length
