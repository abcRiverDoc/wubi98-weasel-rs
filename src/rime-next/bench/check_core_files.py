# -*- coding: utf-8 -*-
"""核心文件一致性门禁（2026-11-17 用户定案，强制）

背景：WeaselServer.exe / weaselx64.dll / weasel.dll / rime.dll / weasel_core.dll 五个文件
用 boost::serialization 传 IPC 数据，**任何一个与批次不一致都会静默故障**
（右键菜单消失、皮肤丢失、IPC input stream error）。历史上安装器对被占用
文件 /nonfatal 静默跳过，装完看着成功、实际旧件仍在跑 —— 本工具就是堵这个洞。

用法（二选一）：
  python check_core_files.py prepack
      建新包前必跑：编译产物 vs packaging/ 五文件逐一比对，
      全部一致才生成/刷新 packaging/CORE_FILES.md5 快照（安装后校验的基准）。
  python check_core_files.py postinstall [安装目录]
      安装后必跑：系统目录（默认 C:\\Program Files\\Rime\\weasel-1.0.0）
      vs packaging/CORE_FILES.md5 快照，任何一个不一致立刻报错。
"""
import hashlib
import io
import os
import sys

HERE = os.path.abspath(os.path.dirname(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))  # 项目根

# 核心文件：packaging 名 -> 编译产物路径（相对项目根）
#
# 2026-11-19：从「四文件」扩到**五文件** —— `weasel_core.dll` 已经承载实际逻辑
# （候选覆盖引擎、布局计算、词典操作、输入串前缀模式判据），它一旦与 exe 不是
# 同批，服务端所有 Rust 调用都会静默回落到 C++：功能还在，但改的 Rust 代码
# 一点没生效，且没有任何报错。这种「装了新包、行为没变」最难查，必须一起卡。
CORE_FILES = {
    # 2026-11-27：改指**主链** `output/WeaselServer.exe`（由 build_ws.sh 产出，
    # 即 08:20 那次、实机验证过 `\` 大写数字的服务端）。
    # 原先指向 `WeaselServer-Qingjian.exe`，那是 `build_ws_qingjian.sh` 的旧产物名；
    # 两者的源码与编译宏完全相同（只差 bld 目录与输出名），但旧链从 11-26 22:01
    # 之后就不再重编，于是门禁一直在拿一个退役产物卡在役产物 —— 实机与 packaging
    # 都是主链，却被判「drift」。这里对齐现实，别再让门禁盯退役文件。
    "WeaselServer.exe": os.path.join("src", "weasel", "output", "WeaselServer.exe"),
    "weaselx64.dll":    os.path.join("src", "weasel", "output", "weaselx64.dll"),
    # 2026-11-27：**主力前端补进门禁**。此前它不在这份清单里，装了旧 DLL 也查不出来 ——
    # 今天一整天的「改了没反应 / 上屏还是 C」有一半是这个漏洞造成的。
    # 它和 C++ 前端一样必须与编译产物同批。
    "weaselx64_rs.dll": os.path.join("src", "weasel-rs", "tsf", "target", "release",
                                     "weasel_tsf_rs.dll"),
    "weasel.dll":       os.path.join("src", "weasel", "output", "weasel.dll"),
    "rime.dll":         os.path.join("src", "rime-next", "target", "release", "librime_next.dll"),
    "weasel_core.dll":  os.path.join("src", "weasel-rs", "weasel_core", "target",
                                     "x86_64-pc-windows-msvc", "release",
                                     "weasel_core.dll"),
}
SNAPSHOT = os.path.join(ROOT, "packaging", "CORE_FILES.md5")
DEFAULT_INSTDIR = r"C:\Program Files\Rime\weasel-1.0.0"

errors = []


def fail(msg):
    errors.append(msg)
    print("FAIL " + msg)


def ok(msg):
    print("OK   " + msg)


def md5(path):
    h = hashlib.md5()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


# ---------------------------------------------------------------------------
# 构建产物时间链（2026-11-19 新增，强制）
#
# 规则：每个产物必须**新于**它依赖的所有源码。时间戳是「改动是否进了产物」
# 唯一可信的证据 —— 构建脚本返回 DONE 不代表成功（编译失败不会中断）。
# ---------------------------------------------------------------------------
# 服务端专用头文件：只有 src/weasel/RimeWithWeasel/ 引用它们，
# WeaselUI / WeaselIPC / WeaselTSF 完全不 include（已 grep 确认）。
# 前端产物在算「最新源码」时必须排除，否则改这些头会让门禁误报。
# 服务端专用头：只有 src/weasel/RimeWithWeasel/、WeaselServer/、WeaselDeployer/
# 引用，WeaselUI / WeaselIPC / WeaselTSF 完全不 include（均经 grep 确认）。
# 算前端产物的「最新源码」时必须排除，否则改服务端接口会让前端 DLL 被误判过期
# —— 2026-11-19 已连续踩三轮：改一个服务端头 = 多 5 分钟编译 + 用户重启一次。
SERVER_ONLY_HEADERS = (
    "CandidateOps.h",
    "CandidateOpsClaim.h",
    # 覆盖库 / 覆盖引擎 / 服务端主 handler：只有服务端与部署工具引用。
    "OverrideDB.h",
    "OverrideEngine.h",
    "RimeWithWeasel.h",
    # 服务端专用 Rust 桥接声明（2026-11-19 从 WeaselCoreLink.h 拆出）。
    "WeaselCoreLinkServer.h",
)

