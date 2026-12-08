# TTL Smart Companion — Windows Portable Release Packager (x86_64)
# Usage: .\scripts\package-release.ps1 [-Version "2.1.0"]
param(
    [string]$Version = "2.1.0"
)

$ErrorActionPreference = "Stop"
$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")
Push-Location $RepoRoot

try {
    Write-Host "Building release binaries (ttl-app + 5 Rust starter addons)..." -ForegroundColor Cyan
    cargo build --release `
        -p ttl-app `
        -p vrchat-osc `
        -p stream-control `
        -p local-economy `
        -p spotify-queue `
        -p live-buddies
    if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed" }

    $DistRoot = Join-Path $RepoRoot "dist"
    $StageName = "ttl-smart-companion-v$Version-windows-x86_64"
    $StageDir = Join-Path $DistRoot $StageName
    if (Test-Path $StageDir) { Remove-Item -Recurse -Force $StageDir }
    New-Item -ItemType Directory -Path $StageDir | Out-Null

    # Core binary & license
    Copy-Item "target\release\ttl-app.exe" (Join-Path $StageDir "ttl-app.exe")
    Copy-Item "LICENSE" (Join-Path $StageDir "LICENSE")
    if (Test-Path "README.md") {
        Copy-Item "README.md" (Join-Path $StageDir "README.md")
    }

    # Portable ./data/addons/ staging
    $AddonsOut = Join-Path $StageDir "data\addons"
    New-Item -ItemType Directory -Path $AddonsOut | Out-Null

    $BinaryAddons = @("vrchat-osc", "stream-control", "local-economy", "spotify-queue", "live-buddies")
    foreach ($id in $BinaryAddons) {
        $Dst = Join-Path $AddonsOut $id
        New-Item -ItemType Directory -Path $Dst | Out-Null
        Copy-Item "addons\$id\manifest.json" (Join-Path $Dst "manifest.json")
        Copy-Item "target\release\$id.exe" (Join-Path $Dst "$id.exe")
        if (Test-Path "addons\$id\overlays") {
            Copy-Item -Recurse "addons\$id\overlays" (Join-Path $Dst "overlays")
        }
    }

    # Pure declarative locale pack
    $LocaleDst = Join-Path $AddonsOut "ja-zh-locales"
    New-Item -ItemType Directory -Path $LocaleDst | Out-Null
    Copy-Item "addons\ja-zh-locales\manifest.json" (Join-Path $LocaleDst "manifest.json")
    Copy-Item -Recurse "addons\ja-zh-locales\locales" (Join-Path $LocaleDst "locales")

    # Lightweight Chromium MV3 Live Center Browser Bridge extension v2.0.0 (clean bundle, no _metadata)
    $ExtDst = Join-Path $AddonsOut "browser-bridge-ext"
    New-Item -ItemType Directory -Path $ExtDst | Out-Null
    $ExtFiles = @("manifest.json", "background.js", "content.js", "popup.html", "popup.js", "rules.json")
    foreach ($f in $ExtFiles) {
        Copy-Item "addons\browser-bridge-ext\$f" (Join-Path $ExtDst $f)
    }

    # Optional Python bridge & Browser Bridge launcher scripts (./data/scripts/)
    $ScriptsOut = Join-Path $StageDir "data\scripts"
    New-Item -ItemType Directory -Path $ScriptsOut | Out-Null
    Copy-Item "scripts\tiktok_bridge.py" (Join-Path $ScriptsOut "tiktok_bridge.py")
    Copy-Item "scripts\launch-browser-bridge.ps1" (Join-Path $ScriptsOut "launch-browser-bridge.ps1")
    Copy-Item "scripts\launch-browser-bridge.sh" (Join-Path $ScriptsOut "launch-browser-bridge.sh")

    # Archive & SHA-256 checksum
    $ZipPath = Join-Path $DistRoot "$StageName.zip"
    if (Test-Path $ZipPath) { Remove-Item -Force $ZipPath }
    Compress-Archive -Path $StageDir -DestinationPath $ZipPath
    $Hash = (Get-FileHash -Algorithm SHA256 -Path $ZipPath).Hash.ToLowerInvariant()
    "$Hash  $StageName.zip" | Out-File -Encoding ascii (Join-Path $DistRoot "$StageName.zip.sha256")

    Write-Host "Packaged portable release: $ZipPath" -ForegroundColor Green
    Write-Host "SHA256: $Hash"
}
finally {
    Pop-Location
}
