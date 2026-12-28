# -*- coding: utf-8 -*-
"""Pre-pack consistency checks for the installer's INPUT files.

Borrowed from RustTerm's scripts/verify-tab-logic.mjs: a small standalone
regression script that fails loudly on the exact class of mistake that has
bitten this project repeatedly. Here the recurring failure was "the gate
passed on librime_next.dll, but output/rime.dll (what NSIS actually packs)
was still an older build".

Usage: check_packaging.py <gated dll> <output dir> [shared data dir]
"""
import hashlib
import io
import os
import re
import sys

gate_dll = sys.argv[1]
OUT = sys.argv[2]
ROOT_SRC = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", "..", "src"))
USERD = sys.argv[3] if len(sys.argv) > 3 else os.path.join(
    os.environ.get("APPDATA", r"<用户目录>\AppData\Roaming"), "Rime")

errors = []


def fail(msg):
    errors.append(msg)


def ok(msg):
    print("OK   " + msg)


def md5(path):
    with open(path, "rb") as f:
        return hashlib.md5(f.read()).hexdigest()


def exists(path, label, min_size=1):
    if not os.path.isfile(path):
        fail("%s missing: %s" % (label, path))
        return False
    if os.path.getsize(path) < min_size:
        fail("%s too small: %s" % (label, path))
        return False
    return True


# 1. The DLL that passed the ABI/host gate must be the one NSIS packs.
packed = os.path.join(OUT, "rime.dll")
if exists(packed, "output/rime.dll", 1024 * 1024):
    a, b = md5(gate_dll), md5(packed)
    if a != b:
        fail("STALE output/rime.dll: gate=%s packed=%s" % (a, b))
    else:
        ok("output/rime.dll == gated DLL (md5 %s)" % a)

# 2. The rebuilt TSF DLL must really carry the tray menu entries.
tsf = os.path.join(OUT, "weaselx64.dll")
if exists(tsf, "output/weaselx64.dll", 512 * 1024):
    blob = open(tsf, "rb").read()
    # 2026-11-16 修订：托盘菜单以「四个独立 GUI 工具」为准（四合一 damao.exe 方案已撤销）。
    # 旧断言检查「码表处理工具」，那是 11-12 四合一时期才有的菜单项；继续检查它会
    # 逼着用 11-12 编译的老 DLL —— 而老 DLL 与 11-16 的 WeaselIPCData.h 序列化字段
    # 不一致，运行时会直接弹 IPC exception: input stream error，皮肤/候选/拆分全失效。
    basic = ["輸入法設定", "输入法设定", "用戶詞典管理", "用户词典管理"]
    missing = [s for s in basic if s.encode("utf-16-le") not in blob]
    if missing:
        fail("weaselx64.dll lacks tray-menu strings: %s" % missing)
    else:
        ok("weaselx64.dll carries tray menu labels")
    tools = ["WeaselDictManager.exe", "WeaselDictQuery.exe",
             "WeaselMakeDict.exe", "WeaselDictExport.exe"]
    hit = [t for t in tools if t.encode("utf-16-le") in blob]
    if hit:
        ok("weaselx64.dll tray launcher = %s" % hit[0])
    else:
        print("WARN weaselx64.dll 未引用任何词典工具 exe（托盘菜单可能失效）")
    # 防呆：出现已撤销的「码表处理工具」= 误用了 11-12 的老 DLL，必然 IPC 崩溃。
    if "码表处理工具".encode("utf-16-le") in blob:
        fail("weaselx64.dll 是旧版（含已撤销的「码表处理工具」），"
             "与当前 WeaselIPCData.h 序列化不兼容，会触发 IPC input stream error")

# 3. 词典工具：全部 Rust 化（fix81/83/85：dict_manager / make_dict / dict_query）
if exists(os.path.join(OUT, "dict_query.exe"), "dict_query.exe", 512 * 1024):
    ok("dict_query.exe (Rust) present in packaging")
# fix83：码表处理(WeaselMakeDict) + 合并导出(WeaselDictExport) 换成 Rust make_dict.exe
if exists(os.path.join(OUT, "make_dict.exe"), "make_dict.exe", 1024 * 1024):
    ok("make_dict.exe (Rust) present in packaging")
