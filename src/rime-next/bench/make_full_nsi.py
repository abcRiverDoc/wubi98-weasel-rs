# -*- coding: utf-8 -*-
"""Create install-rust-full.nsi from install.nsi.

Difference from the stock script: .onInit no longer uninstalls the existing
Weasel / deletes its program directory. It only stops the running server so
files can be replaced in place. %APPDATA%\\Rime is never touched.

2026-11-06 fix: install.nsi is UTF-8 BOM + CRLF. The previous version looked
for a `\\\n` marker and therefore never matched (real bytes were `\\\r\n`).
Normalise line endings before doing the block replacement.
"""
import io
import os
import sys

OUT = r"<用户目录>\WorkBuddy\2026-11-01-13-50-00\weasel_build\weasel-pb\output"
SRC = os.path.join(OUT, "install.nsi")
DST = os.path.join(OUT, "install-rust-full.nsi")

raw = open(SRC, "rb").read()
enc = "utf-8-sig" if raw.startswith(b"\xef\xbb\xbf") else "utf-8"
text = raw.decode(enc)
crlf = "\r\n" in text
text = text.replace("\r\n", "\n")

replacements = [
    ('Name "小狼毫 ${WEASEL_VERSION}"',
     'Name "小狼毫 Rust 版 - 完整安装 ${WEASEL_VERSION}"'),
    ('OutFile "archives\\weasel-${PRODUCT_VERSION}-installer.exe"',
     'OutFile "archives\\weasel-${PRODUCT_VERSION}-rust-full-installer.exe"'),
    # Stock `try` silently SKIPS a locked DLL -- the exact failure mode that
    # shipped five unusable installers. `on` makes a failed overwrite loud.
    ('  SetOverwrite try\n',
     '  SetOverwrite on ; never silently skip a locked rime.dll/weaselx64.dll\n'),
]

OLD_INIT_START = '  ReadRegStr $R0 HKLM \\\n'
start = text.find(OLD_INIT_START)
if start < 0:
    raise SystemExit("cannot find .onInit uninstall block start")
end_marker = "done:\nFunctionEnd"
end = text.find(end_marker, start)
if end < 0:
    raise SystemExit("cannot find .onInit end")

new_init = """  ; ---- Overwrite install: do NOT uninstall the existing Weasel ----
  ; Only stop the running server so files can be replaced in place.
  ; Never call WeaselSetup.exe /u (would unregister TSF and require reboot),
  ; never delete the program directory, never touch %APPDATA%\\Rime.
  ReadRegStr $R1 HKLM "Software\\Rime\\Weasel" "WeaselRoot"
  StrCmp $R1 "" done
  IfFileExists "$R1\\WeaselServer.exe" 0 done
  ExecWait '"$R1\\WeaselServer.exe" /quit'
  nsExec::Exec 'taskkill /F /IM WeaselServer.exe'
  nsExec::Exec 'taskkill /F /IM WeaselDeployer.exe'
"""
text = text[:start] + new_init + text[end:]

for a, b in replacements:
    if a not in text:
        raise SystemExit("missing pattern: " + a)
    text = text.replace(a, b, 1)

# The TSF DLL was replaced: processes that already loaded the old one need a
# reboot (or sign-out) before the new tray menu / input behaviour is visible.
old_tail = '  ; Prompt reboot\n  StrCmp $0 "Upgrade" 0 +2\n  SetRebootFlag true\n'
new_tail = ('  ; Prompt reboot: weaselx64.dll is loaded into running apps; a reboot\n'
            '  ; (or sign-out) is required for them to pick up the new TSF DLL.\n'
            '  SetRebootFlag true\n')
if old_tail not in text:
    raise SystemExit("cannot find section reboot tail")
text = text.replace(old_tail, new_tail, 1)

# Preflight: every `File "x"` source must exist, otherwise makensis fails
# halfway and leaves a truncated installer.
missing = []
for line in text.splitlines():
    s = line.strip()
    if not s.startswith("File "):
        continue
    if s.startswith("File /nonfatal"):
        continue  # optional ARM binaries, intentionally absent in this x64 build
    parts = s.split('"')
    if len(parts) < 2:
        continue
    src = parts[1]
    if src.endswith("*.*"):
        src = src[:-3]
    p = os.path.join(OUT, src.replace("\\", os.sep))
    if not os.path.exists(p):
        missing.append(src)
if missing:
    raise SystemExit("missing File sources: " + ", ".join(missing))

nl = "\r\n" if crlf else "\n"
text = text.replace("\n", nl)
bom = b"\xef\xbb\xbf" if enc == "utf-8-sig" else b""
open(DST, "wb").write(bom + text.encode("utf-8"))
print("wrote", DST, "enc=", enc, "newline=", repr(nl),
      "bytes=", len(bom) + len(text.encode("utf-8")))
print("File-source preflight: OK")
