; Inno Setup 6 script for Continual Intelligence Veritas IDE (Per-User, No Admin Required)
#define MyAppName "Veritas IDE"
#define MyAppVersion "1.0.4"
#define MyAppPublisher "Continual Intelligence"
#define MyAppExeName "veritas-ide.exe"

[Setup]
AppId={{8F6C3E1A-5B2D-4C94-9E71-3F9B2D1A7C01}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={localappdata}\VeritasIDE
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
OutputDir=..\release-bundle
OutputBaseFilename=VeritasIDE-Setup
Compression=lzma
SolidCompression=yes
WizardStyle=modern
ChangesEnvironment=yes

[Files]
Source: "..\target\release\veritas-ide.exe"; DestDir: "{app}\bin"; Flags: ignoreversion
Source: "uninstall.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "INSTALL.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\{#MyAppName}"; Filename: "powershell.exe"; Parameters: "-NoExit -Command ""& '{app}\bin\{#MyAppExeName}' repl"""; WorkingDir: "{%USERPROFILE}"

[Registry]
Root: HKCU; Subkey: "Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}\bin"; Check: NeedsAddPath(ExpandConstant('{app}\bin'))

[Run]
Filename: "{app}\bin\{#MyAppExeName}"; Parameters: "setup --global"; Description: "Run Veritas IDE Setup Wizard (configure provider & data-sharing preference)"; Flags: postinstall nowait skipifsilent

[Code]
function NeedsAddPath(Param: string): boolean;
var
  OrigPath: string;
begin
  if not RegQueryStringValue(HKEY_CURRENT_USER, 'Environment', 'Path', OrigPath) then
  begin
    Result := True;
    exit;
  end;
  Result := Pos(';' + UpperCase(Param) + ';', ';' + UpperCase(OrigPath) + ';') = 0;
end;
