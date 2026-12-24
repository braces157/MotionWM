# Collects the license texts of every library inside motionwm.exe.
param([Parameter(Mandatory)][string]$Out)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$target = 'x86_64-pc-windows-msvc'
$manifest = Join-Path $root 'Cargo.toml'
$tree = cargo tree --locked --manifest-path $manifest -e normal --target $target --prefix none --format '{p}'
if ($LASTEXITCODE) { throw 'cargo tree failed.' }
$metadata = cargo metadata --locked --manifest-path $manifest --format-version 1 --filter-platform $target
if ($LASTEXITCODE) { throw 'cargo metadata failed.' }
$used = $tree | ForEach-Object { ($_ -split ' ')[0..1] -join ' ' } | Sort-Object -Unique
$packages = ($metadata | ConvertFrom-Json).packages |
    Where-Object { $_.source -and $used -contains "$($_.name) v$($_.version)" } | Sort-Object name, version
$texts = [ordered]@{}
foreach ($package in $packages) {
    $folder = Split-Path -Parent $package.manifest_path
    $files = Get-ChildItem -LiteralPath $folder -File | Where-Object { $_.Name -match '^(LICEN[SC]E|COPYING|UNLICENSE|NOTICE|COPYRIGHT)' }
    if (!$files) { throw "$($package.name) has no license file. Add its text by hand." }
    foreach ($file in $files) {
        $text = ((Get-Content -LiteralPath $file.FullName -Raw -Encoding UTF8) -replace "`r`n", "`n").Trim()
        if (!$texts.Contains($text)) { $texts[$text] = New-Object Collections.Generic.List[string] }
        $texts[$text].Add("$($package.name) $($package.version) ($($package.license))")
    }
}
$parts = @("MotionWM contains these open source libraries. Their license texts follow.`n")
$parts += $packages | ForEach-Object { "  $($_.name) $($_.version)  $($_.license)  $($_.repository)" }
foreach ($text in $texts.Keys) {
    $parts += "`n" + ('=' * 78) + "`n" + (($texts[$text] | Select-Object -Unique) -join "`n") + "`n" + ('-' * 78) + "`n`n$text"
}
[IO.File]::WriteAllText($Out, (($parts -join "`n") -replace "`n", "`r`n") + "`r`n", (New-Object Text.UTF8Encoding $false))
Write-Host "Wrote the licenses of $(@($packages).Count) libraries."
