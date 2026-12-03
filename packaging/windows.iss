; Windows installer, built with Inno Setup 6: iscc packaging\windows.iss
#define Exe "..\target\release\ruby-remote.exe"

[Setup]
AppId={{6C1F7B52-3E0B-4B7E-9C4D-5A2E8F0D7A61}
AppName=Ruby Remote
AppVersion={#GetStringFileInfo(Exe, "ProductVersion")}
AppPublisher=yukariuni
AppPublisherURL=https://github.com/yukariuni/Ruby-Remote
DefaultDirName={localappdata}\Programs\RubyRemote
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=RubyRemote-Setup
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\ruby-remote.exe
WizardStyle=modern

[Tasks]
Name: desktop; Description: "Create a desktop shortcut"; Flags: unchecked

[Files]
Source: "{#Exe}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Ruby Remote"; Filename: "{app}\ruby-remote.exe"
Name: "{autodesktop}\Ruby Remote"; Filename: "{app}\ruby-remote.exe"; Tasks: desktop

[Run]
Filename: "{app}\ruby-remote.exe"; Description: "Open Ruby Remote"; Flags: nowait postinstall skipifsilent
