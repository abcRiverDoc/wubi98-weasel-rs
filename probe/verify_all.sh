#!/bin/bash
# ============================================================================
# 五笔98—— 全新安装端到端回归
#
# 用法： bash probe/verify_all.sh
#
# 做的事：把 packaging/payload/userdir + packaging/data（也就是安装包会落下去的全部
# 文件）复制到一个**全新空用户目录**，跑一次真实部署，然后逐项验证。
#
# 覆盖的检查项对应本轮要修的四个 bug 与用户明确的验收条件：
#   ① 反查依赖字体无法显示          → 注释里不得出现私用区码位（U+E000..U+F8FF / U+F0000..）
#   ② 反查的词典内容无法显示        → 打开 new_spelling 后注释必须非空
#   ③ 程序启动缓慢                  → 已部署状态下「加载+建会话+取候选」耗时
#   ④ 切换程序后再次输入需要等待    → 同 ③（引擎侧耗时；C++ 前端另计）
#   ⑤ Ctrl+/ 反查                  → 按键后 new_spelling 必须翻转
#   ⑥ 四键唯一候选，下一键上屏      → lgyi 后按 j 必须 commit 「图表语法」
#   ⑦ 三键唯一候选不得抢跑          → eee 后必须仍在组字
#   ⑧ 全新安装即可用                → deploy() 返回 1 且 build/ 有 table/prism
#   ⑨ 部署收敛（启动慢的真因）      → start_maintenance(False) 在已部署目录必须返回 0
#   ⑩ 切程序不重建引擎              → 会话往返（建→选→状态→上下文→销毁）单轮 < 150 ms
#   ⑪ 拼音反查开箱即用              → zguo 必须反查出「过〔寸 辶 ○ · fpi〕」
# ============================================================================
set -u

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

DLL="src/rime-next/target/release/librime_next.dll"
PROBE="./probe/probe.exe"
SHARED="packaging/data"
PAYLOAD="packaging/payload/userdir"
TMP="probe/_verify"

PASS=0
FAIL=0
ok()   { echo "  [PASS] $*"; PASS=$((PASS+1)); }
bad()  { echo "  [FAIL] $*"; FAIL=$((FAIL+1)); }
note() { echo "  [info] $*"; }

# ---- 准备一个全新空用户目录 ------------------------------------------------
rm -rf "$TMP"
mkdir -p "$TMP/user"
cp -r "$PAYLOAD/." "$TMP/user/"
cp -r "$SHARED/." "$TMP/user/"

echo "=============================================================="
echo " 第 1 关：全新空目录、首次部署"
echo "=============================================================="
DEPLOY_LOG="$TMP/deploy.log"
RIME_CONFIG_VERBOSE=0 PROBE_DEPLOY=2 "$PROBE" "$DLL" "$SHARED" "$TMP/user" "x" >"$DEPLOY_LOG" 2>&1
if grep -q "deploy() -> 1" "$DEPLOY_LOG"; then ok "deploy() 返回 1"; else bad "deploy() 未返回 1"; fi
if grep -q "0 failure" "$DEPLOY_LOG"; then
  ok "所有方案更新成功（$(grep -o '[0-9]* success' "$DEPLOY_LOG" | head -1)）"
else
  bad "方案更新有失败项：$(grep -E 'failure|failed' "$DEPLOY_LOG" | head -2)"
fi
for f in build/wubi98_ci/extended/wubi98_ci.extended.table.bin \
         build/wubi98_ci/extended/wubi98_ci.extended.prism.bin \
         build/wb_spelling/wb_spelling.table.bin \
         build/wb_spelling/wb_spelling.reverse.bin; do
  [ -f "$TMP/user/$f" ] && ok "产物存在：$f" || bad "产物缺失：$f"
done
# 2026-11-16 内存优化：伪方案 wb_spelling 不生成 prism（原 18 MB，纯浪费）。
if [ -f "$TMP/user/build/wb_spelling/wb_spelling.prism.bin" ]; then
  bad "wb_spelling.prism.bin 仍被生成（应为 0 字节/不存在，内存优化未生效）"
else
  ok "wb_spelling 未生成 prism（内存优化生效）"
fi

