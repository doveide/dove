; dove's Windows installer, for Inno Setup 6.3 or newer. bundle-windows.ps1 compiles it:
;   ISCC /DAppVersion=0.1.0 /DSourceExe=C:\...\dove.exe /DOutputDir=C:\...\target\windows dove.iss
; and adds /DSigned with /Sdovesign=<command> when the release is signed.
;
; It installs dove.exe alone, for all users. dove relaunches itself as administrator on every
; start (crates/dove/src/elevate.rs), so the exe must sit where only an administrator can
; replace it: Program Files, never a per-user folder.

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
    Path := '';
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

{ Setup closes a running dove through CloseApplications; the uninstaller has no such
  setting, so it asks the Restart Manager itself. A dove.exe still running could not be
  deleted, and the uninstall would leave it behind. }
function RmStartSession(var Session: DWORD; Flags: DWORD; Key: String): DWORD;
  external 'RmStartSession@rstrtmgr.dll stdcall delayload';
function RmRegisterResources(Session: DWORD; FileCount: UINT; Files: TArrayOfString;
  ApplicationCount: UINT; Applications: DWORD; ServiceCount: UINT; Services: DWORD): DWORD;
  external 'RmRegisterResources@rstrtmgr.dll stdcall delayload';
function RmGetList(Session: DWORD; var Needed: UINT; var Count: UINT; Processes: DWORD;
  var RebootReasons: DWORD): DWORD;
  external 'RmGetList@rstrtmgr.dll stdcall delayload';
function RmShutdown(Session: DWORD; Flags: DWORD; StatusCallback: DWORD): DWORD;
  external 'RmShutdown@rstrtmgr.dll stdcall delayload';
function RmEndSession(Session: DWORD): DWORD;
  external 'RmEndSession@rstrtmgr.dll stdcall delayload';

{ One try at closing every program that has Exe open, the way Setup does. True when
  nothing has it open afterwards. With Ask the person is asked first, and Refused says
  they answered no. }
function CloseRunningOnce(const Exe: String; Ask: Boolean; var Refused: Boolean): Boolean;
var
  Session, RebootReasons, Status: DWORD;
  Needed, Count: UINT;
  Files: TArrayOfString;
begin
  Result := True;
  if RmStartSession(Session, 0, StringOfChar(#0, 33)) <> 0 then
    Exit;
  try
    SetArrayLength(Files, 1);
    Files[0] := Exe;
    if RmRegisterResources(Session, 1, Files, 0, 0, 0, 0) <> 0 then
      Exit;
    Count := 0;
    if RmGetList(Session, Needed, Count, 0, RebootReasons) <> ERROR_MORE_DATA then
      Exit;
    Log(Format('%d running from %s', [Needed, Exe]));
    Result := False;
    if Ask and (MsgBox('dove is running. Close it and uninstall?', mbConfirmation, MB_YESNO) <> IDYES) then
    begin
      Refused := True;
      Exit;
    end;
    Status := RmShutdown(Session, 0, 0);
    Log(Format('RmShutdown: %d', [Status]));
    Result := Status = 0;
  finally
    RmEndSession(Session);
  end;
end;

{ Close dove before its exe is deleted. False when it is still running afterwards, or when
  the person said not to close it. Several tries: Windows opens an exe it has not seen
  before for a moment after it starts (its inventory service does, virus scanners do), and
  while that lasts the Restart Manager's shutdown fails. }
function CloseRunning(const Exe: String): Boolean;
var
  Attempt: Integer;
  Refused: Boolean;
begin
  Refused := False;
  for Attempt := 1 to 10 do
  begin
    Result := CloseRunningOnce(Exe, (Attempt = 1) and not UninstallSilent, Refused);
    if Result or Refused then
      Exit;
    Sleep(500);
  end;
  if not UninstallSilent then
    MsgBox('dove is still running. Close it, then uninstall again.', mbError, MB_OK);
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
      SetOnPath(False);
  end;
end;
