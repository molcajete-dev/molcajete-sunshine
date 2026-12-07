#Requires -Version 5.1
<#
.SYNOPSIS
    Starts molcajete-sunshine on Windows as an external protocol plugin for molcajete-gateway.

.DESCRIPTION
    Locates molcajete-sunshine.exe and the shared secret file from -SharedSecretFile,
    $env:MOLCAJETE_SUNSHINE_SHARED_SECRET_FILE, <scriptDir>\config\sunshine.key (Scoop persist),
    <scriptDir>\sunshine.key, or %ProgramData%\molcajete\sunshine.key. The plugin does not
    start without a shared secret, so when none of these exists, sunshine.toml in the
    working directory names none and $env:MOLCAJETE_SUNSHINE_SHARED_SECRET is not set,
    a random one is written to
    <scriptDir>\config\sunshine.key. molcajete-gateway needs the same secret.
#>
[CmdletBinding()]
param(
    [string]$Listen = "127.0.0.1:4830",
    [string]$SharedSecretFile = "",
    [string]$WebRtcUdpPort = "",
    [string]$LogLevel = "info"
)

$ErrorActionPreference = "Stop"

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$exeCandidates = @(
    (Join-Path $scriptDir "molcajete-sunshine.exe"),
    (Join-Path (Get-Location) "molcajete-sunshine.exe")
)
$exe = $exeCandidates | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $exe) {
    $cmd = Get-Command molcajete-sunshine.exe -ErrorAction SilentlyContinue
    if ($cmd) { $exe = $cmd.Source }
}
if (-not $exe) {
    throw "molcajete-sunshine.exe was not found in the current directory or PATH."
}

$resolvedSecret = $null
if ($SharedSecretFile) {
    $resolvedSecret = $SharedSecretFile
} elseif ($env:MOLCAJETE_SUNSHINE_SHARED_SECRET_FILE) {
    $resolvedSecret = $env:MOLCAJETE_SUNSHINE_SHARED_SECRET_FILE
} elseif (-not $env:MOLCAJETE_SUNSHINE_SHARED_SECRET) {
    $secretCandidates = @(
        (Join-Path $scriptDir "config\sunshine.key"),
        (Join-Path $scriptDir "sunshine.key")
    )
    if ($env:ProgramData) {
        $secretCandidates += (Join-Path $env:ProgramData "molcajete\sunshine.key")
    }
    $resolvedSecret = $secretCandidates | Where-Object { Test-Path $_ } | Select-Object -First 1
}

if ($PSBoundParameters.ContainsKey("Listen")) {
    $env:MOLCAJETE_SUNSHINE_LISTEN = $Listen
} elseif (-not $env:MOLCAJETE_SUNSHINE_LISTEN) {
    $env:MOLCAJETE_SUNSHINE_LISTEN = $Listen
}

# A sunshine.toml in the working directory may name the secret itself.
$toml = Join-Path (Get-Location) "sunshine.toml"
$tomlHasSecret = (Test-Path $toml) -and (Select-String -Path $toml -Pattern '^\s*shared_secret' -Quiet)

if (-not $resolvedSecret -and -not $env:MOLCAJETE_SUNSHINE_SHARED_SECRET -and -not $tomlHasSecret) {
    $configDir = Join-Path $scriptDir "config"
    if (-not (Test-Path $configDir)) {
        New-Item -ItemType Directory -Path $configDir | Out-Null
    }
    $resolvedSecret = Join-Path $configDir "sunshine.key"
    $bytes = New-Object byte[] 32
    $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    $rng.GetBytes($bytes)
    $rng.Dispose()
    $secret = -join ($bytes | ForEach-Object { $_.ToString("x2") })
    Set-Content -Path $resolvedSecret -Value $secret -Encoding ASCII
    Write-Host "Generated a shared secret in $resolvedSecret. Give molcajete-gateway the same secret ([[plugins]] shared_secret_file)."
}

if ($resolvedSecret) {
    $env:MOLCAJETE_SUNSHINE_SHARED_SECRET_FILE = $resolvedSecret
}

if ($PSBoundParameters.ContainsKey("WebRtcUdpPort") -and $WebRtcUdpPort -ne "") {
    $env:MOLCAJETE_SUNSHINE_WEBRTC_UDP_PORT = $WebRtcUdpPort
}

if ($PSBoundParameters.ContainsKey("LogLevel")) {
    $env:MOLCAJETE_SUNSHINE_LOG_LEVEL = $LogLevel
} elseif (-not $env:MOLCAJETE_SUNSHINE_LOG_LEVEL) {
    $env:MOLCAJETE_SUNSHINE_LOG_LEVEL = $LogLevel
}

Write-Host "Starting molcajete-sunshine on $($env:MOLCAJETE_SUNSHINE_LISTEN)..."
& $exe
