; dove's Windows installer, for Inno Setup 6.3 or newer. bundle-windows.ps1 compiles it:
;   ISCC /DAppVersion=0.1.0 /DSourceExe=C:\...\dove.exe /DOutputDir=C:\...\target\windows dove.iss
; and adds /DSigned with /Sdovesign=<command> when the release is signed.
;
; It installs dove.exe alone, for all users. dove can relaunch itself as administrator when it
; starts (Settings > General > Run Dove as administrator; crates/dove/src/elevate.rs), so the
; exe must sit where only an administrator can replace it: Program Files, never a per-user
; folder.

#ifndef AppVersion
  #error AppVersion is not set: build with tools/release/bundle-windows.ps1
#endif
#ifndef SourceExe
  #error SourceExe is not set: build with tools/release/bundle-windows.ps1
#endif
#ifndef OutputDir
  #error OutputDir is not set: build with tools/release/bundle-windows.ps1
#endif

; The file version resource takes numbers only: 0.2.0 of 0.2.0-beta.1.
#define NumericVersion Copy(AppVersion, 1, Pos("-", AppVersion + "-") - 1)

[Setup]
; Identifies dove to Windows and to later setups, which upgrade the install carrying it.
; Never change it.
AppId={{6A1F4B8E-7D2C-4E55-9B0A-3C5D1E8F2A47}
AppName=dove
AppVersion={#AppVersion}
AppVerName=dove {#AppVersion}
AppPublisher=dove
AppPublisherURL=https://github.com/doveide/dove
AppSupportURL=https://github.com/doveide/dove/issues
AppUpdatesURL=https://github.com/doveide/dove/releases
VersionInfoVersion={#NumericVersion}
VersionInfoProductTextVersion={#AppVersion}
VersionInfoDescription=dove Setup

PrivilegesRequired=admin
DefaultDirName={autopf}\dove
DisableDirPage=yes
DisableProgramGroupPage=yes
; The exe is an x64 build. Windows on Arm would run it emulated, which nobody has tried.
ArchitecturesAllowed=x64os
ArchitecturesInstallIn64BitMode=x64os
; Windows 10 1703: the first with icuuc.dll, which dove.exe imports.
MinVersion=10.0.15063

; A running dove is closed (Windows Restart Manager) before its exe is replaced. It has
; not registered for a restart, so the one that starts it again is the last page's
; "Launch dove", or whoever ran the setup silently.
CloseApplications=yes
RestartApplications=no
; The PATH task: running programs are told the environment changed.
ChangesEnvironment=yes

WizardStyle=modern
SetupIconFile=..\..\..\assets\brand\dove-dark.ico
UninstallDisplayName=dove
UninstallDisplayIcon={app}\dove.exe
Compression=lzma2/max
SolidCompression=yes
OutputDir={#OutputDir}
OutputBaseFilename=dove-{#AppVersion}-x64-setup
#ifdef Signed
; Signs the setup and the uninstaller inside it.
SignTool=dovesign
SignedUninstaller=yes
#endif

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Messages]
; The page that offers to close a running dove. The Restart Manager ends dove the way
; Windows does at sign-out, and dove does not ask about unsaved files then.
ApplicationsFound=The following applications are using files that need to be updated by Setup. It is recommended that you allow Setup to automatically close these applications.%n%ndove closes without asking to save: unsaved changes in open files will be lost. Save them first.
ApplicationsFound2=The following applications are using files that need to be updated by Setup. It is recommended that you allow Setup to automatically close these applications. After the installation has completed, Setup will attempt to restart the applications.%n%ndove closes without asking to save: unsaved changes in open files will be lost. Save them first.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "addtopath"; Description: "Add dove to PATH, so ""dove ."" opens a folder from any terminal"; GroupDescription: "Command line:"

[Files]
; ignoreversion: a setup always puts its own dove.exe in place, a reinstall of the same
; version and a downgrade included.
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "dove.exe"; Flags: ignoreversion

[Icons]
; Start in the home folder of whoever opens the shortcut: with no project open yet, dove
; shows the folder it starts in, and the default would be Program Files\dove.
Name: "{autoprograms}\dove"; Filename: "{app}\dove.exe"; WorkingDir: "%USERPROFILE%"
Name: "{autodesktop}\dove"; Filename: "{app}\dove.exe"; WorkingDir: "%USERPROFILE%"; Tasks: desktopicon

[Run]
; Through the Start menu shortcut, so "Launch dove" starts it the same way.
Filename: "{autoprograms}\dove.lnk"; Description: "{cm:LaunchProgram,dove}"; Flags: shellexec nowait postinstall skipifsilent

[Code]
const
  EnvironmentKey = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';
  ERROR_MORE_DATA = 234;

{ Whether two PATH entries name the same folder: case and a trailing backslash aside. }
function SameEntry(const A, B: String): Boolean;
begin
  Result := CompareText(RemoveBackslashUnlessRoot(Trim(A)), RemoveBackslashUnlessRoot(Trim(B))) = 0;
end;

{ Path without its entries for Dir. Each goes with the separator after it, or with the one
  before it when it is the last, so adding an entry and removing it leaves Path as it was. }
function WithoutEntry(const Path, Dir: String): String;
var
  Start, Stop: Integer;
begin
  Result := '';
  Start := 1;
  while Start <= Length(Path) + 1 do
  begin
    Stop := Start;
    while (Stop <= Length(Path)) and (Path[Stop] <> ';') do
      Stop := Stop + 1;
    if SameEntry(Copy(Path, Start, Stop - Start), Dir) then
    begin
      if (Stop > Length(Path)) and (Result <> '') then
        Delete(Result, Length(Result), 1);
    end
    else
    begin
      Result := Result + Copy(Path, Start, Stop - Start);
      if Stop <= Length(Path) then
        Result := Result + ';';
    end;
    Start := Stop + 1;
  end;
end;

{ Path with one entry for Dir: unchanged when it has one already. }
function WithEntry(const Path, Dir: String): String;
begin
  if WithoutEntry(Path, Dir) <> Path then
    Result := Path
  else if Path = '' then
    Result := Dir
  else if Path[Length(Path)] = ';' then
    Result := Path + Dir + ';'
  else
    Result := Path + ';' + Dir;
end;

{ Put dove's folder on the PATH of all users, or take it off. }
procedure SetOnPath(Present: Boolean);
var
  Path, Changed: String;
begin
  if not RegQueryStringValue(HKLM, EnvironmentKey, 'Path', Path) then
  begin
    { No Path at all is an empty one. One that is there and cannot be read as text is left
      alone: writing would replace whatever it holds with dove's folder. }
    if RegValueExists(HKLM, EnvironmentKey, 'Path') then
    begin
      Log('PATH is not a text value: left as it is');
      Exit;
    end;
    Path := '';
  end;
  if Present then
    Changed := WithEntry(Path, ExpandConstant('{app}'))
  else
    Changed := WithoutEntry(Path, ExpandConstant('{app}'));
  if Changed = Path then
    Exit;
  if RegWriteExpandStringValue(HKLM, EnvironmentKey, 'Path', Changed) then
    Log('PATH: ' + Changed)
  else
    Log('PATH could not be written');
end;

{ The checkbox is the state: a setup run again without the task takes the entry off. }
procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    SetOnPath(WizardIsTaskSelected('addtopath'));
end;

{ What dove registers for the user who runs it: Help > Install "dove" Command puts its folder
  on the user's own PATH, and its notifications register their name and icon. The uninstaller
  takes both away for the user it runs as. }
procedure RemoveUserRegistrations;
var
  Path, Changed: String;
begin
  if RegQueryStringValue(HKCU, 'Environment', 'Path', Path) then
  begin
    Changed := WithoutEntry(Path, ExpandConstant('{app}'));
    if Changed <> Path then
    begin
      if Changed = '' then
        RegDeleteValue(HKCU, 'Environment', 'Path')
      else
        { Keeps the value's type: a Path with %variables% stays one. }
        RegWriteStringValue(HKCU, 'Environment', 'Path', Changed);
    end;
  end;
  RegDeleteKeyIncludingSubkeys(HKCU, 'Software\Classes\AppUserModelId\Dove.Editor');
end;

{ Setup closes a running dove through CloseApplications; the uninstaller has no such
  setting, so it asks the Restart Manager itself. A dove.exe still open could not be
  deleted, and the uninstall would leave it behind. }
const
  ERROR_FAIL_NOACTION_REBOOT = 350;
  StatusRefused = -1;

type
  { RM_PROCESS_INFO: one program that has a registered file open. }
  TRmProcessInfo = record
    ProcessId, StartTimeLow, StartTimeHigh: DWORD;
    AppName: array [0..255] of Char;
    ServiceShortName: array [0..63] of Char;
    ApplicationType, AppStatus, SessionId, Restartable: DWORD;
  end;
  TRmProcessInfos = array of TRmProcessInfo;

function RmStartSession(var Session: DWORD; Flags: DWORD; Key: String): DWORD;
  external 'RmStartSession@rstrtmgr.dll stdcall delayload';
function RmRegisterResources(Session: DWORD; FileCount: UINT; Files: TArrayOfString;
  ApplicationCount: UINT; Applications: DWORD; ServiceCount: UINT; Services: DWORD): DWORD;
  external 'RmRegisterResources@rstrtmgr.dll stdcall delayload';
function RmGetList(Session: DWORD; var Needed: UINT; var Count: UINT; Processes: TRmProcessInfos;
  var RebootReasons: DWORD): DWORD;
  external 'RmGetList@rstrtmgr.dll stdcall delayload';
function RmShutdown(Session: DWORD; Flags: DWORD; StatusCallback: DWORD): DWORD;
  external 'RmShutdown@rstrtmgr.dll stdcall delayload';
function RmEndSession(Session: DWORD): DWORD;
  external 'RmEndSession@rstrtmgr.dll stdcall delayload';
function GetTickCount: DWORD;
  external 'GetTickCount@kernel32.dll stdcall';

{ The programs that have the session's file open, by the names the Restart Manager gives
  them ("dove", a service's display name), one per line. '' when none has it open. }
function Holders(Session: DWORD): String;
var
  Needed, Count: UINT;
  RebootReasons, Status: DWORD;
  Infos: TRmProcessInfos;
  I, C: Integer;
begin
  Result := '';
  Needed := 0;
  repeat
    SetArrayLength(Infos, Needed);
    Count := Needed;
    Status := RmGetList(Session, Needed, Count, Infos, RebootReasons);
  until Status <> ERROR_MORE_DATA;
  if Status <> 0 then
  begin
    Log(Format('RmGetList: %d', [Status]));
    Exit;
  end;
  for I := 0 to Count - 1 do
  begin
    if I > 0 then
      Result := Result + #13#10;
    C := 0;
    while (C < 256) and (Infos[I].AppName[C] <> #0) do
    begin
      Result := Result + Infos[I].AppName[C];
      C := C + 1;
    end;
  end;
end;

{ One try at closing every program that has Exe open, the way Setup does: 0 when nothing
  has it open afterwards, StatusRefused when the person was asked and said no, else the
  Restart Manager's error. Ask: ask first; it goes False once they have been asked. }
function TryClose(const Exe: String; var Ask: Boolean): Integer;
var
  Session: DWORD;
  Files: TArrayOfString;
  Names, Listed: String;
begin
  Result := 0;
  if RmStartSession(Session, 0, StringOfChar(#0, 33)) <> 0 then
    Exit;
  try
    SetArrayLength(Files, 1);
    Files[0] := Exe;
    if RmRegisterResources(Session, 1, Files, 0, 0, 0, 0) <> 0 then
      Exit;
    Names := Holders(Session);
    if Names = '' then
      Exit;
    Listed := Names;
    StringChangeEx(Listed, #13#10, ', ', True);
    Log('dove.exe is open in: ' + Listed);
    if Ask then
    begin
      Ask := False;
      if MsgBox('These programs are using dove.exe:' + #13#10#13#10 + Names + #13#10#13#10 +
        'dove closes without asking to save: unsaved changes in open files will be lost.' + #13#10#13#10 +
        'Close them and uninstall dove?', mbConfirmation, MB_YESNO) <> IDYES then
      begin
        Result := StatusRefused;
        Exit;
      end;
    end;
    Result := RmShutdown(Session, 0, 0);
    Log(Format('RmShutdown: %d', [Result]));
  finally
    RmEndSession(Session);
  end;
end;

{ Close what has dove.exe open before it is deleted. False when something still has it
  open, or when the person said not to close it: the uninstall is then called off and
  removes nothing (a silent one ends with exit code 1).

  A shutdown that ends with "no action taken" is tried again, for five seconds: Windows
  opens an exe it has not seen before for a moment after it starts (its inventory service
  does, virus scanners do), and those cannot be closed. Any other failure is final: by
  then the Restart Manager has waited some seconds for a dove that does not answer, and
  a wait like that for every retry would keep a silent uninstall going, with nothing on
  screen, for a minute. }
function CloseRunning(const Exe: String): Boolean;
var
  Ask: Boolean;
  Status: Integer;
  Started: DWORD;
begin
  Ask := not UninstallSilent;
  Started := GetTickCount;
  repeat
    Status := TryClose(Exe, Ask);
    if Status <> ERROR_FAIL_NOACTION_REBOOT then
      Break;
    Sleep(500);
  until GetTickCount - Started > 5000;
  Result := Status = 0;
  if not Result and (Status <> StatusRefused) and not UninstallSilent then
    MsgBox('dove.exe is still in use. Close the programs using it, then uninstall again.', mbError, MB_OK);
end;

{ usAppMutexCheck is the step after "Are you sure you want to remove dove?", and the last
  one that can still call the uninstall off. }
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  case CurUninstallStep of
    usAppMutexCheck:
      if not CloseRunning(ExpandConstant('{app}\dove.exe')) then
        Abort;
    usUninstall:
      begin
        SetOnPath(False);
        RemoveUserRegistrations;
      end;
  end;
end;
