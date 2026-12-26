#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""probe/security_audit.py -- 五笔98「独立代码安全审计」只读自检。

背景（2026-12-13 用户定案）：以后每次引入外部功能/代码，都要先看有无安全隐患/投毒。
设计来源（只学思路不抄代码）：
  - cargo-deny 的「未知源 / git 依赖默认拒绝」供应链收口思路；
  - Chromium 第三方 crate 六步人工清单里「高风险面（net/process/fs/混淆）重点精读，
    承认无法 100% 穷尽、靠自动扫描兜底」的务实边界；
  - Cargo.lock 校验和钉住 / 版本 diff 聚焦 build.rs 与网络调用的投毒特征。

核心机制 = 基线对比，不是「一次性全量告警」：
  首次 --init 把当前所有命中记为可信基线（需人工复核一次）；
  之后每次运行，只有「新增文件 / 新增特征类别 / 同文件同类命中数增加 / 新增顶层目录」
  才判为需复核，既有命中不算异常。这样老代码的常规 API 不会淹没信号，
  而新引入的外部代码一旦带网络外发、进程创建、混淆 blob 就会立即暴露。

扫描范围：自有源码（src/）+ 安装/打包脚本（packaging/）+ 所有 Cargo.toml/lock。
排除：target / deps / reference / out / _verify / 回退点* / 二进制与 huge 文件。

用法：
  python probe/security_audit.py --init       # 建立/重建基线（首次或有意更新）
  python probe/security_audit.py              # 常规审计（对比基线）
  python probe/security_audit.py --detail     # 常规审计 + 打印全部命中
退出码：0 = 无新增风险；1 = 有新增命中/新增目录需人工复核；2 = 环境/参数错误。
"""
import os
import re
import sys
import json
import hashlib
from pathlib import Path

ROOT = Path(r".")
SRC = ROOT / "src"
PKG = ROOT / "packaging"
BASELINE = Path(__file__).resolve().parent / ".security_audit_baseline.json"

SKIP_DIRS = {
    "target", "deps", "reference", "out", "_verify", "orig", "restore_point",
    ".git", "__pycache__", "_gputest", "release", "debug",
}
SKIP_PREFIX = ("回退点_", "回退点")
CODE_EXT = {".rs", ".cpp", ".c", ".h", ".hpp", ".cc", ".m", ".mm", ".toml",
            ".nsi", ".bat", ".ps1", ".sh", ".py", ".ini", ".yaml", ".yml"}
MAX_BYTES = 2 * 1024 * 1024

# (类别, 规则 id, 正则, 说明) —— 命中「调用点」而非裸词；注释在 strip 阶段去掉。
RULES = [
    ("OBFUSCATION", "base64_decode", r"base64::decode|base64_decode|from_base64|atob\s*\(|base64\.b64decode", "base64 解码"),
    ("OBFUSCATION", "hex_decode", r"hex::decode|from_hex|bytes\.fromhex", "hex 解码"),
    ("OBFUSCATION", "long_blob", r"(?<![A-Za-z0-9])[A-Za-z0-9+/=]{120,}(?![A-Za-z0-9])", "超长混淆字符串常量"),
    ("EXEC", "dynamic_exec", r"\beval\s*\(|Invoke-Expression|\biex\b|\bExecute\s*\(", "动态执行"),
    ("EXEC", "process_spawn", r"Command::new\s*\(|CreateProcess[A-Za-z]*\s*\(|ShellExecute[A-Za-z]*\s*\(|\bsystem\s*\(", "进程创建"),
    ("NET", "winhttp", r"WinHttpOpen\s*\(|WinHttpSendRequest\s*\(", "WinHTTP 外发"),
    ("NET", "wininet", r"InternetOpen[A-Za-z]*\s*\(|HttpSendRequest\s*\(", "WinINet 外发"),
    ("NET", "socket", r"socket\s*\(\s*AF_INET|\.connect\s*\(|\.send\s*\(", "socket 连接/发送"),
    ("NET", "reqwest", r"reqwest::|Client::builder\s*\(|\.get\s*\(\s*\"https?://", "Rust HTTP 客户端"),
    ("NET", "curl", r"curl_easy_(?:init|perform|setopt)\s*\(", "libcurl 请求"),
    ("NET", "url_literal", r"https?://[^\s\"'\x27)]+", "URL 字面量"),
    ("PERSIST", "autorun", r"RunOnce|\\Run\\\\|schtasks|CreateService\s*\(|HKLM.*Run", "自启动/服务持久化"),
    ("FS", "fs_write", r"fs::write\s*\(|WriteFile\s*\(|std::fs::write", "文件写入"),
    ("FS", "reg_write", r"reg\s+add\s|WriteRegStr|RegSetValue", "注册表写入"),
    ("DOWNLOAD", "downloader", r"bitsadmin|certutil\s+-urlcache|wget\s+|curl\s+|find_downloader|download_package", "下载器调用"),
]

# 合规白名单：这些 URL / 自启动 / 进程 是本项目已知的合法面，命中降价提示但不计「新增风险」。
KNOWN_OK_URL = ("rime.im", "github.com/rime", "api.github.com/repos/rime",
                "github.com/rust-lang", "docs.rs", "crates.io", "localhost",
                "127.0.0.1", "w3.org", "example.com", "microsoft.com",
                "winsparkle.org", "deepseek.com")
KNOWN_OK_SPAWN = ("addword_gui", "WeaselServer", "WeaselDictQuery", "find_addword_gui",
                  "server_exe", "current_exe", "cmd /c", "icacls", "xcopy",
                  # fix33：MSAA 取点 helper（自有安装件 weasel-carethelp.exe），与 candhost 机制同类
                  "caret_helper", "carethelp")


def strip_comments(text):
    """去 /* */ 与 // / ; 行注释，降低注释误报。按行处理，保留行号。"""
    out, in_block = [], False
    for line in text.splitlines():
        clean = line
        if in_block:
            i = clean.find("*/")
            if i < 0:
                out.append("")
                continue
            clean = clean[i + 2:]
            in_block = False
        while True:
            s = clean.find("/*")
            if s < 0:
                break
            e = clean.find("*/", s + 2)
            if e >= 0:
                clean = clean[:s] + clean[e + 2:]
            else:
                clean = clean[:s]
                in_block = True
                break
        for marker in ("//", ";"):
            i = clean.find(marker)
            if i >= 0:
                clean = clean[:i]
        out.append(clean)
    return out


