# Stop MotionWM and recover hidden windows

## Before starting

Save your work. Exit any other window manager and any helper that owns the same shortcuts. If you use GlazeWM, also stop GlazeMotion or WorkspaceHotkeys if you run them. Confirm that your windows are accessible before starting MotionWM.

Use the same Windows account that started the session. The commands below assume you built MotionWM in the project directory. For the installed app, replace `.\target\release\motionwm.exe` with `& "$env:LOCALAPPDATA\Programs\MotionWM\motionwm.exe"`.

## Disable automatic startup

Right-click the MotionWM tray icon and clear **Start with Windows**. If the app won't open, press **Win + R**, enter `shell:startup`, and remove the **MotionWM** shortcut if present. If you installed with `-RunAsAdmin`, also disable or remove the per-user scheduled task from an elevated PowerShell window:

```powershell
$taskName = "MotionWM - $([Security.Principal.WindowsIdentity]::GetCurrent().User.Value)"
Disable-ScheduledTask -TaskName $taskName -TaskPath '\' -ErrorAction SilentlyContinue
# Or remove it entirely:
# Unregister-ScheduledTask -TaskName $taskName -TaskPath '\' -Confirm:$false
```

This leaves the installed app and your configuration in place.

## Stop a running session

Press **Alt + Shift + Q** or run the following command.

```powershell
.\target\release\motionwm.exe stop
```

The installed tray stays open to handle Left Win for Wincast. To release that shortcut too, right-click the tray icon and choose **Exit**. Check the tiling session from PowerShell if you’re unsure whether it exited.

```powershell
.\target\release\motionwm.exe status
Get-Process -Name motionwm -ErrorAction SilentlyContinue
```

## Recover after a crash

If you start MotionWM from the tray, the tray shows all hidden windows again when MotionWM crashes. If you started it another way and some windows are still hidden, run the recovery command before starting another manager.

```powershell
.\target\release\motionwm.exe recover
```

MotionWM reads `%TEMP%\MotionWM\recovery-journal.json`, checks recorded window identities and tries to reveal matching windows. The summary shows how many entries it restored, skipped or failed to restore. Recovery handles visibility. You may need to reposition windows yourself. The command also works while a session hangs. Add `--unless-running` to leave the windows of a running session alone.

Check all displays and use **Alt + Tab** to confirm that your apps are accessible. You can now restart your usual window manager and shortcut helpers.
