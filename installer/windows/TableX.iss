; Windows installer (Inno Setup 6). Built by `cargo app` on Windows:
;   iscc /DAppVersion=0.1.0 /DSourceExe=..\..\target\release\tablex.exe installer\windows\TableX.iss
; Installs per user (no administrator prompt), so the in-app updater can run
; the next version's installer silently:
;   TableX-Setup-<v>.exe /SILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef SourceExe
  #define SourceExe "..\..\target\release\tablex.exe"
#endif

[Setup]
AppId={{6C1E3B0A-7F2D-4D57-9B1E-7A51EAB1E0C4}
AppName=TableX
AppVersion={#AppVersion}
AppVerName=TableX {#AppVersion}
AppPublisher=TableX
AppPublisherURL=https://github.com/GuilhermePeritto/TableX
AppUpdatesURL=https://github.com/GuilhermePeritto/TableX/releases
DefaultDirName={localappdata}\Programs\TableX
DisableProgramGroupPage=yes
DisableDirPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\..\dist
OutputBaseFilename=TableX-Setup-{#AppVersion}
SetupIconFile=..\..\app\assets\icon\TableX.ico
UninstallDisplayIcon={app}\TableX.exe
UninstallDisplayName=TableX
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=force
RestartApplications=no

[Languages]
Name: "ptbr"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "TableX.exe"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\TableX"; Filename: "{app}\TableX.exe"
Name: "{userdesktop}\TableX"; Filename: "{app}\TableX.exe"; Tasks: desktopicon

[Run]
; Interactive install: "Abrir o TableX" checkbox on the last page.
Filename: "{app}\TableX.exe"; Description: "{cm:LaunchProgram,TableX}"; Flags: nowait postinstall skipifsilent
; Silent install (in-app update): reopen right away.
Filename: "{app}\TableX.exe"; Flags: nowait; Check: WizardSilent

[UninstallDelete]
Type: filesandordirs; Name: "{userappdata}\TableX\updates"
