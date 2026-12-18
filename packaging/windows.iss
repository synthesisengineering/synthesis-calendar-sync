#define Product "Synthesis Calendar"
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
Source: "{#Bin}\smollm2-135m-12fd25f7\*"; DestDir: "{app}\smollm2-135m-12fd25f7"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#Bin}\synthesis-calendar-sync.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Bin}\synthesis-calendar-sync-desktop.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#LicenseFile}"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "{#IconFile}"; DestDir: "{app}"; DestName: "CalendarSync.ico"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\{#Product}"; Filename: "{app}\synthesis-calendar-sync-desktop.exe"; IconFilename: "{app}\CalendarSync.ico"

[Run]
Filename: "{app}\synthesis-calendar-sync-desktop.exe"; Description: "Open {#Product}"; Flags: postinstall nowait skipifsilent unchecked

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

function ProgramIsIdle(const Filename: string): Boolean;
var Probe: TFileStream;
begin
  Result := True;
  if not FileExists(Filename) then Exit;
  try
    Probe := TFileStream.Create(Filename, fmOpenReadWrite or fmShareExclusive);
    Probe.Free;
  except
    Result := False;
  end;
end;

procedure PrepareProgramRemoval(const App: string);
var Cli, Gui: string; ExitCode, Attempt: Integer;
begin
  Cli := AddBackslash(App) + 'synthesis-calendar-sync.exe';
  Gui := AddBackslash(App) + 'synthesis-calendar-sync-desktop.exe';
  if FileExists(Cli) then begin
    if not Exec(Cli, 'service uninstall --installed-app', App, SW_HIDE, ewWaitUntilTerminated, ExitCode) or (ExitCode <> 0) then begin
      Log('Could not stop calendar synchronization. Exit code ' + IntToStr(ExitCode));
      SuppressibleMsgBox('Calendar Sync could not stop its background job. Try uninstalling again.', mbError, MB_OK, IDOK);
      Abort;
    end;
  end;
  repeat
    for Attempt := 1 to 150 do begin
      if ProgramIsIdle(Cli) and ProgramIsIdle(Gui) then Exit;
      Sleep(200);
    end;
    Log('A program still holds one of the installed executables.');
    if SuppressibleMsgBox('Close the Calendar Sync app and any running Calendar Sync commands, then choose Retry.',
         mbError, MB_RETRYCANCEL, IDCANCEL) <> IDRETRY then Abort;
  until False;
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
    PrepareProgramRemoval(App);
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
