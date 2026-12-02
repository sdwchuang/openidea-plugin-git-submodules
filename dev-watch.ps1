# Rebuilds on every save under src\. The IDE still needs one Settings > Plugins
# refresh to pick the new wasm up.
$ErrorActionPreference = 'Continue'

$proj = $PSScriptRoot
$target = 'wasm32-wasip2'

$localEnv = Join-Path $proj 'dev-env.local.ps1'
if (Test-Path $localEnv) { . $localEnv }

if ($env:OPENIDEA_RUST_HOME) {
    $rustHome = $env:OPENIDEA_RUST_HOME
    $env:RUSTUP_HOME = Join-Path $rustHome 'rustup'
    $env:CARGO_HOME = Join-Path $rustHome 'cargo'
    $env:PATH = (Join-Path $rustHome 'cargo\bin') + ';' + $env:PATH
}

function Invoke-PluginBuild {
    Push-Location $proj
    try {
        if ($env:OPENIDEA_TOOLCHAIN) {
            & cargo "+$($env:OPENIDEA_TOOLCHAIN)" build --release --target $target
        }
        else {
            & cargo build --release --target $target
        }
        if ($LASTEXITCODE -ne 0) {
            Write-Host "[$(Get-Date -Format 'HH:mm:ss')] build FAILED"
            return
        }
        $wasm = Join-Path $proj "target\$target\release\openidea_plugin_git_submodules.wasm"
        Copy-Item $wasm (Join-Path $proj 'dist\plugin.wasm') -Force
        $size = (Get-Item (Join-Path $proj 'dist\plugin.wasm')).Length
        Write-Host "[$(Get-Date -Format 'HH:mm:ss')] installed ($size bytes) - refresh Settings > Plugins"
    }
    finally {
        Pop-Location
    }
}

Invoke-PluginBuild

$watchDir = Join-Path $proj 'src'
$watcher = New-Object System.IO.FileSystemWatcher
$watcher.Path = $watchDir
$watcher.Filter = '*.rs'
$watcher.NotifyFilter = [System.IO.NotifyFilters]::LastWrite
$watcher.EnableRaisingEvents = $true

Write-Host "watching $watchDir - Ctrl+C to stop"
while ($true) {
    $change = $watcher.WaitForChanged([System.IO.WatcherChangeTypes]::All, 1000)
    if (-not $change.TimedOut) {
        Start-Sleep -Milliseconds 400
        Invoke-PluginBuild
    }
}