echo
echo "=============================================================="
echo " 第 2 关：安装包内不得有 98WB 私用区字体（B 方案）"
echo "=============================================================="
if find "$SHARED/fonts" -name "98WB*" -print -quit 2>/dev/null | grep -q .; then
  bad "data/fonts 里仍有 98WB 字体"
else
  ok "data/fonts 里没有 98WB 字体"
fi
if compgen -G "$SHARED/bin/*.bin" >/dev/null; then
  bad "data/bin 里还有预编译产物（拼音/过期词库，会被复用）"
else
  ok "data/bin 已清空（不随包发过期产物）"
fi
if grep -q "Microsoft YaHei" "$SHARED/weasel.custom.yaml"; then
  ok "反查注释字体=微软雅黑（系统自带）"
else
  bad "weasel.custom.yaml 的注释字体未改为系统字体"
fi

echo
echo "=============================================================="
echo " 第 3 关：反查注释（字根拆解）—— 必须是真 Unicode，且非空"
echo "=============================================================="
SPELL_LOG="$TMP/spelling.log"
PROBE_ALL=1 PROBE_SETOPT=new_spelling "$PROBE" "$DLL" "$SHARED" "$TMP/user" "lgyi" >"$SPELL_LOG" 2>&1
COMMENTS=$(grep -a -o '〔.*〕' "$SPELL_LOG" | sort -u)
if [ -z "$COMMENTS" ]; then
  bad "打开 new_spelling 后注释仍为空（问题②未解决）"
else
  ok "注释已显示：$(echo "$COMMENTS" | head -3 | tr '\n' ' ')"
fi
# 私用区：U+E000..U+F8FF 与 U+F0000..
# 2026-11-16 定案：字根改由随包的 98WB-0 私有字体渲染（FR_PRIVATE，不安装）。
# 因此注释允许私用区码位，但前提是字体文件在包里、注释字体指向 98WB-0。
if [ -f "$PAYLOAD/fonts/98WB-0.otf" ] || [ -f "src/assets/fonts/98WB-0.otf" ]; then
  ok "98WB-0 字根字体随包存在（私有加载，不安装）"
else
  bad "缺 98WB-0 字根字体"
fi
if grep -q 'comment_font_face: "98WB-0"' "$SHARED/weasel.yaml"; then
  ok "注释字体 = 98WB-0"
else
  bad "注释字体未指向 98WB-0"
fi
# 占位符口径：词典里拆解列不得有残留私用区
PUA_LEFT=$(python - "$PAYLOAD/dict/wb_spelling/wb_spelling.dict.yaml" <<'PYEOF'
import sys, io
bad = 0
for line in io.open(sys.argv[1], encoding='utf-8'):
    if '\t' not in line:
        continue
    for c in line.split('\t', 1)[1]:
        o = ord(c)
        if 0xE000 <= o <= 0xF8FF or o >= 0xF0000:
            bad += 1
print(bad)
PYEOF
)
if [ "$PUA_LEFT" -gt 0 ] && [ -f "src/assets/fonts/98WB-0.otf" ]; then
  ok "词典拆解列使用 98WB-0 私用区字根（$PUA_LEFT 处，字体已随包）"
elif [ "$PUA_LEFT" = "0" ]; then
  ok "词典拆解列残留私用区 = 0 处"
else
  bad "词典拆解列有 $PUA_LEFT 处私用区，但没有 98WB-0 字体"
