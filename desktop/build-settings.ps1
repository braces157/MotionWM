param([string]$Destination = (Join-Path $PSScriptRoot '..\target\release\MotionWMSettings.exe'))

$ErrorActionPreference = 'Stop'
$compiler = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
$icon = Join-Path $PSScriptRoot '..\assets\brand\icons\motionwm.ico'
$options = @(
    '/nologo', '/target:winexe', '/platform:x64', '/langversion:5', '/optimize+'
    '/reference:System.Windows.Forms.dll', '/reference:System.Drawing.dll'
    '/reference:System.Web.Extensions.dll', "/win32icon:$icon", "/out:$Destination"
)
$sources = (Get-ChildItem -Path (Join-Path $PSScriptRoot 'ui/*.cs') -File).FullName
& $compiler @options @sources
if ($LASTEXITCODE -ne 0) { throw 'Settings compilation failed.' }
