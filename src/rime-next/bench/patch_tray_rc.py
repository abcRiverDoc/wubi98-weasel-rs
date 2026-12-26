# -*- coding: utf-8 -*-
"""Insert the code-table tool entry into all three tray-menu variants.

WeaselTSF.rc is UTF-16 LE with BOM; keep that encoding and CRLF line endings.
"""
import io

PATH = r"<用户目录>\WorkBuddy\2026-11-01-13-50-00\weasel_build\weasel-pb\WeaselTSF\WeaselTSF.rc"

ANCHORS = [
    ('MENUITEM "Dictionary manager (&D)",        ID_WEASELTRAY_DICT_MANAGEMENT',
     '        MENUITEM "Code table tool (&M)",            ID_WEASELTRAY_DICT_TOOL'),
    ('MENUITEM "用戶詞典管理 (&D)",                 ID_WEASELTRAY_DICT_MANAGEMENT',
     '        MENUITEM "碼表處理工具 (&M)",                  ID_WEASELTRAY_DICT_TOOL'),
    ('MENUITEM "用户词典管理 (&D)",                 ID_WEASELTRAY_DICT_MANAGEMENT',
     '        MENUITEM "码表处理工具 (&M)",                  ID_WEASELTRAY_DICT_TOOL'),
]

with io.open(PATH, "r", encoding="utf-16") as f:
    text = f.read()

newline = "\r\n" if "\r\n" in text else "\n"
lines = text.splitlines()
out = []
inserted = 0
for line in lines:
    out.append(line)
    for anchor, addition in ANCHORS:
        if anchor in line:
            out.append(addition)
            inserted += 1
            break

if inserted != 3:
    raise SystemExit("expected 3 insertions, got %d" % inserted)

with io.open(PATH, "w", encoding="utf-16", newline="") as f:
    f.write(newline.join(out) + newline)

print("inserted %d menu items; encoding=utf-16, newline=%r" % (inserted, newline))
