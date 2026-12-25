param([string]$Target = 'release')
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$directory = Join-Path $root "target\$Target"
if (!(Test-Path -LiteralPath (Join-Path $directory 'motionwm.exe'))) { throw 'Build the engine first: cargo build --release' }
$compiler = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
$sources = (Get-ChildItem -Path (Join-Path $PSScriptRoot 'ui/*.cs') -File).FullName
$test = Join-Path $directory 'MotionWMSettingsSmoke.exe'
& $compiler /nologo /target:exe /main:SettingsSmoke /platform:x64 /langversion:5 /reference:System.Drawing.dll /reference:System.Windows.Forms.dll /reference:System.Web.Extensions.dll "/out:$test" @sources (Join-Path $PSScriptRoot 'tests\SettingsSmoke.cs')
if ($LASTEXITCODE) { throw 'Settings smoke test compilation failed.' }
$file = Join-Path $directory 'settings-demo.toml'
Copy-Item -LiteralPath (Join-Path $root 'config.example.toml') -Destination $file -Force
& $test $file
if ($LASTEXITCODE) { throw 'Settings smoke test failed.' }
