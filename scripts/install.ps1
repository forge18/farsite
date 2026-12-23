#!/usr/bin/env pwsh
# SHA-256 verified Windows installer for farsite-web and farsite-game.
# Usage:
#   irm https://raw.githubusercontent.com/forge18/farsite/main/scripts/install.ps1 | iex
#   $env:FARSITE_TOOL = "game"; irm https://raw.githubusercontent.com/forge18/farsite/main/scripts/install.ps1 | iex
# Optional environment variables:
#   FARSITE_TOOL        (default: farsite-web; accepts web, farsite-web, game, farsite-game)
#   FARSITE_REPO        (default: forge18/farsite)
#   FARSITE_VERSION     (default: latest, or e.g. 0.9.1 / 0.2.0 / farsite-game-v0.2.0)
#   FARSITE_INSTALL_DIR (default: $env:LOCALAPPDATA\<tool>\bin)
Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$rawTool = if ($env:FARSITE_TOOL) { $env:FARSITE_TOOL } else { "farsite-web" }
$tool = switch ($rawTool) {
    "web" { "farsite-web" }
    "farsite-web" { "farsite-web" }
    "game" { "farsite-game" }
    "farsite-game" { "farsite-game" }
    default { throw "Unsupported FARSITE_TOOL: $rawTool (expected web/farsite-web or game/farsite-game)" }
}

$repo = if ($env:FARSITE_REPO) { $env:FARSITE_REPO } else { "forge18/farsite" }
$version = if ($env:FARSITE_VERSION) { $env:FARSITE_VERSION } else { "latest" }
$installDir = if ($env:FARSITE_INSTALL_DIR) {
    $env:FARSITE_INSTALL_DIR
} else {
    Join-Path $env:LOCALAPPDATA "$tool\bin"
}

$arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture
$target = switch ($arch.ToString()) {
    "X64" { "x86_64-pc-windows-msvc" }
    default { throw "Unsupported Windows architecture: $arch (prebuilt binaries currently target x86_64-pc-windows-msvc; use cargo install --git https://github.com/$repo $tool)" }
}
$archive = "$tool-$target.zip"

$baseUrl = if ($env:FARSITE_BASE_URL) {
    $env:FARSITE_BASE_URL.TrimEnd("/")
} elseif ($version -eq "latest") {
    $releases = Invoke-RestMethod -Uri "https://api.github.com/repos/$repo/releases?per_page=30"
    $match = $releases | Where-Object { -not $_.draft -and $_.tag_name -like "$tool-v*" } | Select-Object -First 1
    if (-not $match) {
        throw "Could not find a published $tool release in $repo"
    }
    "https://github.com/$repo/releases/download/$($match.tag_name)"
} else {
    $tag = if ($version -like "$tool-*") {
        $version
    } elseif ($version -like "v*") {
        "$tool-$version"
    } else {
        "$tool-v$version"
    }
    "https://github.com/$repo/releases/download/$tag"
}

$tmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("$tool-install-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null

try {
    $archivePath = Join-Path $tmpDir $archive
    $sumsPath = Join-Path $tmpDir "SHA256SUMS.txt"

    Write-Host "Downloading $archive from $baseUrl..."
    Invoke-WebRequest -UseBasicParsing -Uri "$baseUrl/$archive" -OutFile $archivePath
    Invoke-WebRequest -UseBasicParsing -Uri "$baseUrl/SHA256SUMS.txt" -OutFile $sumsPath

    $expected = $null
    foreach ($line in (Get-Content -Path $sumsPath)) {
        if ($line -match '^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
            if ($Matches[2] -eq $archive) {
                $expected = $Matches[1].ToLowerInvariant()
                break
            }
        }
    }
    if (-not $expected) {
        throw "Checksum entry for $archive not found in SHA256SUMS.txt"
    }

    $actual = (Get-FileHash -Path $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $expected) {
        throw "SHA-256 mismatch for $archive (expected $expected, got $actual)"
    }

    $extractDir = Join-Path $tmpDir "extracted"
    Expand-Archive -Path $archivePath -DestinationPath $extractDir -Force
    $exePath = Join-Path $extractDir "$tool.exe"
    if (-not (Test-Path $exePath)) {
        throw "Expected $tool.exe not found in archive $archive"
    }

    New-Item -ItemType Directory -Force -Path $installDir | Out-Null
    Copy-Item -Path $exePath -Destination (Join-Path $installDir "$tool.exe") -Force

    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $segments = @()
    if ($userPath) {
        $segments = $userPath -split ';' | Where-Object { $_ -ne '' }
    }
    if ($segments -notcontains $installDir) {
        $newPath = (($segments + $installDir) -join ';')
        [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
        Write-Host "Added $installDir to your user PATH (restart your terminal to pick it up)."
    }

    Write-Host "Installed $tool to $(Join-Path $installDir "$tool.exe")"
}
finally {
    if (Test-Path $tmpDir) {
        Remove-Item -Path $tmpDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
