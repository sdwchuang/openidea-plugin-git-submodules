# Builds the plugin in place: this folder is the linked plugin directory, so
# dist\plugin.wasm is what OpenIDEA reloads from Settings > Plugins.
#
# Toolchain: cargo from PATH, or the folder named by OPENIDEA_RUST_HOME
# (a folder holding cargo\ and rustup\). OPENIDEA_TOOLCHAIN selects a rustup
# toolchain, e.g. stable-x86_64-pc-windows-gnu on a machine without MSVC.
param(
    [switch]$Test,
    [switch]$SkipChecks,
    [string]$RustHome = '',
    [string]$Toolchain = ''
)

$ErrorActionPreference = 'Stop'

$proj = $PSScriptRoot
$target = 'wasm32-wasip2'

# Machine-local paths (Rust location, toolchain) live outside version control.
$localEnv = Join-Path $proj 'dev-env.local.ps1'
if (Test-Path $localEnv) { . $localEnv }
if ($RustHome) { $env:OPENIDEA_RUST_HOME = $RustHome }
if ($Toolchain) { $env:OPENIDEA_TOOLCHAIN = $Toolchain }

if ($env:OPENIDEA_RUST_HOME) {
    $rustHome = $env:OPENIDEA_RUST_HOME
    $env:RUSTUP_HOME = Join-Path $rustHome 'rustup'
    $env:CARGO_HOME = Join-Path $rustHome 'cargo'
    $env:PATH = (Join-Path $rustHome 'cargo\bin') + ';' + $env:PATH
}
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw 'cargo not found: install Rust, or set OPENIDEA_RUST_HOME to the folder holding cargo\ and rustup\'
}

function Invoke-Cargo {
    param([string[]]$Arguments)
    # cargo reports progress on stderr, which PowerShell 5.1 raises as a
    # terminating NativeCommandError under $ErrorActionPreference = 'Stop'.
    # The exit code is the signal; 'Finished' on stderr is not a failure.
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        if ($env:OPENIDEA_TOOLCHAIN) {
            & cargo "+$($env:OPENIDEA_TOOLCHAIN)" @Arguments
        }
        else {
            & cargo @Arguments
        }
        $code = $LASTEXITCODE
    }
    finally {
        $ErrorActionPreference = $previous
    }
    if ($code -ne 0) { throw "cargo $($Arguments -join ' ') failed" }
}

Push-Location $proj
try {
    if (-not $SkipChecks) {
        Invoke-Cargo 'fmt', '--check'
        Invoke-Cargo 'clippy', '--release', '--target', $target, '--', '-D', 'warnings'
    }

    if ($Test) {
        Invoke-Cargo 'test'
    }

    Invoke-Cargo 'build', '--release', '--target', $target

    New-Item -ItemType Directory -Force -Path (Join-Path $proj 'dist') | Out-Null
    $wasm = Join-Path $proj "target\$target\release\openidea_plugin_git_submodules.wasm"
    Copy-Item $wasm (Join-Path $proj 'dist\plugin.wasm') -Force

    $file = Get-Item (Join-Path $proj 'dist\plugin.wasm')
    $hash = (Get-FileHash $file.FullName -Algorithm SHA256).Hash.Substring(0, 12)
    Write-Host ("installed dist\plugin.wasm ({0} bytes, sha256 {1}...)" -f $file.Length, $hash)
    Write-Host 'refresh Settings > Plugins in OpenIDEA to load it'
}
finally {
    Pop-Location
}
