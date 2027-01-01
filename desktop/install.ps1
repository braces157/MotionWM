param(
    [Parameter(ParameterSetName='Full')][switch]$StartWithWindows,
    [Parameter(ParameterSetName='Full')][switch]$RunAsAdmin,
    [Parameter(ParameterSetName='Full', DontShow)][string]$ExpectedUserSid,
    [Parameter(Mandatory,ParameterSetName='Engine')][switch]$EngineOnly
)

$ErrorActionPreference = 'Stop'
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]$identity
$isAdmin = $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)

if ($ExpectedUserSid -and $identity.User.Value -ne $ExpectedUserSid) {
    throw "Elevation switched Windows accounts (expected SID $ExpectedUserSid, running as $($identity.Name) / $($identity.User.Value)). Run this installer while signed in as the target administrator account."
}

# A highest-privilege logon task must be registered from an elevated process.
# Re-enter this installer once through UAC when the caller requested it.
if ($RunAsAdmin -and -not $isAdmin) {
    $arguments = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "`"$PSCommandPath`"", '-RunAsAdmin', '-ExpectedUserSid', $identity.User.Value)
    if ($StartWithWindows) { $arguments += '-StartWithWindows' }
    $child = Start-Process -FilePath 'powershell.exe' -Verb RunAs -ArgumentList $arguments -Wait -PassThru
    if ($child.ExitCode -ne 0) {
        Write-Error "Elevated installer exited with code $($child.ExitCode). If UAC used a different administrator account, cross-account installation is not supported." -ErrorAction Continue
    }
    exit $child.ExitCode
}

$root = Split-Path -Parent $PSScriptRoot
$engine = Join-Path $root 'target\release\motionwm.exe'
$gpuiSettings = Join-Path $root 'target\release\motionwm-settings.exe'
$compiler = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
$installDir = Join-Path $env:LOCALAPPDATA 'Programs\MotionWM'
$tray = Join-Path $installDir 'MotionWMTray.exe'
$configDir = Join-Path $env:APPDATA 'MotionWM'
$config = Join-Path $configDir 'config.toml'

if (-not (Test-Path -LiteralPath $engine -PathType Leaf)) {
    throw "Missing $engine. Run cargo build --release --bin motionwm first."
}
if (!$EngineOnly -and -not (Test-Path -LiteralPath $compiler -PathType Leaf)) {
    throw "Missing .NET Framework compiler at $compiler."
}
if (Get-Process -Name motionwm -ErrorAction SilentlyContinue) {
    throw 'Stop tiling with Alt+Shift+Q before updating MotionWM.'
}
if ($EngineOnly -and !(Test-Path -LiteralPath $tray -PathType Leaf)) {
    throw 'Install the MotionWM tray app before using -EngineOnly.'
}
if (!$EngineOnly -and (Get-Process -Name MotionWMSettings, motionwm-settings -ErrorAction SilentlyContinue)) {
    throw 'Close Settings and allow the stack bar helper to exit before updating.'
}
if (!$EngineOnly -and (Get-Process -Name MotionWMTray -ErrorAction SilentlyContinue)) {
    throw 'Choose Exit in the tray to replace the tray app, or use -EngineOnly to update tiling.'
}

[void][IO.Directory]::CreateDirectory($configDir)
if (-not (Test-Path -LiteralPath $config)) {
    [IO.File]::Copy((Join-Path $root 'config.example.toml'), $config)
}
& $engine config-check $config
if ($LASTEXITCODE -ne 0) {
    throw "MotionWM could not validate $config."
}

[void][IO.Directory]::CreateDirectory($installDir)
if ($EngineOnly) {
    Copy-Item -LiteralPath $engine -Destination (Join-Path $installDir 'motionwm.exe') -Force
    Write-Host 'Updated MotionWM. Choose Start tiling in the tray or open MotionWM from Start.'
    return
}
& (Join-Path $PSScriptRoot 'build-tray.ps1') -Destination (Join-Path $installDir 'MotionWMTray.new.exe')
& (Join-Path $PSScriptRoot 'build-settings.ps1') -Destination (Join-Path $installDir 'MotionWMSettings.new.exe')
Move-Item -LiteralPath (Join-Path $installDir 'MotionWMSettings.new.exe') -Destination (Join-Path $installDir 'MotionWMSettings.exe') -Force
if (Test-Path -LiteralPath $gpuiSettings -PathType Leaf) {
    Copy-Item -LiteralPath $gpuiSettings -Destination (Join-Path $installDir 'motionwm-settings.new.exe') -Force
    Move-Item -LiteralPath (Join-Path $installDir 'motionwm-settings.new.exe') -Destination (Join-Path $installDir 'motionwm-settings.exe') -Force
} else {
    $installedGpui = Join-Path $installDir 'motionwm-settings.exe'
    if (Test-Path -LiteralPath $installedGpui -PathType Leaf) {
        Remove-Item -LiteralPath $installedGpui -Force
    }
    Write-Warning "Missing $gpuiSettings; removed any stale installed copy so MotionWMTray falls back to MotionWMSettings.exe."
}
Copy-Item -LiteralPath $engine -Destination (Join-Path $installDir 'motionwm.exe') -Force
Copy-Item -LiteralPath (Join-Path $root 'config.example.toml') -Destination $installDir -Force
Move-Item -LiteralPath (Join-Path $installDir 'MotionWMTray.new.exe') -Destination $tray -Force

$programs = [Environment]::GetFolderPath('Programs', 'Create')
$startMenuLink = Join-Path $programs 'MotionWM.lnk'
$shell = New-Object -ComObject WScript.Shell
$shortcut = $shell.CreateShortcut($startMenuLink)
$shortcut.TargetPath = $tray
$shortcut.Arguments = ''
$shortcut.WorkingDirectory = $installDir
$shortcut.IconLocation = "$tray,0"
$shortcut.Save()

if ($StartWithWindows) {
    $taskName = "MotionWM - $($identity.User.Value)"
    $startupLink = Join-Path ([Environment]::GetFolderPath('Startup', 'Create')) 'MotionWM.lnk'
    if ($RunAsAdmin) {
        $taskAction = New-ScheduledTaskAction -Execute $tray -WorkingDirectory $installDir
        $taskTrigger = New-ScheduledTaskTrigger -AtLogOn -User $identity.Name
        $taskPrincipal = New-ScheduledTaskPrincipal -UserId $identity.Name -LogonType Interactive -RunLevel Highest
        $taskSettings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances IgnoreNew
        Register-ScheduledTask -TaskName $taskName -TaskPath '\' -Action $taskAction -Trigger $taskTrigger -Principal $taskPrincipal -Settings $taskSettings -Description 'Start MotionWM elevated when this user signs in.' -Force | Out-Null
        if (Test-Path -LiteralPath $startupLink) { Remove-Item -LiteralPath $startupLink -Force }
        Write-Host "MotionWM will start elevated at sign-in through scheduled task '$taskName'."
    } else {
        $existingTask = Get-ScheduledTask -TaskName $taskName -TaskPath '\' -ErrorAction SilentlyContinue
        if ($existingTask) {
            Write-Host "Removing existing elevated startup task '$taskName' before enabling Startup-folder launch..."
            if ($isAdmin) {
                Unregister-ScheduledTask -TaskName $taskName -TaskPath '\' -Confirm:$false
            } else {
                $child = Start-Process -FilePath 'schtasks.exe' -Verb RunAs -ArgumentList @('/Delete', '/TN', "`"\$taskName`"", '/F') -Wait -PassThru
                if ($child.ExitCode -ne 0) {
                    throw "Could not remove elevated startup task '$taskName' (exit code $($child.ExitCode)). Startup-folder shortcut was not created to avoid conflicting registrations."
                }
            }
        }
        Copy-Item -LiteralPath $startMenuLink -Destination $startupLink -Force
    }
}
Write-Host "Installed MotionWM at $installDir. Launch MotionWM from the Start menu."
