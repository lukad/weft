; Inno Setup script for the Weft installer. packaging/windows/package.ps1 runs it:
;   iscc /DVersion=0.1.0 /DOutputDir=<dir> packaging\windows\weft.iss
; NumericVersion is the x.y.z part for the file version and defaults to Version.
; Paths are relative to this file. It expects target\release\weft.exe and
; target\icon\weft.ico (from `cargo xtask icons`).

#ifndef Version
  #error Pass the version with /DVersion=x.y.z
#endif
#ifndef NumericVersion
  #define NumericVersion Version
#endif
#ifndef OutputDir
  #define OutputDir "..\..\target\dist"
#endif
#define Root "..\.."

[Setup]
; Never change the AppId: upgrades and the uninstaller find Weft by it.
AppId={{A5522DA2-4176-4358-842E-0A7EDBCC1930}
AppName=Weft
AppVersion={#Version}
AppVerName=Weft {#Version}
AppPublisher=The Weft contributors
AppPublisherURL=https://github.com/lukad/weft
AppSupportURL=https://github.com/lukad/weft/issues
AppUpdatesURL=https://github.com/lukad/weft/releases
VersionInfoVersion={#NumericVersion}
DefaultDirName={autopf}\Weft
DefaultGroupName=Weft
DisableProgramGroupPage=yes
; Per-user by default, so no admin prompt. The first page offers all users.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir={#OutputDir}
OutputBaseFilename=Weft-{#Version}-windows-x64-setup
SetupIconFile={#Root}\target\icon\weft.ico
UninstallDisplayIcon={app}\weft.exe
UninstallDisplayName=Weft
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
ChangesAssociations=yes
; Tells running programs, Explorer among them, that PATH changed.
ChangesEnvironment=yes
CloseApplications=yes

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "assocvcd"; Description: "Open .vcd waveforms with Weft"; GroupDescription: "File associations:"
Name: "assocfst"; Description: "Open .fst waveforms with Weft"; GroupDescription: "File associations:"
Name: "assocghw"; Description: "Open .ghw waveforms with Weft"; GroupDescription: "File associations:"
Name: "assocweft"; Description: "Open .weft views with Weft"; GroupDescription: "File associations:"
Name: "addtopath"; Description: "Add the weft command to PATH"; GroupDescription: "Command line:"

[Files]
Source: "{#Root}\target\release\weft.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Root}\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Root}\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Root}\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Weft"; Filename: "{app}\weft.exe"
Name: "{autodesktop}\Weft"; Filename: "{app}\weft.exe"; Tasks: desktopicon

[Registry]
; HKA is HKCU for a per-user install and HKLM for an all-users one.
; Weft shows up under "Open with" for every type in any case.
Root: HKA; Subkey: "Software\Classes\Applications\weft.exe"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "Weft"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\Applications\weft.exe\SupportedTypes"; ValueType: string; ValueName: ".vcd"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\weft.exe\SupportedTypes"; ValueType: string; ValueName: ".fst"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\weft.exe\SupportedTypes"; ValueType: string; ValueName: ".ghw"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\weft.exe\SupportedTypes"; ValueType: string; ValueName: ".weft"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\weft.exe\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\weft.exe"" ""%1"""

Root: HKA; Subkey: "Software\Classes\Weft.vcd"; ValueType: string; ValueName: ""; ValueData: "Value Change Dump"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\Weft.vcd\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\weft.exe,0"
Root: HKA; Subkey: "Software\Classes\Weft.vcd\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\weft.exe"" ""%1"""
Root: HKA; Subkey: "Software\Classes\.vcd\OpenWithProgids"; ValueType: string; ValueName: "Weft.vcd"; ValueData: ""; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.vcd"; ValueType: string; ValueName: ""; ValueData: "Weft.vcd"; Flags: uninsdeletevalue; Tasks: assocvcd

Root: HKA; Subkey: "Software\Classes\Weft.fst"; ValueType: string; ValueName: ""; ValueData: "Fast Signal Trace"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\Weft.fst\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\weft.exe,0"
Root: HKA; Subkey: "Software\Classes\Weft.fst\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\weft.exe"" ""%1"""
Root: HKA; Subkey: "Software\Classes\.fst\OpenWithProgids"; ValueType: string; ValueName: "Weft.fst"; ValueData: ""; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.fst"; ValueType: string; ValueName: ""; ValueData: "Weft.fst"; Flags: uninsdeletevalue; Tasks: assocfst

Root: HKA; Subkey: "Software\Classes\Weft.ghw"; ValueType: string; ValueName: ""; ValueData: "GHDL Waveform"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\Weft.ghw\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\weft.exe,0"
Root: HKA; Subkey: "Software\Classes\Weft.ghw\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\weft.exe"" ""%1"""
Root: HKA; Subkey: "Software\Classes\.ghw\OpenWithProgids"; ValueType: string; ValueName: "Weft.ghw"; ValueData: ""; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.ghw"; ValueType: string; ValueName: ""; ValueData: "Weft.ghw"; Flags: uninsdeletevalue; Tasks: assocghw

Root: HKA; Subkey: "Software\Classes\Weft.view"; ValueType: string; ValueName: ""; ValueData: "Weft View"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\Weft.view\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\weft.exe,0"
Root: HKA; Subkey: "Software\Classes\Weft.view\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\weft.exe"" ""%1"""
Root: HKA; Subkey: "Software\Classes\.weft\OpenWithProgids"; ValueType: string; ValueName: "Weft.view"; ValueData: ""; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.weft"; ValueType: string; ValueName: ""; ValueData: "Weft.view"; Flags: uninsdeletevalue; Tasks: assocweft

[Run]
Filename: "{app}\weft.exe"; Description: "{cm:LaunchProgram,Weft}"; Flags: nowait postinstall skipifsilent
; Weft updates itself by running this installer silently with /LAUNCH=1, which
; starts the new version once it is in place.
Filename: "{app}\weft.exe"; Flags: nowait runasoriginaluser; Check: LaunchRequested

[Code]
function LaunchRequested: Boolean;
begin
  Result := ExpandConstant('{param:LAUNCH|0}') = '1';
end;

// PATH holds {app} while the addtopath task is on: the user's PATH for a
// per-user install, the system's for an all-users one. Code rather than a
// [Registry] entry, so the folder is never added twice, an empty PATH gets
// no stray semicolon, and a reinstall without the task takes it out again.
const
  UserEnvironment = 'Environment';
  SystemEnvironment = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';

function EnvironmentRoot: Integer;
begin
  if IsAdminInstallMode then
    Result := HKEY_LOCAL_MACHINE
  else
    Result := HKEY_CURRENT_USER;
end;

function EnvironmentKey: String;
begin
  if IsAdminInstallMode then
    Result := SystemEnvironment
  else
    Result := UserEnvironment;
end;

// Path without Dir and without empty entries. Case and a trailing backslash
// do not count.
function WithoutDir(Path, Dir: String): String;
var
  Rest, Part: String;
  I: Integer;
begin
  Result := '';
  Rest := Path + ';';
  while Rest <> '' do
  begin
    I := Pos(';', Rest);
    Part := Copy(Rest, 1, I - 1);
    Delete(Rest, 1, I);
    if (Part <> '') and (CompareText(RemoveBackslashUnlessRoot(Part), RemoveBackslashUnlessRoot(Dir)) <> 0) then
    begin
      if Result <> '' then
        Result := Result + ';';
      Result := Result + Part;
    end;
  end;
end;

procedure SetDirInPath(Dir: String; Wanted: Boolean);
var
  Path: String;
begin
  if not RegQueryStringValue(EnvironmentRoot, EnvironmentKey, 'Path', Path) then
  begin
    if not Wanted then
      exit;
    Path := '';
  end;
  Path := WithoutDir(Path, Dir);
  if Wanted then
  begin
    if Path <> '' then
      Path := Path + ';';
    Path := Path + Dir;
  end;
  RegWriteExpandStringValue(EnvironmentRoot, EnvironmentKey, 'Path', Path);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    SetDirInPath(ExpandConstant('{app}'), WizardIsTaskSelected('addtopath'));
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    SetDirInPath(ExpandConstant('{app}'), False);
end;
