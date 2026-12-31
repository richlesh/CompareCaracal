; CompareCaracal — Inno Setup installer
; -----------------------------------------------------------------------------
; Builds a single Setup.exe that installs the GUI app to Program Files and
; creates Start Menu (and optional desktop) shortcuts. A matching uninstaller
; reverses all of it.
;
; Invoked by CI as:
;   iscc /DAppVersion=X.Y.Z /DArch=<x64|arm64> /DSourceDir=<dir> comparecaracal.iss
; where <dir> contains comparecaracal-gui.exe.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef Arch
  #define Arch "x64"
#endif
#ifndef SourceDir
  #define SourceDir "..\..\target\release"
#endif

#define AppName "CompareCaracal"
#define AppPublisher "Glowing Cat Software"
#define AppURL "https://glowingcat.com/CompareCaracal.html"
#define GuiExe "comparecaracal-gui.exe"
#define CliExe "comparecaracal.exe"

[Setup]
AppId={{E7C0620A-FC2B-4CEC-B664-578A1C24824C}}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
; Per-user install by default (no admin needed); the user may elect an
; all-users install, which elevates.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog commandline
DisableProgramGroupPage=yes
LicenseFile=..\..\LICENSE
SetupIconFile=..\..\gui\src\resources\app_icon.ico
UninstallDisplayIcon={app}\{#GuiExe}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
OutputDir=.
OutputBaseFilename=CompareCaracal-{#Arch}-Setup
#if Arch == "arm64"
ArchitecturesAllowed=arm64
ArchitecturesInstallIn64BitMode=arm64
#else
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
#endif

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; \
  GroupDescription: "Additional shortcuts:"; Flags: unchecked
Name: "shellmenu"; Description: "Add &Open With CompareCaracal, Select Left to Compare and Compare with Selected to the Explorer right-click menu"; \
  GroupDescription: "Explorer integration:"
Name: "addtopath"; Description: "Add the &command-line tool (comparecaracal) to PATH"; \
  GroupDescription: "Command line:"; Flags: unchecked

[Files]
Source: "{#SourceDir}\{#GuiExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\{#CliExe}"; DestDir: "{app}"; Flags: ignoreversion

[Registry]
; Explorer right-click verb for files and folders. With MultiSelectModel=Player
; Explorer starts one process for a multi-selection and passes the items as
; %1 and %2; the app compares the first two. Removed again on uninstall.
Root: HKA; Subkey: "Software\Classes\*\shell\CompareCaracal"; ValueType: string; \
  ValueData: "Open With {#AppName}"; Flags: uninsdeletekey; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\*\shell\CompareCaracal"; ValueType: string; \
  ValueName: "Icon"; ValueData: """{app}\{#GuiExe}"""; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\*\shell\CompareCaracal"; ValueType: string; \
  ValueName: "MultiSelectModel"; ValueData: "Player"; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\*\shell\CompareCaracal\command"; ValueType: string; \
  ValueData: """{app}\{#GuiExe}"" ""%1"" ""%2"""; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\CompareCaracal"; ValueType: string; \
  ValueData: "Open With {#AppName}"; Flags: uninsdeletekey; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\CompareCaracal"; ValueType: string; \
  ValueName: "Icon"; ValueData: """{app}\{#GuiExe}"""; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\CompareCaracal"; ValueType: string; \
  ValueName: "MultiSelectModel"; ValueData: "Player"; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\CompareCaracal\command"; ValueType: string; \
  ValueData: """{app}\{#GuiExe}"" ""%1"" ""%2"""; Tasks: shellmenu

; Two-step compare for any two items. Explorer starts one process per selected
; item (or hides the verb) when a verb does not handle multi-select, so the
; first item is remembered by `comparecaracal pick` (in
; %LOCALAPPDATA%\CompareCaracal\pick.txt) and the second one opens the GUI.
; shortcut: classic verbs on the console CLI show a console window briefly, and
; sit under "Show more options" on Windows 11. A modern IExplorerCommand needs a
; COM DLL and package identity; upgrade if that is wanted.
Root: HKA; Subkey: "Software\Classes\*\shell\CompareCaracalSelectLeft"; ValueType: string; \
  ValueData: "Select Left to Compare"; Flags: uninsdeletekey; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\*\shell\CompareCaracalSelectLeft"; ValueType: string; \
  ValueName: "Icon"; ValueData: """{app}\{#GuiExe}"""; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\*\shell\CompareCaracalSelectLeft\command"; ValueType: string; \
  ValueData: """{app}\{#CliExe}"" pick ""%1"""; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\*\shell\CompareCaracalCompareWith"; ValueType: string; \
  ValueData: "Compare with Selected"; Flags: uninsdeletekey; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\*\shell\CompareCaracalCompareWith"; ValueType: string; \
  ValueName: "Icon"; ValueData: """{app}\{#GuiExe}"""; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\*\shell\CompareCaracalCompareWith\command"; ValueType: string; \
  ValueData: """{app}\{#CliExe}"" pick --compare ""%1"""; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\CompareCaracalSelectLeft"; ValueType: string; \
  ValueData: "Select Left to Compare"; Flags: uninsdeletekey; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\CompareCaracalSelectLeft"; ValueType: string; \
  ValueName: "Icon"; ValueData: """{app}\{#GuiExe}"""; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\CompareCaracalSelectLeft\command"; ValueType: string; \
  ValueData: """{app}\{#CliExe}"" pick ""%1"""; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\CompareCaracalCompareWith"; ValueType: string; \
  ValueData: "Compare with Selected"; Flags: uninsdeletekey; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\CompareCaracalCompareWith"; ValueType: string; \
  ValueName: "Icon"; ValueData: """{app}\{#GuiExe}"""; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\CompareCaracalCompareWith\command"; ValueType: string; \
  ValueData: """{app}\{#CliExe}"" pick --compare ""%1"""; Tasks: shellmenu

; Per-user PATH entry (only when the task is chosen and not already present).
Root: HKCU; Subkey: "Environment"; ValueType: expandsz; ValueName: "Path"; \
  ValueData: "{olddata};{app}"; Tasks: addtopath; Check: NeedsAddPath(ExpandConstant('{app}'))

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#GuiExe}"
Name: "{group}\Uninstall {#AppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#GuiExe}"; Tasks: desktopicon

[Run]
Description: "Launch {#AppName}"; Filename: "{app}\{#GuiExe}"; \
  Flags: nowait postinstall skipifsilent

[Code]
function NeedsAddPath(Param: string): Boolean;
var
  OrigPath: string;
begin
  if not RegQueryStringValue(HKEY_CURRENT_USER, 'Environment', 'Path', OrigPath) then
  begin
    Result := True;
    exit;
  end;
  Result := Pos(';' + Uppercase(Param) + ';', ';' + Uppercase(OrigPath) + ';') = 0;
end;
