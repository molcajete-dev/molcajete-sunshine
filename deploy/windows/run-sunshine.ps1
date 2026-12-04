#Requires -Version 5.1
<#
.SYNOPSIS
    Starts molcajete-sunshine on Windows as an external protocol plugin for molcajete-gateway.

.DESCRIPTION
    Locates molcajete-sunshine.exe and optional shared secret files from -SharedSecretFile,
    $env:MOLCAJETE_SUNSHINE_SHARED_SECRET_FILE, <scriptDir>\config\sunshine.key (Scoop persist),
    <scriptDir>\sunshine.key, or %ProgramData%\molcajete\sunshine.key.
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
