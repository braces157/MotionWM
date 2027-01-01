; The installer. desktop\package.ps1 passes Version and Source.
#ifndef Version
  #error Run desktop\package.ps1
#endif
#ifndef Name
  #define Name "MotionWM"
#endif

[Setup]
AppId={#Name}-6E0B0B5C-4B0E-4C55-9C52-3D1C5B0E7A11
AppName={#Name}
AppVersion={#Version}
AppPublisher=MotionWM contributors
AppPublisherURL=https://github.com/braces157/MotionWM
AppSupportURL=https://github.com/braces157/MotionWM/issues
VersionInfoVersion={#Version}.0
DefaultDirName={localappdata}\Programs\{#Name}
PrivilegesRequired=lowest
MinVersion=10.0.22000
ArchitecturesAllowed=x64os
ArchitecturesInstallIn64BitMode=x64os
DisableDirPage=yes
DisableProgramGroupPage=yes
CloseApplications=no
SetupIconFile=..\assets\brand\icons\motionwm.ico
UninstallDisplayIcon={app}\MotionWMTray.exe
WizardStyle=modern dynamic
Compression=lzma2/max
SolidCompression=yes

[Tasks]
Name: startup; Description: "Start {#Name} when I sign in"

[Files]
Source: "{#Source}\*"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\{#Name}"; Filename: "{app}\MotionWMTray.exe"
Name: "{userstartup}\{#Name}"; Filename: "{app}\MotionWMTray.exe"; Tasks: startup

[Run]
Filename: "{app}\MotionWMTray.exe"; Description: "Start {#Name} now"; Flags: postinstall nowait skipifsilent
Filename: "{app}\MotionWMTray.exe"; Flags: nowait; Check: RestartAfterSilent

[UninstallDelete]
; The tray can add it later.
Type: files; Name: "{userstartup}\{#Name}.lnk"

[Code]
{ Windows lets nobody write to a program that runs. }
function InUse(Name: String): Boolean;
var
  Stream: TFileStream;
begin
  Result := False;
  if not FileExists(ExpandConstant('{app}\') + Name) then exit;
  try
    Stream := TFileStream.Create(ExpandConstant('{app}\') + Name, fmOpenReadWrite);
    Stream.Free;
  except
    Result := True;
  end;
end;

{ Trays from before 0.1.0 have no version, and --exit would start their tiling. }
function CanExit: Boolean;
var
  Version: String;
begin
  Result := GetVersionNumbersString(ExpandConstant('{app}\MotionWMTray.exe'), Version)
    and (Version <> '0.0.0.0');
end;

{ Asks a running copy to restore all windows and exit. Returns what still runs. }
function CloseRunning: String;
var
  Code, I: Integer;
begin
  Result := '';
  if CheckForMutexes('Local\MotionWM_Settings') then
  begin
    Result := 'Close the MotionWM settings window, then try again.';
    exit;
  end;
  if InUse('MotionWMTray.exe') and CanExit then
    Exec(ExpandConstant('{app}\MotionWMTray.exe'), '--exit', '', SW_HIDE, ewWaitUntilTerminated, Code);
  for I := 1 to 20 do
  begin
    if not (InUse('MotionWMTray.exe') or InUse('motionwm.exe') or InUse('MotionWMSettings.exe') or InUse('motionwm-settings.exe')) then exit;
    Sleep(250);
  end;
  if InUse('MotionWMSettings.exe') or InUse('motionwm-settings.exe') then
    Result := 'Close the MotionWM settings window, then try again.'
  else
    Result := 'MotionWM is still running. Right-click its tray icon, choose Exit, then try again.';
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := CloseRunning;
end;

{ A silent auto-update asks for the tray to start again with /RESTARTTRAY=1. }
function RestartAfterSilent: Boolean;
begin
  Result := WizardSilent and (ExpandConstant('{param:restarttray|0}') = '1');
end;

function InitializeUninstall: Boolean;
var
  Problem: String;
  Code: Integer;
begin
  Problem := CloseRunning;
  Result := Problem = '';
  if not Result then
  begin
    SuppressibleMsgBox(Problem, mbError, MB_OK, IDOK);
    exit;
  end;
  { Afterwards nothing is left that could show a window that did not answer before. }
  if Exec(ExpandConstant('{app}\motionwm.exe'), 'recover', '', SW_HIDE, ewWaitUntilTerminated, Code) and (Code <> 0) then
    Result := SuppressibleMsgBox('{#Name} could not show all of its hidden windows again. ' +
      'If one of your apps is missing, choose No, close that app and try again.' + #13#10#13#10 +
      'Uninstall anyway?', mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDYES) = IDYES;
end;
