# Returns the version in Cargo.toml and writes the assembly information of the C# programs.
param([Parameter(Mandatory)][string]$Out)

$manifest = Get-Content -LiteralPath (Join-Path $PSScriptRoot '..\Cargo.toml') -Raw
if ($manifest -notmatch '(?m)^version = "(\d+\.\d+\.\d+)[^"]*"') { throw 'Cargo.toml has no version.' }
$version = $Matches[1]
[void][IO.Directory]::CreateDirectory((Split-Path -Parent $Out))
@"
using System.Reflection;
[assembly: AssemblyTitle("MotionWM")]
[assembly: AssemblyProduct("MotionWM")]
[assembly: AssemblyCompany("MotionWM contributors")]
[assembly: AssemblyCopyright("Copyright (c) 2026 MotionWM contributors")]
[assembly: AssemblyVersion("$version.0")]
[assembly: AssemblyFileVersion("$version.0")]
"@ | Set-Content -LiteralPath $Out -Encoding UTF8
$version
