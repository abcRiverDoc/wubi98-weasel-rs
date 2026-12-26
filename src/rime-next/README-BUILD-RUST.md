小狼毫 · Rust 引擎（librime-next）完整源码包
================================================
版本：librime-next 0.1.0（2026-11-06 构建，已通过全功能等价门禁）
产物：librime_next.dll —— ABI 兼容官方 rime.dll，可直接替换安装目录里的同名文件。

--------------------------------------------------------------------------
一、需要什么
--------------------------------------------------------------------------
1. Rust 工具链（stable，1.85+；本包用 edition 2024）
     https://rustup.rs  →  安装时勾选 "x86_64-pc-windows-msvc"
2. Visual Studio Build Tools 2022（提供 MSVC 链接器 + Windows SDK）
     rustup 默认用 msvc 目标，必须能找到 link.exe
3. （可选）NSIS，只有要打安装包时才需要
     https://nsis.sourceforge.io

检查环境：
     rustc --version
     cargo --version

--------------------------------------------------------------------------
二、编译
--------------------------------------------------------------------------
在解压出来的 librime-next-src 目录里：

     cargo build --release

产物：
     target\release\librime_next.dll

首次编译会联网拉依赖（mlua / rsmarisa / serde / fancy-regex 等）。
若在国内网络慢，可先设镜像：

     set CARGO_REGISTRIES_CRATES_IO_PROTOCOL=sparse
     set RUSTUP_DIST_SERVER=https://rsproxy.cn
     set RUSTUP_UPDATE_ROOT=https://rsproxy.cn/rustup

--------------------------------------------------------------------------
三、跑测试
--------------------------------------------------------------------------
     cargo test --release --lib

预期：541 passed, 0 failed。

说明：其中 5 个 OpenCC 用例需要 OpenCC 数据（*.ocd2 / s2t.json）。
数据不存在时它们会打印 [skip] 跳过，不算失败；想跑全就装一份小狼毫，
或设环境变量指向数据目录：

     set RIME_OPENCC_DIR=C:\Program Files\Rime\weasel-1.0.0.0\data\opencc

--------------------------------------------------------------------------
四、替换到已安装的小狼毫
--------------------------------------------------------------------------
1. 退出输入法服务：
     "C:\Program Files\Rime\weasel-1.0.0.0\WeaselServer.exe" /quit

2. 备份并替换引擎（需要管理员权限，Program Files 受保护）：
     copy "C:\Program Files\Rime\weasel-1.0.0.0\rime.dll" rime.dll.bak
     copy target\release\librime_next.dll "C:\Program Files\Rime\weasel-1.0.0.0\rime.dll"

3. 重新部署：
     "C:\Program Files\Rime\weasel-1.0.0.0\WeaselDeployer.exe" /deploy

外壳（WeaselServer / WeaselSetup / TSF 前端）仍是 C++ 的，只有引擎换成了 Rust。