BUILD_CHAINS = [
    # (产物相对路径, [参与编译的源码目录], [需要排除的头文件名])
    # 2026-11-27：x64 侧改盯主链 `bld/x64/lib`（build_ws.sh 产出，与在役 exe 同批）；
    # `bld/x64-qingjian/lib` 是退役旧链，不再作为门禁对象（留着只会持续误报）。
    ("src/weasel/bld/x64/lib/WeaselUI.lib",
     ["src/weasel/WeaselUI", "src/weasel/include"], SERVER_ONLY_HEADERS),
    ("src/weasel/bld/x64/lib/WeaselIPC.lib",
     ["src/weasel/WeaselIPC", "src/weasel/include"], SERVER_ONLY_HEADERS),
    ("src/weasel/bld/x86-qingjian/lib/WeaselUI.lib",
     ["src/weasel/WeaselUI", "src/weasel/include"], SERVER_ONLY_HEADERS),
    ("src/weasel/bld/x86-qingjian/lib/WeaselIPC.lib",
     ["src/weasel/WeaselIPC", "src/weasel/include"], SERVER_ONLY_HEADERS),
    ("src/weasel/output/weaselx64.dll",
     ["src/weasel/WeaselTSF", "src/weasel/WeaselUI",
      "src/weasel/WeaselIPC", "src/weasel/include"], SERVER_ONLY_HEADERS),
    ("src/weasel/output/weasel.dll",
     ["src/weasel/WeaselTSF", "src/weasel/WeaselUI",
      "src/weasel/WeaselIPC", "src/weasel/include"], SERVER_ONLY_HEADERS),
    # Rust 主力前端：`.rs` 改了但没重编时，宿主仍然跑旧 DLL，症状就是
    # 「改了没反应」。和 C++ 产物一样卡时间链。
    ("src/weasel-rs/tsf/target/release/weasel_tsf_rs.dll",
     ["src/weasel-rs/tsf/src"], ()),
    ("src/weasel/output/WeaselServer.exe",
     ["src/weasel/RimeWithWeasel", "src/weasel/WeaselIPCServer",
      "src/weasel/WeaselServer", "src/weasel/WeaselUI", "src/weasel/include"],
     ()),
    # Rust 核心：`.rs` 源码变了但 DLL 没重编时，服务端会**静默回落到 C++**，
    # 现象是「装了新包、行为没变」。必须和 C++ 产物一样卡时间链。
    # 2026-11-19：切到 MSVC target —— `rusqlite` 的 bundled 特性要编译 sqlite3.c，
    # 需要 C 编译器，而 GNU host 没有 gcc（cc-rs 找不到 gcc.exe）。MSVC 有 cl.exe。
    ("src/weasel-rs/weasel_core/target/x86_64-pc-windows-msvc/release/weasel_core.dll",
     ["src/weasel-rs/weasel_core/src"], ()),
]

# 源码扩展名：C++ 与 Rust 都要。Rust 侧产物（weasel_core.dll）的时间链
# 之前是假通过 —— 只扫 .cpp/.h/.hpp，`.rs` 改动完全看不见，扫不到文件时
# mtime 退回 1970，任何产物都「比源码新」。
_SRC_EXT = (".cpp", ".h", ".hpp", ".rs")
_SKIP_DIRS = {"deps", "bld", "output", "target", "third_party"}


def _fmt(ts):
    import time as _t
    return _t.strftime("%Y-%m-%d %H:%M:%S", _t.localtime(ts))


def _newest_source(dirs, exclude=()):
    """返回 (最新 mtime, 对应文件)；只扫 .cpp/.h/.hpp，跳过第三方目录。

    exclude 里的文件名会被跳过（用于「服务端专用头」这类不该影响前端的文件）。
    """
    newest = (0.0, "")
    skip = set(exclude)
    for rel in dirs:
        base = os.path.join(ROOT, rel)
        if not os.path.isdir(base):
            continue
        for dp, dns, fns in os.walk(base):
            dns[:] = [d for d in dns if d not in _SKIP_DIRS]
            for fn in fns:
                if not fn.lower().endswith(_SRC_EXT):
                    continue
                if fn in skip:
                    continue
                p = os.path.join(dp, fn)
                try:
                    t = os.path.getmtime(p)
                except OSError:
                    continue
                if t > newest[0]:
                    newest = (t, p)
    return newest


