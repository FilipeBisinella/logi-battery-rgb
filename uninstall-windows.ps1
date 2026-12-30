<#
.SYNOPSIS
    Uninstall Logi Battery RGB for the current Windows user.
#>
$ErrorActionPreference = 'Stop'

$InstallDir = Join-Path $env:LOCALAPPDATA 'logi-battery-rgb'
$ExePath = Join-Path $InstallDir 'logi-battery-rgb.exe'
$ShortcutPath = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Logi Battery RGB.lnk'
$RunKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$RunValueName = 'LogiBatteryRgb'

if (Test-Path $ExePath) {
    $PrevEap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $ExePath --quit-running 2>$null | Out-Null
    } finally {
        $ErrorActionPreference = $PrevEap
    }
    for ($i = 0; $i -lt 30; $i++) {
        $running = Get-Process -Name 'logi-battery-rgb' -ErrorAction SilentlyContinue
        if (-not $running) { break }
        Start-Sleep -Milliseconds 200
    }
}

Remove-ItemProperty -Path $RunKey -Name $RunValueName -ErrorAction SilentlyContinue
Remove-Item -Path $ShortcutPath -Force -ErrorAction SilentlyContinue
Remove-Item -Path $ExePath -Force -ErrorAction SilentlyContinue
Remove-Item -Path (Join-Path $InstallDir 'app.ico') -Force -ErrorAction SilentlyContinue

Write-Host 'Uninstalled Logi Battery RGB.'
Write-Host "Config & ETA stats were kept in: $(Join-Path $env:APPDATA 'logi-battery-rgb')"
Write-Host "Logs were kept in:               $(Join-Path $env:LOCALAPPDATA 'logi-battery-rgb\logs')"
