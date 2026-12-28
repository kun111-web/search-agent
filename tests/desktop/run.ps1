# Dedicated desktop-qa executable, disjoint profiles and hidden windows.
param(
    [switch]$DebugBuild,
    [switch]$BuildOnly,
    [string[]]$Scenarios = @()
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$before = $env:PYTHONUTF8
Push-Location -LiteralPath $root
try {
    $env:PYTHONUTF8 = '1'
    $flags = @('--locked','--features','desktop-qa','--bin','search-agent','--message-format','json-render-diagnostics')
    if (!$DebugBuild) { $flags += '--release' }
    $bin = cargo.exe build @flags | ConvertFrom-Json | Where-Object {
        $_.target.name -eq 'search-agent' -and $_.executable
    } | Select-Object -Last 1
    if ($LASTEXITCODE -ne 0 -or !$bin.executable) { throw 'desktop-qa build failed' }
    $folder = Join-Path $root 'out\qa-rust\app'
    New-Item -ItemType Directory -Force -Path $folder | Out-Null
    $qa = Join-Path $folder 'qa.exe'
    Copy-Item -LiteralPath $bin.executable -Destination $qa -Force
    Get-FileHash -LiteralPath $qa -Algorithm SHA256
    if (!$BuildOnly) {
        python.exe -B -u tests/desktop/scenarios.py @Scenarios
        if ($LASTEXITCODE -ne 0) { throw 'See the named scenario under out\qa-rust\cases' }
    }
} finally {
    $env:PYTHONUTF8 = $before
    Pop-Location
}