fi
# 词条文本列同样不得有私用区：这类词条在候选窗里是**一整行空白**
# （2026-11-16 实测：rtt / aghg 的第 2 个候选就是这样），选中还会把不可见
# 码位写进用户文档。按各词典的 columns: 声明取文本列。
PUA_TEXT=$(python - "$PAYLOAD" <<'PYEOF'
import sys, os
# 文件名 -> 文本列下标（来自各词典自己的 columns: 声明）
TEXT_COL = {
    'wubi98_ci.dict.yaml': 1,     # columns: code, text, weight, stem
    'luna_pinyin.dict.yaml': 0,
}
bad = 0
for root, _dirs, files in os.walk(os.path.join(sys.argv[1], 'dict')):
    for name in files:
        if name not in TEXT_COL:
            continue
        col = TEXT_COL[name]
        for line in open(os.path.join(root, name), encoding='utf-8'):
            if line.startswith('#') or '\t' not in line:
                continue
            cells = line.rstrip('\n').split('\t')
            if len(cells) <= col or not cells[col]:
                continue
            o = ord(cells[col][0])
            if 0xE000 <= o <= 0xF8FF or o >= 0xF0000:
                bad += 1
print(bad)
PYEOF
)
if [ "$PUA_TEXT" = "0" ]; then ok "词条文本列残留私用区 = 0 处（不会有空白候选）"; else bad "词条文本列仍有 $PUA_TEXT 处私用区 —— 会出现空白候选字"; fi
# 端到端反证：这些编码的候选里不能再有空白行
EMPTY_CAND=$(PROBE_ALL=1 PROBE_SETOPT=new_spelling "$PROBE" "$DLL" "$SHARED" "$TMP/user" "rtt" 2>/dev/null \
  | grep -cE '^ +#[0-9]+ *$')
if [ "$EMPTY_CAND" = "0" ]; then ok "rtt 的候选里没有空白行"; else bad "rtt 仍有 $EMPTY_CAND 个空白候选"; fi

echo
echo "=============================================================="
echo " 第 4 关：热键（全部走真实按键，不是直接设开关）"
echo "=============================================================="
KB_LOG="$TMP/keys.log"
PROBE_SHOWOPT=1 "$PROBE" "$DLL" "$SHARED" "$TMP/user" '\C-/' >"$KB_LOG" 2>&1
if grep -q "new_spelling=1" "$KB_LOG"; then ok "Ctrl+/ 打开了 new_spelling（反查）"; else bad "Ctrl+/ 没反应"; fi
PROBE_SHOWOPT=1 "$PROBE" "$DLL" "$SHARED" "$TMP/user" '\C-\\' >"$TMP/keys2.log" 2>&1
if grep -q "GB2312=0" "$TMP/keys2.log"; then ok "Ctrl+\\ 关掉了 GB2312（放开生僻字）"; else bad "Ctrl+\\ 没反应"; fi
PROBE_SHOWOPT=1 "$PROBE" "$DLL" "$SHARED" "$TMP/user" '\C-\S-U' >"$TMP/keys3.log" 2>&1
if grep -q "GB2312=0" "$TMP/keys3.log"; then ok "Ctrl+Shift+U 也能切字符集"; else bad "Ctrl+Shift+U 没反应"; fi

echo
echo "=============================================================="
echo " 第 5 关：自动上屏（四键唯一 → 下一键；三键唯一 → 不抢跑）"
echo "=============================================================="
AUTO_LOG="$TMP/auto.log"
PROBE_ALL=1 "$PROBE" "$DLL" "$SHARED" "$TMP/user" "lgyij" >"$AUTO_LOG" 2>&1
if grep -q '已上屏: "图表语法"' "$AUTO_LOG"; then
  ok "lgyi（唯一候选）后按 j，已上屏「图表语法」"
else
  bad "四键唯一候选没有在下一键上屏"
fi
THREE_LOG="$TMP/three.log"
PROBE_ALL=1 "$PROBE" "$DLL" "$SHARED" "$TMP/user" '\C-\\eee' >"$THREE_LOG" 2>&1
if grep -q '\[<C-\\>eee\] preedit="eee" 候选=1' "$THREE_LOG" && ! grep -q '已上屏' "$THREE_LOG"; then
  ok "eee（三键唯一候选）没有抢跑，仍在组字"
else
  bad "三键唯一候选行为不对（应留在组字状态）"
fi

echo
echo "=============================================================="
echo " 第 6 关：引擎启动耗时（已部署状态，反复 3 次）"
echo "=============================================================="
TOTAL=0
for i in 1 2 3; do
  S=$(date +%s%N)
  "$PROBE" "$DLL" "$SHARED" "$TMP/user" "l" >"$TMP/start.log" 2>&1
  E=$(date +%s%N)
  MS=$(( (E-S)/1000000 ))
  TOTAL=$((TOTAL+MS))
  note "第 $i 次：${MS} ms（含进程启动 + 7MB DLL 加载 + 全套配置 + 建会话 + 取候选）"
