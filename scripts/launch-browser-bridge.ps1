# TTL Smart Companion — Low-RAM Browser Bridge Launcher (Windows)
# Usage: .\scripts\launch-browser-bridge.ps1 -Handle "@creator" [-DataDir ".\data"]
param(
    [Parameter(Mandatory = $true)]
    [string]$Handle,
    [string]$DataDir = ".\data"
)

$ErrorActionPreference = "Stop"
$CleanHandle = $Handle.Trim().TrimStart("@")
$AbsDataDir = (Resolve-Path $DataDir -ErrorAction SilentlyContinue)
if (-not $AbsDataDir) {
    New-Item -ItemType Directory -Path $DataDir -Force | Out-Null
    $AbsDataDir = Resolve-Path $DataDir
}

$ProfileDir = Join-Path $AbsDataDir "browser_bot"
$ExtDir = Join-Path $AbsDataDir "addons\browser-bridge-ext"
if (-not (Test-Path $ExtDir)) {
    $RepoExt = Join-Path (Resolve-Path (Join-Path $PSScriptRoot "..")) "addons\browser-bridge-ext"
    if (Test-Path $RepoExt) {
        $ExtDir = $RepoExt
    } else {
        throw "Browser Bridge extension directory not found at $ExtDir"
    }
}

$Candidates = @(
    "$env:ProgramFiles(x86)\Microsoft\Edge\Application\msedge.exe",
    "$env:ProgramFiles\Microsoft\Edge\Application\msedge.exe",
    "$env:ProgramFiles\Google\Chrome\Application\chrome.exe",
    "$env:LocalAppData\Google\Chrome\Application\chrome.exe"
)
$Browser = $Candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $Browser) {
    throw "Neither Microsoft Edge nor Google Chrome was found."
}

$Args = @(
    "--app=https://www.tiktok.com/@$CleanHandle/live",
    "--user-data-dir=$ProfileDir",
    "--load-extension=$ExtDir",
    "--disable-extensions-except=$ExtDir"
)
Write-Host "Launching Browser Bridge: $Browser $($Args -join ' ')" -ForegroundColor Cyan
Start-Process -FilePath $Browser -ArgumentList $Args
