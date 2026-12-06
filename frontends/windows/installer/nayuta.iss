; Nayuta IME — Windows installer (Inno Setup 6)
;
; Packages the assembled bundle in dist\nayuta-windows-x64 into NayutaSetup-x64.exe:
; stops a running daemon, installs into {autopf}\Nayuta, grants the AppContainer ACL that UWP
; hosts (Notepad, Edge, WinUI) need to load nayuta_tsf.dll, registers the TSF text service,
; registers the daemon for auto-start and starts it hidden.
;
; Compile from the repository root with:
;   iscc frontends\windows\installer\nayuta.iss
; The output lands in dist\NayutaSetup-x64.exe (see [Setup] OutputDir).

#define AppName "Nayuta"
#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#ifndef AppNumericVersion
  #define AppNumericVersion "0.1.0.0"
#endif
#define AppPublisher "Nayuta"
#define AppExeName "nayuta-settings.exe"
#define DaemonExeName "nayuta-daemon.exe"
#define TsfDllName "nayuta_tsf.dll"

; Inno Setup resolves relative paths against this script's directory
; (frontends\windows\installer), so the repository-root dist lives three levels up.
#define BundleDir "..\..\..\dist\nayuta-windows-x64"

; Fail the compile instead of shipping an installer with no binaries or dictionary.
#if !FileExists(AddBackslash(SourcePath) + BundleDir + "\nayuta_tsf.dll")
  #error The bundle dist\nayuta-windows-x64 is not assembled (nayuta_tsf.dll is missing).
#endif

[Setup]
AppId={{6F1D2C0B-7E4A-4B36-9C1E-2A5D8F3B7C41}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher={#AppPublisher}
VersionInfoVersion={#AppNumericVersion}
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
OutputDir=..\..\..\dist
OutputBaseFilename=NayutaSetup-x64
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
SetupIconFile=..\..\..\apps\nayuta-settings\icons\icon.ico
UninstallDisplayIcon={app}\{#AppExeName}
UninstallDisplayName={#AppName}
; Writing the TSF registration under HKCR and granting ACLs both need elevation.
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
DisableDirPage=no
CloseApplications=no

[Languages]
Name: "japanese"; MessagesFile: "compiler:Languages\Japanese.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "autostart"; Description: "デーモンを Windows 起動時に自動起動する"; GroupDescription: "スタートアップ:"
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
; The bundle is flat except for assets\, which must keep its subdirectory layout
; (assets\dict\*, assets\model\*).
Source: "{#BundleDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs restartreplace
#if FileExists(AddBackslash(SourcePath) + "..\..\..\dist\vc_redist.x64.exe")
Source: "..\..\..\dist\vc_redist.x64.exe"; DestDir: "{tmp}"; Flags: deleteafterinstall
#endif

[Icons]
Name: "{group}\{#AppName} 設定"; Filename: "{app}\{#AppExeName}"
Name: "{group}\{cm:UninstallProgram,{#AppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#AppName} 設定"; Filename: "{app}\{#AppExeName}"; Tasks: desktopicon

[Registry]
; HKCU so the daemon starts in the interactive user session, where the TSF DLL (running in the
; user's applications) can reach its pipe.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "NayutaDaemon"; ValueData: """{app}\{#DaemonExeName}"""; Flags: uninsdeletevalue; Tasks: autostart

[Run]

; AppContainer read/execute: ALL APPLICATION PACKAGES (S-1-15-2-1) and ALL RESTRICTED
; APPLICATION PACKAGES (S-1-15-2-2) must be able to load nayuta_tsf.dll inside UWP hosts.
Filename: "{sys}\icacls.exe"; Parameters: """{app}"" /grant ""*S-1-15-2-1:(OI)(CI)RX"" /T /C"; Flags: runhidden waituntilterminated; StatusMsg: "AppContainer のアクセス権を設定しています..."
Filename: "{sys}\icacls.exe"; Parameters: """{app}"" /grant ""*S-1-15-2-2:(OI)(CI)RX"" /T /C"; Flags: runhidden waituntilterminated; StatusMsg: "AppContainer のアクセス権を設定しています..."

; Register the in-process COM server / TSF profile.
Filename: "{sys}\regsvr32.exe"; Parameters: "/s ""{app}\{#TsfDllName}"""; Flags: runhidden waituntilterminated; StatusMsg: "テキストサービスを登録しています..."

; Add Nayuta to the current user's Japanese keyboard list so it appears in Advanced keyboard settings immediately.
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -Command ""try {{ $tip='0411:{{8C4D3B2A-6E1F-4A95-9B3C-7D2E5F1A4B01}{{8C4D3B2A-6E1F-4A95-9B3C-7D2E5F1A4B02}'; $l=Get-WinUserLanguageList; $ja=$l|Where-Object{{$_.LanguageTag -match '^ja(-|$)'}|Select-Object -First 1; if(-not $ja){{$a=New-WinUserLanguageList -Language 'ja';$l.Add($a[0]);$ja=$a[0]}; if($ja.InputMethodTips -notcontains $tip){{$ja.InputMethodTips.Add($tip);Set-WinUserLanguageList $l -Force} } catch {{}"""; Flags: runhidden waituntilterminated; StatusMsg: "日本語キーボード一覧に Nayuta を追加しています..."

#if FileExists(AddBackslash(SourcePath) + "..\..\..\dist\vc_redist.x64.exe")
; Install Microsoft Visual C++ 2015-2022 Redistributable (x64) required by MSVC binaries and onnxruntime.dll.
Filename: "{tmp}\vc_redist.x64.exe"; Parameters: "/install /quiet /norestart"; Flags: runhidden waituntilterminated; StatusMsg: "Visual C++ ランタイムをインストールしています..."
#endif

; Start the daemon hidden and keep going: the installer must not wait for a long-running service.
Filename: "{app}\{#DaemonExeName}"; Flags: runhidden nowait

[UninstallRun]
; Remove Nayuta from the user's keyboard list, deregister the text service, then stop the daemon.
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -Command ""try {{ $tip='0411:{{8C4D3B2A-6E1F-4A95-9B3C-7D2E5F1A4B01}{{8C4D3B2A-6E1F-4A95-9B3C-7D2E5F1A4B02}'; $l=Get-WinUserLanguageList; $c=$false; foreach($x in $l){{if($x.InputMethodTips.Remove($tip)){{$c=$true}}; if($c){{Set-WinUserLanguageList $l -Force} } catch {{}"""; Flags: runhidden waituntilterminated; RunOnceId: "RemoveTip"
Filename: "{sys}\regsvr32.exe"; Parameters: "/u /s ""{app}\{#TsfDllName}"""; Flags: runhidden waituntilterminated; RunOnceId: "UnregisterTsf"
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM {#DaemonExeName}"; Flags: runhidden waituntilterminated; RunOnceId: "StopDaemon"

[Code]
procedure CurStepChanged(CurStep: TSetupStep);
var
  ResultCode: Integer;
begin
  if CurStep = ssInstall then
  begin
    // Stop running binaries before [Files] overwrites them during upgrades.
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM {#DaemonExeName}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM {#AppExeName}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  end;
end;