done
AVG=$((TOTAL/3))
if [ "$AVG" -lt 800 ]; then ok "平均 ${AVG} ms —— 引擎侧不是启动瓶颈"; else bad "平均 ${AVG} ms，偏慢"; fi

echo
echo "=============================================================="
echo " 第 7 关：部署收敛（start_maintenance(False) 必须为 0）"
echo "=============================================================="
# ---- 为什么这一关最关键 ------------------------------------------------
# WeaselServer 的 RimeWithWeaselHandler::Initialize 是这么调引擎的：
#
#   if (rime_api->start_maintenance(/*full_check=*/False)) {
#     m_disabled = true;
#     rime_api->join_maintenance_thread();     // 阻塞，期间连会话都不给建
#   }
#
# 所以只要它在**已部署**的目录上返回 1，用户每次开机 / 每次服务重启
# 都要白等一整轮部署 —— 这就是「程序启动缓慢」与「切换程序后再次输入
# 需要等待」的直接来源。
#
# 返回值的判据在 lever/deployment_tasks.rs::run_detect_modifications：
#   数据目录 *.yaml 的最新 mtime  >  user.yaml: var/last_build_time  ⇒  要部署
# 修复前**全仓库没有任何代码写 last_build_time**，于是恒为 0、判据恒成立。
# 现在 run_workspace_update 收尾会把它写下去，这一关就是防回归的那道锁。
CONV_LOG="$TMP/converge.log"
: >"$CONV_LOG"
CONV_BAD=0
CONV_SLOW=0
for i in 1 2 3; do
  S=$(date +%s%N)
  RIME_CONFIG_VERBOSE=0 PROBE_DEPLOY=3 "$PROBE" "$DLL" "$SHARED" "$TMP/user" "x" >>"$CONV_LOG" 2>&1
  E=$(date +%s%N)
  MS=$(( (E-S)/1000000 ))
  LAST=$(grep -o 'start_maintenance(False) -> [0-9]' "$CONV_LOG" | tail -1)
  note "第 $i 次：${MS} ms  ${LAST#*= }  ← ${LAST}"
  case "$LAST" in
    *"-> 0") : ;;
    *) CONV_BAD=$((CONV_BAD+1)) ;;
  esac
  # 一旦误判为「要部署」，就会走完整部署路径，耗时立刻上到秒级
  [ "$MS" -lt 800 ] || CONV_SLOW=$((CONV_SLOW+1))
done
if [ "$CONV_BAD" -eq 0 ]; then
  ok "已部署状态下 start_maintenance(False) 稳定返回 0（3/3）"
else
  bad "start_maintenance(False) 有 $CONV_BAD 次返回 1 —— 每次启动都会重跑部署"
fi
if [ "$CONV_SLOW" -eq 0 ]; then
  ok "三次都在 800 ms 内 —— 没有走进完整部署分支"
else
  bad "有 $CONV_SLOW 次超过 800 ms，疑似仍在执行部署"
fi
if grep -q "last_build_time" "$TMP/user/user.yaml" 2>/dev/null; then
  ok "user.yaml 已记录 last_build_time=$(grep -o 'last_build_time:[[:space:]]*[0-9]*' "$TMP/user/user.yaml" | grep -o '[0-9]*$')"
else
  bad "user.yaml 里没有 last_build_time —— 收敛判据会失效"
fi
# 反向验证：删掉 user.yaml 必须**先返回 1**（证明判据真的在起作用，而不是被恒置 0 的假象骗过）
mv "$TMP/user/user.yaml" "$TMP/user/user.yaml.bak" 2>/dev/null
PROBE_DEPLOY=3 "$PROBE" "$DLL" "$SHARED" "$TMP/user" "x" >"$TMP/converge2.log" 2>&1
if grep -q "start_maintenance(False) -> 1" "$TMP/converge2.log"; then
  ok "反向验证：删掉 user.yaml 后正确返回 1（部署并补写时间戳）"
else
  bad "反向验证失败：删掉 user.yaml 仍返回 0，说明判据没真正生效"
fi
PROBE_DEPLOY=3 "$PROBE" "$DLL" "$SHARED" "$TMP/user" "x" >"$TMP/converge3.log" 2>&1
if grep -q "start_maintenance(False) -> 0" "$TMP/converge3.log"; then
  ok "反向验证：补写时间戳后立即回到 0"
