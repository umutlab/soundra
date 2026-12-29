; Built by build.ps1 with Inno Setup 6.
#define Exe "..\build\app\Soundra.exe"

[Setup]
AppId=io.github.umutlab.soundra
AppName=Soundra
AppVersion={#GetVersionNumbersString(Exe)}
VersionInfoVersion={#GetVersionNumbersString(Exe)}
AppPublisher=umutlab
AppPublisherURL=https://github.com/umutlab/soundra
UninstallDisplayIcon={app}\Soundra.exe
SetupIconFile=..\src\Soundra\icon.ico
; Fixed, because the microphone effect always lives here and only administrators may write to it.
DefaultDirName={commonpf64}\Soundra
DisableDirPage=yes
UsePreviousAppDir=no
DisableProgramGroupPage=yes
PrivilegesRequired=admin
; The effect must match Windows itself, so not on Arm.
ArchitecturesAllowed=x64os
ArchitecturesInstallIn64BitMode=x64os
MinVersion=10.0.17763
AppMutex=SoundraRunning
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
OutputDir=..\build
OutputBaseFilename=Soundra-Setup

[Languages]
Name: tr; MessagesFile: compiler:Languages\Turkish.isl

[Tasks]
Name: desktop; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: ..\build\app\*; DestDir: {app}; Excludes: *.pdb; Flags: ignoreversion recursesubdirs
Source: licenses.txt; DestDir: {app}; Flags: ignoreversion

[Icons]
Name: {autoprograms}\Soundra; Filename: {app}\Soundra.exe
Name: {autodesktop}\Soundra; Filename: {app}\Soundra.exe; Tasks: desktop

[Run]
Filename: {app}\Soundra.exe; Description: "{cm:LaunchProgram,Soundra}"; Flags: postinstall nowait skipifsilent

[UninstallDelete]
; Normally gone already, but Windows can hold it for a moment after disconnecting.
Type: files; Name: {app}\soundra_apo.dll

[Code]
const
  NeedsRestart = 12; // Failure.AudioService in MicrophoneSetup.cs

function Connected: Boolean;
begin
  Result := FileExists(ExpandConstant('{app}\backup.json')) or
    RegKeyExists(HKLM64, 'SOFTWARE\Classes\CLSID\{7C1F0B52-93D4-4E0A-A6A7-5E9D2B8F4C31}');
end;

// The microphone must be put back while the program that can do so still exists.
procedure Disconnect;
var
  Code: Integer;
begin
  if not Exec(ExpandConstant('{app}\Soundra.exe'), '--uninstall-effect', '', SW_HIDE, ewWaitUntilTerminated, Code) then
    Code := 1;
  if Code = NeedsRestart then
    SuppressibleMsgBox('Mikrofon ayarların eski haline döndü. Sesin geri gelmesi için bilgisayarı yeniden başlat.',
      mbInformation, MB_OK, IDOK)
  else if Code <> 0 then
  begin
    SuppressibleMsgBox('Mikrofon ayarları eski haline döndürülemedi, bu yüzden Soundra kaldırılmadı.' + #13#10#13#10 +
      'Bilgisayarı yeniden başlatıp tekrar dene.', mbError, MB_OK, IDOK);
    Abort;
  end;
end;

procedure DeleteSounds;
var
  Folder: String;
begin
  Folder := ExpandConstant('{localappdata}\io.github.umutlab.soundra');
  if DirExists(Folder) and (SuppressibleMsgBox('Eklediğin sesler ve ayarların da silinsin mi?' + #13#10#13#10 +
    'Bu geri alınamaz. Soundra''yı yeniden kurabilirsen Hayır''ı seç.',
    mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES) then
    DelTree(Folder, True, True, True);
end;

procedure CurUninstallStepChanged(Step: TUninstallStep);
begin
  if (Step = usUninstall) and Connected then Disconnect;
  if Step = usPostUninstall then DeleteSounds;
end;