def iter_files():
    for base, dirs, files in os.walk(SRC):
        dirs[:] = [d for d in dirs if d not in SKIP_DIRS and not d.startswith(SKIP_PREFIX)]
        for f in files:
            if os.path.splitext(f)[1].lower() in CODE_EXT:
                yield Path(base) / f
    for f in PKG.iterdir():
        if f.is_file() and os.path.splitext(f.name)[1].lower() in CODE_EXT:
            yield f


def rel(p):
    try:
        return p.relative_to(ROOT).as_posix()
    except ValueError:
        return p.as_posix()


def scan():
    """→ { category: { pattern_id: { relpath: count } } }  + files_count"""
    hits = {}
    nfiles = 0
    for p in iter_files():
        try:
            if p.stat().st_size > MAX_BYTES:
                continue
            text = p.read_bytes().decode("utf-8", "replace")
        except OSError:
            continue
        nfiles += 1
        lines = strip_comments(text)
        for cat, pid, pat, _ in RULES:
            rx = re.compile(pat, re.I)
            cnt = 0
            for line in lines:
                if not rx.search(line):
                    continue
                # 合法 URL / 自有进程 / 本地 mpsc send 不算异常命中
                if pid == "url_literal" and any(k in line for k in KNOWN_OK_URL):
                    continue
                if pid == "process_spawn" and any(k in line for k in KNOWN_OK_SPAWN):
                    continue
                if pid == "socket" and ".send(" in line and "mpsc" in text[:2000]:
                    continue
                cnt += 1
            if cnt:
                hits.setdefault(cat, {}).setdefault(pid, {})[rel(p)] = cnt
    return hits, nfiles


def supply_chain():
    """→ (issues, stat)：git/未知源、build.rs、proc-macro。"""
    issues, stat = [], {"locks": 0, "sources": 0, "registry": 0, "git": 0, "build_rs": 0}
    for p in SRC.rglob("Cargo.lock"):
        if "target" in p.parts or "reference" in p.parts:
            continue
        stat["locks"] += 1
        txt = p.read_text(encoding="utf-8", errors="replace")
        for m in re.finditer(r'source\s*=\s*"([^"]+)"', txt):
            stat["sources"] += 1
            src = m.group(1)
            if src.startswith("registry+"):
                stat["registry"] += 1
            elif src.startswith("git+"):
                stat["git"] += 1
                issues.append(f"git 依赖源: {rel(p)} -> {src[:90]}")
            else:
                issues.append(f"未知依赖源: {rel(p)} -> {src[:90]}")
    for p in SRC.rglob("build.rs"):
        if "target" in p.parts or "reference" in p.parts:
            continue
        stat["build_rs"] += 1
        issues.append(f"build.rs（构建期任意代码执行面）: {rel(p)}")
    for p in SRC.rglob("Cargo.toml"):
        if "target" in p.parts or "reference" in p.parts:
            continue
        txt = p.read_text(encoding="utf-8", errors="replace")
        if re.search(r"proc-macro\s*=\s*true", txt):
            issues.append(f"proc-macro crate（构建期执行面）: {rel(p)}")
    return issues, stat


