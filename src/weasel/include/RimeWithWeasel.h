#pragma once
#include <WeaselIPC.h>
#include <WeaselUI.h>
#include <map>
#include <string>
#include <mutex>
#include <vector>

#include <rime_api.h>

#include <OverrideDB.h>
#include <OverrideEngine.h>

struct CaseInsensitiveCompare {
  bool operator()(const std::string& str1, const std::string& str2) const {
    std::string str1Lower, str2Lower;
    std::transform(str1.begin(), str1.end(), std::back_inserter(str1Lower),
                   [](char c) { return std::tolower(c); });
    std::transform(str2.begin(), str2.end(), std::back_inserter(str2Lower),
                   [](char c) { return std::tolower(c); });
    return str1Lower < str2Lower;
  }
};

typedef std::map<std::string, bool> AppOptions;
typedef std::map<std::string, AppOptions, CaseInsensitiveCompare>
    AppOptionsByAppName;

struct SessionStatus {
  SessionStatus() : style(weasel::UIStyle()), __synced(false), session_id(0) {
    RIME_STRUCT(RimeStatus, status);
  }
  weasel::UIStyle style;
  RimeStatus status;
  bool __synced;
  RimeSessionId session_id;
};
typedef std::map<DWORD, SessionStatus> SessionStatusMap;
typedef DWORD WeaselSessionId;

void LoadWeaselUIStyle(RimeConfig* config,
                       weasel::UIStyle& style,
                       bool initialize = true,
                       const std::string& color_scheme = std::string());

class RimeWithWeaselHandler : public weasel::RequestHandler {
 public:
  RimeWithWeaselHandler(weasel::UI* ui);
  virtual ~RimeWithWeaselHandler();
  virtual void Initialize(bool force = false);
  virtual void Finalize();
  virtual DWORD FindSession(WeaselSessionId ipc_id);
  virtual DWORD AddSession(LPWSTR buffer, EatLine eat = 0);
  virtual DWORD RemoveSession(WeaselSessionId ipc_id);
  virtual BOOL ProcessKeyEvent(weasel::KeyEvent keyEvent,
                               WeaselSessionId ipc_id,
                               EatLine eat);
  virtual void CommitComposition(WeaselSessionId ipc_id);
  virtual void ClearComposition(WeaselSessionId ipc_id);
  virtual void SelectCandidateOnCurrentPage(size_t index,
                                            WeaselSessionId ipc_id);
  virtual bool HighlightCandidateOnCurrentPage(size_t index,
                                               WeaselSessionId ipc_id,
                                               EatLine eat);
  virtual bool ChangePage(bool backward, WeaselSessionId ipc_id, EatLine eat);
  // 加词结果回传（2026-11-17 架构改造）：前端在宿主进程弹窗填完后调用。
  // 词条/编码由前端写入 %TEMP%\weasel_addword.txt（UTF-8，词条\t编码），
  // 这里只接收权重 —— 管道消息只有两个 DWORD，塞不下中文串。
  virtual void AddWordCommit(int weight, WeaselSessionId ipc_id);
  // 按词条生成五笔编码：读 %TEMP%\weasel_wubi_in.txt，写 ..._out.txt
  virtual void MakeWubiCode(WeaselSessionId ipc_id);
  virtual void FocusIn(DWORD param, WeaselSessionId ipc_id);
  virtual void FocusOut(DWORD param, WeaselSessionId ipc_id);
  virtual void UpdateInputPosition(RECT const& rc, WeaselSessionId ipc_id);
  virtual void StartMaintenance();
  virtual void EndMaintenance();
  virtual void SetOption(WeaselSessionId ipc_id,
                         const std::string& opt,
                         bool val);
  virtual void UpdateColorTheme(BOOL darkMode);

  void OnUpdateUI(std::function<void()> const& cb);

 private:
  void _Setup();
  bool _IsDeployerRunning();
  void _UpdateUI(WeaselSessionId ipc_id);
  void _LoadSchemaSpecificSettings(WeaselSessionId ipc_id,
                                   const std::string& schema_id);
  void _LoadAppInlinePreeditSet(WeaselSessionId ipc_id,
                                bool ignore_app_name = false);
  bool _ShowMessage(weasel::Context& ctx, weasel::Status& status);
  bool _Respond(WeaselSessionId ipc_id, EatLine eat);
  void _ReadClientInfo(WeaselSessionId ipc_id, LPWSTR buffer);
  void _GetCandidateInfo(weasel::CandidateInfo& cinfo,
                        RimeContext& ctx,
                        RimeSessionId session_id);
  void _GetStatus(weasel::Status& stat,
                  WeaselSessionId ipc_id,
                  weasel::Context& ctx);
  void _GetContext(weasel::Context& ctx, RimeSessionId session_id);
  void _UpdateShowNotifications(RimeConfig* config, bool initialize = false);

  // 启动 / 部署后检查：源码 yaml 改过但与候选覆盖数据库不一致时弹确认框。
  void _CheckOverrideMismatch();

