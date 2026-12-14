; Installateur Windows de Relais (Inno Setup 6).
;   iscc /DAppVersion=0.1.0 deploy\windows\relais.iss
; Installation par utilisateur (sans droits administrateur), raccourci du menu
; Démarrer (AppUserModelID pour les notifications), lancement à l'ouverture de session.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

[Setup]
AppId={{566F4730-4A28-4F6D-B8BB-99E2B953B34B}
AppName=Relais
AppVersion={#AppVersion}
AppVerName=Relais {#AppVersion}
AppPublisher=Relais contributors
AppPublisherURL=https://github.com/loicdelaunay/DevicesManagement
DefaultDirName={localappdata}\Programs\Relais
DefaultGroupName=Relais
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\..\dist
OutputBaseFilename=Relais-{#AppVersion}-windows-x64-setup
SetupIconFile=..\..\apps\desktop\assets\icon.ico
UninstallDisplayIcon={app}\relais-desktop.exe
LicenseFile=..\..\LICENSE-MIT
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes

[Languages]
Name: "french"; MessagesFile: "compiler:Languages\French.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "autostart"; Description: "Lancer Relais à l'ouverture de session (recommandé)"; Flags: checkedonce
Name: "desktopicon"; Description: "Créer une icône sur le bureau"; Flags: unchecked

[Files]
Source: "..\..\target\release\relais-desktop.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\Relais"; Filename: "{app}\relais-desktop.exe"; AppUserModelID: "dev.relais.desktop"
Name: "{userdesktop}\Relais"; Filename: "{app}\relais-desktop.exe"; Tasks: desktopicon

[Registry]
; Même entrée que l'option « Lancer au démarrage » de l'application.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Relais"; ValueData: """{app}\relais-desktop.exe"" --hidden"; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\relais-desktop.exe"; Description: "Lancer Relais"; Flags: nowait postinstall skipifsilent
; Mise à jour depuis l'application (installation silencieuse) : relance automatique.
Filename: "{app}\relais-desktop.exe"; Flags: nowait; Check: WizardSilent

[UninstallRun]
Filename: "{sys}\taskkill.exe"; Parameters: "/IM relais-desktop.exe /F"; Flags: runhidden; RunOnceId: "StopRelais"
