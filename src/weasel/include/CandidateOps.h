#pragma once

// 候选操作（删除 / 增加 / 调序）的入口。
// 由 RimeWithWeaselHandler::ProcessKeyEvent 在最前面调用：
// 命中快捷键就自己处理掉，不命中就原样交给 librime。

#include <KeyEvent.h>
#include <rime_api.h>

#include <functional>
#include <string>
#include <vector>

namespace candidate_ops {

// 这些开关都能在 %APPDATA%\Rime\weasel.yaml 里覆盖，改完「重新部署」即生效：
//
//   candidate_ops:
//     enabled: true            # 总开关
//     reorder_enabled: true    # Ctrl+数字：把当前高亮候选调到第 N 位
//     delete_enabled: true     # Ctrl+Shift+数字：删除第 N 个候选
//     add_enabled: true        # Ctrl+=：新增候选
//     weight_step: 10          # 调序时的权重步长
//     confirm_delete: true     # 删除前弹确认框
//     auto_reload: true        # 改完码表后自动重新部署
//
struct Options {
  bool enabled = true;
  bool reorder_enabled = true;
  bool delete_enabled = true;
  bool add_enabled = true;
  int weight_step = 10;
  bool confirm_delete = true;
  bool auto_reload = true;
};

Options LoadOptions();

enum class OpKind { Reorder, Delete, Add, DictQuery };

struct Params {
  RimeSessionId session = 0;
  UINT keycode = 0;
  UINT mask = 0;

  // 改完码表后由调用方触发「重新部署并重载」。
  //
  // 关键：HandleKey 内部**绝不**调用 reload，只把 reload_requested 置位。
  // 因为重新部署 = StartMaintenance() → Finalize() → rime_api->finalize()，
  // 它会销毁整个 Rime 实例、所有会话一起失效。若在这里就调用，
  // 调用方随后执行的 _Respond(ipc_id, ...) 会拿一个已经不存在的 session_id
  // 去问 get_commit / get_status，轻则状态错乱，重则崩。
  // 正确顺序是：HandleKey 返回 → 调用方先把响应发回客户端 → 再 reload。
  std::function<void()> reload;
  bool* reload_requested = nullptr;

  // 异步模式下（见 HandleKey）由工作线程在 reload() 之后调用，
  // 给调用方一个「会话已经失效了」的通知时机（比如清掉缓存的 active session）。
  // 可以为空；只在别的工作线程上跑，不要在这里动 UI 资源。
  std::function<void()> reload_done;

