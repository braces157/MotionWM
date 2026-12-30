param([string]$Destination = (Join-Path $PSScriptRoot '..\target\release\MotionWMTray.exe'))

$ErrorActionPreference = 'Stop'
$compiler = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
$icon = Join-Path $PSScriptRoot '..\assets\brand\icons\motionwm.ico'
$info = Join-Path $PSScriptRoot '..\target\generated\TrayInfo.cs'
[void](& (Join-Path $PSScriptRoot 'version.ps1') -Out $info)
$options = @(
    '/nologo', '/target:winexe', '/platform:x64', '/langversion:5', '/optimize+'
    '/reference:System.Windows.Forms.dll', '/reference:System.Drawing.dll'
    '/reference:System.Web.Extensions.dll'
    "/win32icon:$icon", "/out:$Destination"
)
& $compiler @options (Join-Path $PSScriptRoot 'MotionWMTray.cs') (Join-Path $PSScriptRoot 'AppLifecycle.cs') (Join-Path $PSScriptRoot 'AutoUpdater.cs') (Join-Path $PSScriptRoot 'WincastShortcut.cs') $info
if ($LASTEXITCODE -ne 0) { throw 'Tray compilation failed.' }
