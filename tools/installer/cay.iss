; Cay's installer: per user, no admin. tools/ci/portable_zip.py fills the folder it packs, so the installer
; and the zip hold the same files. Build:
;   ISCC /DVersion=0.1.0 /DSource=<that folder> /O<out folder> tools\installer\cay.iss

#ifndef Version
  #error Pass /DVersion=
#endif
#ifndef Source
  #error Pass /DSource=
#endif

[Setup]
; Never change it: an update finds the installed Cay by it.
AppId={{6E0B7A52-2C4D-4C0B-9C39-5D7B1B0E4CA1}
AppName=Cay
AppVersion={#Version}
AppVerName=Cay {#Version}
AppPublisher=The Cay project
AppPublisherURL=https://github.com/CoPrime69/cay
AppSupportURL=https://github.com/CoPrime69/cay/issues
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
DefaultDirName={localappdata}\Programs\Cay
DisableProgramGroupPage=yes
DisableDirPage=auto
; Cay's own single-instance mutex, so setup and uninstall ask for it to be closed first.
AppMutex=CayApp
OutputBaseFilename=cay-{#Version}-windows-x64-setup
SetupIconFile=cay.ico
UninstallDisplayIcon={app}\cay.ico
LicenseFile=..\..\LICENSE
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern

[Tasks]
Name: desktop; Description: "Put a Cay shortcut on the desktop"; Flags: unchecked

[Files]
Source: "{#Source}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs
Source: "cay.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\Cay"; Filename: "{app}\cay.exe"; IconFilename: "{app}\cay.ico"
Name: "{userdesktop}\Cay"; Filename: "{app}\cay.exe"; IconFilename: "{app}\cay.ico"; Tasks: desktop

[Registry]
; Cay writes this itself when the user lets it start with Windows; only the uninstall touches it.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "Cay"; Flags: dontcreatekey uninsdeletevalue

[Run]
Filename: "{app}\cay.exe"; Description: "Start Cay"; Flags: nowait postinstall skipifsilent

[Code]
{ The models are gigabytes and the memory is personal, so the user says whether they go too. A silent
  uninstall keeps them unless it is given /REMOVEDATA. }
procedure ForgetKey(Name: String);
var
  Code: Integer;
begin
  Exec(ExpandConstant('{sys}\cmdkey.exe'), '/delete:Cay/' + Name, '', SW_HIDE, ewWaitUntilTerminated, Code);
end;

function GivenRemoveData: Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
    if CompareText(ParamStr(I), '/REMOVEDATA') = 0 then
      Result := True;
end;

procedure CurUninstallStepChanged(Step: TUninstallStep);
var
  Data: String;
  Remove: Boolean;
begin
  if Step <> usPostUninstall then
    Exit;
  Data := ExpandConstant('{localappdata}\Cay');
  if not DirExists(Data) then
    Exit;
  Remove := GivenRemoveData;
  if not Remove and not UninstallSilent then
    Remove := MsgBox('Also delete what Cay keeps on this PC? That is the downloaded models, your settings, '
      + 'saved keys and what Cay remembers about you. It can''t be undone.', mbConfirmation,
      MB_YESNO or MB_DEFBUTTON2) = IDYES;
  if not Remove then
    Exit;
  DelTree(Data, True, True, True);
  ForgetKey('data_key');
  ForgetKey('lookup_key');
  ForgetKey('openai_key');
  ForgetKey('anthropic_key');
  ForgetKey('gemini_key');
  ForgetKey('openrouter_key');
end;
