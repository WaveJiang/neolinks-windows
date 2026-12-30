"""Generate localized strings and Windows resources for the desktop viewer."""
import json
import runpy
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

# ICO accepts the original PNG payload. Only wrap it in a directory entry.
png = (root / "assets/neolinks-icon.png").read_bytes()
w, h = struct.unpack_from(">II", png, 16)
assert 0 < w <= 256 and 0 < h <= 256
ico = struct.pack("<HHHBBBBHHII", 0, 1, 1, w % 256, h % 256, 0, 0, 1, 32, len(png), 22)
(out / "viewer.ico").write_bytes(ico + png)
(out / "notices.txt").write_bytes((root / "THIRD_PARTY_NOTICES.txt").read_bytes())
(out / "viewer.manifest").write_text('''<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency><dependentAssembly><assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/></dependentAssembly></dependency>
</assembly>
''', encoding="utf-8")
(out / "viewer.rc").write_text('1 ICON "viewer.ico"\n2 RCDATA "notices.txt"\n1 24 "viewer.manifest"\n', encoding="ascii")
