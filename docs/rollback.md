# Stop MotionWM and recover hidden windows

## Before starting

Save your work. Exit any other window manager and any helper that owns the same shortcuts. If you use GlazeWM, also stop GlazeMotion or WorkspaceHotkeys if you run them. Confirm that your windows are accessible before starting MotionWM.

Keep a second PowerShell window open in the project directory. Use the same Windows account that started the session.

## Stop a running session

Press **Alt + Shift + Q** or run the following command.

```powershell
.\target\release\motionwm.exe stop
```

Wait for the session terminal to return to its prompt. Check the session from PowerShell if you’re unsure whether it exited.

```powershell
.\target\release\motionwm.exe status
Get-Process -Name motionwm -ErrorAction SilentlyContinue
```

## Recover after a crash

If MotionWM has exited and some windows are still hidden, run the recovery command before starting another manager.

```powershell
.\target\release\motionwm.exe recover
```

MotionWM reads `%TEMP%\MotionWM\recovery-journal.json`, checks recorded window identities and tries to reveal matching windows. The summary shows how many entries it restored, skipped or failed to restore. Recovery handles visibility. You may need to reposition windows yourself.

Check all displays and use **Alt + Tab** to confirm that your apps are accessible. You can now restart your usual window manager and shortcut helpers.
