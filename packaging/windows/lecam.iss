; LeCam Windows Installer (Inno Setup 6)
; Builds a signed-optional, zero-bloat installer that installs lecam.exe, lecam-cli.exe,
; and registers the user-mode DirectShow Virtual Camera DLL (lecam_vcam_win.dll).

#ifndef AppVersion
  #define AppVersion "0.3.5"
#endif

[Setup]
AppId={{8F3A4C2B-9E12-4D4B-A130-7B5D9E2C4F01}
AppName=LeCam
AppVersion={#AppVersion}
AppPublisher=Lavn1sh
AppPublisherURL=https://github.com/Lavn1sh/lecam
AppSupportURL=https://github.com/Lavn1sh/lecam/issues
DefaultDirName={autopf}\LeCam
DefaultGroupName=LeCam
LicenseFile=..\..\LICENSE
SetupIconFile=..\..\assets\lecam.ico
UninstallDisplayIcon={app}\lecam.exe
Compression=lzma2/max
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
OutputDir=..\..\dist
OutputBaseFilename=lecam-v{#AppVersion}-windows-x86_64-setup
WizardStyle=modern

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "registervcam"; Description: "Register LeCam Virtual Camera (for OBS, Chrome, Meet, Zoom, Discord)"; GroupDescription: "Virtual Camera:"

[Files]
Source: "..\..\dist\win-stage\lecam.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\dist\win-stage\lecam-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\dist\win-stage\lecam_vcam_win.dll"; DestDir: "{app}"; Flags: ignoreversion regserver; Tasks: registervcam
Source: "..\..\dist\win-stage\lecam_vcam_win.dll"; DestDir: "{app}"; Flags: ignoreversion; Tasks: not registervcam
Source: "..\..\dist\win-stage\register-vcam.bat"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\dist\win-stage\unregister-vcam.bat"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\LeCam"; Filename: "{app}\lecam.exe"
Name: "{group}\Uninstall LeCam"; Filename: "{uninstallexe}"
Name: "{autodesktop}\LeCam"; Filename: "{app}\lecam.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\lecam.exe"; Description: "{cm:LaunchProgram,LeCam}"; Flags: nowait postinstall skipifsilent