--------------------------------------------------------------------------
四之二、发布前必须跑的自检
--------------------------------------------------------------------------
`cargo test` 只覆盖引擎逻辑，**测不出 C ABI 与 Weasel 外壳的兼容性**。
2026-11-06 就因此连发过四次坏包：

  * 第一次：`rime_setup()` 是空实现 + 13 个 `config_*` 槽位为 NULL，
    WeaselServer 起来即崩（`0xC0000005 @ 0x0`），bench 却全绿。
  * 第二次：`start_maintenance()` 把「同步跑完」也返回成 true，
    WeaselServer::Initialize() 见到 true 就置 `m_disabled = true`，
    FindSession 恒为 0 → 客户端 `Echo()` 判服务断开 → 前端把每个按键
    都透传（表现：打字出来是英文字母），而服务端进程明明活着。
  * 第三次（最隐蔽）：`prebuilt_data_dir` 被宿主设成 `<install>\data`，
    而 `Global::build_dir()` 曾把它**直接当 build 目录**（那里没有 .bin），
    Engine 装配失败 → `Session::process_key` 对所有键返回 0 → 字母透传。
    自检之所以全绿，是因为它用的是「简化版 RimeTraits」（没设这个字段），
    且总是先 `select_schema()` 重新装配引擎，恰好把问题掩盖了。
    现在 abi_check 的 traits **完全复刻 WeaselServer::_Setup()**，并强制
    额外测一个「不调 select_schema 的裸会话」，旧 DLL 会明确报 FAIL。
  * 第四次：自检靠人工列「以为宿主会用的 20 个槽位」做非空检查，漏掉了
    `config_begin_list`。weasel.yaml 没配 show_notifications 时，
    `_UpdateShowNotifications()` 必然走 `ForEachRimeList`，而该函数
    **不判空直接 `call [rax+0x228]`** → 跳到地址 0 → 服务每次启动必崩。
    旧 DLL 整张表共 23 个 NULL 槽位，自检却全绿。
    现在 `build_api()` **全表禁止 None**（未实现能力一律挂安全桩），
    abi_check 改为**按 data_size 扫描全部 105 个槽位**，并显式复现 list 分支；
    一键脚本在自检失败时拒绝部署、启动后服务不存活则自动回滚。

出包前请用配套的 `abi_check.exe`（源码在 weasel 的 `bench/abi_check.c`）压一遍：

     abi_check.exe <rime.dll> "<shared_data>" "<user_data>"

它会按 WeaselServer 的真实顺序调用 setup / initialize / start_maintenance /
config_open / config_get_* / schema_open / create_session / select_schema，
再用**官方 `RIME_STRUCT` 宏**真实读写 get_status / get_context / get_commit：
扫描全部 105 个函数指针槽位（一个 NULL 都不许有）、显式复现
`ForEachRimeList` 崩溃路径、逐个调用所有安全桩、start_maintenance 必须返回 false、
裸会话 process_key 必须吞键、`RIME_STRUCT_HAS_MEMBER` 能读到 menu、
`wq` 要出 3 个候选且能提交「你」。
**返回 0 才算可发布。**

更关键的一步：**从做好的安装包里把 rime.dll 提取出来再跑一次**，
并比对它与交付 DLL 的 MD5。只看「大小对得上」会漏掉打包时拿错文件的情况。

    7z e -y -o_pkgcheck 小狼毫安装包.exe rime.dll
    abi_check.exe _pkgcheck\rime.dll "<shared_data>" "<user_data>"

预期输出结尾：

    ===== 通过（失败 0 项）=====

配套诊断工具（bench/ 下，按需使用）：
  abi_check.exe       引擎 + C ABI 全链路
  ctx_probe.exe       用官方头文件逐项打印 status/context/commit
  pipe_probe.exe      直连命名管道，验证 START_SESSION / ECHO 握手
  tsf_activate.exe    查询/强制激活 TSF 语言配置
  tsf_compartment.exe 查看/打开 TSF 键盘开关 compartment
  type_test.exe       端到端模拟按键，剪贴板读回判断有没有吞键
  commit_probe.exe    四条真实上屏路径（空格/当前页选字/数字键/对照），带超时
  label_probe.exe     删除、调序后的候选序号是否跳号

--------------------------------------------------------------------------
四之三、2026-11-06 两个真实回归（已在本包修复）
--------------------------------------------------------------------------
1) 空格键 → 输入法卡死（100% CPU，之后所有调用无响应）

   标准98五笔方案自带 `{send: space, accept: space, when: has_menu}` 这类**自指绑定**。
   官方 librime 用 `KeyBinder::redirecting_` 在**同步递归转发全程**置位挡住它。
   本实现把转发改成了排队重放，那个瞬时标志在重放阶段早已复位 →
   空格投回队列又被自己命中 → 无限循环，同时一直占着 c_api 的全局锁。

   修复：`Engine.replaying_synthetic` 在整个重放阶段置位，`KeyBinder` 见到它
   就返回 Noop；另加 64 键硬上限 + 异常日志兜底。
   回归：`commit_probe.exe <dll> 0`（0=空格、1=选当前页、2=数字键、3=对照），
   四条都必须打印 `UP-SCREEN OK`，且不得出现 `HANG`。