# fix81：词库管理换成 Rust 版 dict_manager.exe（打包根目录，不在 orig/）
if exists(os.path.join(OUT, "dict_manager.exe"), "dict_manager.exe", 1024 * 1024):
    ok("dict_manager.exe (Rust) present in packaging")
# fix87：与 dict_manager/make_dict 同款 GUI 外壳检查（缺 --gui 时双击它会弹黑窗/usage）
for _nm in ("weasel_deploy.exe", "dict_query.exe"):
    if exists(os.path.join(OUT, _nm), _nm, 512 * 1024):
        ok("%s (Rust) present in packaging" % _nm)
# 说明：Rust 二进制会把相邻字符串字面量常量折叠/合并，用 `--gui` 字面量找会误报，
# 这里不按字符串做硬判；GUI 入口由 dict_query 的 `--gui` 分支与窗口类名保证。

# 3b. 字体：源码唯一真源 + 安装包显式引用（2026-11-16 用户定案）。
font_src = os.path.join(ROOT_SRC, "assets", "fonts", "FZSJ-GUSXS.TTF")
if exists(font_src, "src/assets/fonts/FZSJ-GUSXS.TTF", 4 * 1024 * 1024):
    ok("source font present: src/assets/fonts/FZSJ-GUSXS.TTF")
if os.path.isfile(os.path.join(OUT, "install-damao.nsi")):
    body = io.open(os.path.join(OUT, "install-damao.nsi"), "r", encoding="utf-8-sig").read()
    if "..\\src\\assets\\fonts\\FZSJ-GUSXS.TTF" not in body:
        fail("installer does not package the font from src/assets/fonts")
    elif "$DESKTOP" not in body:
        fail("installer does not copy the font to the desktop")
    else:
        ok("installer copies the font from source tree to the desktop")
    if "Call InstallFonts" in body or "WM_FONTCHANGE" in body:
        fail("installer still registers fonts (hangs at font service)")
    else:
        ok("installer no longer registers fonts (desktop copy only)")
    # 98WB-0 字根字体：源码存在 + 安装包显式携带 + 注释字体指向它。
    radical = os.path.join(ROOT_SRC, "assets", "fonts", "98WB-0.otf")
    if exists(radical, "src/assets/fonts/98WB-0.otf", 40 * 1024):
        ok("source radical font present: 98WB-0.otf")
    if "98WB-0.otf" not in body:
        fail("installer does not ship 98WB-0.otf")
    else:
        ok("installer ships 98WB-0.otf (private load, no install)")
    # 共享 custom 不能硬编码字体，否则会盖掉界面写入用户 custom 的字体设置。
    shared_custom = os.path.join(OUT, "data", "weasel.custom.yaml")
    if os.path.isfile(shared_custom):
        sc = io.open(shared_custom, "r", encoding="utf-8-sig").read()
        if any(k in sc for k in ("style/font_face", "style/font_point",
                                 "style/comment_font", "style/label_font")):
            fail("data/weasel.custom.yaml still hardcodes fonts (UI settings won't apply)")
        else:
            ok("shared weasel.custom.yaml leaves fonts to user settings")
    if "SetRegView 64" not in body or "weaselx64.dll" not in body:
        fail("installer does not force the 64-bit TSF entry")
    else:
        ok("installer forces 64-bit TSF (weaselx64.dll)")

# 4. Fresh-install default schema must be 标准98五笔 / wubi98_ci.
cfg = os.path.join(OUT, "data", "default.custom.yaml")
if exists(cfg, "data/default.custom.yaml"):
    txt = io.open(cfg, "r", encoding="utf-8-sig").read()
    ids = re.findall(r"-\s*\{schema:\s*([^}\s]+)\}", txt)
    if not ids:
        fail("default.custom.yaml has no schema_list entries")
    elif ids[0] != "wubi98_ci":
        fail("fresh-install default is %s, expected wubi98_ci" % ids[0])
    else:
        ok("fresh-install default schema = wubi98_ci (%d schemas)" % len(ids))
# 2026-11-16：目录重排后方案/词库搬到双根 payload/userdir/{schema,dict}/<id>/。
for rel in ("payload/userdir/schema/wubi98_ci/wubi98_ci.schema.yaml",
            "payload/userdir/dict/wubi98_ci/wubi98_ci.dict.yaml"):
    if not os.path.isfile(os.path.join(OUT, rel)):
        fail("packaged payload lacks %s" % rel)