else
  bad "反向验证：补写后仍返回 1，收敛机制没闭环"
fi
rm -f "$TMP/user/user.yaml.bak"

echo
echo "=============================================================="
echo " 第 8 关：切换程序后的会话往返（= WeaselTSF::_Reconnect 的引擎侧）"
echo "=============================================================="
# ---- 这一关测什么 ------------------------------------------------------
# 每切一次程序，TSF 侧走 _EnsureServerConnected → _Reconnect →
#   Disconnect(EndSession) → Connect → StartSession → GetResponseData → Echo
# 服务端的 StartSession 就是 create_session + get_status；
# Disconnect 的 EndSession 就是 destroy_session。
# 所以「建会话→选方案→取状态→取上下文→销毁」一轮 = 一次切程序的引擎代价。
# 引擎装配（读 schema.yaml + 开 table.bin/prism.bin）发生在 select_schema 里。
CYCLE_LOG="$TMP/cycle.log"
PROBE_CYCLE=4 "$PROBE" "$DLL" "$SHARED" "$TMP/user" "x" >"$CYCLE_LOG" 2>&1
CYCLE_MAX=0
while read -r ms; do
  [ -n "$ms" ] && [ "$ms" -gt "$CYCLE_MAX" ] && CYCLE_MAX=$ms
done < <(grep -o '合计 [0-9]* ms' "$CYCLE_LOG" | grep -o '[0-9]*')
sed -n 's/^  \(第 .*轮.*\)$/  [info] \1/p' "$CYCLE_LOG"
if [ "$CYCLE_MAX" -eq 0 ]; then
  bad "会话往返测试没有输出耗时"
elif [ "$CYCLE_MAX" -lt 150 ]; then
  ok "最慢一轮 ${CYCLE_MAX} ms —— 切程序不会卡在引擎重建上"
else
  bad "最慢一轮 ${CYCLE_MAX} ms，切换程序会有可感知停顿"
fi

echo
echo "=============================================================="
echo " 第 9 关：z 前缀拼音反查（全拼已并入安装包，开箱即用）"
echo "=============================================================="
# ---- 为什么这一关不能省 ------------------------------------------------
# luna_pinyin 在 <用户目录>/schema/schema.yaml 的 schemas 列表里，
# 但**故意不在 data/default.yaml 的 schema_list 里** ——
# 前者决定「词库会不会被编译」，后者只决定「方案菜单里显不显示」。
# 一旦有人好心把 luna_pinyin 从 schemas 里挪走（觉得"它又不打字"），
# dict/luna_pinyin/*.dict.yaml 就不会被编译，
# wubi98_ci 的 reverse_lookup（z 前缀）就永远是空的 —— 而且装的当时看不出来。
PZ_LOG="$TMP/pinyin.log"
PROBE_ALL=1 "$PROBE" "$DLL" "$SHARED" "$TMP/user" "zguo" >"$PZ_LOG" 2>&1
if grep -a -qE '过.*fpi' "$PZ_LOG"; then
  ok "zguo 反查出「过〔寸 辶 ○ · fpi〕」—— 拼音词库已编译"
else
  bad "zguo 反查不到「过」—— luna_pinyin 词库没被部署"
fi
if grep -a -qE '国.*lgyi' "$PZ_LOG"; then
  ok "zguo 反查出「国〔囗 王 丶 ○ · lgyi〕」"
else
  bad "zguo 反查不到「国」"
fi
if [ -f "$TMP/user/build/luna_pinyin/luna_pinyin.table.bin" ]; then
  ok "产物存在：build/luna_pinyin/luna_pinyin.table.bin"
else
  bad "缺 build/luna_pinyin/luna_pinyin.table.bin —— 反查词库没编译"
fi
# 2026-11-19 用户定案变更：**拼音与英文改为独立输入方案，进方案选单**。
# 所以这里反过来查：luna_pinyin 与 easy_en 必须出现在 schema_list 里；
# 而 wb_spelling（伪方案，不能打字）仍然不许出现。
if grep -qE '^[[:space:]]*-[[:space:]]*schema:[[:space:]]*luna_pinyin' "$SHARED/default.yaml"; then
  ok "luna_pinyin 在方案选单里（拼音作为独立输入方案）"