def top_dirs():
    return sorted(d.name for d in SRC.iterdir() if d.is_dir()
                  and d.name not in SKIP_DIRS and not d.name.startswith(SKIP_PREFIX))


def flatten(hits):
    """→ { 'CAT|pid|relpath': count }"""
    return {f"{c}|{pid}|{rp}": n
            for c, pids in hits.items() for pid, rps in pids.items() for rp, n in rps.items()}


def main():
    args = set(sys.argv[1:])
    init = "--init" in args
    detail = "--detail" in args
    if not SRC.is_dir() or not PKG.is_dir():
        print("源码/打包目录不存在，审计中止:", SRC)
        return 2

    hits, nfiles = scan()
    flat = flatten(hits)
    chain_issues, chain_stat = supply_chain()
    dirs = top_dirs()

    print("=" * 70)
    print("五笔98 · 独立代码安全审计（只读）")
    print("=" * 70)
    print(f"扫描自有源码/脚本: {nfiles} 个（排除 target/deps/reference/回退点）")
    print(f"供应链: {chain_stat['locks']} 个 Cargo.lock / {chain_stat['sources']} 个来源条目"
          f" / registry {chain_stat['registry']} / git {chain_stat['git']}"
          f" / build.rs {chain_stat['build_rs']}")
    print(f"顶层自有目录: {len(dirs)} 个")

    if init:
        BASELINE.write_text(json.dumps({
            "hits": flat, "dirs": dirs,
            "chain_issues": chain_issues,
            "sha256": hashlib.sha256(json.dumps(sorted(flat.items()), ensure_ascii=False).encode()).hexdigest(),
        }, ensure_ascii=False, indent=2), encoding="utf-8")
        print(f"\n[INIT] 基线已建立: {BASELINE}")
        print("       请人工复核下方全部命中后再把基线视为可信。")
        print(f"       基线命中条目: {len(flat)}；顶层目录: {len(dirs)}；供应链问题: {len(chain_issues)}")
        if detail:
            for k, n in sorted(flat.items()):
                print(f"   {n:3}  {k}")
        return 0

    if not BASELINE.exists():
        print("\n[ERROR] 基线不存在。首次运行请用 --init 建立并人工复核。")
        return 2

    base = json.loads(BASELINE.read_text(encoding="utf-8"))
    bh = base.get("hits", {})
    new_hits = {k: n for k, n in flat.items() if k not in bh or n > bh[k]}
    gone_hits = {k: n for k, n in bh.items() if k not in flat or flat[k] < n}
    new_dirs = sorted(set(dirs) - set(base.get("dirs", [])))
    new_chain = [x for x in chain_issues if x not in base.get("chain_issues", [])]

    print("\n[1] 供应链新增风险（git/未知源/build.rs/proc-macro）")
    if new_chain:
        for x in new_chain:
            print("   [NEW]", x)
    else:
        print("   (none) 与基线一致")
    print("\n[2] 新增顶层目录（引入外部代码的信号）")
    if new_dirs:
        for d in new_dirs:
            print("   [NEW DIR]", d)
    else:
        print("   (none)")
    print("\n[3] 新增投毒特征命中（混淆/进程/网络/持久化/下载）")
    if new_hits:
        for k, n in sorted(new_hits.items()):
            print(f"   [NEW] {n:3}  {k}")
    else:
        print("   (none) 全部命中与基线一致")
    if gone_hits:
        print(f"\n[提示] {len(gone_hits)} 处基线命中已消失/减少（属代码清理，正常）")

    if detail:
        print("\n[附] 全部命中（含基线内）")
        for k, n in sorted(flat.items()):
            mark = "NEW" if k in new_hits else "   "
            print(f"   {mark} {n:3}  {k}")

    total_new = len(new_chain) + len(new_dirs) + len(new_hits)
    print("\n" + "=" * 70)
    if total_new == 0:
        print("[OK] 无新增安全风险；与已复核基线一致。")
    else:
        print(f"[REVIEW] 新增 {total_new} 项需人工复核——确认是否为有意引入的外部功能/代码，")
        print("          并核对来源、许可证、网络/进程/持久化必要性，复核后可用 --init 更新基线。")
    print("=" * 70)
    return 1 if total_new else 0


if __name__ == "__main__":
    sys.exit(main())
