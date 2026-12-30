<#
.SYNOPSIS
    Build and install Logi Battery RGB for the current Windows user (no admin required).
.DESCRIPTION
    Builds the release binary, installs it to %LOCALAPPDATA%\logi-battery-rgb\,
    creates a Start Menu shortcut ("Logi Battery RGB"), registers auto-start at
    login under HKCU\Software\Microsoft\Windows\CurrentVersion\Run, and starts
    the tray app immediately.
.EXAMPLE
    .\install-windows.ps1
    .\install-windows.ps1 --brightness 80 --charging cyan
#>
param(
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$AppArgs
)

$ErrorActionPreference = 'Stop'

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$InstallDir = Join-Path $env:LOCALAPPDATA 'logi-battery-rgb'
$ExePath = Join-Path $InstallDir 'logi-battery-rgb.exe'
$BuiltExe = Join-Path $ScriptDir 'target\release\logi-battery-rgb.exe'
$StartMenuDir = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'
$ShortcutPath = Join-Path $StartMenuDir 'Logi Battery RGB.lnk'
$RunKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$RunValueName = 'LogiBatteryRgb'

Write-Host '==> Building release binary...'
Push-Location $ScriptDir
try {
    & cargo build --release
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release failed with exit code $LASTEXITCODE"
    }
} finally {
    Pop-Location
}

if (-not (Test-Path $BuiltExe)) {
    throw "Expected binary not found at $BuiltExe"
}

# Stop any running instance cleanly so it releases 0x8071 RGB control and unlocks the .exe.
if (Test-Path $ExePath) {
    Write-Host '==> Stopping existing instance (if running)...'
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

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
Copy-Item -Path $BuiltExe -Destination $ExePath -Force

$SrcIcon = Join-Path $ScriptDir 'assets\app.ico'
$IconPath = Join-Path $InstallDir 'app.ico'
if (Test-Path $SrcIcon) {
    Copy-Item -Path $SrcIcon -Destination $IconPath -Force
}

# Format optional forwarded CLI arguments for Start Menu & Run registry entry.
$ArgString = ''
if ($AppArgs -and $AppArgs.Count -gt 0) {
    $Quoted = $AppArgs | ForEach-Object {
        if ($_ -match '\s|"') { '"' + ($_ -replace '"', '\"') + '"' } else { $_ }
    }
    $ArgString = $Quoted -join ' '
}

Write-Host "==> Creating Start Menu shortcut at $ShortcutPath..."
$WshShell = New-Object -ComObject WScript.Shell
$Shortcut = $WshShell.CreateShortcut($ShortcutPath)
$Shortcut.TargetPath = $ExePath
if ($ArgString) {
    $Shortcut.Arguments = $ArgString
}
$Shortcut.WorkingDirectory = $InstallDir
$Shortcut.Description = 'Logitech HID++ battery-dependent RGB controller'
if (Test-Path $IconPath) {
    $Shortcut.IconLocation = "$IconPath,0"
}
$Shortcut.Save()

Write-Host '==> Registering auto-start on login (HKCU Run)...'
if (-not (Test-Path $RunKey)) {
    New-Item -Path $RunKey -Force | Out-Null
}
$RunCommand = if ($ArgString) { "`"$ExePath`" $ArgString" } else { "`"$ExePath`"" }
Set-ItemProperty -Path $RunKey -Name $RunValueName -Value $RunCommand

Write-Host '==> Starting Logi Battery RGB...'
if ($ArgString) {
    Start-Process -FilePath $ExePath -ArgumentList $ArgString
} else {
    Start-Process -FilePath $ExePath
}

Write-Host ''
Write-Host "Installed and started Logi Battery RGB ($ExePath)."
Write-Host "Config: $(Join-Path $env:APPDATA 'logi-battery-rgb\config.toml')"
Write-Host "Logs:   $(Join-Path $env:LOCALAPPDATA 'logi-battery-rgb\logs\logi-battery-rgb.log')"
Write-Host ''
Write-Host 'Tip: Hide the tray icon anytime from its menu. To show it again:'
Write-Host '  - Open "Logi Battery RGB" from the Start Menu, or'
Write-Host "  - Run: `"$ExePath`" --show-tray"