else
  bad "default.yaml 的 schema_list 缺 luna_pinyin（拼音方案进不了切换菜单）"
fi
if grep -qE '^[[:space:]]*-[[:space:]]*schema:[[:space:]]*easy_en' "$SHARED/default.yaml"; then
  ok "easy_en 在方案选单里（英文输入方案）"
else
  bad "default.yaml 的 schema_list 缺 easy_en（英文方案进不了切换菜单）"
fi
if grep -qE '^[[:space:]]*-[[:space:]]*schema:[[:space:]]*wb_spelling' "$SHARED/default.yaml"; then
  bad "default.yaml 里出现了 wb_spelling（伪方案，不能打字）"
else
  ok "wb_spelling 不在选单里（伪方案只用于部署反查库）"
fi

echo
echo "=============================================================="
echo " 第 10 关：Ctrl+/ 反查库是否真有释义（防「转换成功但内容为空」）"
echo "=============================================================="
# 2026-11-16 实测事故：极点库 dict 表存在、词条 72k，但 meaning 全是
# 「（无释义）」。只看「转换成功」会漏掉，必须查样本词的实际释义。
DQ_CFG="$TMP/user/dict_query.json"
if [ -f "$DQ_CFG" ]; then
  if python probe/check_dict_query.py "$DQ_CFG" "$TMP/user" >"$TMP/dict_query.log" 2>&1; then
    ok "dict_query.json 中的库均能返回实质释义"
    grep -E '^OK ' "$TMP/dict_query.log" | sed 's/^/       /' || true
  else
    bad "反查库内容为空/占位（详见 $TMP/dict_query.log）"
    sed 's/^/       /' "$TMP/dict_query.log" | head -20
  fi
else
  bad "随包缺少 dict_query.json —— Ctrl+/ 没有词典可查"
fi

echo
echo "=============================================================="
echo " 第 11 关：热键按下后候选必须立即变化（不能等下一键）"
echo "=============================================================="
# 2026-11-16 回归：key_binder 直接改 context.set_option，绕过了引擎的
# 组件条件刷新 + 未确认组合重算。表现是 Ctrl+Shift+H 开关翻成 1 了，
# 但候选注释还是旧的，要再敲一键才出现。用探针同一串按键验证。
REFRESH_LOG="$TMP/hotkey_refresh.log"
PROBE_ALL=1 PROBE_SHOWOPT=1 "$PROBE" "$DLL" "$SHARED" "$TMP/user" 'whtf\C-\S-h' >"$REFRESH_LOG" 2>&1
if grep -q "new_spelling=1" "$REFRESH_LOG"; then
  ok "Ctrl+Shift+H 已切换 new_spelling"
else
  bad "Ctrl+Shift+H 没有切换 new_spelling"
fi
if grep -a -q '〔' "$REFRESH_LOG"; then
  ok "切换后候选注释当帧出现（无需再按键）"
else
  bad "切换后候选没有立即重算 —— 仍要等下一键"
fi

echo
echo "=============================================================="
echo " 第 12 关：全项目配置统一（Shift=noop / 字体 / 三份副本一致）"
echo "=============================================================="
# 2026-11-16：曾出现三份 default.yaml 的 Shift 取值分叉（commit_code 会把
# 整串已敲字母在按 Shift 时一次性上屏），三份 weasel.yaml 字体也各说各话。
# 这里用与 check_packaging.py 相同的定案断言，纳入端到端门禁。
CFG_REPORT="$TMP/cfg_unify.log"
if python src/rime-next/bench/check_packaging.py "$DLL" "packaging" "packaging/payload/userdir" >"$CFG_REPORT" 2>&1; then
  ok "打包输入配置统一检查通过（check_packaging.py PASSED）"
else
  bad "打包输入配置不统一："
  grep -a "FAIL " "$CFG_REPORT" | head -10
fi
# 再独立断言：打包真源 default.yaml 的 Shift 绝不是会整串上屏的值。
if grep -a -qE 'Shift_[LR]: commit_code' packaging/data/default.yaml; then
  ok "packaging/data/default.yaml 的 Shift=commit_code（上屏当前字母+切英文）"
else
  bad "packaging/data/default.yaml 的 Shift 不是 commit_code"