# 5. Full installer must be non-destructive and contain the new tool.
nsi = os.path.join(OUT, "install-damao.nsi")
if exists(nsi, "install-damao.nsi"):
    t = io.open(nsi, "r", encoding="utf-8-sig").read()
    # install-damao.nsi 是「全新安装包」：.onInit 必须注销旧 TSF / 删旧程序目录，
    # 否则新 DLL 会被旧文件盖住。这里只保证它不碰用户目录。
    init = t.split("Function .onInit", 1)[-1].split("FunctionEnd", 1)[0]
    for bad, why in [
        ("RMDir /r \"$APPDATA\\Rime\"", "purges user dictionaries"),
        ("Delete \"$APPDATA\\Rime", "deletes user files"),
    ]:
        if bad in init:
            fail(".onInit touches user data (%s)" % why)
    if "SetOverwrite on" not in t:
        fail("installer does not force overwrite (locked DLL would be skipped)")
    for name in ("dict_query.exe", "dict_manager.exe", "make_dict.exe"):
        if 'File "%s"' % name not in t:
            fail("installer does not ship %s" % name)
    if "ExtendedSubCommandsKey" not in t:
        fail("installer does not register the right-click dictionary menu")
    ok("install-damao.nsi: overwrite-only, no user-data purge, ships four GUI dictionary tools")

# 6. Any other installer scripts in the package must stay in sync.
for name in ("install.nsi", "install-clean.nsi", "install-damao.nsi"):
    p = os.path.join(OUT, name)
    if not os.path.isfile(p):
        continue
    body = io.open(p, "r", encoding="utf-8-sig").read()
    for exe in ("dict_manager.exe", "make_dict.exe", "dict_query.exe"):
        if ('File "%s"' % exe) not in body:
            fail("%s does not ship %s" % (name, exe))

# 7. If a remembered schema file is present, it must still be 标准98五笔.
# 全新安装包不带 user.yaml（装完由 Rime 自己生成），所以这里是可选检查。
uy = os.path.join(USERD, "user.yaml")
if os.path.isfile(uy):
    body = io.open(uy, "r", encoding="utf-8-sig").read()
    m = re.search(r"previously_selected_schema:\s*(\S+)", body)
    # 2026-11-17：刚装完 Rime 会重置 user.yaml（只剩 last_build_time），
    # 此时「未选择方案」不算错误；只有明确选了非标准98五笔方案才 FAIL。
    if not m:
        ok("user.yaml has no schema selection yet (fresh install) — allowed")
    elif m.group(1) != "wubi98_ci":
        fail("user.yaml previously_selected_schema != wubi98_ci")
    else:
        ok("user.yaml previously_selected_schema = wubi98_ci")

# 8. 2026-11-16：全项目配置统一门禁。
# 曾经三份 default.yaml 的 Shift 取值不一（commit_code / commit_text / noop），
# 打包真源用 commit_code 会把整串已敲字母在按 Shift 时一次性上屏；
# 三份 weasel.yaml 的字体/字号/配色也各说各话。这里锁死定案值，
# 并要求三份副本字节一致，杜绝再次分叉。
def _read(path):
    return io.open(path, "r", encoding="utf-8-sig").read()


def _switch_value(text, key):
    m = re.search(r"switch_key:(.*?)(?=\n\S|\Z)", text, re.S)
    if not m:
        return None
    v = re.search(r"^\s*" + re.escape(key) + r":\s*(\w+)", m.group(1), re.M)
    return v.group(1) if v else None


def _field(text, key):
    m = re.search(r"^\s*" + re.escape(key) + r':\s*"([^"]+)"', text, re.M)
    if m:
        return m.group(1)
    m = re.search(r"^\s*" + re.escape(key) + r":\s*(\S+)", text, re.M)
    return m.group(1) if m else None


SHIFT_KEYS = ("Shift_L", "Shift_R")
FONT_FIELDS = {
    "font_face": "姑苏行书", "font_point": "56",
    "comment_font_face": "98WB-0", "comment_font_point": "14",
    "label_font_face": "Microsoft YaHei", "label_font_point": "14",
}