  // 候选被「删除」隐藏掉、而 RIME 自己的高亮正停在那一条时，把 RIME 的高亮
  // 挪到当前显示的第一条。
  //
  // 必须做：空格提交的是 RIME 的 highlighted_candidate_index，而删除只发生在
  // 渲染层。不修的话就会出现「候选栏里看不见它了，按空格却把它上屏」。
  // 只能在 ProcessKeyEvent 里、_UpdateUI 之后调用（librime 不是线程安全的，
  // 也不能在 get_context 的调用栈里回调它）。
  void _FixHighlightIfHidden(WeaselSessionId ipc_id);

  // AI 结果写进码表后登记了「待部署」，这里在确认当前没有组字（候选已上屏）
  // 时执行一次 deploy。deploy 会销毁所有会话，正在打字时绝不能做。
  void _RunPendingDeploy(WeaselSessionId ipc_id);

  void _UpdateInlinePreeditStatus(WeaselSessionId ipc_id);

  RimeSessionId to_session_id(WeaselSessionId ipc_id) {
    return m_session_status_map[ipc_id].session_id;
  }
  SessionStatus& get_session_status(WeaselSessionId ipc_id) {
    return m_session_status_map[ipc_id];
  }
  SessionStatus& new_session_status(WeaselSessionId ipc_id) {
    return m_session_status_map[ipc_id] = SessionStatus();
  }

  AppOptionsByAppName m_app_options;
  weasel::UI* m_ui;  // reference
  DWORD m_active_session;
  bool m_disabled;
  // QingjianDeployerWatchdog: GetTickCount() when
  // StartMaintenance() began; 0 when not in maintenance.
  DWORD m_maintenance_since;
  std::string m_last_schema_id;
  std::string m_last_app_name;
  weasel::UIStyle m_base_style;
  std::map<std::string, bool> m_show_notifications;
  std::map<std::string, bool> m_show_notifications_base;
  std::function<void()> _UpdateUICallback;

  static void OnNotify(void* context_object,
                       uintptr_t session_id,
                       const char* message_type,
                       const char* message_value);
  static std::string m_message_type;
  static std::string m_message_value;
  static std::string m_message_label;
  static std::string m_option_name;
  static std::mutex m_notifier_mutex;
  SessionStatusMap m_session_status_map;
  // 每个 rime 会话当前页的「显示序号 → RIME 序号」映射，选词 / 高亮时查它。
  // 值是 -1 表示这一条是「新增词」（覆盖库里的 Action::Add），RIME 里不存在，
  // 选中时由服务端直接把文本提交给前端。
  std::map<RimeSessionId, std::vector<int>> m_remap;
  // 与显示序号对齐：虚拟候选对应位置是它的文本，真实候选是空串。
  std::map<RimeSessionId, std::vector<std::string>> m_virtual_texts;
  // 当前显示里高亮是第几条（用于空格 / 回车提交虚拟候选）。
  std::map<RimeSessionId, int> m_display_highlight;
  // 待提交的虚拟候选文本：_Respond 会把它当成 commit 发给前端。
  std::string m_forced_commit;
  // 2026-11-22：`~` 以形查音进行中。为 true 时 _GetCandidateInfo 在 Rime
  // 返回 0 候选的情况下，改用 rime.dll 里 Rust 索引（37 万条前缀匹配）兜底。
  bool m_showing_zhuyin = false;
  // 2026-11-26：`\` 大写数字进行中（照 `~` 的模型）。
  //
  // 为什么必须在服务端做：`\2024` 交给 Rime 的话，数字会被「位置化选词」当
  // 选第 N 个候选吃掉（见 ProcessKeyEvent 里那段注释），多位数永远打不全。
  // 这里改成：拦 `\` → 数字不进 Rime、自己累积到 m_num_buf → 候选自己产出。
  bool m_showing_num = false;
  std::string m_num_buf;
  // 生成候选（大写 / 金额 / 中文 / 原样），空串表示没有有效输入。
  std::vector<std::string> _BuildNumCandidates() const;
  // 把虚拟候选的文本交给前端上屏（先清掉 RIME 的组合）。
  bool _CommitVirtualText(const std::string& text, WeaselSessionId ipc_id);
  // 待纠正的高亮：-1 表示没有。_GetCandidateInfo 发现「高亮的那条被删了」
  // 时记在这里，ProcessKeyEvent 在 _UpdateUI 之后立刻去改 RIME 的高亮。
  // Deadline (GetTickCount) for keeping the candidate window alive after a
  // reorder shortcut; a plain bool was cleared by the first _UpdateUI().
  DWORD m_keep_candidate_window_until = 0;
  void _EnsureCandidateWindowVisible(WeaselSessionId ipc_id);
  int m_pending_highlight_index = -1;
  RimeSessionId m_pending_highlight_session = 0;
  bool m_current_dark_mode;
  bool m_global_ascii_mode;
  int m_show_notifications_time;
  DWORD m_pid;
};