2) 删除候选后，屏幕上的候选序号跳号（1,3,4…）

   `rime_get_context()` 以前把 `select_labels` 恒设为 NULL，前端
   `_GetCandidateInfo` 于是走兜底分支 `select_keys[rime_index]`。删除/调序后
   rime_index 不再等于显示位置，序号就跳号；`select_keys` 只有 9 个字符，
   rime_index>=9 还会读到空标签。

   修复：按候选数填 `select_labels`（"1".."9","0"），并在 `rime_free_context`
   里配对释放。前端随即走正确的 `(i+1)%10` 分支。
   回归：`label_probe.exe <dll>`，要求 `select_labels=NON-NULL` 且
   `ACTIVE branch = branch1`。

两条都已并入 `prepack_check.sh` 的第 6 阶段。发布前完整跑：
    bash bench/prepack_check.sh <rime.dll>

--------------------------------------------------------------------------
五、目录结构
--------------------------------------------------------------------------
src/
  c_api.rs             rime_get_api() 的 C ABI 实现（ABI 兼容层）
  dict/                词典层
    mapped_file.rs     文件镜像（mmap + 按路径共享）
    win_mmap.rs        Windows 只读文件映射（CreateFileMapping）
    shared_cache.rs    按路径缓存"解析后"结构（StringTable / DoubleArray）
    table.rs prism.rs  .table.bin / .prism.bin
    reverse_lookup_dictionary.rs   反查表
    opencc.rs          OpenCC 最小移植（读 .ocd2）
    dictionary.rs      Dictionary 门面（Table + Prism + ReverseDb）
  engine/
    runtime.rs         Engine / 组件装配 / 翻译与过滤链 / LRN_PROF 剖析
    gear/              各组件
      lua_component.rs Lua 5.4 桥接（lua_processor / lua_translator / lua_filter）
      reverse_lookup_translator.rs / reverse_lookup_filter.rs
      table_translator.rs / script_translator.rs / speller.rs / simplifier.rs
      yaml_table_translator.rs     直读 .dict.yaml 的附加词库回退
test/                  集成测试与 e2e fixture（保留，cargo test 需要）
doc/                   设计文档
tool/                  辅助工具（rime-scan 等）

--------------------------------------------------------------------------
六、环境变量（调试用）
--------------------------------------------------------------------------
LRN_DEBUG=1     打印组件装配、词典打开、翻译/滤镜细节
LRN_PROF=1      打印翻译 vs 滤镜耗时占比（Engine 析构时输出）
LRN_MEM=1       打印每个词库/组件占用的私有内存增量
LRN_NO_MMAP=1   强制回退到"整份读"，用于对照 mmap 效果

--------------------------------------------------------------------------
七、已知边界
--------------------------------------------------------------------------
* Lua 的 yield 是收集式而非 coroutine 挂起，LuaFilter 会全量物化候选。
* Switcher / Memory / LevelDb 等扩展对象仍为空桩。
* context.input 直接赋值不回写引擎。
* marisa trie 的解析仍是拷贝（rsmarisa 的 Vector::map 逐元素复制），
  这是 Rust 版私有内存 31 MB、C++ 版 9 MB 的主要原因。
* 拼音长输入路径比 C++ 慢约 2.3 倍（DictEntry.text 存 String 而非 string id）。

--------------------------------------------------------------------------
八、许可证
--------------------------------------------------------------------------
本引擎沿用 librime-next 原仓库许可证（见 LICENSE）。
mlua / Lua 5.4 / rsmarisa / fancy-regex 等依赖各自许可证在 Cargo.toml 注释里注明。
