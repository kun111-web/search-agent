# Run from a clean project checkout with the MSVC x64 toolchain and NSIS 3.
param(
    [switch]$Qa,
    [string]$MakeNsis
)
$ErrorActionPreference = 'Stop'
# A Windows PowerShell child may inherit a PSModulePath for PowerShell 7.
# Use the matching built-in module to check Microsoft's Authenticode signature.
foreach ($builtin in @('Security', 'Utility', 'Management')) {
    Import-Module -Name (Join-Path $PSHOME "Modules\Microsoft.PowerShell.$builtin") -Scope Local
}
$root = Split-Path -Parent $PSScriptRoot
if (!$MakeNsis) {
    $MakeNsis = Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'NSIS\makensis.exe'
}
if (!(Test-Path -LiteralPath $MakeNsis -PathType Leaf)) { throw 'NSIS 3 is required. Set -MakeNsis to makensis.exe.' }

function Get-SetupDigest([string]$Path) {
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}
function Confirm-X64Image([string]$Path) {
    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($Path))
    try {
        $reader.BaseStream.Position = 60
        $reader.BaseStream.Position = $reader.ReadInt32()
        if ($reader.ReadInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) { throw "Not an x64 PE file: $Path" }
    } finally { $reader.Dispose() }
    $strings = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($Path))
    if ($strings -match '(?:vcruntime|msvcp|concrt)\d+(?:_\d+)?\.dll') {
        throw "External Visual C++ DLL detected. Check .cargo/config.toml and RUSTFLAGS: $Path"
    }
    if ($strings -match '[a-z]:[\\/]Users[\\/]') { throw "Unmapped user directory in $Path" }
}

