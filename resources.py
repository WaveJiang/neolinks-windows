"""Generate localized strings and Windows resources for the desktop viewer."""
import json
import runpy
import re
import struct
import sys
from pathlib import Path

root = Path(__file__).resolve().parent
out = Path(sys.argv[1])
rows = runpy.run_path(str(root / "tools/batches.py"))["WINDOWS_BATCHES"]
keys = set()
with (out / "strings.rs").open("w", encoding="utf-8") as f:
    for zh, key, en in rows:
        if not zh.strip() or not en.strip() or key.upper() in keys or not key.isidentifier():
            raise ValueError(key)
        keys.add(key.upper())
        values = json.dumps([zh, en], ensure_ascii=False)
        f.write(f"pub const {key.upper()}: [&str; 2] = {values};\n")

# Multi-resolution ICO (16..256) so taskbar, Alt+Tab and Explorer get sharp icons.
ico = (root / "assets/neolinks.ico").read_bytes()
assert ico[:4] == b"\x00\x00\x01\x00"
count = struct.unpack_from("<H", ico, 4)[0]
assert count >= 6 and len(ico) >= 6 + 16 * count
(out / "viewer.ico").write_bytes(ico)
(out / "notices.txt").write_bytes((root / "THIRD_PARTY_NOTICES.txt").read_bytes())
(out / "viewer.manifest").write_text('''<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency><dependentAssembly><assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/></dependentAssembly></dependency>
  <application>
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
    </windowsSettings>
  </application>
  <compatibility>
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
</assembly>
''', encoding="utf-8")
version = re.search(r'^version = "(\d+\.\d+\.\d+)"$', (root / "Cargo.toml").read_text(encoding="utf-8"), re.M).group(1)
version_tuple = version.replace(".", ",") + ",0"
(out / "viewer.rc").write_text(f'''1 ICON "viewer.ico"
2 RCDATA "notices.txt"
1 24 "viewer.manifest"
1 VERSIONINFO
 FILEVERSION {version_tuple}
 PRODUCTVERSION {version_tuple}
 FILEFLAGSMASK 0x3fL
 FILEFLAGS 0x0L
 FILEOS 0x40004L
 FILETYPE 0x1L
 FILESUBTYPE 0x0L
BEGIN
 BLOCK "StringFileInfo"
 BEGIN
  BLOCK "040904b0"
  BEGIN
   VALUE "CompanyName", "WaveJiang"
   VALUE "FileDescription", "NeoLinks"
   VALUE "FileVersion", "{version}"
   VALUE "InternalName", "NeoLinks"
   VALUE "OriginalFilename", "NeoLinks.exe"
   VALUE "ProductName", "NeoLinks"
   VALUE "ProductVersion", "{version}"
  END
 END
 BLOCK "VarFileInfo"
 BEGIN
  VALUE "Translation", 0x409, 1200
 END
END
''', encoding="ascii")
