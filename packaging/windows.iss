#define Product "Synthesis Calendar Sync"
[Setup]
AppId={{D9546757-752F-4301-A842-6FD9967BA151}
AppName={#Product}
AppPublisher=Synthesis Work
AppPublisherURL=https://synthesiswork.org/calendar-sync/
AppVersion={#ProductVersion}
DefaultDirName={localappdata}\Programs\{#Product}
DefaultGroupName={#Product}
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
UninstallDisplayIcon={app}\CalendarSync.ico
SetupIconFile={#IconFile}
Compression=lzma2
SolidCompression=yes
OutputDir={#Out}
OutputBaseFilename={#Stem}-setup
WizardStyle=modern
ChangesEnvironment=yes
DisableProgramGroupPage=yes

[Files]
Source: "{#Bin}\synthesis-calendar-sync.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Bin}\synthesis-calendar-sync-desktop.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#LicenseFile}"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "{#IconFile}"; DestDir: "{app}"; DestName: "CalendarSync.ico"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\{#Product}"; Filename: "{app}\synthesis-calendar-sync-desktop.exe"; IconFilename: "{app}\CalendarSync.ico"

[Run]
Filename: "{app}\synthesis-calendar-sync-desktop.exe"; Description: "Open {#Product}"; Flags: postinstall nowait skipifsilent unchecked

[UninstallRun]
Filename: "{app}\synthesis-calendar-sync.exe"; Parameters: "service uninstall"; Flags: runhidden waituntilterminated skipifdoesntexist; RunOnceId: "StopCalendarSync"

[Code]
const Marker = 'Software\Synthesis Work\Calendar Sync\Installer';
function WithoutApp(const Value, App: string; var Found: Boolean): string;
var Remaining, Item: string; Separator: Integer;
begin
  Found := False;
  Result := '';
  Remaining := Value + ';';
  while Length(Remaining) > 0 do begin
    Separator := Pos(';', Remaining);
    Item := Copy(Remaining, 1, Separator - 1);
    Delete(Remaining, 1, Separator);
    if CompareText(RemoveBackslashUnlessRoot(Trim(Item)), RemoveBackslashUnlessRoot(App)) = 0 then
      Found := True
    else if Item <> '' then begin
      if Result <> '' then Result := Result + ';';
      Result := Result + Item;
    end;
  end;
end;
procedure CurStepChanged(CurStep: TSetupStep);
var Old, App: string; Found: Boolean;
begin
  if CurStep = ssPostInstall then begin
    App := ExpandConstant('{app}');
    RegQueryStringValue(HKCU, 'Environment', 'Path', Old);
    WithoutApp(Old, App, Found);
    if not Found then begin
      if (Old <> '') and (Copy(Old, Length(Old), 1) <> ';') then Old := Old + ';';
      if RegWriteExpandStringValue(HKCU, 'Environment', 'Path', Old + App) then
        RegWriteStringValue(HKCU, Marker, 'PathAdded', App);
    end;
  end;
end;
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var Old, App, Owned, NewPath: string; Found: Boolean;
begin
  if CurUninstallStep = usUninstall then begin
    App := ExpandConstant('{app}');
    if RegQueryStringValue(HKCU, Marker, 'PathAdded', Owned) and (CompareText(App, Owned) = 0) then begin
      if RegQueryStringValue(HKCU, 'Environment', 'Path', Old) then begin
        NewPath := WithoutApp(Old, App, Found);
        if Found then RegWriteExpandStringValue(HKCU, 'Environment', 'Path', NewPath);
      end;
      RegDeleteValue(HKCU, Marker, 'PathAdded');
      RegDeleteKeyIfEmpty(HKCU, Marker);
    end;
  end;
end;
