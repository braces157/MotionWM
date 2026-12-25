# Builds the files of a release in target\dist: an installer, a ZIP and their checksums.
#   .\desktop\package.ps1 [-Iscc <path of ISCC.exe>]
# Needs what a normal build needs, and Inno Setup 6 (https://jrsoftware.org/isinfo.php).
param([string]$Iscc = (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'))

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$dist = Join-Path $root 'target\dist'
$app = Join-Path $dist 'MotionWM'
if (!(Test-Path -LiteralPath $Iscc -PathType Leaf)) { throw "Missing $Iscc. Install Inno Setup 6 or pass -Iscc." }
if (Test-Path -LiteralPath $app) { Remove-Item -LiteralPath $app -Recurse -Force }
[void][IO.Directory]::CreateDirectory($app)
$version = & (Join-Path $PSScriptRoot 'version.ps1') -Out (Join-Path $root 'target\generated\Info.cs')

# A clean PC has no Visual C++ runtime, so it goes into the program. The folder names of
# this PC stay out.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $HOME '.cargo' }
$sysroot = rustc --print sysroot
$target = 'x86_64-pc-windows-msvc'
$flags = @('-Ctarget-feature=+crt-static', "--remap-path-prefix=$cargoHome=cargo", "--remap-path-prefix=$sysroot=rust",
    "--remap-path-prefix=$root=motionwm", '-Clink-arg=/PDBALTPATH:motionwm.pdb')
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
try {
    cargo build --release --locked --bin motionwm --target $target --manifest-path (Join-Path $root 'Cargo.toml') --target-dir (Join-Path $dist 'build')
    if ($LASTEXITCODE) { throw 'The engine did not build.' }
} finally { $env:CARGO_ENCODED_RUSTFLAGS = $null }
Copy-Item -LiteralPath (Join-Path $dist "build\$target\release\motionwm.exe") -Destination $app
& (Join-Path $PSScriptRoot 'build-tray.ps1') -Destination (Join-Path $app 'MotionWMTray.exe')
& (Join-Path $PSScriptRoot 'build-settings.ps1') -Destination (Join-Path $app 'MotionWMSettings.exe')
foreach ($file in 'config.example.toml', 'LICENSE-MIT', 'LICENSE-APACHE') {
    Copy-Item -LiteralPath (Join-Path $root $file) -Destination $app
}
& (Join-Path $PSScriptRoot 'notices.ps1') -Out (Join-Path $app 'THIRD-PARTY-LICENSES.txt')

# The release must not tell where it was built.
foreach ($exe in Get-ChildItem -LiteralPath $app -Filter *.exe) {
    $text = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes($exe.FullName))
    foreach ($bytes in $text, ($text -replace "`0", '')) {
        if ($bytes.Contains($HOME) -or $bytes.Contains($root)) { throw "$($exe.Name) contains a folder of this PC." }
    }
    if ($text -match 'VCRUNTIME\d+\.dll') { throw "$($exe.Name) needs the Visual C++ runtime." }
}
& (Join-Path $app 'motionwm.exe') config-check (Join-Path $app 'config.example.toml')
if ($LASTEXITCODE) { throw 'The example configuration is not valid.' }

$name = "MotionWM-$version-x64"
# Compress-Archive of Windows PowerShell writes paths that only Windows understands.
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
$zip = Join-Path $dist "$name.zip"
if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip }
$archive = [IO.Compression.ZipFile]::Open($zip, 'Create')
try {
    foreach ($file in Get-ChildItem -LiteralPath $app -File) {
        [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $file.FullName, "MotionWM/$($file.Name)", 'Optimal')
    }
} finally { $archive.Dispose() }
& $Iscc /Qp "/DVersion=$version" "/DSource=$app" "/O$dist" "/F$name-setup" (Join-Path $PSScriptRoot 'setup.iss')
if ($LASTEXITCODE) { throw 'The installer did not build.' }
# sha256sum -c takes a carriage return for a part of the name.
$sums = Get-ChildItem -LiteralPath $dist -File | Where-Object { $_.Name -in "$name.zip", "$name-setup.exe" } | ForEach-Object {
    "$((Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLower())  $($_.Name)`n"
}
[IO.File]::WriteAllText((Join-Path $dist 'SHA256SUMS.txt'), -join $sums)
Get-ChildItem -LiteralPath $dist -File | Select-Object Name, @{ n = 'MB'; e = { [math]::Round($_.Length / 1MB, 1) } } | Format-Table
