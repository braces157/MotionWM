$ErrorActionPreference = 'Stop'
$compiler = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
$directory = Join-Path $env:TEMP ('MotionWMUpdaterTests-' + [guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($directory)
try {
    $test = Join-Path $directory 'UpdaterTests.exe'
    $sources = @(
        (Join-Path $PSScriptRoot 'AutoUpdater.cs'),
        (Join-Path $PSScriptRoot 'tests\UpdaterTests.cs')
    )
    & $compiler /nologo /target:exe /main:UpdaterTests /platform:x64 /langversion:5 /optimize+ /reference:System.dll /reference:System.Web.Extensions.dll "/out:$test" @sources
    if ($LASTEXITCODE) { throw 'Updater test compilation failed.' }
    & $test
    if ($LASTEXITCODE) { throw 'Updater test failed.' }
} finally {
    if (Test-Path -LiteralPath $directory) { Remove-Item -LiteralPath $directory -Recurse -Force }
}
