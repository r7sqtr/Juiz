#Requires -Version 5.1
<#
.SYNOPSIS
Builds Juiz for Windows and packs it into dist\Juiz-<version>-windows-x64.zip.
#>
param(
    [ValidateSet("release", "debug")]
    [string]$BuildProfile = "release"
)

$ErrorActionPreference = "Stop"

$Root = Resolve-Path (Join-Path $PSScriptRoot "..")
$TargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $Root "target" }
$Dist = Join-Path $Root "dist"

Push-Location $Root
try {
    if ($BuildProfile -eq "release") {
        $PreviousFlags = $env:RUSTFLAGS
        $env:RUSTFLAGS = "$PreviousFlags --remap-path-prefix=$HOME=~".Trim()
        try {
            cargo build --locked --release -p juiz
        } finally {
            $env:RUSTFLAGS = $PreviousFlags
        }
    } else {
        cargo build --locked -p juiz
    }
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }

    $Version = (Select-String -Path (Join-Path $Root "Cargo.toml") -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
    $Staging = Join-Path $Dist "Juiz-windows"
    $Zip = Join-Path $Dist "Juiz-$Version-windows-x64.zip"

    if (Test-Path $Staging) { Remove-Item -Recurse -Force $Staging }
    New-Item -ItemType Directory -Force -Path $Staging | Out-Null
    Copy-Item (Join-Path $TargetDir "$BuildProfile\juiz.exe") (Join-Path $Staging "Juiz.exe")
    Copy-Item (Join-Path $Root "LICENSE") $Staging
    Copy-Item (Join-Path $Root "apps\juiz\assets\icons\LICENSE-LUCIDE") $Staging
    Copy-Item (Join-Path $Root "apps\juiz\assets\fonts\LICENSE-IBM-Plex.txt") $Staging

    if (Test-Path $Zip) { Remove-Item -Force $Zip }
    Compress-Archive -Path (Join-Path $Staging "*") -DestinationPath $Zip
    Remove-Item -Recurse -Force $Staging
    $Hash = (Get-FileHash -Algorithm SHA256 $Zip).Hash.ToLowerInvariant()
    Set-Content -Encoding ascii -Path "$Zip.sha256" -Value "$Hash  $(Split-Path -Leaf $Zip)"
    Write-Host "Built $Zip"
} finally {
    Pop-Location
}
