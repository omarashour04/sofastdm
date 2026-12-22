; sofastdm-Setup.exe: installs the finished program for this Windows user. No admin rights needed.
; Contains the compiled app and the Chrome extension, not the app's source.
; Built by setup\build-setup.ps1:  ISCC /DAppVersion=<ver> /DExe=<path> sofastdm.iss

#ifndef Exe
  #error Run build-setup.ps1 instead of compiling this file directly
#endif
#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

[Setup]
AppId=sofastdm
AppName=sofastdm
AppVersion={#AppVersion}
AppVerName=sofastdm {#AppVersion}
AppPublisher=sofastdm
AppPublisherURL=https://github.com/omarashour04/sofastdm
DefaultDirName={autopf}\sofastdm
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=yes
DisableWelcomePage=no
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir=..\dist
OutputBaseFilename=sofastdm-Setup-{#AppVersion}
SetupIconFile=..\app\icons\icon.ico
UninstallDisplayIcon={app}\sofastdm.exe
UninstallDisplayName=sofastdm
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
; the app is closed by --quit below, which saves running downloads first
CloseApplications=no

[Tasks]
Name: "desktop"; Description: "Add a desktop shortcut"
Name: "startmenu"; Description: "Add a Start menu shortcut"
Name: "autostart"; Description: "Open sofastdm when the PC starts (it waits next to the clock)"

[Files]
Source: "{#Exe}"; DestDir: "{app}"; DestName: "sofastdm.exe"; Flags: ignoreversion
Source: "..\extension\*"; DestDir: "{app}\extension"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{autodesktop}\sofastdm"; Filename: "{app}\sofastdm.exe"; Tasks: desktop
Name: "{autoprograms}\sofastdm"; Filename: "{app}\sofastdm.exe"; Tasks: startmenu

[Registry]
; the same entry as "Start with Windows" in the app's settings, so either one can turn it off
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "sofastdm"; ValueData: """{app}\sofastdm.exe"" --hidden"; Tasks: autostart
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "sofastdm"; Flags: uninsdeletevalue
; the app's first name: both would open at startup and the old one could win
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "fast-dm"; Flags: deletevalue

[Run]
Filename: "{app}\sofastdm.exe"; Description: "Open sofastdm now"; Flags: postinstall nowait skipifsilent

[UninstallRun]
Filename: "{app}\sofastdm.exe"; Parameters: "--quit"; Flags: waituntilterminated; RunOnceId: "QuitApp"

[UninstallDelete]
Type: filesandordirs; Name: "{localappdata}\sofastdm\webview"

[Messages]
WelcomeLabel2=This installs sofastdm, a fast download manager, on this PC.%n%nIf it is already installed, this updates it. Your download list is kept, and running downloads continue afterwards.
UninstalledAll=sofastdm was removed. Your downloaded files and download list were kept.%n%nYou can also remove its extension in chrome://extensions.

[Code]
{ The window is drawn by Microsoft's WebView2, which Windows 11 includes. }
function HasWebView: Boolean;
var
  v, k: String;
begin
  k := 'Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';
  Result := (RegQueryStringValue(HKLM, 'SOFTWARE\WOW6432Node\' + k, 'pv', v) or
             RegQueryStringValue(HKCU, 'Software\' + k, 'pv', v)) and (v <> '') and (v <> '0.0.0.0');
end;

function InitializeSetup: Boolean;
begin
  Result := HasWebView;
  if not Result then
    SuppressibleMsgBox('sofastdm needs Microsoft Edge WebView2, which is missing on this PC. Install the "Evergreen Runtime" ' +
      'from Microsoft''s WebView2 page, then run this setup again.', mbError, MB_OK, IDOK);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  code: Integer;
  exe: String;
begin
  Result := '';
  exe := ExpandConstant('{app}\sofastdm.exe');
  if FileExists(exe) then Exec(exe, '--quit', '', SW_HIDE, ewWaitUntilTerminated, code);
end;

{ The finished page is built before the folder is known, so fill it in when it shows. }
procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = wpFinished then
    WizardForm.FinishedLabel.Caption := ExpandConstant('sofastdm is installed.' + #13#10#13#10 +
      'To send Chrome downloads to it: open chrome://extensions, turn on Developer mode, choose Load unpacked, and pick this folder:' + #13#10#13#10 +
      '{app}\extension');
end;
