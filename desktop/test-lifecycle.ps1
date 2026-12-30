$ErrorActionPreference = 'Stop'
$compiler = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
$directory = Join-Path $env:TEMP ('MotionWMLifecycleTests-' + [guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($directory)
try {
    $test = Join-Path $directory 'AppLifecycleTests.exe'
    $sources = @(
        (Join-Path $PSScriptRoot 'AppLifecycle.cs'),
        (Join-Path $PSScriptRoot 'tests\AppLifecycleTests.cs')
    )
    & $compiler /nologo /target:exe /main:AppLifecycleTests /platform:x64 /langversion:5 /optimize+ /reference:System.dll "/out:$test" @sources
    if ($LASTEXITCODE) { throw 'Lifecycle test compilation failed.' }
    & $test
    if ($LASTEXITCODE) { throw 'Lifecycle test failed.' }
} finally {
    if (Test-Path -LiteralPath $directory) { Remove-Item -LiteralPath $directory -Recurse -Force }
}