$previousRustFlags = $env:CARGO_ENCODED_RUSTFLAGS
$previousApp = $env:SEARCH_AGENT_PAYLOAD_SHA256
$previousWeb = $env:SEARCH_AGENT_WEBVIEW_SHA256
$previousMode = $env:SEARCH_AGENT_RUNTIME_KIND
Push-Location -LiteralPath $root
try {
    # Cargo source paths survive symbol stripping in panic locations. Rebuild
    # dependencies with neutral prefixes rather than publishing host paths.
    # Encoded flags take precedence over .cargo/config.toml, so retain +crt-static.
    $rustFlags = @('-C','target-feature=+crt-static')
    foreach ($prefix in @($env:USERPROFILE, $env:CARGO_HOME, $env:RUSTUP_HOME, $root)) {
        if ($prefix) {
            $rustFlags += "--remap-path-prefix=$prefix=/build"
            $rustFlags += "--remap-path-prefix=$($prefix.Replace('\','/'))=/build"
        }
    }
    $env:CARGO_ENCODED_RUSTFLAGS = $rustFlags -join [char]31
    $meta = cargo.exe metadata --locked --no-deps --format-version 1 | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read the Cargo package.' }
    $version = ($meta.packages | Where-Object name -eq 'search-agent').version
    if ($version -notmatch '^(\d+\.\d+\.\d+)(?:-(alpha|beta|rc)\.(\d+))?$') { throw 'Unsupported package version.' }
    $numeric = $Matches[1] + '.' + [int]$Matches[3]
    $profile = 'release'
    $flags = @('--locked','--release')
    $output = if ($Qa) { Join-Path $root 'out\qa-setup\package' } else { Join-Path $root 'dist\rust' }
    New-Item -ItemType Directory -Path $output -Force | Out-Null
    $installerName = if ($Qa) { "Isolated Setup $version x64.exe" } else { 'Search.Agent.Setup.exe' }
    $artifact = Join-Path $output $installerName
    $target = Join-Path $meta.target_directory $profile
    $app = Join-Path $target 'search-agent.exe'
    $helper = Join-Path $target 'search-agent-setup.exe'
    # Production always asks Cargo for the normal default-feature executable.
    # A previous desktop-qa build can have the same PE version but different behavior.
    cargo.exe build @flags --bin search-agent
    if ($LASTEXITCODE -ne 0) { throw 'Application compilation failed.' }
    Confirm-X64Image $app
    if (!$Qa -and (Get-Item -LiteralPath $app).VersionInfo.ProductVersion -ne $version) {
        throw 'Application PE version differs from Cargo version.'
    }
    $env:SEARCH_AGENT_PAYLOAD_SHA256 = Get-SetupDigest $app
    $defines = @('/V3','/WX','/INPUTCHARSET','UTF8',"/DVERSION=$version","/DNUMERIC=$numeric",
        "/DOUT=$artifact","/DAPP=$app","/DHELPER=$helper","/DICON=$root\assets\icon.ico")
    if ($Qa) {
        $flags += @('--features','setup-qa')
        $defines += '/DISOLATED'
        $env:SEARCH_AGENT_WEBVIEW_SHA256 = $null
        $env:SEARCH_AGENT_RUNTIME_KIND = $null
    } else {
        $webName = 'MicrosoftEdgeWebview2Setup.exe'
        $link = 'https://go.microsoft.com/fwlink/p/?LinkId=2124703'
        $env:SEARCH_AGENT_RUNTIME_KIND = 'online'
        $web = Join-Path $meta.target_directory $webName
        if (!(Test-Path -LiteralPath $web -PathType Leaf)) {
            $tempDownload = $web + '.partial'
            curl.exe -q --fail --location --proto '=https' --proto-redir '=https' --max-time 600 --retry 2 --output $tempDownload $link
            if ($LASTEXITCODE -ne 0) { throw 'Official Microsoft WebView2 download failed.' }
            Move-Item -LiteralPath $tempDownload -Destination $web
        }
        $signature = Get-AuthenticodeSignature -LiteralPath $web
        $runtime = Get-Item -LiteralPath $web
        if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch '^CN=Microsoft Corporation,' -or
            $runtime.VersionInfo.OriginalFilename -ne 'MicrosoftEdgeUpdateSetup.exe' -or
            $runtime.Length -gt 20MB) {
            throw 'Microsoft WebView2 installer signature, type or identity is invalid.'
        }
        $env:SEARCH_AGENT_WEBVIEW_SHA256 = Get-SetupDigest $web
        $defines += "/DBOOTSTRAP=$web"
    }
    cargo.exe build @flags --bin search-agent-setup
    if ($LASTEXITCODE -ne 0) { throw 'Installer helper compilation failed.' }
    Confirm-X64Image $helper
    if ($Qa) {
        # Other Cargo builds can replace target\release\search-agent-setup.exe
        # while a long-running test suite is executing. Pin this exact binary.
        $fixture = Join-Path $output 'qa-window.exe'
        Copy-Item -LiteralPath $helper -Destination $fixture -Force
        Get-SetupDigest $fixture | Set-Content -LiteralPath (Join-Path $output 'qa-window.sha256') -Encoding Ascii
    }
    $helperHash = Get-SetupDigest $helper
    if ((Get-SetupDigest $app) -ne $env:SEARCH_AGENT_PAYLOAD_SHA256) { throw 'Payload changed while building.' }
    & $MakeNsis @defines (Join-Path $PSScriptRoot 'search-agent.nsi')
    if ($LASTEXITCODE -ne 0) { throw 'NSIS compilation failed.' }
    if (!$Qa) {
        if ((Get-SetupDigest $app) -ne $env:SEARCH_AGENT_PAYLOAD_SHA256 -or (Get-SetupDigest $helper) -ne $helperHash -or
            (Get-SetupDigest $web) -ne $env:SEARCH_AGENT_WEBVIEW_SHA256) { throw 'Build inputs changed while packaging.' }
        # The standalone download must match the main program inside the installer.
        $standalone = Join-Path $output 'Search.Agent.exe'
        Copy-Item -LiteralPath $app -Destination $standalone -Force
        if ((Get-SetupDigest $standalone) -ne $env:SEARCH_AGENT_PAYLOAD_SHA256) { throw 'Standalone copy mismatch.' }
        $public = Join-Path $root 'dist\artifacts'
        New-Item -ItemType Directory -Path $public -Force | Out-Null
        foreach ($part in @(@($artifact, 'Setup'), @($standalone, 'Portable'))) {
            $dest = Join-Path $public "Search-Agent-$version-Windows-x64-$($part[1]).exe"
            Copy-Item -LiteralPath $part[0] -Destination $dest -Force
            if ((Get-SetupDigest $dest) -ne (Get-SetupDigest $part[0])) { throw 'Release file mismatch.' }
        }
        $record = [ordered]@{
            version = $version; kind = $env:SEARCH_AGENT_RUNTIME_KIND; fresh = $true
            package = Get-SetupDigest $artifact
            app = $env:SEARCH_AGENT_PAYLOAD_SHA256; helper = $helperHash
            component = $webName; runtime = $env:SEARCH_AGENT_WEBVIEW_SHA256
            publisher = $signature.SignerCertificate.Subject
            source = $link
        }
        $record | ConvertTo-Json | Set-Content -Encoding UTF8 -LiteralPath (Join-Path $meta.target_directory "$installerName.json")
    } else {
        Get-SetupDigest $artifact | Set-Content -LiteralPath (Join-Path $output 'isolated.sha256') -Encoding Ascii
    }
    Get-FileHash -LiteralPath $artifact -Algorithm SHA256
} finally {
    $env:CARGO_ENCODED_RUSTFLAGS = $previousRustFlags
    $env:SEARCH_AGENT_PAYLOAD_SHA256 = $previousApp
    $env:SEARCH_AGENT_WEBVIEW_SHA256 = $previousWeb
    $env:SEARCH_AGENT_RUNTIME_KIND = $previousMode
    Pop-Location
}