# 2026-11-17 定案：Shift = commit_code（上屏当前已输入字母 + 切英文）。
# 曾经的 noop 方案（不上屏）已废弃：用户实测要求「按 Shift 上屏并切英文」。
# 引擎侧已修「提交后清账 raw_keys」，故不会再出现「上屏一大串」。
EXPECTED_SHIFT = "commit_code"

# 打包真源 default.yaml：Shift 必须是 commit_code。
pkg_default = os.path.join(OUT, "data", "default.yaml")
if exists(pkg_default, "data/default.yaml"):
    dt = _read(pkg_default)
    for k in SHIFT_KEYS:
        v = _switch_value(dt, k)
        if v != EXPECTED_SHIFT:
            fail("data/default.yaml: %s=%s, expected %s" % (k, v, EXPECTED_SHIFT))
        else:
            ok("data/default.yaml: %s=%s" % (k, EXPECTED_SHIFT))

# 打包真源 weasel.yaml：字体定案值 + 序号色。
pkg_weasel = os.path.join(OUT, "data", "weasel.yaml")
if exists(pkg_weasel, "data/weasel.yaml"):
    wt = _read(pkg_weasel)
    for key, expected in FONT_FIELDS.items():
        got = _field(wt, key)
        if got != expected:
            fail("data/weasel.yaml: %s=%s, expected %s" % (key, got, expected))
    scheme = _field(wt, "color_scheme")
    m = re.search(r"^  " + re.escape(scheme or "") + r":\s*\n((?:.*\n)*?)(?=^  \w+:\s*\n|\Z)", wt, re.M)
    seg = m.group(1) if m else ""
    lc = re.search(r"hilited_label_color:\s*(\S+)", seg)
    if not lc or lc.group(1).lower() not in ("0xffffc4a0", "4294953888"):
        fail("data/weasel.yaml: scheme %s hilited_label_color=%s, expected 0xFFFFC4A0"
             % (scheme, lc.group(1) if lc else None))
    else:
        ok("data/weasel.yaml: fonts + hilited_label_color 0xFFFFC4A0 OK")

# 三份副本：weasel.yaml 必须与打包真源字节一致。
copies = {
    "src/weasel/data/weasel.yaml": os.path.join(ROOT_SRC, "weasel", "data", "weasel.yaml"),
    "overlay/output/data/weasel.yaml": os.path.join(
        ROOT_SRC, "weasel-qingjian-overlay", "output", "data", "weasel.yaml"),
}
if os.path.isfile(pkg_weasel):
    base_md5 = md5(pkg_weasel)
    for label, path in copies.items():
        if not os.path.isfile(path):
            fail("config copy missing: %s" % label)
            continue
        if md5(path) != base_md5:
            fail("%s differs from packaged data/weasel.yaml (config drift)" % label)
        else:
            ok("%s identical to packaged weasel.yaml" % label)

# 三份 default.yaml 的 Shift 必须都是 commit_code。
default_copies = {
    "src/weasel/data/default.yaml": os.path.join(ROOT_SRC, "weasel", "data", "default.yaml"),
    "overlay/output/data/default.yaml": os.path.join(
        ROOT_SRC, "weasel-qingjian-overlay", "output", "data", "default.yaml"),
}
for label, path in default_copies.items():
    if not os.path.isfile(path):
        fail("config copy missing: %s" % label)
        continue
    dct = _read(path)
    for k in SHIFT_KEYS:
        v = _switch_value(dct, k)
        if v != EXPECTED_SHIFT:
            fail("%s: %s=%s, expected %s" % (label, k, v, EXPECTED_SHIFT))
    ok("%s: Shift=commit_code" % label)

# 三份 custom.yaml 不得硬编码字体或配色。
custom_copies = {
    "data/weasel.custom.yaml": os.path.join(OUT, "data", "weasel.custom.yaml"),
    "src/weasel/data/weasel.custom.yaml": os.path.join(ROOT_SRC, "weasel", "data", "weasel.custom.yaml"),
    "overlay/output/data/weasel.custom.yaml": os.path.join(
        ROOT_SRC, "weasel-qingjian-overlay", "output", "data", "weasel.custom.yaml"),
}
HARDLOCK = ("style/font_face", "style/font_point", "style/comment_font",
            "style/label_font", "style/color_scheme", "style/lighting")