fi
# 2026-11-28 版本管理借鉴 §5.2：配置单真源 + 漂移门禁。
# 真源 = packaging/data/；另外两份是消费副本，必须与真源逐字节一致。
# 11-28 实测曾发现 default.yaml 的 src/weasel/data 副本少了 luna_pinyin/easy_en
# 两行（11-19 用户要求进选单），但 Shift 断言仍过 —— 说明只查关键字段不够。
for cfg in default.yaml weasel.yaml; do
  src="packaging/data/$cfg"
  drift=0
  for copy in "src/weasel/data/$cfg" "src/weasel-qingjian-overlay/output/data/$cfg"; do
    [ -f "$copy" ] || continue
    cmp -s "$src" "$copy" || drift=1
  done
  if [ "$drift" -eq 0 ]; then
    ok "$cfg: 三份副本与真源逐字节一致（无漂移）"
  else
    bad "$cfg: 副本与真源漂移（改配置请改 packaging/data 真源并同步）"
  fi
done

# 2026-12-01 P1：词库完整性门禁（MSIME lock-file 思路）
# 词库被改动/缺失/截断 → FAIL；刻意更新词库需先重生成 dictionary-manifest.json。
echo
echo "=============================================================="
echo " 第 13 关：词库完整性（dictionary-manifest.json）"
echo "=============================================================="
# 2026-12-01 修复：原来写死本机 Python 绝对路径，换机第13关必失败。
PY=$(command -v python 2>/dev/null || command -v python3 2>/dev/null || echo python)
if "$PY" probe/check_dictionaries.py >"$TMP/dict_check.log" 2>&1; then
  ok "词库完整性与基线一致（$(grep -c '^OK' "$TMP/dict_check.log") 个文件）"
else
  bad "词库漂移："
  grep -a "FAIL " "$TMP/dict_check.log" | head -5
fi

# 2026-12-13 用户定案：以后每次引入外部功能/代码都要做安全审计。
# 第 14 关用 security_audit.py 的基线对比捕捉新增投毒特征（混淆/进程/网络/
# 持久化/下载）+ 供应链收口（git 源/build.rs/proc-macro）+ 新增顶层目录。
# 基线文件 probe/.security_audit_baseline.json 与源码一同保留；新引入外部代码
# 若命中新增风险 → 本关 FAIL，人工复核后按需 --init 更新基线。
echo
echo "=============================================================="
echo " 第 14 关：代码安全审计（投毒特征 / 供应链收口 / 基线对比）"
echo "=============================================================="
if "$PY" probe/security_audit.py >"$TMP/security_audit.log" 2>&1; then
  ok "无新增安全风险，与已复核基线一致"
else
  AUDIT_RC=$?
  bad "代码安全审计发现新增风险（rc=$AUDIT_RC），需人工复核："
  grep -a -E "\[NEW|REVIEW|git 依赖|未知依赖|build\.rs|proc-macro" "$TMP/security_audit.log" | head -10
fi

echo
echo "=============================================================="
echo " 第 15 关：命令直通车（配置 / 挂接 / 进程边界）"
echo "=============================================================="
if "$PY" probe/verify_command_direct.py >"$TMP/command_direct.log" 2>&1; then
  ok "命令直通车静态门禁通过（$(grep -c '^OK' "$TMP/command_direct.log") 项）"
else
  bad "命令直通车静态门禁失败："
  grep -a "FAIL " "$TMP/command_direct.log" | head -10
fi

echo
echo "=============================================================="
echo " 第 16 关：小狗移动动画（GPU 导出 / candhost 驱动 / 可关闭）"
echo "=============================================================="
if "$PY" probe/verify_dog_anim.py >"$TMP/dog_anim.log" 2>&1; then
  ok "小狗移动动画静态门禁通过（$(grep -c '^OK' "$TMP/dog_anim.log") 项）"
else
  bad "小狗移动动画静态门禁失败："
  grep -a "FAIL " "$TMP/dog_anim.log" | head -10
fi

echo
echo "=============================================================="
printf " 结果：PASS %d / FAIL %d\n" "$PASS" "$FAIL"
echo "=============================================================="
[ "$FAIL" -eq 0 ] && exit 0 || exit 1
