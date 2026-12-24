# Builds the CollabVNC Windows installer: target\installer\CollabVNC-Setup-<version>-x64.exe
#
#   powershell -ExecutionPolicy Bypass -File installer\windows\build.ps1
#
# Compiles the desktop client and the server in release mode, then packs both
# into one NSIS installer (installer\windows\collabvnc.nsi) that asks which to
# install. Needs Rust (MSVC) and NSIS 3: makensis on PATH, the standard NSIS
# install, or -Makensis <path>. Without one it stops and says how to get it.
#
# -SkipBuild packs the exes already in target\release.
param(
    [string]$Channel = "alpha",
    [string]$Makensis = "",
    [switch]$SkipBuild,
    # Cargo's target folder (default: target).
    [string]$TargetDir = "target"
)
$ErrorActionPreference = "Stop"
$root = (Resolve-Path "$PSScriptRoot\..\..").Path
Set-Location $root

# The version: [workspace.package] in Cargo.toml.
$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
if (-not $version) { throw "No version found in Cargo.toml" }
$display = if ($Channel) { "$version-$Channel" } else { $version }
Write-Host "CollabVNC $display"

# ---- 1. Build ----
if (-not $SkipBuild) {
    # Only a copy running from this build's folder is in the way.
    $outDir = [IO.Path]::GetFullPath((Join-Path $root $TargetDir))
    foreach ($exe in "collabvnc-tauri", "collabvnc-server", "collabvnc-tray", "collabvnc") {
        $running = Get-Process $exe -ErrorAction SilentlyContinue |
            Where-Object { $_.Path -and $_.Path.StartsWith($outDir, [StringComparison]::OrdinalIgnoreCase) }
        if ($running) {
            throw "$exe is running from $outDir; close it first (its exe can't be replaced while it runs), or build with -TargetDir elsewhere."
        }
    }
    # custom-protocol is what `cargo tauri build` turns on: the release app
    # serves its bundled frontend (distDir).
    cargo build --release -p collabvnc-tauri --features custom-protocol --target-dir $TargetDir
    if ($LASTEXITCODE) { throw "Client build failed" }
    cargo build --release -p collabvnc-server -p collabvnc-tray -p collabvnc-cli --target-dir $TargetDir
    if ($LASTEXITCODE) { throw "Server build failed" }
}
$client = Join-Path $root "$TargetDir\release\collabvnc-tauri.exe"
$server = Join-Path $root "$TargetDir\release\collabvnc-server.exe"
$tray = Join-Path $root "$TargetDir\release\collabvnc-tray.exe"
$cli = Join-Path $root "$TargetDir\release\collabvnc.exe"
foreach ($f in $client, $server, $tray, $cli) { if (-not (Test-Path $f)) { throw "Missing $f" } }

# ---- 2. Tools ----
$tools = Join-Path $root "target\installer-tools"
New-Item -ItemType Directory -Force $tools | Out-Null

if (-not $Makensis) {
    $onPath = Get-Command makensis -ErrorAction SilentlyContinue
    $candidates = @(
        $(if ($onPath) { $onPath.Source }),
        "${env:ProgramFiles(x86)}\NSIS\makensis.exe",
        "$env:ProgramFiles\NSIS\makensis.exe"
    ) | Where-Object { $_ -and (Test-Path $_) }
    $Makensis = $candidates | Select-Object -First 1
}
if (-not $Makensis) {
    throw "NSIS 3 not found. Install it (winget install NSIS.NSIS, or https://nsis.sourceforge.io) or pass -Makensis <path to makensis.exe>."
}

# The WebView2 bootstrapper the installer runs when a PC lacks the runtime: a
# small stub from Microsoft, fetched once and checked for Microsoft's signature.
$wv2 = Join-Path $tools "MicrosoftEdgeWebview2Setup.exe"
if (-not (Test-Path $wv2)) {
    Write-Host "Downloading the WebView2 bootstrapper from Microsoft..."
    Invoke-WebRequest "https://go.microsoft.com/fwlink/p/?LinkId=2124703" -OutFile $wv2 -UseBasicParsing
}
$sig = Get-AuthenticodeSignature $wv2
if ($sig.Status -ne "Valid" -or $sig.SignerCertificate.Subject -notmatch "O=Microsoft Corporation") {
    Remove-Item $wv2
    throw "The WebView2 bootstrapper isn't validly signed by Microsoft ($($sig.Status)); deleted it."
}

# ---- 3. Pack ----
$outDir = Join-Path $root "target\installer"
New-Item -ItemType Directory -Force $outDir | Out-Null
$out = Join-Path $outDir "CollabVNC-Setup-$display-x64.exe"
# VIProductVersion must be four numbers.
$vi = (($version -split '[-+]')[0] + ".0.0.0").Split('.')[0..3] -join '.'

$nsisArgs = @("/V2", "/INPUTCHARSET", "UTF8",
    "/DVERSION=$version", "/DVIVERSION=$vi",
    "/DCLIENT_EXE=$client", "/DSERVER_EXE=$server", "/DTRAY_EXE=$tray", "/DCLI_EXE=$cli", "/DWEBVIEW2_SETUP=$wv2",
    "/DOUTFILE=$out")
if ($Channel) { $nsisArgs += "/DCHANNEL=$Channel" }
& $Makensis @nsisArgs (Join-Path $PSScriptRoot "collabvnc.nsi")
if ($LASTEXITCODE) { throw "makensis failed" }

$mb = [math]::Round((Get-Item $out).Length / 1MB, 1)
Write-Host "Built $out ($mb MB)"