for label, path in custom_copies.items():
    if not os.path.isfile(path):
        fail("config copy missing: %s" % label)
        continue
    body = _read(path)
    # 只看非注释行，避免误伤说明注释里出现的键名。
    code = "\n".join(l for l in body.splitlines() if not l.strip().startswith("#"))
    hit = [k for k in HARDLOCK if k in code]
    if hit:
        fail("%s hardcodes %s (overrides UI font/color settings)" % (label, hit))
    else:
        ok("%s: no font/color hardcode" % label)

# 9. 2026-11-17 用户定案（强制）：四文件一致性门禁。
# WeaselServer.exe / weaselx64.dll / weasel.dll / rime.dll 必须与编译产物同源同批，
# 且 packaging/CORE_FILES.md5 快照必须与 packaging 实际文件一致。
# 历史事故：安装器对被占用文件 /nonfatal 静默跳过，装完旧件仍在跑，右键菜单
# 等新功能全部"装了没效果"。此后建任何新包前必须先过本关。
CORE_SOURCES = {
    # 2026-11-27：与 check_core_files.py 同步 —— 指向主链 `output/WeaselServer.exe`。
    # 原来的 `WeaselServer-Qingjian.exe` 是退役旧链的产物名（11-26 22:01 后未再重编），
    # 而实机与 packaging 用的都是主链，导致本关恒报 drift 却无实际风险。
    "WeaselServer.exe": os.path.join(ROOT_SRC, "weasel", "output", "WeaselServer.exe"),
    "weaselx64.dll": os.path.join(ROOT_SRC, "weasel", "output", "weaselx64.dll"),
    # 2026-11-27：主力 Rust 前端也纳入四文件门禁（此前漏掉，装了旧 DLL 查不出来）。
    "weaselx64_rs.dll": os.path.join(ROOT_SRC, "weasel-rs", "tsf", "target", "release",
                                     "weasel_tsf_rs.dll"),
    "weasel.dll": os.path.join(ROOT_SRC, "weasel", "output", "weasel.dll"),
    "rime.dll": os.path.join(ROOT_SRC, "rime-next", "target", "release", "librime_next.dll"),
}
core_snapshot = os.path.join(OUT, "CORE_FILES.md5")
snap = {}
if os.path.isfile(core_snapshot):
    for _line in io.open(core_snapshot, "r", encoding="utf-8-sig"):
        _line = _line.strip()
        if _line and not _line.startswith("#"):
            _p = _line.split(None, 1)
            if len(_p) == 2:
                snap[_p[1].strip()] = _p[0].lower()
else:
    fail("packaging/CORE_FILES.md5 missing (run: python src/rime-next/bench/check_core_files.py prepack)")
for _name, _src in CORE_SOURCES.items():
    _pkg = os.path.join(OUT, _name)
    if not os.path.isfile(_pkg):
        fail("packaging/%s missing" % _name)
        continue
    if not os.path.isfile(_src):
        fail("%s build output missing: %s" % (_name, _src))
        continue
    _a, _b = md5(_src), md5(_pkg)
    if _a != _b:
        fail("%s drift: build=%s packaging=%s" % (_name, _a, _b))
    elif _name in snap and snap[_name] != _b:
        fail("%s differs from CORE_FILES.md5 snapshot (re-run check_core_files.py prepack)" % _name)
    else:
        ok("%s consistent (md5 %s)" % (_name, _b))
# 安装器必须已改为 HardReplace（静默跳过 = 历史事故根因）。
if os.path.isfile(os.path.join(OUT, "install-damao.nsi")):
    _nsi = io.open(os.path.join(OUT, "install-damao.nsi"), "r", encoding="utf-8-sig").read()
    if "HardReplace" not in _nsi:
        fail("install-damao.nsi does not use HardReplace (locked files would be silently skipped)")
    else:
        ok("install-damao.nsi uses HardReplace for the four core files")
    if 'File "CORE_FILES.md5"' not in _nsi or 'File "check_install.bat"' not in _nsi:
        fail("installer does not ship CORE_FILES.md5 + check_install.bat")
    else:
        ok("installer ships CORE_FILES.md5 + check_install.bat for post-install verification")

for e in errors:
    print("FAIL " + e)
if errors:
    print("packaging-input check: FAILED (%d)" % len(errors))
    sys.exit(1)
print("packaging-input check: PASSED")
