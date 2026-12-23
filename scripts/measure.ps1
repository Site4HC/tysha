# Measures speed, .exe size and peak memory of the release build.
# Usage: powershell -ExecutionPolicy Bypass -File scripts\measure.ps1

$ErrorActionPreference = 'Stop'

$release = Join-Path $PSScriptRoot '..\target\release'
$cli = Join-Path $release 'tysha-cli.exe'
$exes = (Join-Path $release 'Tysha.exe'), $cli

foreach ($exe in $exes) {
    if (-not (Test-Path $exe)) {
        Write-Host "$exe not found. Run 'cargo build --release' first."
        exit 1
    }
}

function Format-Megabytes($bytes) {
    ($bytes / 1MB).ToString('0.0', [Globalization.CultureInfo]::InvariantCulture)
}

$process = Start-Process $cli -ArgumentList 'bench' -NoNewWindow -PassThru
# Without this, Windows PowerShell 5.1 loses the exit code.
$null = $process.Handle

# Windows itself remembers the peak, so reading it often is enough to catch it.
$peak = 0
while (-not $process.HasExited) {
    $process.Refresh()
    $peak = [Math]::Max($peak, [long]$process.PeakWorkingSet64)
    Start-Sleep -Milliseconds 20
}
$process.WaitForExit()
if ($process.ExitCode -ne 0) {
    Write-Host "bench failed with exit code $($process.ExitCode)"
    exit $process.ExitCode
}

if ($peak -eq 0) {
    Write-Host 'bench ended before its memory could be measured'
    exit 1
}

Write-Host "peak_ram_mb=$(Format-Megabytes $peak)"
foreach ($exe in $exes) {
    Write-Host "size_mb=$(Format-Megabytes (Get-Item $exe).Length) $(Split-Path $exe -Leaf)"
}
