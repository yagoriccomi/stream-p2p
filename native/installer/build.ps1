# Local build of the native installer: native\target\release\stream-p2p-native_<version>_x64-setup.exe
# Uses makensis from PATH or the copy Tauri downloads. Signing for latest.json stays with the release flow.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
cargo build --release --manifest-path "$root\Cargo.toml"
$version = (Select-String -Path "$root\Cargo.toml" -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
$nsis = (Get-Command makensis -ErrorAction SilentlyContinue).Source
if (-not $nsis) { $nsis = "$env:LOCALAPPDATA\tauri\NSIS\makensis.exe" }
& $nsis /V2 "/DVERSION=$version" "$PSScriptRoot\installer.nsi"
if ($LASTEXITCODE) { exit $LASTEXITCODE }
