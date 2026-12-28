#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""每轮「更新」必跑：上游 + 固定清单 + ximeiorg 组织级扫描。

用法：python check_upstream.py [days]
  days = 只看近 N 天有推送的仓库（默认 7）；0 = 全部列出。

输出每个仓库的最新提交 sha8 / 日期 / message 首行，供「检索表」直接使用。
不修改任何文件、不联网写操作——纯只读 GET。
"""
import urllib.request, json, ssl, sys, datetime, time

UA = {"User-Agent": "WorkBuddy", "Accept": "application/vnd.github+json"}
CTX = ssl.create_default_context()

# 固定清单（与 docs/更新必查项目清单.md 对应）
REPOS = [
    "rime/weasel", "rime/librime",
    "luckbloke/RustTerm", "luckbloke/RustTerm-Egui",
    "goliajp/inputx", "huanfeng/WindInput", "ximeiorg/Xime",
    "BambooEngine/bamboo-core", "rimecraft-rs/rimecraft",
    "fxliang/fcitx5-android",
    "chewing/windows-chewing-tsf",
    "metasequoiaime/msime-windows", "tanpero/Yi",  # 水杉 Windows TSF 版（组织名≠仓库名）
    # 2026-12-13 用户定案：Ferrite（MIT，Rust/egui YAML 编辑器）纳入每轮同步，
    # 与 probe/sync_ferrite_yaml_editor.py 配对；只取 YAML 编辑能力，命令直通车 dcge 用。
    "OlaProeis/Ferrite",
    # 2026-12-24 用户定案：小狼毫 RS（Rust 2024 全量重写 Windows Rime 前端，TLA+ 规约 + PBT）
    # 纳入每轮同步；fix37 已借鉴密码/隐私框直通、标准 compartment 双向同步、注入键
    # dwExtraInfo 打标、空焦点 50ms 容忍、UILess 候选列表 UIElement、锚点校验六项机制。
    "ksqsf/weasel-rs",
    # 2026-12-25 用户定案：MiniIME（Android 纯离线拼音输入法，4M/12M INT8 本地重排 +
    # Bigram PMI / 字符 3-gram / 18 类词性 PosLm / 条件 PMI 下一词联想）纳入每轮同步；
    # 只取「小模型重排 + 统计语言模型分层 + 零延迟联想」机制，不复制代码、不跨平台移植。
    "jackaltong/offline-Input-Method-Editor",
    # 2026-12-26 用户定案：rime.toy（fxliang，Rust 重写 Rime 的 Windows 试验项目，默认分支 rust）
    # 纳入每轮同步；只取「渲染/输入解耦、Host↔UI Protobuf v1 契约、revision/epoch、Job Object」
    # 架构思路（fix63/fix64 已参考其「UI 按自己节奏渲染」），不复制代码、全流程保持 Rust。
    "fxliang/rime.toy",
    # 2026-12-27 用户定案：同赛道五笔项目纳入每轮必查（只学机制不抄代码）。
    # 海峰五笔：86/98 双版、10 万余字、四档词库，98 生僻字覆盖度对照（我方 31,868 字）。
    "haifengwubi/haifengwubi",
    # 薄壳 TSF + 独立引擎进程，与本项目进程结构同构；20.7 万词库含古诗词整句，整句组织对照。
    "whatisnull/wubi-ime",
]
# 2026-12-05 核实：青简官方 GitHub 账号 qingjian-team 已整体 404（用户/repo/releases
# API 全 404、组织下 0 仓库），但官网 qingjian.app 仍在引用旧地址；官方同步镜像在
# Gitee 且活跃（本体 12-03、models 12-04 有推送）。改从 Gitee 拉取提交。
GITEE_REPOS = [
    "qingjian-team/qingjian",
    # 2026-12-27 用户定案：风行五笔（纯 Rust 前端 TSF + 独立引擎、不依赖 Rime），
    # 智能标点配对光标定位、修 WPS 状态栏闪现、热路径降分配、9.8 万词库 + Unicode17 CJK A~J。
    "cztj/fxwb",
]
# 用户 2026-11-29 15:17 指定：整个 ximeiorg 组织为必查对象
ORG = "ximeiorg"

# 2026-12-25 用户定案：/releases 页也纳入每轮必查。
# MiniIME 的关键更新（Lite/Pro 双版本、INT8 重排模型、词库碎片净化、PosLm）
# 只在 releases 发布说明与 assets 里，commits 首行看不出，故单独走 releases API。
RELEASE_REPOS = ["jackaltong/offline-Input-Method-Editor"]


def get(url):
    # 代理偶发 502 / SSL EOF，重试 3 次（间隔 1.5s）
    last = None
    for i in range(3):
        try:
            req = urllib.request.Request(url, headers=UA)
            with urllib.request.urlopen(req, timeout=25, context=CTX) as r:
                return json.load(r)
        except Exception as e:
            last = e
            if i < 2:
                time.sleep(1.5)
    raise last


def commits(repo):
    try:
        data = get(f"https://api.github.com/repos/{repo}/commits?per_page=1")
        c = data[0]
        return c["sha"][:8], c["commit"]["committer"]["date"][:10], c["commit"]["message"].splitlines()[0]
    except Exception as e:
        return "ERROR", "-", f"{type(e).__name__}: {str(e)[:50]}"


def gitee_commits(repo):
    """Gitee API v5：commit 结构与 GitHub 不同（commit.committer.date / message）。"""
    try:
        data = get(f"https://gitee.com/api/v5/repos/{repo}/commits?per_page=1")
        c = data[0]
        cm = c.get("commit", {})
        d = cm.get("committer", {}).get("date", "")[:10]
        msg = cm.get("message", "").splitlines()[0]
        return c.get("sha", "")[:8], d or "-", msg
    except Exception as e:
        return "ERROR", "-", f"{type(e).__name__}: {str(e)[:50]}"


def releases(repo):
    """返回 [(tag, 发布日期, 名称, [(asset名, 字节数)])]，按发布时间倒序。"""
    try:
        data = get(f"https://api.github.com/repos/{repo}/releases?per_page=5")
        out = []
        for r in data:
            if r.get("draft"):
                continue
            out.append((
                r.get("tag_name", "-"),
                (r.get("published_at") or "")[:10],
                (r.get("name") or "").strip(),
                [(a.get("name", "?"), a.get("size", 0)) for a in r.get("assets", [])],
            ))
        return out
    except Exception as e:
        return [("ERROR", "-", f"{type(e).__name__}: {str(e)[:50]}", [])]


def main():
    days = int(sys.argv[1]) if len(sys.argv) > 1 else 7
    cutoff = (datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(days=days)).date() if days else None

    print(f"=== 固定清单（{len(REPOS)} 仓库）===")
    for repo in REPOS:
        sha, d, msg = commits(repo)
        print(f"{repo:34} {sha:9} {d:10} {msg[:64]}")

    print(f"\n=== Gitee 官方镜像（{len(GITEE_REPOS)} 仓库，GitHub 账号已下线）===")
    for repo in GITEE_REPOS:
        sha, d, msg = gitee_commits(repo)
        print(f"{repo:34} {sha:9} {d:10} {msg[:64]}")

    print(f"\n=== 组织级必查：{ORG}（用户指定）===")
    try:
        repos = get(f"https://api.github.com/orgs/{ORG}/repos?per_page=100&sort=updated")
        print(f"组织共 {len(repos)} 仓库")
        for x in repos:
            pushed = x["pushed_at"][:10]
            if cutoff and datetime.date.fromisoformat(pushed) < cutoff:
                continue
            sha, d, msg = commits(f"{ORG}/{x['name']}")
            print(f"{ORG+'/'+x['name']:34} {sha:9} {d:10} {msg[:48]}")
    except Exception as e:
        print("组织扫描失败:", type(e).__name__, str(e)[:80])

    print(f"\n=== Releases 必查（{len(RELEASE_REPOS)} 仓库，近 {days} 天）===")
    for repo in RELEASE_REPOS:
        for i, (tag, d, name, assets) in enumerate(releases(repo)[:3]):
            fresh = cutoff and d != "-" and datetime.date.fromisoformat(d) >= cutoff
            flag = "NEW" if fresh else ("最新" if i == 0 else "")
            print(f"{(repo if i == 0 else ''):48} {tag:10} {d:10} {flag:5} {name[:32]:32} assets={len(assets)}")
            for an, sz in assets[:6]:
                print(f"    - {an:46} {sz:,} B")


if __name__ == "__main__":
    main()
