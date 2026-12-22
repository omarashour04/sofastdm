; sofastdm-Setup.exe: installs the finished program for this Windows user. No admin rights needed.
; Contains the compiled app and the Chrome extension, not the app's source.
; Built by setup\build-setup.ps1:  ISCC /DAppVersion=<ver> /DExe=<path> sofastdm.iss

#ifndef Exe
  #error Run build-setup.ps1 instead of compiling this file directly
#endif
; A trial build (/DAppKey=sofastdm-trial) installs beside the real app without touching it
#ifndef AppKey
  #define AppKey "sofastdm"
#endif
#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

[Setup]
AppId={#AppKey}
AppName=sofastdm
AppVersion={#AppVersion}
AppVerName=sofastdm {#AppVersion}
AppPublisher=Whobuiltdis
AppPublisherURL=https://github.com/omarashour04/sofastdm
DefaultDirName={autopf}\{#AppKey}
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=yes
DisableWelcomePage=no
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir=..\dist
OutputBaseFilename={#AppKey}-Setup-{#AppVersion}
SetupIconFile=..\app\icons\icon.ico
UninstallDisplayIcon={app}\sofastdm.exe
UninstallDisplayName={#AppKey}
; the app's look: cream or plum, whichever Windows is set to, with the mascot's sunset
WizardStyle=modern dynamic windows11 hidebevels
WizardSizePercent=120,120
WizardBackColor=#fffaf2
WizardBackColorDynamicDark=#2b1438
WizardBackImageFile=art\back-light.png
WizardBackImageFileDynamicDark=art\back-dark.png
WizardBackImageOpacity=255
WizardImageFile=art\side-*.png
WizardImageFileDynamicDark=art\side-*.png
WizardSmallImageFile=art\logo-*.png
WizardSmallImageFileDynamicDark=art\logo-*.png
Compression=lzma2/max
SolidCompression=yes
; the app is closed by --quit below, which saves running downloads first
CloseApplications=no

[Tasks]
Name: "desktop"; Description: "Add a desktop shortcut"
Name: "startmenu"; Description: "Add a Start menu shortcut"
Name: "torrents"; Description: "Open magnet links and .torrent files with sofastdm"
Name: "autostart"; Description: "Open sofastdm when the PC starts (it waits next to the clock)"

[Files]
Source: "{#Exe}"; DestDir: "{app}"; DestName: "sofastdm.exe"; Flags: ignoreversion
Source: "..\extension\*"; DestDir: "{app}\extension"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{autodesktop}\{#AppKey}"; Filename: "{app}\sofastdm.exe"; Tasks: desktop
Name: "{autoprograms}\{#AppKey}"; Filename: "{app}\sofastdm.exe"; Tasks: startmenu

[Registry]
; the same entry as "Start with Windows" in the app's settings, so either one can turn it off
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "{#AppKey}"; ValueData: """{app}\sofastdm.exe"" --hidden"; Tasks: autostart
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "{#AppKey}"; Flags: uninsdeletevalue
; the app's first name: both would open at startup and the old one could win
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "fast-dm"; Flags: deletevalue
; .torrent files: Windows asks which app to use if there are several
Root: HKCU; Subkey: "Software\Classes\sofastdm.torrent"; ValueType: string; ValueData: "Torrent file"; Flags: uninsdeletekey; Tasks: torrents
Root: HKCU; Subkey: "Software\Classes\sofastdm.torrent\shell\open\command"; ValueType: string; ValueData: """{app}\sofastdm.exe"" ""%1"""; Tasks: torrents
Root: HKCU; Subkey: "Software\Classes\.torrent\OpenWithProgids"; ValueType: string; ValueName: "sofastdm.torrent"; Flags: uninsdeletevalue; Tasks: torrents
; magnet links: only if no other app has them
Root: HKCU; Subkey: "Software\Classes\magnet"; ValueType: string; ValueData: "URL:Magnet link"; Flags: uninsdeletekey; Tasks: torrents; Check: MagnetFree
Root: HKCU; Subkey: "Software\Classes\magnet"; ValueType: string; ValueName: "URL Protocol"; Tasks: torrents; Check: MagnetFree
Root: HKCU; Subkey: "Software\Classes\magnet\shell\open\command"; ValueType: string; ValueData: """{app}\sofastdm.exe"" ""%1"""; Tasks: torrents; Check: MagnetFree
; made by the app, for its notifications
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\{#AppKey}"; ValueType: none; Flags: dontcreatekey uninsdeletekey

[Run]
Filename: "{app}\sofastdm.exe"; Description: "Open sofastdm now"; Flags: postinstall nowait skipifsilent

[UninstallRun]
Filename: "{app}\sofastdm.exe"; Parameters: "--quit"; Flags: waituntilterminated; RunOnceId: "QuitApp"

[UninstallDelete]
Type: filesandordirs; Name: "{localappdata}\{#AppKey}\webview"
Type: filesandordirs; Name: "{localappdata}\{#AppKey}\update"

[Messages]
WelcomeLabel1=Welcome to sofastdm
WelcomeLabel2=This installs sofastdm, a fast download manager, on this PC.%n%nIf it is already installed, this updates it. Your download list is kept, and running downloads continue afterwards.
FinishedHeadingLabel=sofastdm is ready
FinishedLabel=Paste a link into sofastdm, or click a download in Chrome.%n%nClosing its window keeps downloads going. To quit, right-click its icon next to the clock.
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

{ True if magnet links are unclaimed, or already ours from an earlier setup. Asked once, before anything is written. }
var
  MagnetAsked, MagnetIsFree: Boolean;
function MagnetFree: Boolean;
var
  c: String;
begin
  if not MagnetAsked then begin
    MagnetAsked := True;
    MagnetIsFree := not RegQueryStringValue(HKCR, 'magnet\shell\open\command', '', c) or (c = '') or (Pos('sofastdm.exe', c) > 0);
  end;
  Result := MagnetIsFree;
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

{ --- The Chrome page, shown right after installing --- }

var
  Address, Folder: TNewEdit;
  ChromePageID: Integer;

procedure CopyFrom(Box: TNewEdit; Button: TObject);
begin
  Box.SelectAll;
  SendMessage(Box.Handle, $0301, 0, 0);  { WM_COPY }
  TNewButton(Button).Caption := 'Copied';
end;

procedure CopyAddress(Sender: TObject);
begin
  CopyFrom(Address, Sender);
end;

procedure CopyFolder(Sender: TObject);
begin
  CopyFrom(Folder, Sender);
end;

{ Adds one numbered step and returns where the next one starts. }
function Step(Page: TWizardPage; Number, Text: String; Top: Integer): Integer;
var
  n, t: TNewStaticText;
begin
  n := TNewStaticText.Create(Page);
  n.Parent := Page.Surface;
  n.Top := Top;
  n.Font.Name := 'Bahnschrift';
  n.Font.Size := 14;
  n.Font.Style := [fsBold];
  n.Caption := Number;

  t := TNewStaticText.Create(Page);
  t.Parent := Page.Surface;
  t.AutoSize := False;
  t.WordWrap := True;
  t.Left := ScaleX(28);
  t.Top := Top + ScaleY(4);
  t.Width := Page.SurfaceWidth - t.Left;
  t.Caption := Text;
  t.AdjustHeight;
  Result := t.Top + t.Height + ScaleY(8);
end;

function CopyRow(Page: TWizardPage; Value: String; Top: Integer; Click: TNotifyEvent; var Box: TNewEdit): Integer;
var
  b: TNewButton;
begin
  b := TNewButton.Create(Page);
  b.Parent := Page.Surface;
  b.Caption := 'Copy';
  b.Width := ScaleX(80);
  b.Height := ScaleY(25);
  b.Left := Page.SurfaceWidth - b.Width;
  b.Top := Top;
  b.OnClick := Click;

  Box := TNewEdit.Create(Page);
  Box.Parent := Page.Surface;
  Box.ReadOnly := True;
  Box.Text := Value;
  Box.Left := ScaleX(28);
  Box.Top := Top + ScaleY(1);
  Box.Width := b.Left - Box.Left - ScaleX(8);
  Result := Top + b.Height + ScaleY(12);
end;

{ The wizard's style picks the text colour unless told not to. }
procedure WhiteText(L: TNewStaticText);
begin
  L.StyleElements := L.StyleElements - [seFont];
  L.Font.Color := clWhite;
end;

procedure InitializeWizard;
var
  Page: TWizardPage;
  By: TNewStaticText;
  y: Integer;
begin
  WizardForm.WelcomeLabel1.Font.Name := 'Bahnschrift';
  WizardForm.WelcomeLabel1.Font.Size := 20;
  WizardForm.FinishedHeadingLabel.Font.Name := 'Bahnschrift';
  WizardForm.FinishedHeadingLabel.Font.Size := 20;
  WizardForm.PageNameLabel.Font.Name := 'Bahnschrift';
  WizardForm.PageNameLabel.Font.Size := 13;
  { headings sit on the sunset }
  WhiteText(WizardForm.WelcomeLabel1);
  WhiteText(WizardForm.FinishedHeadingLabel);
  WhiteText(WizardForm.PageNameLabel);
  WhiteText(WizardForm.PageDescriptionLabel);
  { the larger heading needs a taller line, in step with the text under it }
  WizardForm.PageNameLabel.Left := WizardForm.PageDescriptionLabel.Left;
  WizardForm.PageNameLabel.Top := ScaleY(6);
  WizardForm.PageNameLabel.Height := ScaleY(24);
  WizardForm.PageDescriptionLabel.Top := ScaleY(32);

  By := TNewStaticText.Create(WizardForm);
  By.Parent := WizardForm.WelcomePage;
  By.Caption := 'by Whobuiltdis';
  By.Left := WizardForm.WelcomeLabel1.Left;
  By.Top := WizardForm.WelcomePage.Height - By.Height - ScaleY(16);
  By.Anchors := [akLeft, akBottom];

  Page := CreateCustomPage(wpInfoAfter, 'Add sofastdm to Chrome',
    'Do this once, and the files you download in Chrome go to sofastdm.');
  ChromePageID := Page.ID;
  y := Step(Page, '1', 'Copy this address, paste it into Chrome''s address bar and press Enter.', 0);
  y := CopyRow(Page, 'chrome://extensions', y, @CopyAddress, Address);
  y := Step(Page, '2', 'Turn on Developer mode, at the top right of that page.', y);
  y := Step(Page, '3', 'Click Load unpacked, at the top left. Paste this folder into the Folder box and click Select Folder.', y);
  y := CopyRow(Page, '', y, @CopyFolder, Folder);
  y := Step(Page, '4', 'Done when sofastdm appears in the list. To keep its button in view, click the puzzle piece in Chrome''s toolbar, then the pin.', y);
  Step(Page, '', 'Using Edge? It works the same way, from edge://extensions.', y);
end;

{ The install folder isn't known yet when the page is created. }
procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = ChromePageID then Folder.Text := ExpandConstant('{app}\extension');
end;