def do_check_freshness():
    print("== 构建产物时间链（产物必须新于它依赖的源码）==")
    all_ok = True
    for out_rel, src_dirs, exclude in BUILD_CHAINS:
        out_abs = os.path.join(ROOT, out_rel)
        name = os.path.basename(out_rel)
        if not os.path.isfile(out_abs):
            fail("%s 不存在（未构建）" % out_rel)
            all_ok = False
            continue
        out_t = os.path.getmtime(out_abs)
        src_t, src_p = _newest_source(src_dirs, exclude)
        if src_t > out_t:
            fail("%s 比源码旧 —— 编译没跑完或编译失败，禁止打包\n"
                 "       产物 = %s\n"
                 "       源码 = %s  (%s)"
                 % (name, _fmt(out_t), _fmt(src_t),
                    os.path.relpath(src_p, ROOT)))
            all_ok = False
        else:
            ok("%-22s 正常（产物 %s ≥ 源码 %s）"
               % (name, _fmt(out_t), _fmt(src_t)))
    return all_ok


def load_snapshot():
    """读 CORE_FILES.md5 -> {packaging名: md5}；不存在则报错。"""
    if not os.path.isfile(SNAPSHOT):
        fail("packaging/CORE_FILES.md5 不存在 —— 先跑 prepack 生成快照")
        return {}
    out = {}
    for line in io.open(SNAPSHOT, "r", encoding="utf-8-sig"):
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(None, 1)
        if len(parts) == 2:
            out[parts[1].strip()] = parts[0].lower()
    return out


def do_prepack():
    # 2026-11-19：先核对构建时间链，再做五文件比对。
    # 事故背景：build_ws 因 `OverrideEngine.obj: Permission denied`（杀软瞬时
    # 占用）编译失败，但构建脚本**不会中断** —— build_tsf 仍用旧 WeaselUI.lib
    # 链接出一个时间戳很新的 DLL，而服务端 exe 停在旧时间。差一点打出
    # 「改动没进产物」的包。时间戳是唯一可信证据，所以前置强制检查。
    if not do_check_freshness():
        print("\nprepack: FAILED —— 构建产物时间链不成立，禁止打包")
        return 1
    snap_lines = []
    all_ok = True
    print("\n== prepack：编译产物 vs packaging/ 五文件一致性 ==")
    for name, rel in CORE_FILES.items():
        src = os.path.join(ROOT, rel)
        dst = os.path.join(ROOT, "packaging", name)
        if not os.path.isfile(src):
            fail("%s 编译产物缺失: %s" % (name, rel))
            all_ok = False
            continue
        if not os.path.isfile(dst):
            fail("%s packaging 缺失: packaging/%s" % (name, name))
            all_ok = False
            continue
        a, b = md5(src), md5(dst)
        if a != b:
            fail("%s 不一致: 编译产物=%s packaging=%s（先同步再打包）" % (name, a, b))
            all_ok = False
        else:
            ok("%s 一致 (%s)" % (name, a))
        snap_lines.append("%s  %s" % (b, name))
    if not all_ok:
        print("\nprepack: FAILED —— 五文件未对齐，禁止打包")
        return 1
    with io.open(SNAPSHOT, "w", encoding="utf-8") as f:
        f.write("# 五文件快照（check_core_files.py prepack 生成，postinstall 以它为准）\n")
        f.write("\n".join(snap_lines) + "\n")
    print("\nprepack: PASSED —— 快照已写入 packaging/CORE_FILES.md5")
    return 0


def do_postinstall(instdir):
    snap = load_snapshot()
    if errors:
        return 1
    print("== postinstall：%s vs CORE_FILES.md5 ==" % instdir)
    for name, want in snap.items():
        p = os.path.join(instdir, name)
        if not os.path.isfile(p):
            fail("%s 安装目录里不存在: %s" % (name, p))
            continue
        got = md5(p)
        if got != want:
            fail("%s 仍是旧件: 安装目录=%s 应为=%s —— 替换没成功！" % (name, got, want))
        else:
            ok("%s 已是新版 (%s)" % (name, got))
    if errors:
        print("\npostinstall: FAILED —— 存在未替换成功的文件，功能不会生效")
        return 1
    print("\npostinstall: PASSED —— 五文件全部一致，可正常使用")
    return 0


def main():
    mode = sys.argv[1] if len(sys.argv) > 1 else ""
    if mode == "prepack":
        rc = do_prepack()
    elif mode == "postinstall":
        instdir = sys.argv[2] if len(sys.argv) > 2 else DEFAULT_INSTDIR
        rc = do_postinstall(instdir)
    else:
        print(__doc__)
        rc = 2
    for e in errors:
        print("FAIL " + e)
    sys.exit(rc)


if __name__ == "__main__":
    main()