  // 轻量刷新：当某个操作只改了「覆盖数据库」、没触发重新部署时，
  // 工作线程调用它让前端把候选列表按新覆盖重新画一遍（无需销毁 Rime 实例）。
  // 可以为空；只在别的工作线程上跑。
  std::function<void()> refresh;
};

// 延迟部署：改完码表后，**不**在后台线程立刻 deploy。
//
// deploy 会销毁整个 Rime 实例、所有会话一起失效 —— 用户正组字时被这么来一下，
// 正在打的东西就没了。所以这里只登记一个「待部署」，由主线程在确认当前没有
// 组字（也就是候选已经上屏）之后再做。
void RequestPendingDeploy(const std::string& schema_id);
// 有没有待部署；schema_id 传 nullptr 表示不关心是哪个方案。
bool PeekPendingDeploy(std::string* schema_id);
void ClearPendingDeploy();

// 调序之后要「把高亮挪到第 N 个显示位置」的一次性请求。
// 不直接调用 RIME 的 highlight 接口 —— 那会触发 RIME 自己的上下文通知，
// 前端会连着重绘两次（肉眼就是闪一下）。改成下一次生成候选时在渲染层指定高亮。
void RequestForceHighlight(RimeSessionId session, int display_index);
bool TakeForceHighlight(RimeSessionId session, int* display_index);

// 「粘住」的高亮目标：调序把某个词顶到第一位后，希望它是选中项。
//
// 为什么不能用 TakeForceHighlight 一次性生效：调序返回后 _UpdateUI 会连续
// 取好几次上下文（先画一次、再补一次），一次性标记在第二次取上下文时就用掉了，
// 高亮又回到 RIME 的原始位置 —— 表现就是「高亮跳回去了、空格上屏第二个」。
// 所以这里按会话记住「要高亮的那个词」，每次生成候选都重新对准，直到这条
// 组合结束（上屏 / 清空）或用户自己按方向键换候选为止。
void SetStickyHighlight(RimeSessionId session, const std::string& word);
bool GetStickyHighlight(RimeSessionId session, std::string* word);
void ClearStickyHighlight(RimeSessionId session);

// 写一行诊断日志（%TEMP%\weasel_candidate_ops.log），给别的模块打点用。
void LogLine(const std::wstring& text);

// 返回 true 表示这个按键已被候选操作接管（调用方应直接返回 TRUE）//
// 注意：命中快捷键后，真正的活儿（解析码表链 / 查词 / 弹窗 / 落盘 / 重新部署）
// 全部丢到后台线程去做，这个函数立刻返回。原因有两个：
//   1) 主码表 37 万行，同步解析会把处理按键的线程卡住一两秒，用户就觉得输入法死了；
//   2) 更致命的是——弹窗打开后，用户往输入框里打中文，这次击键要走
//      输入法前端 → IPC → 本进程的服务端。如果服务端线程正阻塞在「等弹窗返回」上，
//      这次击键永远得不到应答，中文就打不进去（这不是输入法坏了，是死锁）。
bool HandleKey(const Params& params);

// ---------------------------------------------------------------------------
// 加词对话框：改由前端（宿主进程）弹出（2026-11-17 架构改造）
// ---------------------------------------------------------------------------
// 旧做法在服务端进程里 RunDialog，用 future.wait_for 同步阻塞处理按键的线程；
// 用户在弹窗里打中文时按键要经 前端→IPC→服务端 才能出字，而服务端正卡着等弹窗
// 返回 —— 中文永远打不进去（死锁）。且候选/上屏发生在宿主应用，落不进弹窗编辑框。
//
// 新链路：
//   1) Ctrl+= → DoAdd() 只调 RequestAddWord() 登记默认值（不弹窗、不阻塞）
//   2) RimeWithWeaselHandler::_UpdateUI 用 ConsumeAddWord 取走并放进响应
//      （ctx.addword=active|word|code|weight）
//   3) 前端在宿主进程弹窗（宿主是正常 TSF 应用，输入法天然可用）
//   4) 用户确认 → WEASEL_IPC_ADD_WORD_COMMIT 回传 → ApplyAddWordResult 写库
void RequestAddWord(const std::wstring& word,
                    const std::wstring& code,
                    const std::wstring& weight,
                    const std::string& schema_id);

// 取走待发送的加词请求（一次性）。返回 false 表示当前没有请求。
bool ConsumeAddWord(std::wstring* word,
                    std::wstring* code,
                    std::wstring* weight,
                    std::string* schema_id);

// 前端填完后写库：插入覆盖库 + 清理同名删除记录。返回是否成功。
bool ApplyAddWordResult(const std::string& schema_id,
                        const std::string& word,
                        const std::string& code,
                        int weight);

// 按词条自动生成五笔编码（前端加词框「改词条→编码跟着变」用）。
// 规则：单字取前 4 码；两字各取前 2；三字 1+1+2；四字及以上 1+1+1+末字首码。
// 字根表来自 <用户>/dict/wb_spelling/wb_spelling.dict.yaml。
std::wstring MakeWubiCodeForWord(const std::wstring& word);

// 独立词典反查进程（WeaselDictQuery.exe）入口：弹出与旧服务端完全相同的
// 词典对话框（多词典勾选/排序/字号/窗口记忆/Freewb 解码/字根拆分置顶）。
// word 为空时对话框里可手动填词条。
void ShowDictQueryDialog(const std::wstring& word);

// 「刚被候选快捷键认领的那个键」的抬键，必须一并吞掉。
//
// 这是 ProcessKeyEvent 最前面的守门函数：命中返回 true，调用方应直接
// _Respond + _UpdateUI 后 return TRUE，绝不能让这次事件继续往下走到
// 「位置化选词」分支或 rime_api->process_key()。
//
// 为什么：Ctrl+数字 调序的键按下被 HandleKey 认领，但抬键 HandleKey 会
// 按 RELEASE_MASK 放行。一旦 Ctrl 先松开、或宿主应用没在 lParam 里给
// isKeyUp 位，这次抬键就退化成一个裸数字 '2'，掉进数字选词分支 /
// speller 的选词键：候选被直接提交、组字结束、候选窗隐藏，用户没法
// 继续选候选上屏（而调序记录其实已经写成功了）。
//
// 借鉴青简 crate-notes.md 的 preflight_digit 工程原则：数字键是否被
// 接管必须由服务端显式裁决，不能让「没被认领的裸数字」自己决定。
bool ConsumeClaimedKeyUp(RimeSessionId session, UINT keycode, UINT mask);

// 后台线程干的活儿。HandleKey 里已经把需要的上下文都快照好了，
// 这里不再碰 Rime 会话（会话可能已经被别的线程销毁重建）。
// 把覆盖库里的「删除」记录真正落到码表文件上（重新部署前调用）。
// 返回从码表里删掉的行数；0 表示没有需要落地的删除。
int PurgeDeletedFromDicts(const std::string& schema_id);

void RunOperationAsync(const Params& params,
                       const Options& opt,
                       const std::string& schema_id,
                       const std::string& input,
                       const std::vector<std::string>& texts,
                       int highlighted,
                       OpKind kind,
                       int digit);

}  // namespace candidate_ops
