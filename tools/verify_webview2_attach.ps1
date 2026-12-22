#!/usr/bin/env pwsh
# Live Windows WebView2 (msedgewebview2.exe) CDP attach verification for Farsite.
# Zero pre-installed SDKs required: downloads Microsoft.Web.WebView2 NuGet into a temp
# directory, launches a live WinForms WebView2 host pointing at a local HTTP fixture with
# WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=<port>, attaches via
# `farsite --connect`, exercises map/click/eval/shot/close, and cleans up cleanly.
Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$farsiteCmd = Get-Command farsite-web -ErrorAction SilentlyContinue
if (-not $farsiteCmd) {
    $farsiteCmd = Get-Command farsite -ErrorAction SilentlyContinue
}
if (-not $farsiteCmd) {
    throw "farsite-web executable not found in PATH"
}
$farsite = $farsiteCmd.Source

function Get-FreeTcpPort {
    $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
    $listener.Start()
    $port = ([System.Net.IPEndPoint]$listener.LocalEndpoint).Port
    $listener.Stop()
    return $port
}

$work = Join-Path ([System.IO.Path]::GetTempPath()) ("farsite-webview2-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $work | Out-Null
$hostProc = $null
$httpProc = $null
$sock = Join-Path $work "farsite.sock"

try {
    $nupkg = Join-Path $work "Microsoft.Web.WebView2.zip"
    $pkgDir = Join-Path $work "pkg"
    Invoke-WebRequest -UseBasicParsing -Uri "https://www.nuget.org/api/v2/package/Microsoft.Web.WebView2" -OutFile $nupkg
    Expand-Archive -Path $nupkg -DestinationPath $pkgDir -Force

    $arch = if ([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture -eq "Arm64") { "arm64" } else { "x64" }
    $coreDll = Get-ChildItem -Path (Join-Path $pkgDir "lib") -Recurse -Filter "Microsoft.Web.WebView2.Core.dll" |
        Where-Object { $_.FullName -match "net462|net45|netcoreapp3\.0|net5\.0|net6\.0" } | Select-Object -First 1
    $winFormsDll = Get-ChildItem -Path (Join-Path $pkgDir "lib") -Recurse -Filter "Microsoft.Web.WebView2.WinForms.dll" |
        Where-Object { $_.FullName -match "net462|net45|netcoreapp3\.0|net5\.0|net6\.0" } | Select-Object -First 1
    $loaderDll = Join-Path $pkgDir "runtimes\win-$arch\native\WebView2Loader.dll"
    if (-not $coreDll -or -not $winFormsDll -or -not (Test-Path $loaderDll)) {
        throw "Could not locate WebView2 assemblies in NuGet package"
    }

    $libDir = Join-Path $work "bin"
    New-Item -ItemType Directory -Path $libDir | Out-Null
    Copy-Item $coreDll.FullName, $winFormsDll.FullName, $loaderDll -Destination $libDir

    $htmlPath = Join-Path $work "index.html"
    @'
<!doctype html>
<html>
<head><meta charset="utf-8"><title>WebView2 Farsite Fixture</title></head>
<body>
  <h1 id="heading">WebView2 Live</h1>
  <button id="btn" onclick="document.getElementById('status').textContent='clicked'">Click Me</button>
  <p id="status">idle</p>
</body>
</html>
'@ | Set-Content -Path $htmlPath -Encoding UTF8

    $httpPort = Get-FreeTcpPort
    $cdpPort = Get-FreeTcpPort
    $httpProc = Start-Process -FilePath "python" -ArgumentList @("-m", "http.server", "$httpPort", "--bind", "127.0.0.1", "--directory", "`"$work`"") -PassThru -WindowStyle Hidden

    $hostScript = Join-Path $work "host.ps1"
    @"
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
[System.Reflection.Assembly]::LoadFrom('$($libDir.Replace("'", "''"))\Microsoft.Web.WebView2.Core.dll') | Out-Null
[System.Reflection.Assembly]::LoadFrom('$($libDir.Replace("'", "''"))\Microsoft.Web.WebView2.WinForms.dll') | Out-Null
`$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = '--remote-debugging-port=$cdpPort'
`$userData = '$((Join-Path $work "wv2-data").Replace("'", "''"))'
`$form = New-Object System.Windows.Forms.Form
`$form.Text = 'Farsite WebView2 Host'
`$form.Size = New-Object System.Drawing.Size(640, 480)
`$wv = New-Object Microsoft.Web.WebView2.WinForms.WebView2
`$wv.Dock = [System.Windows.Forms.DockStyle]::Fill
`$wv.CreationProperties = New-Object Microsoft.Web.WebView2.WinForms.CoreWebView2CreationProperties
`$wv.CreationProperties.UserDataFolder = `$userData
`$wv.CreationProperties.AdditionalBrowserArguments = '--remote-debugging-port=$cdpPort'
`$wv.add_CoreWebView2InitializationCompleted({ param(`$s, `$e) if (-not `$e.IsSuccess) { [Console]::Error.WriteLine("WV2 init failed: " + `$e.InitializationException) } })
`$form.Controls.Add(`$wv)
`$form.Add_Shown({
    `$wv.Source = [Uri]'http://127.0.0.1:$httpPort/index.html'
})
[void][System.Windows.Forms.Application]::Run(`$form)
"@ | Set-Content -Path $hostScript -Encoding UTF8

    # Prefer Windows PowerShell 5.1 (STA + .NET Framework WinForms built-in) for WebView2 WinForms host.
    $hostErr = Join-Path $work "host.err"
    $hostShell = if (Get-Command powershell.exe -ErrorAction SilentlyContinue) { "powershell.exe" } else { "pwsh.exe" }
    $hostProc = Start-Process -FilePath $hostShell -ArgumentList @("-STA", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "`"$hostScript`"") -RedirectStandardError $hostErr -PassThru

    $ready = $false
    for ($i = 0; $i -lt 40; $i++) {
        try {
            $resp = Invoke-RestMethod -Uri "http://127.0.0.1:$cdpPort/json/list" -TimeoutSec 1
            if ($resp -and ($resp | Where-Object { $_.url -match "127\.0\.0\.1:$httpPort" })) {
                $ready = $true
                break
            }
        } catch {}
        Start-Sleep -Milliseconds 300
    }
    if (-not $ready) {
        $errText = if (Test-Path $hostErr) { Get-Content $hostErr -Raw } else { "" }
        throw "WebView2 CDP endpoint on port $cdpPort did not expose fixture page in time. host stderr: $errText"
    }

    function Invoke-Farsite {
        param([string[]]$ArgsList)
        $out = & $farsite --socket $sock --json @ArgsList 2>&1
        if ($LASTEXITCODE -ne 0) {
            throw "farsite $($ArgsList -join ' ') failed ($LASTEXITCODE): $out"
        }
        return ($out -join "`n")
    }

    $null = Invoke-Farsite @("--connect", "http://127.0.0.1:$cdpPort", "attach-target", "--url-match", "127.0.0.1:$httpPort")
    $null = Invoke-Farsite @("map")
    $findJson = Invoke-Farsite @("find", "Click Me", "--role", "button") | ConvertFrom-Json
    $btnRef = if ($findJson.value.hits) { $findJson.value.hits[0].ref } else { $findJson.value.matches[0].ref }
    if (-not $btnRef) { throw "Failed to locate WebView2 button ref" }

    $null = Invoke-Farsite @("act", $btnRef, "click")
    $evalJson = Invoke-Farsite @("eval", "document.getElementById('status').textContent") | ConvertFrom-Json
    $evalVal = if ($null -ne $evalJson.content) { $evalJson.content } elseif ($null -ne $evalJson.value.content) { $evalJson.value.content } else { $evalJson.value.value }
    if ($evalVal -ne "clicked") {
        throw "Expected status='clicked' after WebView2 click, got: $evalVal"
    }

    $shotPath = Join-Path $work "webview2.png"
    $null = Invoke-Farsite @("shot", "--out", $shotPath)
    if (-not (Test-Path $shotPath) -or (Get-Item $shotPath).Length -lt 100) {
        throw "WebView2 screenshot missing or empty"
    }

    $null = Invoke-Farsite @("session", "close")
    $null = Invoke-Farsite @("daemon", "stop")
    Write-Host "PASS live Windows WebView2 CDP attach (map, find, click, eval, shot, close)"
}
finally {
    try { & $farsite --socket $sock daemon stop 2>$null | Out-Null } catch {}
    if ($hostProc -and -not $hostProc.HasExited) {
        try { Stop-Process -Id $hostProc.Id -Force -ErrorAction SilentlyContinue } catch {}
    }
    if ($httpProc -and -not $httpProc.HasExited) {
        try { Stop-Process -Id $httpProc.Id -Force -ErrorAction SilentlyContinue } catch {}
    }
    if (Test-Path $work) {
        Remove-Item -Path $work -Recurse -Force -ErrorAction SilentlyContinue
    }
}
