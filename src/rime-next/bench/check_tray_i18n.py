# -*- coding: utf-8 -*-
"""Tray-menu i18n / resource-ID alignment check.

Borrowed from RustTerm's scripts/check-i18n.mjs (verify that every language
has the same string set and that references resolve). Here the "languages"
are the three MENU resource blocks in WeaselTSF.rc (English / Traditional /
Simplified Chinese), and the references are the ID_* defines in two copies of
resource.h (include/ and WeaselServer/).

The .rc is UTF-16 LE **with BOM**; editing it in a text editor that assumes
UTF-8 silently destroys the menu resources, so the encoding is checked too.
"""
import io
import os
import re
import sys

ROOT = r"<用户目录>\WorkBuddy\2026-11-01-13-50-00\weasel_build\weasel-pb"
RC = os.path.join(ROOT, "WeaselTSF", "WeaselTSF.rc")
HEADERS = [
    os.path.join(ROOT, "include", "resource.h"),
    os.path.join(ROOT, "WeaselServer", "resource.h"),
]
ID = "ID_WEASELTRAY_DICT_TOOL"
EXPECTED_LABELS = ("Code table tool", "碼表處理工具", "码表处理工具")

errors = []
raw = open(RC, "rb").read()
if not raw.startswith(b"\xff\xfe"):
    errors.append("WeaselTSF.rc lost its UTF-16 LE BOM")
text = raw.decode("utf-16")

lines = [ln.strip() for ln in text.splitlines() if ID in ln]
if len(lines) != 3:
    errors.append("expected %s in exactly 3 language menus, found %d" % (ID, len(lines)))

labels = []
for ln in lines:
    m = re.search(r'MENUITEM\s+"([^"]+)"\s*,\s*' + ID, ln)
    if m:
        labels.append(m.group(1))
    else:
        errors.append("malformed MENUITEM line: %r" % ln)

for want in EXPECTED_LABELS:
    if not any(want in lab for lab in labels):
        errors.append("missing %s label in tray menu" % want)

# Every ID_WEASELTRAY_* define must have a unique numeric value in BOTH
# headers, and the two headers must agree on the new item's value.
values = {}
for h in HEADERS:
    t = io.open(h, "r", encoding="utf-8-sig", errors="replace").read()
    defs = re.findall(r"#define\s+(ID_WEASELTRAY_\w+)\s+(\d+)", t)
    nums = [int(v) for _, v in defs]
    dups = sorted({v for v in nums if nums.count(v) > 1})
    if dups:
        errors.append("%s has duplicate menu IDs: %s" % (os.path.basename(h), dups))
    mine = [int(v) for n, v in defs if n == ID]
    if mine != [40018]:
        errors.append("%s: %s = %s, expected 40018" % (os.path.basename(h), ID, mine))
    values[os.path.basename(h)] = mine
if len(set(tuple(v) for v in values.values())) > 1:
    errors.append("resource.h copies disagree: %s" % values)

for e in errors:
    print("FAIL " + e)
if errors:
    print("tray i18n / resource-ID check: FAILED")
    sys.exit(1)
print("tray i18n / resource-ID check: OK")
print("  BOM utf-16-le: OK")
print("  3 language menu items: " + " | ".join(labels))
print("  %s = 40018 in both resource.h copies, no ID collisions" % ID)
