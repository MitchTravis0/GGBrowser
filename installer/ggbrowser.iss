; Makes GGBrowser-Setup.exe. Run installer/build.ps1, which passes Programs, Version and Out.
;
; The app and the program that sets up search go to Program Files\GGBrowser\App. That program puts its
; own copy into Program Files\GGBrowser and registers it, exactly as the app's "Set up search" does.
; Trial makes a setup for tests that needs no administrator and never touches the service.

#define Service "SYSTEM\CurrentControlSet\Services\ggbrowser"
; The hidden window of the app that waits for the shortcut to search from anywhere.
#ifdef Trial
  #define Waiting "GGBrowserTrial shortcut"
#else
  #define Waiting "GGBrowser shortcut"
#endif

[Setup]
#ifdef Trial
AppId=GGBrowserTrial
AppName=GGBrowser trial
PrivilegesRequired=lowest
DefaultDirName={localappdata}\GGBrowserTrial\App
#else
; Never change this: Windows knows the installed app by it.
AppId={{6E0B2C53-3C0B-4B0E-9B6A-7E1F6A1C5D42}
AppName=GGBrowser
PrivilegesRequired=admin
DefaultDirName={autopf}\GGBrowser\App
; The service must not lie in a folder that others can write to.
DisableDirPage=yes
UsePreviousAppDir=no
#endif
AppVersion={#Version}
AppPublisher=GGBrowser
AppPublisherURL=https://github.com/MitchTravis0/GGBrowser
AppSupportURL=https://github.com/MitchTravis0/GGBrowser/issues
VersionInfoVersion={#Version}
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
DisableProgramGroupPage=yes
DisableReadyPage=yes
WizardStyle=modern
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\GGBrowser.exe
UninstallDisplayName={#SetupSetting("AppName")}
CloseApplications=yes
RestartApplications=no
OutputDir={#Out}
OutputBaseFilename=GGBrowser-Setup
Compression=lzma2/max
SolidCompression=yes

[Tasks]
Name: search; Description: "Set up fast &search. A small service lists the names of the files on this PC's drives. Nothing leaves this PC."; Check: IsFirstTime
Name: desktop; Description: "Add an icon to the &desktop"; Flags: unchecked

[Files]
Source: "{#Programs}\ggb-app.exe"; DestDir: "{app}"; DestName: "GGBrowser.exe"; Flags: ignoreversion
Source: "{#Programs}\ggb-service.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "{#Out}\THIRD-PARTY.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#SetupSetting("AppName")}"; Filename: "{app}\GGBrowser.exe"
Name: "{autodesktop}\{#SetupSetting("AppName")}"; Filename: "{app}\GGBrowser.exe"; Tasks: desktop

#ifndef Trial
[Registry]
; Only takes it away again: the app adds it when someone turns the shortcut on.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "GGBrowser"; Flags: dontcreatekey uninsdeletevalue
#endif

[Run]
Filename: "{app}\GGBrowser.exe"; Description: "Open GGBrowser"; Flags: postinstall nowait skipifsilent
; After an update from the app, which has just been closed for it. Not as administrator.
Filename: "{app}\GGBrowser.exe"; Flags: nowait runasoriginaluser skipifnotsilent; Check: IsUpdateFromApp

[Code]
var
  HadApp: Boolean;

function HasService: Boolean;
begin
#ifdef Trial
  Result := False;
#else
  Result := RegKeyExists(HKLM, '{#Service}');
#endif
end;

{ An update neither asks about search again nor sets it up for someone who removed it. }
function IsFirstTime: Boolean;
begin
  Result := not HadApp and not HasService;
end;

{ The program can't be replaced while it waits for the shortcut. The app starts it again. }
procedure StopWaiting;
var
  Tries: Integer;
begin
  Tries := 0;
  while (FindWindowByWindowName('{#Waiting}') <> 0) and (Tries < 50) do
  begin
    if Tries = 0 then
      PostMessage(FindWindowByWindowName('{#Waiting}'), 16, 0, 0);  { WM_CLOSE }
    Sleep(100);
    Tries := Tries + 1;
  end;
  { The window goes a moment before the program does. }
  if Tries > 0 then
    Sleep(300);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopWaiting;
  Result := '';
end;

function IsUpdateFromApp: Boolean;
begin
  Result := ExpandConstant('{param:REOPEN|0}') = '1';
end;

function InitializeSetup: Boolean;
begin
  HadApp := RegKeyExists(HKA, 'Software\Microsoft\Windows\CurrentVersion\Uninstall\' +
    ExpandConstant('{#emit SetupSetting("AppId")}_is1'));
  Result := True;
end;

function RunService(const Word: String): Boolean;
var
  Code: Integer;
begin
  Result := Exec(ExpandConstant('{app}\ggb-service.exe'), Word, '', SW_HIDE, ewWaitUntilTerminated, Code)
    and (Code = 0);
  if not Result then
    Log(Format('ggb-service %s ended with %d', [Word, Code]));
end;

procedure CurStepChanged(Step: TSetupStep);
begin
  if (Step = ssPostInstall) and (WizardIsTaskSelected('search') or HasService) then
  begin
    WizardForm.StatusLabel.Caption := 'Setting up search...';
    if not RunService('install') then
      SuppressibleMsgBox('GGBrowser is installed, but search could not be set up.' + #13#10#13#10 +
        'You can browse, and try again from the app: press Ctrl+K and choose "Set up or update search". ' +
        'It also tells you the reason.', mbError, MB_OK, IDOK);
  end;
end;

procedure CurUninstallStepChanged(Step: TUninstallStep);
begin
  if Step = usUninstall then
    StopWaiting;
  { Takes its lists of files away too. }
  if (Step = usUninstall) and HasService and not RunService('remove') then
    SuppressibleMsgBox('The search service could not be removed completely. ' +
      'Restart the PC, install GGBrowser again and then remove it once more.', mbError, MB_OK, IDOK);
  { Only goes if it is empty. }
  if Step = usPostUninstall then
    RemoveDir(ExtractFileDir(ExpandConstant('{app}')));
end;
