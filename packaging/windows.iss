[Setup]
AppId=tercet
AppName=Tercet
AppVersion={#Version}
AppPublisher=Tercet contributors
AppPublisherURL=https://github.com/JeremyMoeglich/tercet
DefaultDirName={localappdata}\Programs\tercet
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
SetupIconFile=..\assets\icon\tercet.ico
UninstallDisplayIcon={app}\tercet.exe
OutputDir=..\dist
OutputBaseFilename=tercet-{#Version}-windows-x64-setup
Compression=lzma2
SolidCompression=yes
ChangesEnvironment=yes
ChangesAssociations=yes
WizardStyle=modern

[Tasks]
Name: "addpath"; Description: "Add tercet to my PATH for command-line use"; Flags: unchecked
Name: "menu"; Description: "Add ""Open in Tercet"" to the right-click menu of files and folders"

[Files]
Source: "..\target\package-tercet\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs

[Icons]
Name: "{autoprograms}\Tercet"; Filename: "{app}\tercet.exe"; WorkingDir: "{%USERPROFILE}"

[Registry]
; Offer Tercet under "Open with". Windows keeps the current default.
Root: HKCU; Subkey: "Software\Classes\tercet.file"; ValueType: string; ValueData: "File"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\tercet.file\shell\open\command"; ValueType: string; ValueData: """{app}\tercet.exe"" ""%1"""
Root: HKCU; Subkey: "Software\tercet\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "Tercet"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\tercet\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "Review Git changes and open files"
Root: HKCU; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "Tercet"; ValueData: "Software\tercet\Capabilities"; Flags: uninsdeletevalue
#define Offer(str Ext) \
  'Root: HKCU; Subkey: "Software\Classes\.' + Ext + '\OpenWithProgids"; ValueType: none; ValueName: "tercet.file"; Flags: uninsdeletevalue uninsdeletekeyifempty' + NewLine + \
  'Root: HKCU; Subkey: "Software\tercet\Capabilities\FileAssociations"; ValueType: string; ValueName: ".' + Ext + '"; ValueData: "tercet.file"' + NewLine
#emit Offer("txt")
#emit Offer("log")
#emit Offer("md")
#emit Offer("csv")
#emit Offer("tsv")
#emit Offer("json")
#emit Offer("jsonl")
#emit Offer("xml")
#emit Offer("yaml")
#emit Offer("yml")
#emit Offer("toml")
#emit Offer("ini")
#emit Offer("diff")
#emit Offer("patch")
#emit Offer("xlsx")
#emit Offer("xlsm")
#emit Offer("db")
#emit Offer("sqlite")
#emit Offer("sqlite3")
#emit Offer("pdf")
#emit Offer("ttf")
#emit Offer("otf")
#emit Offer("ttc")
#emit Offer("otc")
#emit Offer("woff")
#emit Offer("woff2")
#emit Offer("png")
#emit Offer("jpg")
#emit Offer("jpeg")
#emit Offer("gif")
#emit Offer("webp")
#emit Offer("avif")
#emit Offer("heic")
#emit Offer("jxl")
#emit Offer("tif")
#emit Offer("tiff")
#emit Offer("exr")
#emit Offer("hdr")
#emit Offer("qoi")
#emit Offer("tga")
#emit Offer("psd")
#emit Offer("ppm")
#emit Offer("pgm")
#emit Offer("pbm")
#emit Offer("pnm")
#emit Offer("bmp")
#emit Offer("ico")
#emit Offer("svg")
#emit Offer("mp4")
#emit Offer("webm")
#emit Offer("mkv")
#emit Offer("mov")
#emit Offer("avi")
#emit Offer("mpg")
#emit Offer("mpeg")
#emit Offer("flv")
#emit Offer("wmv")
#emit Offer("ogv")
#emit Offer("mp3")
#emit Offer("m4a")
#emit Offer("flac")
#emit Offer("wav")
#emit Offer("ogg")
#emit Offer("opus")
#emit Offer("zip")
#emit Offer("7z")
#emit Offer("iso")
#emit Offer("tar")
#emit Offer("tgz")
#emit Offer("gz")
#emit Offer("zst")
#emit Offer("xz")
#emit Offer("txz")
#emit Offer("bz2")
#emit Offer("tbz2")

; Windows 11 shows these under "Show more options". The dot keeps the backslash
; of a drive such as C:\ away from the quotation mark.
#define Menu(str Class, str Path) \
  'Root: HKCU; Subkey: "Software\Classes\' + Class + '\shell\tercet"; ValueType: string; ValueData: "Open in Tercet"; Tasks: menu; Flags: uninsdeletekey' + NewLine + \
  'Root: HKCU; Subkey: "Software\Classes\' + Class + '\shell\tercet"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\tercet.exe"""; Tasks: menu' + NewLine + \
  'Root: HKCU; Subkey: "Software\Classes\' + Class + '\shell\tercet\command"; ValueType: string; ValueData: """{app}\tercet.exe"" ""' + Path + '"""; Tasks: menu' + NewLine
#emit Menu("*", "%1")
#emit Menu("Directory", "%1")
#emit Menu("Directory\Background", "%V\.")
#emit Menu("Drive", "%1\.")

[Code]
const
  StateKey = 'Software\tercet\Installer';

procedure CurStepChanged(Step: TSetupStep);
var
  Dir, Paths: String;
begin
  if (Step <> ssPostInstall) then exit;
  if WizardIsTaskSelected('addpath') then begin
    Dir := ExpandConstant('{app}');
    Paths := '';
    if RegValueExists(HKCU, 'Environment', 'Path') and
       not RegQueryStringValue(HKCU, 'Environment', 'Path', Paths) then exit;
    if Pos(';' + Lowercase(Dir) + ';', ';' + Lowercase(Paths) + ';') = 0 then begin
      if Paths <> '' then Paths := Paths + ';';
      if RegWriteExpandStringValue(HKCU, 'Environment', 'Path', Paths + Dir) then
        RegWriteStringValue(HKCU, StateKey, 'AddedPath', Dir);
    end;
  end;
  if (not WizardSilent) and (FileSearch('git.exe', GetEnv('PATH')) = '') then
    MsgBox('You can browse folders now. To compare revisions, install Git for Windows and make git.exe available on PATH.', mbInformation, MB_OK);
end;

procedure CurUninstallStepChanged(Step: TUninstallStep);
var
  Dir, Paths: String;
  I: Integer;
begin
  if (Step <> usPostUninstall) or (not RegQueryStringValue(HKCU, StateKey, 'AddedPath', Dir)) then exit;
  if (Dir = ExpandConstant('{app}')) and RegQueryStringValue(HKCU, 'Environment', 'Path', Paths) then begin
    Paths := ';' + Paths + ';';
    I := Pos(';' + Dir + ';', Paths);
    if I <> 0 then begin
      Delete(Paths, I, Length(Dir) + 1);
      RegWriteExpandStringValue(HKCU, 'Environment', 'Path', Copy(Paths, 2, Length(Paths) - 2));
    end;
  end;
  RegDeleteValue(HKCU, StateKey, 'AddedPath');
  RegDeleteKeyIfEmpty(HKCU, StateKey);
end;
