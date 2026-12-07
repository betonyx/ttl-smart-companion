# TTL Smart Companion — Low-RAM Browser Bridge Launcher (Windows)
# Usage: .\scripts\launch-browser-bridge.ps1 [-Url "https://livecenter.tiktok.com/live_monitor?apply_mode=11"] [-Handle "@creator"] [-DataDir ".\data"]
param(
    [string]$Url = "https://livecenter.tiktok.com/live_monitor?apply_mode=11",
    [string]$Handle = "",
    [string]$DataDir = ".\data"
)

$ErrorActionPreference = "Stop"

$TargetUrl = $Url.Trim()
if (-not $PSBoundParameters.ContainsKey("Url") -and -not [string]::IsNullOrWhiteSpace($Handle)) {
    $CleanHandle = $Handle.Trim().TrimStart("@")
    $TargetUrl = "https://www.tiktok.com/@$CleanHandle/live"
}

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

$Roots = @(
    ${env:ProgramFiles},
    ${env:ProgramFiles(x86)},
    ${env:LocalAppData}
) | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }

$RelativeBrowsers = @(
    "BraveSoftware\Brave-Browser\Application\brave.exe",
    "Microsoft\Edge\Application\msedge.exe",
    "Google\Chrome\Application\chrome.exe"
)

$Candidates = @()
foreach ($rel in $RelativeBrowsers) {
    foreach ($root in $Roots) {
        $Candidates += (Join-Path $root $rel)
    }
}

$Browser = $Candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $Browser) {
    throw "No supported Chromium browser (Brave, Microsoft Edge, or Google Chrome) was found."
}

$Args = @(
    "--app=$TargetUrl",
    "--user-data-dir=$ProfileDir",
    "--load-extension=$ExtDir",
    "--disable-extensions-except=$ExtDir"
)
Write-Host "Launching Browser Bridge: $Browser $($Args -join ' ')" -ForegroundColor Cyan
Start-Process -FilePath $Browser -ArgumentList $Args
