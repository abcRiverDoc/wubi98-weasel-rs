#include "stdafx.h"

#include <Json.h>
#include <CandidateOps.h>
#include <DictEditor.h>
#include <WeaselUtility.h>

#include <commctrl.h>
#include <commdlg.h>
#include <windowsx.h>
#include <msctf.h>
// 2026-11-17：反查结果框改用 RichEdit50W，按选区切换字体需要 CHARFORMAT2W /
// EM_SETCHARFORMAT / EM_EXSETSEL。
#include <richedit.h>
#include <sqlite3.h>

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <ctime>
#include <fstream>
#include <unordered_set>
#include <unordered_map>
#include <vector>
#include <cwchar>
#include <functional>
#include <future>
#include <map>
#include <memory>
#include <mutex>
#include <thread>
#include <utility>

#include <OverrideDB.h>
#include <OverrideEngine.h>
#include <CandidateOpsClaim.h>

namespace fs = std::filesystem;

namespace candidate_ops {
namespace {

// 诊断日志：候选操作「没效果」时用来定位卡在哪一步。
// 追加写到 %TEMP%\weasel_candidate_ops.log（UTF-8）。只在候选操作路径打点，
// 普通击键不写，开销可忽略。同文件内 HandleKey / Do* 都能直接调用。
void CandidateOpsLog(const std::wstring& msg) {
  // 2026-11-21（用户要求「_GetCandidateInfo 没用就关了它」）：
  // 这一类日志每次取候选写 3~5 行，而一次按键会走 3 次取候选 → 每键 9~15 次
  // 同步 fopen/fwrite/fclose。1.4MB 日志里 18397 条全是它，是「打字发涩」
  // 的直接来源之一。默认关闭；需要排查时设 WEASEL_CAND_DBG=1。
  static const bool cand_dbg = [] {
    wchar_t buf[8] = {0};
    const DWORD n = ::GetEnvironmentVariableW(L"WEASEL_CAND_DBG", buf, 8);
    // 值 "0" 也算关闭，理由见 RimeWithWeasel.cpp 的 CandDbgOn。
    return n > 0 && !(n == 1 && buf[0] == L'0');
  }();
  if (!cand_dbg && msg.rfind(L"_GetCandidateInfo", 0) == 0)
    return;
  static std::mutex s_mu;
  std::lock_guard<std::mutex> lk(s_mu);
  wchar_t tmp[MAX_PATH] = {0};
  DWORD n = GetTempPathW(MAX_PATH, tmp);
  if (n == 0 || n >= MAX_PATH)
    return;
  std::wstring path = std::wstring(tmp) + L"weasel_candidate_ops.log";
  if (FILE* f = _wfopen(path.c_str(), L"a, ccs=UTF-8")) {
    SYSTEMTIME st;
    GetLocalTime(&st);
    fwprintf(f, L"[%02d:%02d:%02d.%03d] %s\n", st.wHour, st.wMinute, st.wSecond,
             st.wMilliseconds, msg.c_str());
    fclose(f);
  }
}

// ---------------------------------------------------------------------------
// 极简窗口：不往 .rc 里塞资源，全部用 CreateWindow 现搭。
// 对话框跑在独立线程上（自己一套消息循环），主线程只等结果，
// 这样既不用在服务端消息循环里开嵌套循环，也不会让输入法卡死。
// ---------------------------------------------------------------------------

const wchar_t kWindowClass[] = L"WeaselCandidateOpsWindow";

enum : int {
  kIdOk = 1,
  kIdCancel = 2,
  kIdList = 101,
  kIdEditWord = 102,
  kIdEditCode = 103,
  kIdEditWeight = 104,
  // 查词典对话框
  kIdDictList = 201,    // 词典列表（可多选）
  kIdDictWord = 202,    // 要查的词
  kIdDictFont = 203,    // 结果字号
  kIdDictSearch = 204,  // 查询按钮
  kIdDictResult = 205,  // 结果区
  kIdDictAll = 206,     // 全选
  kIdDictNone = 207,    // 全不选
  kIdDictDelDb = 208,   // 从列表移除选中的词典
  kIdDictDelWord = 209, // 从选中的词典里删除该词条
  kIdDictUp = 210,      // 上移一位
  kIdDictTop = 211,     // 移到最上面
  kIdDictDown = 212,    // 下移一位
  kIdDictRestore = 213, // 恢复全部被移除的词典
  kIdDictSide = 214,    // 隐藏/显示侧栏（词典列表 + 字根键盘）
  kIdDictImport = 215,  // 导入词典（.db 直接装；.txt/.mdx.txt 转 SQLite）
  kIdDictMinimize = 216, // 最小化词典窗口（不关掉，托盘/任务栏可恢复）
};

enum class DialogKind { Message, Pick, AddWord, DictQuery };

struct DialogRequest {
  DialogKind kind = DialogKind::Message;
  std::wstring title;
  std::wstring message;
  std::vector<std::wstring> items;
  std::vector<std::wstring> dbs;  // 查词典：候选词典库的完整路径
  std::wstring word;
  // 查词典：当前候选的字根拆分（置顶显示）
  std::wstring split;
  std::wstring code;
  std::wstring weight;
  // 0 = 用默认字号；词典查询这类长文本可以自己指定（单位：磅）。
  int font_point = 0;
  // 查词典窗上次的大小（0 = 用默认）
  int win_w = 0;
  int win_h = 0;
};

struct DialogResult {
  bool ok = false;
  int index = -1;
  int font_point = 0;
  int win_w = 0;
  int win_h = 0;
  std::wstring word;
  std::wstring code;
  std::wstring weight;
};

// ---------------------------------------------------------------------------
// 覆盖数据库辅助：把「调序 / 删除」这类日常调整写成数据库记录（candidate_overrides.db），
// 渲染层（RimeWithWeaselHandler::_GetCandidateInfo）据此过滤 / 重排候选，
// 全程不碰 yaml、不触发重编译，所以快。
// ---------------------------------------------------------------------------

// 把 RIME 顺序的候选快照，按当前覆盖记录换算成「用户在屏幕上看到的顺序」。
// Ctrl+数字 里的「第 N 个」指的是显示出来的第 N 个，而不是 RIME 原始顺序——
// 做过一次删/调序之后两者会不一样，必须换算，否则第二次操作会选错候选。
// 返回带 rime_index 的视图：调序后要用它把高亮移到被顶的候选上。
std::vector<candidate_overrides::CandView> DisplayOrderViews(
    const std::string& schema_id,
    const std::vector<std::string>& rime_texts,
    const std::string& code = std::string()) {
  using namespace candidate_overrides;
  std::vector<CandView> page;
  page.reserve(rime_texts.size());
  for (size_t i = 0; i < rime_texts.size(); ++i) {
    CandView cv;
    cv.text = rime_texts[i];
    cv.rime_index = static_cast<int>(i);
    page.push_back(std::move(cv));
  }
  std::vector<Record> recs = OverrideDBInstance().QuerySchema(schema_id);
  ApplyResult r = ApplyOverrides(page, recs, -1, code);
  return r.ordered;
}

// 「顶到第一位」的权重：必须比该方案现有所有调序权重都大，才能排到最前。
// 取 max(当前时间秒, 现有最大权重+1)，保证同秒连按、重启进程之后依然单调递增。
int NextPromoteWeight(const std::string& schema_id) {
  using namespace candidate_overrides;
  int mx = 0;
  for (const auto& r : OverrideDBInstance().QuerySchema(schema_id))
    if (r.action == Action::Reorder && r.weight > mx)
      mx = r.weight;
  int w = static_cast<int>(time(nullptr));
  if (w <= mx)
    w = mx + 1;
  return w;
}

// 清掉某个词的「删除」覆盖记录。
//
// 删除只是在渲染层隐藏（词本身还在码表里），所以「删了又想加回来」时不能
// 直接报「已存在」—— 正确做法是先把这个隐藏标记摘掉。同一个词可能按不同编码
// 留下多条记录，这里按 code 逐条删。
bool ClearDeleteRecords(const std::string& schema_id, const std::string& text) {
  using namespace candidate_overrides;
  auto recs = OverrideDBInstance().QuerySchema(schema_id);
  bool any = false;
  for (const auto& r : recs) {
    if (r.action == Action::Delete && r.text == text) {
      if (OverrideDBInstance().Remove(schema_id, r.text, r.code))
        any = true;
    }
  }
  if (any) {
    OverrideDBInstance().Save();
    CandidateOpsLog(L"ClearDeleteRecords: restored [" + u8tow(text) + L"]");
  }
  return any;
}

// 把该方案的「源码 yaml 指纹」记进数据库——改完覆盖顺手刷新，避免下次启动误报不一致。
static void UpdateSchemaSignature(const std::string& schema_id) {
  std::wstring err;
  auto chain = ResolveDictChain(schema_id, &err);
  if (chain.empty())
    return;
  candidate_overrides::OverrideDBInstance().SetYamlSig(
      schema_id, candidate_overrides::HashYamlChain(chain));
}

// 读词典窗的界面设置：字号、窗口大小、词典顺序
struct DictUiCfg {
  int font = 22;
  int w = 0;
  int h = 0;
  // 2026-11-12 用户要求「内部布局可调 + 右键问位置」：
  // 分栏宽度、窗口位置都记住；pinned=false 时每次居中，true 时回到上次位置。
  int split = 240;
  // 2026-12-07：右侧字根键盘宽度 + 三栏布局，持久化。
  int radical_w = 640;
  int x = -1;
  int y = -1;
  bool pinned = false;
  // 2026-11-21（用户要求）：侧栏（词典列表 + 字根键盘）可整体隐藏，
  // 让反查结果占满整宽。状态持久化，下次打开保持。
  bool hide_side = false;
  std::vector<std::string> order;
  std::vector<std::string> hidden;  // 从列表里移除的词典（不删库文件）
};

struct DialogContext {
  DialogRequest req;
  DialogResult result;
  bool done = false;
  HWND hwnd = nullptr;
  HWND list = nullptr;
  HWND edit_word = nullptr;
  HWND edit_code = nullptr;
  HWND edit_weight = nullptr;
  // 查词典对话框专用的控件
  HWND dict_list = nullptr;
  HWND dict_word = nullptr;
  HWND dict_font = nullptr;
  HWND dict_result = nullptr;
  HWND dict_lab_word = nullptr;
  HWND dict_lab_font = nullptr;
  HWND dict_btn_search = nullptr;
  HWND dict_btn_all = nullptr;
  HWND dict_btn_none = nullptr;
  HWND dict_btn_close = nullptr;
  HWND dict_btn_del_db = nullptr;
  HWND dict_btn_del_word = nullptr;
  HWND dict_btn_up = nullptr;
  HWND dict_btn_top = nullptr;
  HWND dict_btn_down = nullptr;
  HWND dict_btn_restore = nullptr;
  HWND dict_btn_import = nullptr;
  HWND dict_btn_min = nullptr;  // 最小化（词典窗口常驻但不挡住正文）
  int font_point = 13;
  HWND dict_btn_side = nullptr;  // 隐藏/显示侧栏
  bool hide_side = false;        // 侧栏是否隐藏（结果区占满整宽）
  // 查词典：左侧词典栏宽度（可拖动分隔条调整）
  int list_w = 240;
  bool dragging_split = false;
  // 2026-12-07：右侧字根面板宽度（可拖右侧分隔条调整）+ 拖动状态。
  int radical_w = 640;
  bool dragging_radical = false;
  int radical_scroll = 0;       // 右侧字根面板垂直滚动偏移（像素）
  int radical_max_scroll = 0;   // 2026-12-07：由绘制时算出的动态滚动上限
  RECT sb_rect{0, 0, 0, 0};     // 2026-12-07：右侧面板滚动条轨道/滑块矩形（点击拖动用）
  RECT sb_thumb{0, 0, 0, 0};
  bool dragging_sb = false;
  int sb_drag_start_y = 0;
  int sb_drag_start_scroll = 0;
  int drag_item = -1;   // 词典列表正在拖动的那一项
  // 新增词对话框：编码是不是用户手改过（手改之后就不再自动生成）
  bool code_manual = false;
  bool setting_code = false;
  HFONT font = nullptr;
  std::promise<DialogResult> promise;
};

// 同一时刻只允许一个候选操作在跑。
//
// 放开输入法之后（见 Apply-Patch.ps1 对 ImmDisableIME 的处理），服务进程自己
// 也能「打字」了：用户在「新增候选」弹窗里用中文输入法组词时，那几次击键会走
// 「前端 → IPC → 服务端」回到同一个进程。要是弹窗里的 Ctrl+数字 又被认成
// 调序/删除快捷键，就会在弹窗还没关掉时又弹一个 —— 套娃。
// 所以用这个标志拦住重入：有操作在飞，新来的快捷键一律不接管。
std::atomic<bool> g_busy{false};

// ---------------------------------------------------------------------------
// 快捷键「认领 → 抬键」配对。
//
// HandleKey 只认领按下（抬键一律按 RELEASE_MASK 放行）。放行之后那次抬键会
// 继续走 ProcessKeyEvent 的「位置化选词」和 rime_api->process_key()。如果宿主
// 应用没在 lParam 里给 isKeyUp 位、或者 Ctrl 比数字先松开，这次抬键就是一个
// 裸数字：数字选词分支 / speller 会把它当选词键直接提交 → 组字结束 → 候选窗
// 隐藏，用户看到的就是「调序成功了，但候选框没了、没法再选候选上屏」。
//
// 真实 DLL 探针 bench/reorder_probe.exe 复现：
//   process_key('2', 0x40000004)  -> composing=1 n=3  （带 Release 位，安全）
//   process_key('2', 0x00000000)  -> composing=0 n=0  （裸数字，直接提交）
//
// 所以按下时记一笔，抬键到达时由 ConsumeClaimedKeyUp 在 ProcessKeyEvent
// 最前面吞掉，连 _Respond 一起重发当前候选，候选窗就一直保持可见。
// ---------------------------------------------------------------------------
// 状态机本体在 include/CandidateOpsClaim.h（服务端与 claim_probe 共用同一份）。
void ClaimShortcut(RimeSessionId session, UINT keycode) {
  claim_detail::Claim(session, keycode);
}

HFONT MakeFont(int point = 0) {
  LOGFONTW lf{};
  // point 是磅值，按系统 DPI 换成像素高度。
  if (point > 0) {
    HDC dc = GetDC(nullptr);
    const int dpi = dc ? GetDeviceCaps(dc, LOGPIXELSY) : 96;
    if (dc)
      ReleaseDC(nullptr, dc);
    lf.lfHeight = -MulDiv(point, dpi, 72);
  } else {
    lf.lfHeight = -15;
  }
  lf.lfWeight = FW_NORMAL;
  lf.lfCharSet = DEFAULT_CHARSET;
  wcsncpy(lf.lfFaceName, L"Microsoft YaHei UI", LF_FACESIZE - 1);
  HFONT f = CreateFontIndirectW(&lf);
  return f ? f : reinterpret_cast<HFONT>(GetStockObject(DEFAULT_GUI_FONT));
}

void SetFont(HWND h, HFONT f) {
  if (h && f)
    SendMessageW(h, WM_SETFONT, reinterpret_cast<WPARAM>(f), TRUE);
}

// 2026-11-08 词典反查新增「拆分分析」：98 五笔字根字形在私用区（U+F0xxx）。
// 2026-11-17 实机核对字体内部名：
//   98WB-0.otf → 家族名 "98WB-0"（88 KB，仅 369 个 PUA 字根，不含汉字）
//   98WB-1.otf → 家族名 "98WB-2"（8.6 MB，含 20945 汉字，可整框用）
// 本函数下方 CreateFont 用的是 "98WB-2"，因此**必须**加载 98WB-1.otf；
// 之前优先找 98WB-0 并部署 98WB-0，家族名不匹配 → CreateFont 落空 →
// 字根/正文全部回落默认字体（用户看到「字根显示不对」）。
static void EnsureWubiRadicalFont() {
  static bool done = false;
  if (done)
    return;
  done = true;
  const fs::path paths[] = {
      WeaselUserDataPath() / L"fonts" / L"98WB-1.otf",
      WeaselSharedDataPath() / L"fonts" / L"98WB-1.otf",
      WeaselUserDataPath() / L"fonts" / L"98WB-2.otf",
      WeaselSharedDataPath() / L"fonts" / L"98WB-2.otf",
  };
  for (const fs::path& path : paths) {
    std::error_code ec;
    if (fs::exists(path, ec) && AddFontResourceW(path.c_str()) > 0) {
      CandidateOpsLog(L"WubiRadicalFont: loaded " + path.wstring());
      return;
    }
  }
  CandidateOpsLog(L"WubiRadicalFont: not found, radicals fall back to letters");
}

HFONT MakeDictResultFont(int point) {
  EnsureWubiRadicalFont();
  LOGFONTW lf{};
  HDC dc = GetDC(nullptr);
  const int dpi = dc ? GetDeviceCaps(dc, LOGPIXELSY) : 96;
  if (dc)
    ReleaseDC(nullptr, dc);
  lf.lfHeight = -MulDiv(point > 0 ? point : 13, dpi, 72);
  lf.lfWeight = FW_NORMAL;
  lf.lfCharSet = DEFAULT_CHARSET;
  wcsncpy(lf.lfFaceName, L"98WB-2", LF_FACESIZE - 1);
  HFONT f = CreateFontIndirectW(&lf);
  return f ? f : reinterpret_cast<HFONT>(GetStockObject(DEFAULT_GUI_FONT));
}

// 2026-11-17 用户定案：反查结果「正文」用姑苏行书（与候选窗一致）；
// 只有私用区（U+F0000–U+F0FFF）的字根字形才需要 98WB 字体。
// 因此结果框改用 RichEdit50W，正文设姑苏行书，再按区间把字根段单独切字体。
static HFONT MakeDictBodyFont(int point) {
  // 关键：ApplyRadicalRuns 要把字根段切成 "98WB-2"，必须先让该字体以
  // FR_PRIVATE 方式加载进本进程。漏掉这一句 → CreateFont/CHARFORMAT 落空
  // → 字根全部显示成方框 □（2026-11-17 实机复盘的实际原因）。
  EnsureWubiRadicalFont();
  LOGFONTW lf{};
  HDC dc = GetDC(nullptr);
  const int dpi = dc ? GetDeviceCaps(dc, LOGPIXELSY) : 96;
  if (dc)
    ReleaseDC(nullptr, dc);
  lf.lfHeight = -MulDiv(point > 0 ? point : 13, dpi, 72);
  lf.lfWeight = FW_NORMAL;
  lf.lfCharSet = DEFAULT_CHARSET;
  // GDI CreateFontIndirect 对中文家族名的匹配在部分环境不稳，
  // 这里优先用字体内部英文名 FZSJ-GUSXS（与「姑苏行书」是同一字体）。
  wcsncpy(lf.lfFaceName, L"FZSJ-GUSXS", LF_FACESIZE - 1);
  HFONT f = CreateFontIndirectW(&lf);
  if (f) {
    // 记录实际拿到的字体名，便于确认有没有被系统替换成默认字体。
    HDC dc2 = GetDC(nullptr);
    if (dc2) {
      HFONT old = static_cast<HFONT>(SelectObject(dc2, f));
      wchar_t face[LF_FACESIZE] = {0};
      GetTextFaceW(dc2, LF_FACESIZE, face);
      CandidateOpsLog(L"DictBodyFont: request=FZSJ-GUSXS actual=" +
                      std::wstring(face));
      SelectObject(dc2, old);
      ReleaseDC(nullptr, dc2);
    }
    return f;
  }
  wcsncpy(lf.lfFaceName, L"Microsoft YaHei", LF_FACESIZE - 1);
  f = CreateFontIndirectW(&lf);
  return f ? f : reinterpret_cast<HFONT>(GetStockObject(DEFAULT_GUI_FONT));
}

// 把文本里的字根区间（UTF-16 代理对，码位 U+F0000–U+F0FFF）单独切成 98WB-2。
// 必须在 SetWindowText 之后调用：RichEdit 设置文本会把格式重置成控件默认。
static void ApplyRadicalRuns(HWND rich, int point) {
  if (!rich || !IsWindow(rich))
    return;
  // 2026-11-17：个别字根仍掉成方框，根因不是字体缺字（实测 369 个码位
  // 在 98WB-2 里全部有字形），而是 RichEdit 默认开启 AUTOFONT/FONTBINDING，
  // 会把 U+F0xxx 代理对当"未知脚本"自动换字体，盖掉我们设的 98WB-2。
  // 关掉这两项后，字根段才会真正用上字根字体。
  LRESULT lang = SendMessageW(rich, EM_GETLANGOPTIONS, 0, 0);
  SendMessageW(rich, EM_SETLANGOPTIONS, 0,
               lang & ~static_cast<LRESULT>(IMF_AUTOFONT |
                                            IMF_AUTOFONTSIZEADJUST |
                                            IMF_NORTFFONTSUBSTITUTE));

  const int len = GetWindowTextLengthW(rich);
  if (len <= 0)
    return;
  std::wstring text(static_cast<size_t>(len) + 1, L'\0');
  const int got = GetWindowTextW(rich, &text[0], len + 1);
  if (got <= 0)
    return;
  text.resize(static_cast<size_t>(got));

  // 2026-12-05 实机复盘（探针三窗口对比确认）：
  // ① EM_FINDTEXTEXW 对 SIP 代理对（U+F0xxx）**全部 0 命中** —— 此路不通，
  //    用它会让所有字根丢失（探针窗口 A 实测），故回退到偏移法。
  // ② 偏移法的真正 bug：RichEdit 内部把段落符存成单个 \r，而 WM_GETTEXT
  //    读回的是 \r\n 两个 UTF-16 单元。用外部偏移直接 EM_EXSETSEL 时，
  //    每跨一个换行就比内部 cp 多算 1 —— 「教」在首行偏移准，能显示；
  //    「师」在第二行、前面跨过换行，偏移多算，字根字体设错位置而丢失。
  // 修法：建立 外部UTF-16索引 -> 内部cp 的映射，遇到 \r\n 只给内部 cp 加 1。
  std::vector<int> ext_to_int(static_cast<size_t>(got) + 1);
  int shift = 0;
  for (int i = 0; i < got; ++i) {
    ext_to_int[static_cast<size_t>(i)] = i - shift;
    if (text[static_cast<size_t>(i)] == L'\r' && i + 1 < got &&
        text[static_cast<size_t>(i + 1)] == L'\n')
      ++shift;  // 外部两个单元，内部只占一个段落符
  }
  ext_to_int[static_cast<size_t>(got)] = got - shift;

  CHARFORMAT2W cf{};
  cf.cbSize = sizeof(cf);
  cf.dwMask = CFM_FACE | CFM_SIZE | CFM_CHARSET | CFM_LCID;
  cf.yHeight = (point > 0 ? point : 13) * 20;  // twips
  cf.bCharSet = DEFAULT_CHARSET;
  cf.lcid = 0x0409;
  wcsncpy(cf.szFaceName, L"98WB-2", LF_FACESIZE - 1);

  struct Run {
    int start;
    int len;
  };
  std::vector<Run> runs;
  for (int i = 0; i < got;) {
    const wchar_t c = text[static_cast<size_t>(i)];
    int clen = 1;
    bool is_radical = false;
    if (c >= 0xD800 && c <= 0xDBFF && i + 1 < got) {
      const wchar_t c2 = text[static_cast<size_t>(i + 1)];
      if (c2 >= 0xDC00 && c2 <= 0xDFFF) {
        const int cp = 0x10000 + ((c - 0xD800) << 10) + (c2 - 0xDC00);
        is_radical = (cp >= 0xF0000 && cp <= 0xF0FFF);
        clen = 2;
      }
    }
    if (is_radical) {
      const int start = ext_to_int[static_cast<size_t>(i)];
      int end = ext_to_int[static_cast<size_t>(i + clen)];
      if (end <= start)
        end = start + 1;
      runs.push_back({start, end - start});
    }
    i += clen;
  }

  for (const Run& r : runs) {
    CHARRANGE cr{r.start, r.start + r.len};
    SendMessageW(rich, EM_EXSETSEL, 0, reinterpret_cast<LPARAM>(&cr));
    SendMessageW(rich, EM_SETCHARFORMAT, SCF_SELECTION,
                 reinterpret_cast<LPARAM>(&cf));
  }
  CandidateOpsLog(L"ApplyRadicalRuns: " + std::to_wstring(runs.size()) +
                  L" runs applied (crlf-corrected)");
  CHARRANGE cr0{0, 0};
  SendMessageW(rich, EM_EXSETSEL, 0, reinterpret_cast<LPARAM>(&cr0));
}

// 2026-11-17：用户反馈「查词窗口下面的文字太挤」。RichEdit 单倍行距配
// 姑苏行书大字号会让释义行互相贴住；这里统一设 1.25 倍行距 + 少量段后距。
static void ApplyRichTextSpacing(HWND rich, int point) {
  if (!rich || !IsWindow(rich))
    return;
  PARAFORMAT2 pf{};
  pf.cbSize = sizeof(pf);
  pf.dwMask = PFM_LINESPACING | PFM_SPACEAFTER;
  pf.bLineSpacingRule = 4;  // 4 = AT_LEAST，按 twips 给下限
  // 2026-11-17 用户反馈「文字还是太挤」：行距 125% -> 150%，段后距 1pt -> 4pt。
  // twips = pt * 20；150% 是中文多行阅读比较舒展的取值。
  pf.dyLineSpacing = (point > 0 ? point : 13) * 20 * 150 / 100;
  pf.dySpaceAfter = 80;  // 4pt 段后距
  SendMessageW(rich, EM_SETPARAFORMAT, 0, reinterpret_cast<LPARAM>(&pf));
}

// 单字的拆分信息，来自 wb_spelling.dict.yaml（只读，绝不改 %APPDATA%\Rime）。
// 每条形如：物<TAB>[※<PUA字根>※<PUA字根>…,※cqrt※,※wù※,※GB2312※]
// 字根与全码字母一一对应，取码即全码前两位（物 cq / 理 gj）。
struct WubiSplit {
  std::vector<std::wstring> radicals;  // 每个元素可能是一个 UTF-16 代理对
  std::wstring code;
  std::wstring pinyin;
  std::wstring charset;
};

static std::vector<std::wstring> SplitW(const std::wstring& s, wchar_t sep) {
  std::vector<std::wstring> out;
  size_t pos = 0;
  while (pos <= s.size()) {
    const size_t e = s.find(sep, pos);
    out.push_back(s.substr(pos, (e == std::wstring::npos ? s.size() : e) - pos));
    if (e == std::wstring::npos)
      break;
    pos = e + 1;
  }
  return out;
}

const std::unordered_map<std::wstring, WubiSplit>& WubiSplitTable() {
  static const std::unordered_map<std::wstring, WubiSplit> table = [] {
    std::unordered_map<std::wstring, WubiSplit> t;
    const fs::path paths[] = {
        // 2026-11-17 修复：安装包实际把字根表放在 dict/wb_spelling/ 下，
        // 原列表只找根目录，导致日志「WubiSplitTable: loaded 0」、字根全丢。
        WeaselUserDataPath() / L"dict" / L"wb_spelling" / L"wb_spelling.dict.yaml",
        WeaselUserDataPath() / L"wb_spelling.dict.yaml",
        WeaselSharedDataPath() / L"dict" / L"wb_spelling" / L"wb_spelling.dict.yaml",
        WeaselSharedDataPath() / L"wb_spelling.dict.yaml",
    };
    for (const fs::path& path : paths) {
      std::ifstream in(path, std::ios::binary);
      if (!in)
        continue;
      const std::string raw((std::istreambuf_iterator<char>(in)),
                            std::istreambuf_iterator<char>());
      size_t pos = 0;
      while (pos < raw.size()) {
        const size_t nl = raw.find('\n', pos);
        std::string line = raw.substr(
            pos, (nl == std::string::npos ? raw.size() : nl) - pos);
        pos = (nl == std::string::npos) ? raw.size() : nl + 1;
        if (!line.empty() && line.back() == '\r')
          line.pop_back();
        if (line.empty() || line[0] == '#' || line[0] == '-')
          continue;
        const size_t tab = line.find('\t');
        const size_t lb = line.find('[');
        const size_t rb = line.rfind(']');
        if (tab == std::string::npos || tab == 0 ||
            lb == std::string::npos || rb == std::string::npos || rb <= lb)
          continue;
        const std::wstring key = u8tow(line.substr(0, tab));
        if (key.size() != 1)
          continue;
        // "※,※" -> '|' so the 4 fields split cleanly; keep "※" between roots.
        const std::wstring src = u8tow(line.substr(lb + 1, rb - lb - 1));
        std::wstring norm;
        for (size_t i = 0; i < src.size(); ++i) {
          if (src[i] == L'\u203b' && i + 2 < src.size() &&
              src[i + 1] == L',' && src[i + 2] == L'\u203b') {
            norm.push_back(L'|');
            i += 2;
          } else {
            norm.push_back(src[i]);
          }
        }
        while (!norm.empty() && norm.front() == L'\u203b')
          norm.erase(norm.begin());
        while (!norm.empty() && norm.back() == L'\u203b')
          norm.pop_back();
        const std::vector<std::wstring> f = SplitW(norm, L'|');
        if (f.size() < 2 || f[1].empty())
          continue;
        WubiSplit s;
        for (const std::wstring& r : SplitW(f[0], L'\u203b'))
          if (!r.empty())
            s.radicals.push_back(r);
        s.code = f[1];
        if (f.size() > 2)
          s.pinyin = f[2];
        if (f.size() > 3)
          s.charset = f[3];
        if (!s.radicals.empty())
          t.emplace(key, std::move(s));
      }
      if (!t.empty())
        break;
    }
    CandidateOpsLog(L"WubiSplitTable: loaded " + std::to_wstring(t.size()));
    return t;
  }();
  return table;
}

// 2026-12-06 R5 落地：优先调用 rime.dll 里的 Rust 拆分实现（已 golden 验证），
// 取不到导出或返回空则回退下面的原 C++ 逻辑 —— 零功能风险。
static std::wstring SplitAnalysisFromRust(const std::wstring& word) {
  // 2026-12-07：独立反查进程 WeaselDictQuery.exe 启动时并未加载 rime.dll，
  // 单纯 GetModuleHandleW 必为空 → 整词编码/拆分全走 C++ 回退甚至缺失。
  // 先查已加载，未加载则主动 LoadLibrary（同目录），拿不到才返回空。
  HMODULE h = GetModuleHandleW(L"rime.dll");
  if (!h) h = LoadLibraryW(L"rime.dll");
  if (!h) return {};
  using Fn = char* (*)(const char*);
  using FreeFn = void (*)(char*);
  auto fn = reinterpret_cast<Fn>(GetProcAddress(h, "rime_wubi_split_analysis"));
  auto fr = reinterpret_cast<FreeFn>(GetProcAddress(h, "rime_rust_free"));
  if (!fn || !fr) return {};
  const std::string u8 = wtou8(word);
  char* p = fn(u8.c_str());
  if (!p) return {};
  std::string text(p);
  fr(p);
  return u8tow(text);
}

// 2026-12-06 用户要求：词语反查时，除逐字拆分外再显示整词五笔编码
// （参考 z 键反查）。调 rime.dll 的 Rust 导出 `rime_phrase_code`，
// 按五笔词组规则从单字全码拼出（可能=skce / 教师=ftjg）。取不到则回退空。
static std::wstring PhraseCodeFromRust(const std::wstring& word) {
  // 同 SplitAnalysisFromRust：独立进程需主动加载 rime.dll 才能取到导出。
  HMODULE h = GetModuleHandleW(L"rime.dll");
  if (!h) h = LoadLibraryW(L"rime.dll");
  if (!h) return {};
  using Fn = char* (*)(const char*);
  using FreeFn = void (*)(char*);
  auto fn = reinterpret_cast<Fn>(GetProcAddress(h, "rime_phrase_code"));
  auto fr = reinterpret_cast<FreeFn>(GetProcAddress(h, "rime_rust_free"));
  if (!fn || !fr) return {};
  const std::string u8 = wtou8(word);
  char* p = fn(u8.c_str());
  if (!p) return {};
  std::string text(p);
  fr(p);
  return u8tow(text);
}

// 2026-12-07：整词拼音走 z 键反查同源的 rime.dll 导出（rime_phrase_pinyin）。
// 独立反查进程里拼音索引默认没加载，首次调用时主动 load 用户目录。
static std::wstring PhrasePinyinFromRust(const std::wstring& word) {
  HMODULE h = GetModuleHandleW(L"rime.dll");
  if (!h) h = LoadLibraryW(L"rime.dll");
  if (!h) return {};
  using LoadFn = unsigned (*)(const char*);
  using PinyinFn = char* (*)(const char*);
  using FreeFn = void (*)(char*);
  auto load = reinterpret_cast<LoadFn>(GetProcAddress(h, "rime_zhuyin_load"));
  auto fn = reinterpret_cast<PinyinFn>(GetProcAddress(h, "rime_phrase_pinyin"));
  auto fr = reinterpret_cast<FreeFn>(GetProcAddress(h, "rime_rust_free"));
  if (!fn || !fr)
    return {};
  if (load) {
    static bool tried = false;
    if (!tried) {
      tried = true;
      const std::string u8 = wtou8(WeaselUserDataPath().wstring());
      load(u8.c_str());
    }
  }
  const std::string u8 = wtou8(word);
  char* p = fn(u8.c_str());
  if (!p)
    return {};
  std::string text(p);
  fr(p);
  return u8tow(text);
}

std::wstring BuildWubiSplitAnalysis(const std::wstring& word) {
  // 2026-12-07：命令行/编辑框传来的词条常带首尾空白（如 lpCmdLine 的
  // 尾空格），rime_phrase_code 对「可能 」返回空 → 整词编码行丢失。
  // 统一先 trim 再取码，词典查询也用干净词条。
  auto is_ws = [](wchar_t c) { return c == L' ' || c == L'\t' || c == L'\r' || c == L'\n'; };
  size_t b = 0, e = word.size();
  while (b < e && is_ws(word[b])) ++b;
  while (e > b && is_ws(word[e - 1])) --e;
  const std::wstring clean = word.substr(b, e - b);
  if (clean.empty())
    return std::wstring();
  std::wstring out = SplitAnalysisFromRust(clean);
  if (out.empty()) {
    const auto& table = WubiSplitTable();
    int found = 0;
    for (wchar_t ch : clean) {
      if (found >= 8)
        break;
      const auto it = table.find(std::wstring(1, ch));
      if (it == table.end())
        continue;
      const WubiSplit& s = it->second;
      if (!found)
        out += L"【拆分结果】五笔98 字根与取码\n";
      out += std::wstring(1, ch) + L" = ";
      for (size_t k = 0; k < s.radicals.size(); ++k) {
        if (k)
          out += L" + ";
        out += s.radicals[k];
        if (k < s.code.size())
          out += L"(" + std::wstring(1, s.code[k]) + L")";
      }
      const std::wstring take = s.code.substr(0, (std::min)(s.code.size(), size_t(2)));
      out += L"  〔取码 " + take + L"〕";
      if (!s.pinyin.empty())
        out += L"  " + s.pinyin;
      out += L"\n";
      ++found;
    }
    if (!found)
      return std::wstring();
    out += L"----------------------------------------\n\n";
  }
  // 词语（≥2 字）追加整词编码行。单字不加（它的全码已在逐字行里）。
  if (clean.size() > 1) {
    std::wstring code = PhraseCodeFromRust(clean);
    std::wstring py = code.empty() ? std::wstring() : PhrasePinyinFromRust(clean);
    if (!code.empty()) {
      out += L"【整词编码】" + clean + L" = " + code;
      if (!py.empty())
        out += L"  " + py;  // z 键反查同源拼音（整词优先，连写）
      out += L"\n\n";
    }
    CandidateOpsLog(L"BuildWubiSplitAnalysis: word=" + clean + L" phrase_code=" +
                    (code.empty() ? L"(empty)" : code) + L" pinyin=" +
                    (py.empty() ? L"(empty)" : py));
  }
  return out;
}

std::wstring GetText(HWND h) {
  if (!h)
    return std::wstring();
  int len = GetWindowTextLengthW(h);
  if (len <= 0)
    return std::wstring();
  std::wstring s(static_cast<size_t>(len) + 1, L'\0');
  GetWindowTextW(h, &s[0], len + 1);
  while (!s.empty() && s.back() == L'\0')
    s.pop_back();
  return s;
}

// ---------------------------------------------------------------------------
// 让弹窗里的编辑框能打中文
// ---------------------------------------------------------------------------
//
// WeaselServer.cpp 的 WinMain 里有这么一句：
//
//     // 防止服务进程开启输入法
//     ImmDisableIME(-1);
//
// 那个 -1 是「本进程所有线程」的意思，调完之后整个 WeaselServer.exe 里
// 任何窗口都拿不到输入法服务。我们新增的「新增候选」弹窗正好在这个进程里，
// 于是编辑框只能进 ASCII，中文既打不出来也粘不进去。
//
// ImmDisableIME 没有对应的 Un-ImmDisableIME，所以补丁脚本会直接把那行
// 注释掉（见 tools/Apply-Patch.ps1 的第 4 步）。但光注释掉还不够：
// 输入法走的是 TSF，一个从 std::thread 新建的工作线程默认没有激活的
// ITfThreadMgr，编辑框拿到焦点时不会自动挂上文档管理器，照样打不出中文。
// 这里在工作线程上补一次 COM 初始化 + ITfThreadMgr::Activate。

struct TsfScope {
  bool co_inited = false;
  ITfThreadMgr* mgr = nullptr;

  TsfScope() {
    HRESULT hr = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
    // RPC_E_CHANGED_MODE：本线程 COM 已经初始化过了，不算失败，
    // 但也不能在析构里 CoUninitialize（会拆掉别人的引用计数）。
    co_inited = SUCCEEDED(hr);
    if (!co_inited && hr != RPC_E_CHANGED_MODE)
      return;
    if (SUCCEEDED(CoCreateInstance(CLSID_TF_ThreadMgr, nullptr,
                                   CLSCTX_INPROC_SERVER, IID_ITfThreadMgr,
                                   reinterpret_cast<void**>(&mgr))) &&
        mgr) {
      TfClientId cid = TF_CLIENTID_NULL;
      mgr->Activate(&cid);  // 失败也无所谓，顶多是退回打不出中文
    }
  }

  ~TsfScope() {
    if (mgr) {
      mgr->Deactivate();
      mgr->Release();
      mgr = nullptr;
    }
    if (co_inited) {
      CoUninitialize();
      co_inited = false;
    }
  }

  TsfScope(const TsfScope&) = delete;
  TsfScope& operator=(const TsfScope&) = delete;
};

// SetForegroundWindow 在「别的进程正占着前台」时会被系统直接拒绝，
// 表现就是弹窗弹出来了但打不了字。这里借 AttachThreadInput 把输入焦点
// 抢过来 —— 输入法进程里弹窗必须这么干，否则用户根本没法往框里输中文。
void ForceForeground(HWND hwnd) {
  if (!hwnd)
    return;
  HWND fg = GetForegroundWindow();
  if (fg == hwnd) {
    SetFocus(hwnd);
    return;
  }
  DWORD fg_tid = GetWindowThreadProcessId(fg, nullptr);
  DWORD my_tid = GetCurrentThreadId();
  if (fg_tid && fg_tid != my_tid)
    AttachThreadInput(my_tid, fg_tid, TRUE);
  ShowWindow(hwnd, SW_SHOWNORMAL);
  BringWindowToTop(hwnd);
  SetForegroundWindow(hwnd);
  SetFocus(hwnd);
  if (fg_tid && fg_tid != my_tid)
    AttachThreadInput(my_tid, fg_tid, FALSE);
}

void Center(HWND hwnd) {
  RECT rc{};
  GetWindowRect(hwnd, &rc);
  int w = rc.right - rc.left;
  int h = rc.bottom - rc.top;
  HMONITOR mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY);
  MONITORINFO mi{sizeof(mi)};
  GetMonitorInfoW(mon, &mi);
  int x = mi.rcMonitor.left + ((mi.rcMonitor.right - mi.rcMonitor.left) - w) / 2;
  int y = mi.rcMonitor.top + ((mi.rcMonitor.bottom - mi.rcMonitor.top) - h) / 3;
  SetWindowPos(hwnd, nullptr, x, y, 0, 0, SWP_NOZORDER | SWP_NOSIZE);
}

void Collect(DialogContext* ctx) {
  if (ctx->list) {
    LRESULT sel = SendMessageW(ctx->list, LB_GETCURSEL, 0, 0);
    ctx->result.index = (sel == LB_ERR) ? 0 : static_cast<int>(sel);
  }
  ctx->result.font_point = ctx->font_point;
  if (ctx->hwnd) {
    RECT rc{};
    if (GetWindowRect(ctx->hwnd, &rc)) {
      ctx->result.win_w = rc.right - rc.left;
      ctx->result.win_h = rc.bottom - rc.top;
    }
  }
  ctx->result.word = GetText(ctx->edit_word);
  ctx->result.code = GetText(ctx->edit_code);
  ctx->result.weight = GetText(ctx->edit_weight);
}

void Finish(DialogContext* ctx, bool ok) {
  Collect(ctx);
  ctx->result.ok = ok;
  if (ctx->hwnd)
    DestroyWindow(ctx->hwnd);
}

// 在对话框里执行一次查询（选中的词典 + 当前词条 + 当前字号）。
// 实现在文件后半段（依赖词典查询辅助函数），这里先声明。
void RunDictQueryInDialog(DialogContext* ctx);
void ImportDictionary(HWND hwnd, DialogContext* ctx);  // 定义在文件后半段
void ApplyDictFont(DialogContext* ctx);
void LayoutDictDialog(DialogContext* ctx, int W, int H);
void MoveDictItem(DialogContext* ctx, int from, int to);
void ShowDictOrderMenu(DialogContext* ctx);
void RestoreAllHiddenDicts(DialogContext* ctx);
void PersistDictOrder(DialogContext* ctx);
DictUiCfg LoadDictUiCfg();
void SaveDictUiCfg(const DictUiCfg& cfg);
void AutoFillCode(HWND hwnd);

// ---- 五笔 98 组词：字 → 全码 ----
//
// 表来自「98单字.txt」：每行「字<TAB>全码」，31868 条，绝大多数是 4 码。
// 首次用到时才加载，之后常驻内存（约 3 万条，开销很小）。
const std::unordered_map<std::wstring, std::wstring>& SingleCharCodes() {
  static std::unordered_map<std::wstring, std::wstring> table;
  static bool loaded = false;
  if (loaded)
    return table;
  // 2026-11-12：加载失败**不再永久缓存**。
  // 旧实现先把 loaded 置 true 再读文件；一旦进程启动时 98单字.txt 还没就位
  // （新装/刚部署/用户目录被清理），这张表就永远是空的——
  // 表现正是「Ctrl+= 造词时编码不自动生成」，而且重启前怎么试都没用。
  // 现在只有真的读到内容才置位，否则下次调用会重试。

  std::vector<fs::path> candidates;
  candidates.push_back(WeaselUserDataPath() / L"98单字.txt");
  candidates.push_back(WeaselUserDataPath() / L"dicts" / L"98单字.txt");
  candidates.push_back(WeaselSharedDataPath() / L"98单字.txt");

  for (const fs::path& p : candidates) {
    std::ifstream in(p, std::ios::binary);
    if (!in)
      continue;
    std::string raw((std::istreambuf_iterator<char>(in)),
                    std::istreambuf_iterator<char>());
    if (raw.size() < 3)
      continue;
    // UTF-16LE（带 BOM）转 wstring
    std::wstring w;
    const size_t start = (raw.size() >= 2 &&
                          static_cast<unsigned char>(raw[0]) == 0xFF &&
                          static_cast<unsigned char>(raw[1]) == 0xFE)
                             ? 2
                             : 0;
    for (size_t i = start; i + 1 < raw.size(); i += 2)
      w.push_back(static_cast<wchar_t>(static_cast<unsigned char>(raw[i]) |
                                       (static_cast<unsigned char>(raw[i + 1]) << 8)));

    size_t pos = 0;
    while (pos < w.size()) {
      size_t nl = w.find(L'\n', pos);
      std::wstring line =
          (nl == std::wstring::npos) ? w.substr(pos) : w.substr(pos, nl - pos);
      pos = (nl == std::wstring::npos) ? w.size() : nl + 1;
      while (!line.empty() && (line.back() == L'\r' || line.back() == L' '))
        line.pop_back();
      const size_t tab = line.find(L'\t');
      if (tab == std::wstring::npos || tab == 0)
        continue;
      std::wstring ch = line.substr(0, tab);
      std::wstring code = line.substr(tab + 1);
      if (ch.size() == 1 && code.size() >= 2)
        table.emplace(std::move(ch), std::move(code));
    }
    if (!table.empty())
      break;
  }
  loaded = !table.empty();
  CandidateOpsLog(L"SingleCharCodes: loaded " + std::to_wstring(table.size()) +
                  (loaded ? L"" : L"（未找到 98单字.txt，下次调用会重试）"));
  return table;
}

// 按五笔的构词规则拼编码：
//   1 字：全码
//   2 字：a 前两码 + b 前两码
//   3 字：a 第一码 + b 第一码 + c 前两码
//   4 字：每字第一码
//   >4 字：第 1、2、3 字第一码 + 末字第一码
std::wstring MakeWubiCode(const std::wstring& word) {
  if (word.empty())
    return std::wstring();
  const auto& table = SingleCharCodes();
  auto code_of = [&](wchar_t ch) -> std::wstring {
    auto it = table.find(std::wstring(1, ch));
    return it == table.end() ? std::wstring() : it->second;
  };

  const size_t n = word.size();
  if (n == 1) {
    std::wstring c = code_of(word[0]);
    return c.empty() ? c : c.substr(0, (std::min)(c.size(), size_t(4)));
  }
  std::wstring out;
  if (n == 2) {
    std::wstring a = code_of(word[0]), b = code_of(word[1]);
    if (a.size() < 2 || b.size() < 2)
      return std::wstring();
    out = a.substr(0, 2) + b.substr(0, 2);
  } else if (n == 3) {
    std::wstring a = code_of(word[0]), b = code_of(word[1]),
                c = code_of(word[2]);
    if (a.empty() || b.empty() || c.size() < 2)
      return std::wstring();
    out = a.substr(0, 1) + b.substr(0, 1) + c.substr(0, 2);
  } else {
    std::wstring a = code_of(word[0]), b = code_of(word[1]),
                c = code_of(word[2]);
    std::wstring d = code_of(word[n - 1]);
    if (a.empty() || b.empty() || c.empty() || d.empty())
      return std::wstring();
    out = a.substr(0, 1) + b.substr(0, 1) + c.substr(0, 1) + d.substr(0, 1);
  }
  return out;
}

// ---------------------------------------------------------------- 单键字根图
//
// 2026-11-20（用户要求 A2）：反查窗右侧的迷你键盘。
//
// 数据：`wb_spelling.dict.yaml`，每行 `<字根>\t[<拆分PUA>,<编码>,<拼音>,<GB标记>]`。
// 按编码首字母分组，即得「键 → 该键下的字根」。
//
// **为什么只亮一个键**：25 键 × 200 多个字根挤一张图，信息过载、记忆效率低
// （WubiLex 作者的结论）。只显示当前字**首码**所在的键，才能建立「字根 → 键位」
// 的映射 —— 这才是学五笔真正缺的那一环。
//
// 数据加载失败不永久缓存（与 `SingleCharCodes` 同一套思路）：新装/刚部署时
// 词库可能还没就位，下次调用重试。
static const std::map<wchar_t, std::vector<std::wstring>>& RadicalMap() {
  static std::map<wchar_t, std::vector<std::wstring>> map;
  static bool loaded = false;
  if (loaded)
    return map;

  std::vector<fs::path> candidates;
  candidates.push_back(WeaselUserDataPath() / L"dict" / L"wb_spelling" /
                       L"wb_spelling.dict.yaml");
  candidates.push_back(WeaselSharedDataPath() / L"dict" / L"wb_spelling" /
                       L"wb_spelling.dict.yaml");

  for (const fs::path& p : candidates) {
    std::ifstream in(p, std::ios::binary);
    if (!in)
      continue;
    std::string raw((std::istreambuf_iterator<char>(in)),
                    std::istreambuf_iterator<char>());
    if (raw.size() < 16)
      continue;
    std::wstring w = u8tow(raw);
    size_t pos = 0;
    while (pos < w.size()) {
      size_t nl = w.find(L'\n', pos);
      std::wstring line =
          (nl == std::wstring::npos) ? w.substr(pos) : w.substr(pos, nl - pos);
      pos = (nl == std::wstring::npos) ? w.size() : nl + 1;
      while (!line.empty() && (line.back() == L'\r' || line.back() == L' '))
        line.pop_back();
      const size_t tab = line.find(L'\t');
      if (tab == std::wstring::npos || tab == 0)
        continue;
      // 2026-11-21 修正（用户「词典反查显示的字根是错的」）：
      // 本文件第一列是**单字**，不是字根；真正的字根在第二列第一个
      // ※...※ 段里（PUA 字形，例如「大」= 󰂝󰂝󰂝󰂝）。
      // 原实现把第一列当字根，于是「D 键的字根」列出的是「五笔码以 d
      // 开头的单字」（元/长/县/页/龙/厂/大/尤/大/石…），一眼就是错的。
      std::wstring rest = line.substr(tab + 1);
      const size_t comma0 = rest.find(L',');
      const std::wstring split_part =
          (comma0 == std::wstring::npos) ? rest : rest.substr(0, comma0);
      std::vector<std::wstring> radical_glyphs;
      for (size_t gi = 0; gi < split_part.size();) {
        if (split_part[gi] != 0x203B) {  // ※
          ++gi;
          continue;
        }
        const size_t gj = split_part.find(0x203B, gi + 1);
        if (gj == std::wstring::npos)
          break;
        std::wstring g = split_part.substr(gi + 1, gj - gi - 1);
        if (!g.empty() && g.size() <= 2) {
          // 只取**首字根**：五笔首码 = 首字根所在键，所以首字根才属于本键。
          // 若把整串拆解都收进来，「石」的第二个字根「口」(K 键) 会混进 D 键，
          // 「D 键的字根」又会变成一锅杂烩。
          radical_glyphs.push_back(g);
          break;
        }
        gi = gj + 1;
      }
      if (radical_glyphs.empty())
        continue;
      // 第 2 个逗号字段是编码
      size_t c1 = rest.find(L',');
      if (c1 == std::wstring::npos)
        continue;
      size_t c2 = rest.find(L',', c1 + 1);
      if (c2 == std::wstring::npos)
        continue;
      std::wstring code = rest.substr(c1 + 1, c2 - c1 - 1);
      // 去掉 ※ 修饰符
      std::wstring clean;
      for (wchar_t ch : code)
        if (ch != 0x203B)
          clean.push_back(ch);
      if (clean.empty())
        continue;
      wchar_t key = static_cast<wchar_t>(towlower(clean[0]));
      if (key < L'a' || key > L'z')
        continue;
      auto& bucket = map[key];
      if (bucket.size() >= 24)
        continue;
      for (const auto& g : radical_glyphs) {
        if (bucket.size() >= 24)
          break;
        if (std::find(bucket.begin(), bucket.end(), g) == bucket.end())
          bucket.push_back(g);
      }
    }
  }
  loaded = !map.empty();
  CandidateOpsLog(L"RadicalMap: loaded " + std::to_wstring(map.size()) +
                  (loaded ? L"" : L"（未找到 wb_spelling.dict.yaml）"));
  return map;
}

// 某个字的首码键（小写字母）；查不到返回 0。
static wchar_t FirstCodeKey(const std::wstring& word) {
  if (word.empty())
    return 0;
  const auto& table = SingleCharCodes();
  auto it = table.find(std::wstring(1, word[0]));
  if (it == table.end() || it->second.empty())
    return 0;
  wchar_t c = static_cast<wchar_t>(towlower(it->second[0]));
  return (c >= L'a' && c <= L'z') ? c : 0;
}

// 右侧「字根键盘」面板宽度 —— LayoutDictDialog 与 WM_PAINT 必须用同一个值。
// 2026-11-21 血泪：布局里留的是 516，绘制却按 rc.right-660 算，键帽又放大到
// 54px（10 键一行 = 594px），三者对不上 → 键盘左边被结果框盖住、最左两列
// （W/E、A/S、Z）整列被裁，用户看到的就是「显示不全」。
constexpr int kRadicalPanelW = 640;

// 2026-12-05（用户提供「五笔98版码元全图」要求）：98 版字根口诀表（25 键）。
// 口径 = 王码五笔 98 版标准助记词（与 86 版不同，例如 11G 98=王旁青头五夫一，
// 86=王旁青头戋五一）。只记口诀文本，字根 PUA 字形由 RadicalMap 从词库取，
// 不依赖词库加载，口诀恒显示。区位号按 1/2/3/4/5 区 + 位号。
struct Wubi98Mnemonic {
  wchar_t key;
  const wchar_t* area;  // 区位号，如 L"11"
  const wchar_t* text;  // 口诀，如 L"王旁青头五夫一"
};
static const Wubi98Mnemonic& Wubi98MnemonicOf(wchar_t key) {
  static const Wubi98Mnemonic kTable[] = {
      {L'g', L"11", L"王旁青头五夫一"}, {L'f', L"12", L"土干十寸未甘雨"},
      {L'd', L"13", L"大犬戊其古石厂"}, {L's', L"14", L"木丁西甫一四里"},
      {L'a', L"15", L"工戈草头右框七"}, {L'h', L"21", L"目上卜止虎头具"},
      {L'j', L"22", L"日早两竖与虫依"}, {L'k', L"23", L"口中两川三个竖"},
      {L'l', L"24", L"田甲方框四车里"}, {L'm', L"25", L"山由贝骨下框集"},
      {L't', L"31", L"禾竹反文双人立"}, {L'r', L"32", L"白斤气丘叉手提"},
      {L'e', L"33", L"月用力豸毛衣臼"}, {L'w', L"34", L"人八登头单人几"},
      {L'q', L"35", L"金夕鸟儿犭边鱼"}, {L'y', L"41", L"言文方点谁人去"},
      {L'u', L"42", L"立辛六羊病门里"}, {L'i', L"43", L"水族三点鳖头小"},
      {L'o', L"44", L"火业广鹿四点米"}, {L'p', L"45", L"之字宝盖补礻衤"},
      {L'n', L"51", L"已类左框心尸羽"}, {L'b', L"52", L"子耳了也乃框皮"},
      {L'v', L"53", L"女刀九艮山西倒"}, {L'c', L"54", L"又巴牛厶马失蹄"},
      {L'x', L"55", L"幺母贯头弓和匕"},
  };
  static const Wubi98Mnemonic kFallback = {L'?', L"--", L""};
  key = static_cast<wchar_t>(towlower(key));
  for (const auto& m : kTable)
    if (m.key == key)
      return m;
  return kFallback;
}

// 画迷你键盘：25 键轮廓，高亮词中用到的所有键（角标标出编码位序），
// 下方逐键显示 98 版口诀 + 该键 PUA 字根字形，最后逐字显示拆分。
static void PaintRadicalKeyboard(HDC dc, const RECT& rc, HFONT font,
                                 const std::wstring& word, int scroll = 0,
                                 int* out_max_scroll = nullptr) {
  if (rc.right - rc.left < 60 || rc.bottom - rc.top < 60)
    return;

  // 2026-12-05（用户「要把词语用到的所有字根都点亮」）：原实现只取每个字的
  // 首码键（SingleCharCodes 的 [0]），查「中国」只亮 K、L 两个首键，词里实际
  // 用到的 H/G/Y/I 等字根键都没亮。现在改为：逐字取 WubiSplitTable 的**完整
  // 编码**（每个字根对应一位），把词中所有字根用到的键全部点亮，与下方逐字
  // 字根显示共用同一数据源，保证「键盘亮的键」与「字根标注的键」一一对应。
  // 例：中国 → K H L G Y I 六个键同时亮。（键帽数量无上限，26 键都能亮。）
  std::vector<wchar_t> keys;
  // 2026-12-05（用户「每个键上用角标数字标顺序，重复的键可以标两个」）：
  // key_order[k] = 该键在**整词编码串**里出现的位序（1 起），同一键重复取全部。
  // 例：中国 = k h k l g y i → K:[1,3] H:[2] L:[4] G:[5] Y:[6] I:[7]。
  std::map<wchar_t, std::vector<int>> key_order;
  {
    const auto& table = WubiSplitTable();
    int seq = 0;
    for (wchar_t ch : word) {
      auto itc = table.find(std::wstring(1, ch));
      if (itc == table.end() || itc->second.code.empty())
        continue;
      for (wchar_t raw : itc->second.code) {
        wchar_t kc = static_cast<wchar_t>(towlower(raw));
        if (kc < L'a' || kc > L'z')
          continue;
        key_order[kc].push_back(++seq);
        if (std::find(keys.begin(), keys.end(), kc) == keys.end())
          keys.push_back(kc);
      }
    }
  }
  const wchar_t hi = keys.empty() ? 0 : keys[0];
  // 2026-11-20（用户要求）：按**真实键盘顺序**排 —— QWERTY 三行 10/9/7 键，
  // 逐行左缩进（第二行半键、第三行一键），而不是原来按字母切成的 5×5 方块。
  struct KRow {
    const wchar_t* keys;
    int indent;  // 0 = 顶格，1 = 左偏半键
  };
  static const KRow kRows[] = {
      {L"qwertyuiop", 0},
      {L"asdfghjkl", 1},
      {L"zxcvbnm", 2},
  };
  // 2026-11-21（用户要「字根+键盘图再大点，接近内容反查」）：
  // 按键方框 30x30 -> 42x42，间距 4 -> 5。字号配置 dict_query.json 也从
  // 13 提到 20，键帽字母/字根文字跟着窗口字体一起变大。
  // 2026-11-21（用户「这片字体太小了」→ 又「显示不全」）：
  // 键帽不再写死，按**可用宽度**反算：10 键一行 + 9 个间隙必须塞得下。
  // 上限 54（用户要的大字），下限 26（再小就没法看），中间自适应。
  const int kGap = 6;
  const int avail = (rc.right - rc.left) - 24;  // 左右各留 12
  int kW = (avail - 9 * kGap) / 10;
  if (kW > 54) kW = 54;
  if (kW < 26) kW = 26;
  const int kH = kW;
  int x0 = rc.left + 12;
  int y0 = rc.top + 36;

  SetBkMode(dc, TRANSPARENT);
  HFONT old = font ? (HFONT)SelectObject(dc, font) : nullptr;
  SetTextColor(dc, RGB(0x5F, 0x5E, 0x5A));
  RECT t = rc;
  t.bottom = y0 - 2;
  DrawTextW(dc, L"这个字根在哪个键", -1, &t, DT_LEFT | DT_SINGLELINE);

  const int kStep = kW + kGap;
  for (int r = 0; r < 3; ++r) {
    const int base = x0 + kRows[r].indent * kStep / 2;
    for (int c = 0; kRows[r].keys[c]; ++c) {
      wchar_t k = kRows[r].keys[c];
      RECT kr;
      kr.left = base + c * kStep;
      kr.top = y0 + r * (kH + kGap);
      kr.right = kr.left + kW;
      kr.bottom = kr.top + kH;
      const bool on = (std::find(keys.begin(), keys.end(), k) != keys.end());
      HBRUSH b = CreateSolidBrush(on ? RGB(0xFA, 0xC7, 0x75)
                                    : RGB(0xFF, 0xFF, 0xFF));
      HPEN pen = CreatePen(PS_SOLID, on ? 3 : 1,
                           on ? RGB(0x85, 0x4F, 0x0B) : RGB(0xD3, 0xD1, 0xC7));
      HBRUSH ob = (HBRUSH)SelectObject(dc, b);
      HPEN op = (HPEN)SelectObject(dc, pen);
      RoundRect(dc, kr.left, kr.top, kr.right, kr.bottom, 8, 8);
      SelectObject(dc, ob);
      SelectObject(dc, op);
      DeleteObject(b);
      DeleteObject(pen);
      wchar_t up[2] = {static_cast<wchar_t>(towupper(k)), 0};
      SetTextColor(dc, on ? RGB(0x41, 0x24, 0x02) : RGB(0xB4, 0xB2, 0xA9));
      DrawTextW(dc, up, 1, &kr, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

      // 2026-12-05（用户要求）：键帽右上角小字角标标出该键在词编码里的位序；
      // 同一键被多个字根命中则并列标多个（如 K 命中第 1、3 位 → "1·3"）。
      auto oit = key_order.find(k);
      if (on && oit != key_order.end() && !oit->second.empty()) {
        // 2026-12-05 实机反馈：9pt 角标太小、"1·5" 挤成一团 → 加大到 12pt、
        // 深红、键帽右上角留足宽度（右 62%），顶端对齐。
        static HFONT s_badge_font = MakeFont(12);
        HFONT prev_font = s_badge_font
                              ? static_cast<HFONT>(SelectObject(dc, s_badge_font))
                              : nullptr;
        std::wstring badge;
        for (size_t bi = 0; bi < oit->second.size(); ++bi) {
          if (bi)
            badge += L"·";
          badge += std::to_wstring(oit->second[bi]);
        }
        RECT br = kr;
        br.left = kr.right - kW * 62 / 100;
        br.top = kr.top;
        br.bottom = kr.top + kW * 40 / 100;
        SetTextColor(dc, RGB(0xB0, 0x1A, 0x14));  // 深红角标，与键帽字母区分
        DrawTextW(dc, badge.c_str(), -1, &br,
                  DT_RIGHT | DT_TOP | DT_SINGLELINE | DT_NOCLIP);
        if (prev_font)
          SelectObject(dc, prev_font);
      }
    }
  }

  if (keys.empty()) {
    if (out_max_scroll)
      *out_max_scroll = 0;
    if (old)
      SelectObject(dc, old);
    return;
  }

  // 2026-12-05（用户要求）：词语反查时，右侧要把词里**每个字**拆出的字根
  // 逐个显示，并标出每个字根所在的键（大写字母）。键盘上方已把所有用到的
  // 键点亮，这里再做「逐字 → 字根 → 对应键」的文字对应，两者都要。
  // 数据源 wb_spelling.dict.yaml 的 WubiSplitTable：字根与全码字母一一对应，
  // 第 k 个字根对应编码第 k 位（大写即键帽字母）。
  const auto& splits = WubiSplitTable();
  static HFONT s_radical_font = nullptr;
  if (!s_radical_font)
    s_radical_font = MakeDictResultFont(18);
  // 2026-12-07 修复：内容区与键盘区分离裁剪 + 动态滚动上限。
  // 旧实现的内容用 DT_NOCLIP 且裁剪区含整个面板，滚动上移时会盖住键盘；
  // 加上 lines>=6 / shown>=8 硬截断，滚到底也看不到被截掉的行（用户截图
  // 「字根挤成一团」的直接原因）。现在把内容单独裁到键盘下方视口，
  // 完整绘制所有行，靠 scroll 偏移 + 裁剪实现真正的滚动。
  const int contentTop0 = y0 + 3 * (kH + kGap) + 8;  // 未滚动时内容起点
  const int clipTop = y0 + 3 * (kH + kGap);          // 键盘底部：内容裁剪上沿
  const int clipBottom = rc.bottom - 4;
  const int savedClip = SaveDC(dc);
  IntersectClipRect(dc, rc.left + 4, clipTop, rc.right - 4, clipBottom);
  int ly = contentTop0 - scroll;

  // 2026-12-05（用户提供「五笔98版码元全图」，要求口诀显示得更详细）：
  // 按点亮键在词中首次出现的顺序，每个键分**两行**显示（用户反馈同行排版错位）：
  //   第一行：区位号 字母 98版口诀（窗口正文字体）
  //   第二行：该键 PUA 字根字形（98WB-2 字体），缩进对齐
  // 两种字体字号不同，分行后各自顶端对齐（DT_TOP），不再有基线错位。
  // 口诀表内置，词库未就位时口诀仍显示。
  {
    const auto& rmap = RadicalMap();
    std::wstring title = L"字根口诀（五笔98）：";
    HFONT body_font = font;
    HFONT tprev = body_font ? static_cast<HFONT>(SelectObject(dc, body_font)) : nullptr;
    SetTextColor(dc, RGB(0x63, 0x38, 0x06));
    RECT hr = rc;
    hr.left = x0; hr.top = ly; hr.bottom = ly + 28;
    DrawTextW(dc, title.c_str(), -1, &hr,
              DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOCLIP);
    if (tprev)
      SelectObject(dc, tprev);
    ly += 28;
    int lines = 0;
    // 2026-12-07：不再按 rc.bottom / 6 键提前 break —— 完整画完所有用到的键，
    // 由视口裁剪负责「露出哪一段」，滚动才能看到后面的键。
    for (wchar_t k : keys) {
      const Wubi98Mnemonic& m = Wubi98MnemonicOf(k);
      wchar_t up = static_cast<wchar_t>(towupper(k));
      std::wstring line = std::wstring(m.area) + L" " + up + L"  " + m.text;
      // 第一行：口诀，正文字体，顶端对齐。
      HFONT prev = body_font ? static_cast<HFONT>(SelectObject(dc, body_font)) : nullptr;
      SetTextColor(dc, RGB(0x41, 0x24, 0x02));
      RECT lr = rc;
      lr.left = x0; lr.top = ly; lr.bottom = ly + 34;
      DrawTextW(dc, line.c_str(), -1, &lr,
                DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOCLIP);
      if (prev)
        SelectObject(dc, prev);
      // 2026-12-05 实机反馈「上下两行有点挤」→ 行距 26 拉大到 34。
      ly += 34;

      // 第二行：该键字根 PUA 字形（98WB-2 字体），缩进 16px，顶端对齐。
      auto rit = rmap.find(k);
      if (rit != rmap.end() && !rit->second.empty()) {
        HFONT gprev = s_radical_font
                          ? static_cast<HFONT>(SelectObject(dc, s_radical_font))
                          : nullptr;
        SetTextColor(dc, RGB(0x85, 0x4F, 0x0B));
        int gx = x0 + 16;
        int drawn = 0;
        for (const auto& g : rit->second) {
          if (gx > rc.right - 40 || drawn >= 16)
            break;
          wchar_t buf[8] = {0};
          wcsncpy(buf, g.c_str(), 7);
          RECT gr = rc;
          gr.left = gx; gr.top = ly; gr.bottom = ly + 42;
          DrawTextW(dc, buf, -1, &gr,
                    DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOCLIP);
          SIZE gsz = {0, 0};
          GetTextExtentPoint32W(dc, buf, (int)wcslen(buf), &gsz);
          gx += gsz.cx + 5;
          ++drawn;
        }
        if (gprev)
          SelectObject(dc, gprev);
        // 字形实际高度 > 18pt 字号，28 会压到下一行口诀 → 42px。
        ly += 42;
      }
      ++lines;
    }
    ly += 8;
  }

  int shown = 0;
  // 2026-12-07：同上，完整画完逐字拆分，视口裁剪 + 滚动决定可见区间。
  for (wchar_t ch : word) {
    auto it = splits.find(std::wstring(1, ch));
    if (it == splits.end() || it->second.radicals.empty())
      continue;
    const WubiSplit& s = it->second;

    // 标题行：字 + 编码，深色正文字体。
    std::wstring head = std::wstring(1, ch) + L"  " + s.code;
    SetTextColor(dc, RGB(0x63, 0x38, 0x06));
    RECT rl = rc;
    rl.left = x0;
    rl.top = ly;
    rl.bottom = ly + 26;
    DrawTextW(dc, head.c_str(), -1, &rl, DT_LEFT | DT_SINGLELINE);
    ly += 26;

    // 字根行：每个 PUA 字根后用括号标出它对应的键（编码字母大写）。
    // 例：中 = 口(K) 囗?… 逐根对应键，键盘上这些键已点亮。
    std::wstring roots;
    for (size_t k = 0; k < s.radicals.size(); ++k) {
      if (k)
        roots += L" ";
      roots += s.radicals[k];
      wchar_t key = k < s.code.size() ? s.code[k] : 0;
      if (key >= L'a' && key <= L'z')
        key = static_cast<wchar_t>(towupper(key));
      roots += L"(";
      roots += (key ? std::wstring(1, key) : std::wstring(L"?"));
      roots += L")";
    }
    RECT rb = rc;
    rb.left = x0;
    rb.top = ly;
    rb.right = rc.right - 6;
    rb.bottom = (std::min)(static_cast<int>(ly + 46),
                           static_cast<int>(rc.bottom));
    SetTextColor(dc, RGB(0x41, 0x24, 0x02));
    // 字根是 PUA 字形，必须切到 98WB-2 字体，否则显示成方块；
    // 但括号里的键字母在该字体里没有字形，会丢失——所以分两段画：
    // 字根（字根字体）+ 键标注（正文字体），逐个交替绘制。
    HFONT body_font = font;
    for (size_t k = 0; k < s.radicals.size(); ++k) {
      // 字根段（98WB-2）
      HFONT prev = s_radical_font
                       ? static_cast<HFONT>(SelectObject(dc, s_radical_font))
                       : nullptr;
      wchar_t mark[8] = {0};
      swprintf(mark, 8, L"%s", s.radicals[k].c_str());
      DrawTextW(dc, mark, -1, &rb, DT_LEFT | DT_SINGLELINE);
      SIZE sz = {0, 0};
      GetTextExtentPoint32W(dc, mark, (int)wcslen(mark), &sz);
      rb.left += sz.cx;
      if (prev)
        SelectObject(dc, prev);
      // 键标注段（正文字体）
      wchar_t key = k < s.code.size() ? s.code[k] : 0;
      if (key >= L'a' && key <= L'z')
        key = static_cast<wchar_t>(towupper(key));
      std::wstring tag = L"(" + (key ? std::wstring(1, key) : std::wstring(L"?")) + L") ";
      prev = body_font ? static_cast<HFONT>(SelectObject(dc, body_font)) : nullptr;
      DrawTextW(dc, tag.c_str(), -1, &rb, DT_LEFT | DT_SINGLELINE);
      GetTextExtentPoint32W(dc, tag.c_str(), (int)tag.size(), &sz);
      rb.left += sz.cx;
      if (prev)
        SelectObject(dc, prev);
    }
    ly += 50;
    ++shown;
  }

  // 2026-12-06 用户要求：词语反查时，逐字字根下面再显示整词五笔编码
  // （参考 z 键反查）。调 rime.dll 的 Rust 导出按词组规则拼码。
  if (word.size() > 1) {
    std::wstring code = PhraseCodeFromRust(word);
    if (!code.empty()) {
      std::wstring py = PhrasePinyinFromRust(word);
      std::wstring code_line = L"整词编码  " + word + L" = " + code;
      SetTextColor(dc, RGB(0x8B, 0x45, 0x13));
      // 2026-12-07 18:1x 用户定案：整词编码字号「比其它字体大两号」即可，
      // 加粗 + 深棕色更醒目；不用 1.3 倍（太大导致右侧拼音超出面板看不见）。
      // 两号 ≈ +2pt ≈ +3px @96dpi（lfHeight 为负，减 3 即变大）。
      HFONT big_font = font;
      LOGFONTW lf{};
      if (font && GetObjectW(font, sizeof(lf), &lf) == sizeof(lf)) {
        lf.lfHeight -= 3;
        lf.lfWeight = FW_BOLD;
        big_font = CreateFontIndirectW(&lf);
      }
      HFONT prev = big_font ? static_cast<HFONT>(SelectObject(dc, big_font)) : nullptr;

      // 1.0.0：先量宽度。一行能放下就和拼音同排；放不下则拼音另起一行，
      // 保证右侧带调拼音一定可见（之前同排超宽被面板右缘裁掉）。
      const int raw_avail_w = static_cast<int>(rc.right - 6 - x0);
      const int avail_w = raw_avail_w > 1 ? raw_avail_w : 1;
      SIZE ts = {0, 0};
      GetTextExtentPoint32W(dc, code_line.c_str(), (int)code_line.size(), &ts);
      int code_w = ts.cx;
      int py_w = 0;
      if (!py.empty()) {
        GetTextExtentPoint32W(dc, py.c_str(), (int)py.size(), &ts);
        py_w = ts.cx;
      }
      const bool same_line = !py.empty() && code_w + 12 + py_w <= avail_w;
      if (same_line)
        code_line += L"  " + py;

      RECT lr = rc;
      lr.left = x0;
      lr.right = rc.right - 6;
      lr.top = ly;
      lr.bottom = ly + 30;  // 行高 26→30（大两号）
      DrawTextW(dc, code_line.c_str(), -1, &lr,
                DT_LEFT | DT_TOP | DT_SINGLELINE);
      ly += 30;  // 必须按实际行高推进，否则滚动上限算短、末行被裁。

      if (!py.empty() && !same_line) {
        std::wstring py_line = L"拼音  " + py;
        RECT pr = rc;
        pr.left = x0;
        pr.right = rc.right - 6;
        pr.top = ly;
        pr.bottom = ly + 28;
        DrawTextW(dc, py_line.c_str(), -1, &pr,
                  DT_LEFT | DT_TOP | DT_SINGLELINE);
        ly += 28;
      }

      if (prev)
        SelectObject(dc, prev);
      if (big_font && big_font != font)
        DeleteObject(big_font);
    }
  }

  // 2026-12-07：内容绘制完毕，ly 即内容底部（含 -scroll 偏移）。
  // 内容总高 = (ly + scroll) - contentTop0；可滚距离 = 总高 - 视口高。
  // 视口高取面板可用高度减去键盘占用高度。
  if (out_max_scroll) {
    const int content_h = (ly + scroll) - contentTop0;
    const int viewport_h = clipBottom - clipTop;
    int mx = content_h - viewport_h;
    if (mx < 0) mx = 0;
    *out_max_scroll = mx;
  }
  RestoreDC(dc, savedClip);
  if (old)
    SelectObject(dc, old);
}


// 词条变了就自动填编码（用户手改过编码就不覆盖）
void AutoFillCode(HWND hwnd) {
  DialogContext* c = reinterpret_cast<DialogContext*>(
      GetWindowLongPtrW(hwnd, GWLP_USERDATA));
  if (!c || !c->edit_word || !c->edit_code)
    return;
  if (c->code_manual)
    return;
  wchar_t buf[128] = {0};
  GetWindowTextW(c->edit_word, buf, 127);
  const std::wstring code = MakeWubiCode(std::wstring(buf));
  c->setting_code = true;
  SetWindowTextW(c->edit_code, code.c_str());
  c->setting_code = false;
}

// 按当前客户区摆放查词典窗口里的控件（窗口可拖动改变大小时反复调用）。
// ---------------------------------------------------------------------------
// 词典面板的「删除」与「移除」实现（2026-11-12 用户要求）
//
// 两种删除的语义不同，必须分开：
//   · 删除词条  —— 真的从词典库里删掉（SQLite DELETE），不可撤销，所以先确认；
//   · 移除词典  —— 只是从面板清单里隐藏，库文件不动，随时可以「恢复全部」。
// ---------------------------------------------------------------------------

// 从一本 SQLite 词典里删掉 key == word 的行；返回删除条数，-1 表示打不开。
int DeleteWordFromOneDb(const std::string& u8_path, const std::string& word) {
  sqlite3* db = nullptr;
  if (sqlite3_open_v2(u8_path.c_str(), &db,
                      SQLITE_OPEN_READWRITE | SQLITE_OPEN_NOMUTEX,
                      nullptr) != SQLITE_OK) {
    if (db)
      sqlite3_close(db);
    return -1;
  }
  int removed = 0;
  std::vector<std::string> tables;
  sqlite3_stmt* st = nullptr;
  if (sqlite3_prepare_v2(db, "SELECT name FROM sqlite_master WHERE type='table'",
                         -1, &st, nullptr) == SQLITE_OK) {
    while (sqlite3_step(st) == SQLITE_ROW) {
      const unsigned char* t = sqlite3_column_text(st, 0);
      if (!t)
        continue;
      std::string name(reinterpret_cast<const char*>(t));
      if (name.rfind("sqlite_", 0) == 0)
        continue;
      tables.push_back(name);
    }
    sqlite3_finalize(st);
  }
  // 词条列候选：Freewb 用 code，其它库常见 word/name/ci/key
  const char* kKeyCols[] = {"code", "word", "name", "ci", "key"};
  for (const std::string& table : tables) {
    std::vector<std::string> cols;
    sqlite3_stmt* ci = nullptr;
    const std::string pragma = "PRAGMA table_info(\"" + table + "\");";
    if (sqlite3_prepare_v2(db, pragma.c_str(), -1, &ci, nullptr) == SQLITE_OK) {
      while (sqlite3_step(ci) == SQLITE_ROW) {
        const unsigned char* cn = sqlite3_column_text(ci, 1);
        if (!cn)
          continue;
        std::string c(reinterpret_cast<const char*>(cn));
        for (char& ch : c)
          ch = static_cast<char>(::tolower(static_cast<unsigned char>(ch)));
        cols.push_back(c);
      }
      sqlite3_finalize(ci);
    }
    std::string col;
    for (const char* want : kKeyCols) {
      for (const std::string& c : cols)
        if (c == want) {
          col = c;
          break;
        }
      if (!col.empty())
        break;
    }
    if (col.empty())
      continue;
    const std::string sql =
        "DELETE FROM \"" + table + "\" WHERE \"" + col + "\" = ?;";
    sqlite3_stmt* del = nullptr;
    if (sqlite3_prepare_v2(db, sql.c_str(), -1, &del, nullptr) != SQLITE_OK)
      continue;
    sqlite3_bind_text(del, 1, word.c_str(), -1, SQLITE_TRANSIENT);
    if (sqlite3_step(del) == SQLITE_DONE)
      removed += sqlite3_changes(db);
    sqlite3_finalize(del);
  }
  sqlite3_close(db);
  return removed;
}

// 面板里「移除词典」：把勾选的库名字记进 hidden，不删文件。
void HideCheckedDicts(DialogContext* ctx) {
  if (!ctx || !ctx->dict_list)
    return;
  DictUiCfg cfg = LoadDictUiCfg();
  std::vector<std::wstring> keep;
  int hidden_now = 0;
  const int n = ListView_GetItemCount(ctx->dict_list);
  for (int i = 0; i < n && i < static_cast<int>(ctx->req.dbs.size()); ++i) {
    if (ListView_GetCheckState(ctx->dict_list, i)) {
      cfg.hidden.push_back(wtou8(ctx->req.dbs[i]));
      ++hidden_now;
    } else {
      keep.push_back(ctx->req.dbs[i]);
    }
  }
  if (hidden_now == 0) {
    MessageBoxW(ctx->hwnd, L"先勾选要移除的词典。", L"词典反查",
                MB_OK | MB_ICONINFORMATION);
    return;
  }
  SaveDictUiCfg(cfg);
  ctx->req.dbs = keep;
  // 重建列表
  ListView_DeleteAllItems(ctx->dict_list);
  for (size_t i = 0; i < keep.size(); ++i) {
    std::wstring name = keep[i];
    const size_t slash = name.find_last_of(L"\\/");
    if (slash != std::wstring::npos)
      name = name.substr(slash + 1);
    LVITEMW it{};
    it.mask = LVIF_TEXT;
    it.iItem = static_cast<int>(i);
    it.pszText = const_cast<wchar_t*>(name.c_str());
    SendMessageW(ctx->dict_list, LVM_INSERTITEMW, 0,
                 reinterpret_cast<LPARAM>(&it));
    ListView_SetCheckState(ctx->dict_list, static_cast<int>(i), TRUE);
  }
  RunDictQueryInDialog(ctx);
}

// 面板里「删除词条」：从所有勾选的库里真删，删前确认。
void DeleteWordFromCheckedDicts(DialogContext* ctx) {
  if (!ctx || !ctx->dict_list)
    return;
  const std::string word = wtou8(ctx->req.word);
  if (word.empty())
    return;
  std::vector<std::string> targets;
  const int n = ListView_GetItemCount(ctx->dict_list);
  for (int i = 0; i < n && i < static_cast<int>(ctx->req.dbs.size()); ++i)
    if (ListView_GetCheckState(ctx->dict_list, i))
      targets.push_back(wtou8(ctx->req.dbs[i]));
  if (targets.empty()) {
    MessageBoxW(ctx->hwnd, L"先勾选要删词条的词典。", L"词典反查",
                MB_OK | MB_ICONINFORMATION);
    return;
  }
  std::wstring ask = L"要从 " + std::to_wstring(targets.size()) +
                     L" 本词典中删除「" + ctx->req.word +
                     L"」？\n\n这是直接改词典库文件，删掉后无法恢复。";
  if (MessageBoxW(ctx->hwnd, ask.c_str(), L"确认删除",
                  MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) != IDYES)
    return;

  int total = 0;
  int failed = 0;
  for (const std::string& db : targets) {
    const int r = DeleteWordFromOneDb(db, word);
    if (r < 0)
      ++failed;
    else
      total += r;
  }
  std::wstring msg = L"已删除 " + std::to_wstring(total) + L" 条。";
  if (failed > 0)
    msg += L"\n有 " + std::to_wstring(failed) + L" 本库打不开（可能被占用）。";
  MessageBoxW(ctx->hwnd, msg.c_str(), L"词典反查", MB_OK | MB_ICONINFORMATION);
  RunDictQueryInDialog(ctx);
}

// 2026-11-17：按按钮实际字体测量文字宽度。
// 用户把字号调到 13pt/更大时，写死的按钮宽度会让文字溢出按钮、看起来"挤成一排"。
// 用真实字体量一次，宽度 = 文字宽 + 左右留白，字号怎么变都不会挤。
static int MeasureTextW(HFONT font, const wchar_t* s) {
  if (!s)
    return 0;
  HDC dc = ::GetDC(nullptr);
  if (!dc)
    return 0;
  HGDIOBJ old = font ? ::SelectObject(dc, font) : nullptr;
  SIZE sz{0, 0};
  ::GetTextExtentPoint32W(dc, s, static_cast<int>(wcslen(s)), &sz);
  if (old)
    ::SelectObject(dc, old);
  ::ReleaseDC(nullptr, dc);
  return sz.cx;
}

void LayoutDictDialog(DialogContext* ctx, int W, int H) {
  if (!ctx || !ctx->dict_list || W <= 0 || H <= 0)
    return;
  const int margin = 14;
  const int btn_h = 36;   // 底部按钮行真实高度
  const int sort_h = 30;  // 排序行（上移/置顶/下移/恢复默认）
  const int row = 26;
  int y = margin;

  MoveWindow(ctx->dict_lab_word, margin, y + 3, 48, 22, TRUE);
  MoveWindow(ctx->dict_word, margin + 48, y, 180, row, TRUE);
  int x = margin + 48 + 180 + 14;
  MoveWindow(ctx->dict_lab_font, x, y + 3, 48, 22, TRUE);
  MoveWindow(ctx->dict_font, x + 48, y, 54, row, TRUE);
  MoveWindow(ctx->dict_btn_search, x + 116, y - 2, 84, btn_h, TRUE);

  y += 40;

  // 2026-11-17 修「下面那一层（上移/下移）太挤」：
  // 旧实现三个毛病叠在一起——① 计算用 btn_h=30、实际按钮却是 36，
  // 底部行算高 → 排序行被压到只剩 4px 间距；② 排序行与底部按钮行几乎贴死；
  // ③ 结果框底边紧贴排序行。现在统一常量，自上而下按真实高度排版：
  //   底部按钮行 by → 排序行 oy = by - gap - sort_h → 结果框底 = oy - 16。
  const int gap = 14;  // 排序行与底部按钮行之间的空隙
  const int by = H - margin - btn_h;
  const int oy = by - gap - sort_h;
  const int bottom = oy - 18;  // 结果框底边距排序行的空隙
  int body_h = bottom - y;
  if (body_h < 80)
    body_h = 80;  // 窗口被拖得很矮时保底，避免控件重叠

  // 左侧词典栏宽度可拖动（ctx->list_w），给个下限免得拖没了
  // 2026-12-07：三栏（词典/结果/字根）都可拖动调整。
  // 给中间结果区保底 360px，左右两栏从可用宽度里分。
  const int kMinList = 150;
  const int kMinResult = 360;
  const int kMinRadical = 300;
  int avail = W - 2 * margin - 16 - kMinResult;  // 左右栏可用总和
  if (avail < kMinList + kMinRadical)
    avail = kMinList + kMinRadical;
  int list_w = ctx->list_w;
  int radical_w = ctx->radical_w;
  if (list_w < kMinList)
    list_w = kMinList;
  if (radical_w < kMinRadical)
    radical_w = kMinRadical;
  if (list_w + radical_w > avail) {
    // 按比例压缩，保证中间结果区不被挤没。
    int sum = list_w + radical_w;
    list_w = kMinList + (list_w - kMinList) * (avail - kMinList - kMinRadical) /
                            (sum > 0 ? sum : 1);
    radical_w = avail - list_w;
    if (radical_w < kMinRadical) {
      radical_w = kMinRadical;
      list_w = avail - radical_w;
    }
  }
  ctx->list_w = list_w;
  ctx->radical_w = radical_w;

  if (ctx->hide_side) {
    // 2026-11-21（用户要求）：侧栏整体隐藏，结果区占满整宽。
    ShowWindow(ctx->dict_list, SW_HIDE);
    MoveWindow(ctx->dict_result, margin, y, W - 2 * margin, body_h, TRUE);
  } else {
    ShowWindow(ctx->dict_list, SW_SHOW);
    MoveWindow(ctx->dict_list, margin, y, list_w, body_h, TRUE);
    MoveWindow(ctx->dict_result, margin + list_w + 8, y,
               W - 2 * margin - list_w - 8 - radical_w, body_h, TRUE);
  }
  if (ctx->dict_btn_side)
    SetWindowTextW(ctx->dict_btn_side,
                   ctx->hide_side ? L"显示侧栏" : L"隐藏侧栏");
  ListView_SetColumnWidth(ctx->dict_list, 0, list_w - 26);

  // 底部按钮行：宽度按文字实测（不再写死，字号变大也不会溢出）
  const int bpad = 34;  // 左右留白合计
  int bx = margin;
  {
    int w1 = MeasureTextW(ctx->font, L"全选") + bpad;
    if (w1 < 78) w1 = 78;
    MoveWindow(ctx->dict_btn_all, bx, by, w1, btn_h, TRUE);
    bx += w1 + 10;

    int w2 = MeasureTextW(ctx->font, L"全不选") + bpad;
    if (w2 < 92) w2 = 92;
    MoveWindow(ctx->dict_btn_none, bx, by, w2, btn_h, TRUE);
    bx += w2 + 10;

    int w3 = MeasureTextW(ctx->font, L"删除词条") + bpad;
    if (w3 < 104) w3 = 104;
    MoveWindow(ctx->dict_btn_del_word, bx, by, w3, btn_h, TRUE);
    bx += w3 + 10;

    int w4 = MeasureTextW(ctx->font, L"移除词典") + bpad;
    if (w4 < 104) w4 = 104;
    MoveWindow(ctx->dict_btn_del_db, bx, by, w4, btn_h, TRUE);
  }
  MoveWindow(ctx->dict_btn_close, W - margin - 110, by, 110, btn_h, TRUE);
  if (ctx->dict_btn_side)
    MoveWindow(ctx->dict_btn_side, W - margin - 110 - 12 - 110, by, 110, btn_h,
               TRUE);
  if (ctx->dict_btn_min) {
    const int min_x = W - margin - 110 - 12 - 110 - 12 - 90;
    MoveWindow(ctx->dict_btn_min, min_x, by, 90, btn_h, TRUE);
  }

  // 排序行：同样按文字实测宽度，彼此间隔 12px
  const int spad = 36;
  int sx = margin;
  {
    int w1 = MeasureTextW(ctx->font, L"上移一位") + spad;
    if (w1 < 96) w1 = 96;
    MoveWindow(ctx->dict_btn_up, sx, oy, w1, sort_h, TRUE);
    sx += w1 + 12;

    int w2 = MeasureTextW(ctx->font, L"移到最上面") + spad;
    if (w2 < 112) w2 = 112;
    MoveWindow(ctx->dict_btn_top, sx, oy, w2, sort_h, TRUE);
    sx += w2 + 12;

    int w3 = MeasureTextW(ctx->font, L"下移一位") + spad;
    if (w3 < 96) w3 = 96;
    MoveWindow(ctx->dict_btn_down, sx, oy, w3, sort_h, TRUE);
    sx += w3 + 12;

    int w4 = MeasureTextW(ctx->font, L"恢复全部词典") + spad;
    if (w4 < 132) w4 = 132;
    MoveWindow(ctx->dict_btn_restore, sx, oy, w4, sort_h, TRUE);
    sx += w4 + 12;

    int w5 = MeasureTextW(ctx->font, L"导入词典") + spad;
    if (w5 < 100) w5 = 100;
    MoveWindow(ctx->dict_btn_import, sx, oy, w5, sort_h, TRUE);
  }
}

void ApplyDictFont(DialogContext* ctx) {
  if (!ctx || !ctx->dict_font || !ctx->dict_result)
    return;
  wchar_t buf[16] = {0};
  GetWindowTextW(ctx->dict_font, buf, 15);
  int pt = _wtoi(buf);
  if (pt < 9)
    pt = 9;
  if (pt > 40)
    pt = 40;
  ctx->font_point = pt;
  HFONT f = MakeDictResultFont(pt);
  SendMessageW(ctx->dict_result, WM_SETFONT, reinterpret_cast<WPARAM>(f), TRUE);
  // 旧字体在窗口销毁时统一处理，这里不删（避免正在使用时被释放）。
}

LRESULT CALLBACK WindowProc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) {
  DialogContext* ctx = reinterpret_cast<DialogContext*>(
      GetWindowLongPtrW(hwnd, GWLP_USERDATA));
  switch (msg) {
    case WM_CREATE: {
      CREATESTRUCTW* cs = reinterpret_cast<CREATESTRUCTW*>(lp);
      DialogContext* c = reinterpret_cast<DialogContext*>(cs->lpCreateParams);
      SetWindowLongPtrW(hwnd, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(c));
      c->hwnd = hwnd;
      c->font = MakeFont(c->req.font_point);

      HINSTANCE inst = GetModuleHandleW(nullptr);
      RECT rc{};
      GetClientRect(hwnd, &rc);
      int W = rc.right - rc.left;
      int H = rc.bottom - rc.top;
      const int margin = 14;
      const int btn_w = 92;
      const int btn_h = 30;
      int bottom = H - margin - btn_h;

      // 提示文字 / 长文本
      //
      // Message 类型过去用 STATIC，高度写死 40 —— 词典结果一多就显示不全。
      // 改成只读多行 EDIT：能滚动、能选中复制，字号也跟随 req.font_point。
      if (c->req.kind == DialogKind::Message) {
        c->list = CreateWindowExW(
            WS_EX_CLIENTEDGE, L"EDIT", c->req.message.c_str(),
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | ES_MULTILINE | ES_READONLY |
                ES_AUTOVSCROLL,
            margin, margin, W - 2 * margin, bottom - margin - 6, hwnd, nullptr,
            inst, nullptr);
        SetFont(c->list, c->font);
      } else if (c->req.kind != DialogKind::DictQuery) {
        HWND hint = CreateWindowW(L"STATIC", c->req.message.c_str(),
                                  WS_CHILD | WS_VISIBLE, margin, margin,
                                  W - 2 * margin, 40, hwnd, nullptr, inst,
                                  nullptr);
        SetFont(hint, c->font);
      }

      if (c->req.kind == DialogKind::Pick) {
        int top = margin + 44;
        c->list = CreateWindowW(
            L"LISTBOX", nullptr,
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | WS_BORDER | LBS_NOTIFY |
                LBS_HASSTRINGS,
            margin, top, W - 2 * margin, bottom - margin - top, hwnd,
            reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdList)), inst,
            nullptr);
        SetFont(c->list, c->font);
        for (const std::wstring& item : c->req.items)
          SendMessageW(c->list, LB_ADDSTRING, 0,
                       reinterpret_cast<LPARAM>(item.c_str()));
        SendMessageW(c->list, LB_SETCURSEL, 0, 0);
      } else if (c->req.kind == DialogKind::DictQuery) {
        // 查词典对话框：左边勾词典，右边结果，顶部能改词条 / 字号。
        // 控件先建出来，位置交给 LayoutDictDialog 统一摆（窗口可拖动改变大小）。
        InitCommonControls();
        c->dict_lab_word = CreateWindowW(L"STATIC", L"词条：",
                                         WS_CHILD | WS_VISIBLE, 0, 0, 10, 10,
                                         hwnd, nullptr, inst, nullptr);
        c->dict_word = CreateWindowExW(
            WS_EX_CLIENTEDGE, L"EDIT", c->req.word.c_str(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL, 0, 0, 10, 10,
            hwnd, reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdDictWord)), inst,
            nullptr);
        c->dict_lab_font = CreateWindowW(L"STATIC", L"字号：",
                                         WS_CHILD | WS_VISIBLE, 0, 0, 10, 10,
                                         hwnd, nullptr, inst, nullptr);
        c->dict_font = CreateWindowExW(
            WS_EX_CLIENTEDGE, L"EDIT", std::to_wstring(c->font_point).c_str(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_NUMBER | ES_AUTOHSCROLL, 0,
            0, 10, 10, hwnd,
            reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdDictFont)), inst,
            nullptr);
        c->dict_btn_search = CreateWindowW(
            L"BUTTON", L"查询", WS_CHILD | WS_VISIBLE | WS_TABSTOP, 0, 0, 10, 10,
            hwnd, reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdDictSearch)),
            inst, nullptr);
        c->dict_btn_all = CreateWindowW(
            L"BUTTON", L"全选", WS_CHILD | WS_VISIBLE | WS_TABSTOP, 0, 0, 10, 10,
            hwnd, reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdDictAll)), inst,
            nullptr);
        c->dict_btn_none = CreateWindowW(
            L"BUTTON", L"全不选", WS_CHILD | WS_VISIBLE | WS_TABSTOP, 0, 0, 10,
            10, hwnd,
            reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdDictNone)), inst,
            nullptr);

        c->dict_list = CreateWindowExW(
            WS_EX_CLIENTEDGE, WC_LISTVIEW, nullptr,
            WS_CHILD | WS_VISIBLE | LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS,
            0, 0, 10, 10, hwnd,
            reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdDictList)), inst,
            nullptr);
        ListView_SetExtendedListViewStyle(
            c->dict_list,
            LVS_EX_CHECKBOXES | LVS_EX_FULLROWSELECT | LVS_EX_GRIDLINES);
        {
          LVCOLUMNW col{};
          col.mask = LVCF_TEXT | LVCF_WIDTH;
          col.pszText = const_cast<wchar_t*>(L"词典");
          col.cx = 180;
          SendMessageW(c->dict_list, LVM_INSERTCOLUMNW, 0,
                       reinterpret_cast<LPARAM>(&col));
          for (size_t i = 0; i < c->req.dbs.size(); ++i) {
            std::wstring name = c->req.dbs[i];
            const size_t slash = name.find_last_of(L"\\/");
            if (slash != std::wstring::npos)
              name = name.substr(slash + 1);
            LVITEMW it{};
            it.mask = LVIF_TEXT;
            it.iItem = static_cast<int>(i);
            it.pszText = const_cast<wchar_t*>(name.c_str());
            SendMessageW(c->dict_list, LVM_INSERTITEMW, 0,
                         reinterpret_cast<LPARAM>(&it));
            ListView_SetCheckState(c->dict_list, static_cast<int>(i), TRUE);
          }
        }

        // 2026-11-17：结果框改用 RichEdit50W（Msftedit.dll）。
        // 普通 EDIT 不支持按选区设置字体，无法做到「正文姑苏行书 + 字根 98WB」。
        static bool msftedit_loaded = false;
        if (!msftedit_loaded) {
          LoadLibraryW(L"Msftedit.dll");
          msftedit_loaded = true;
        }
        c->dict_result = CreateWindowExW(
            WS_EX_CLIENTEDGE, L"RICHEDIT50W", nullptr,
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | ES_MULTILINE | ES_READONLY |
                ES_AUTOVSCROLL,
            0, 0, 10, 10, hwnd,
            reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdDictResult)), inst,
            nullptr);
        if (!c->dict_result) {
          // 极少数环境 Msftedit 不可用 ⇒ 退回普通 EDIT，正文只能整框用 98WB。
          c->dict_result = CreateWindowExW(
              WS_EX_CLIENTEDGE, L"EDIT", nullptr,
              WS_CHILD | WS_VISIBLE | WS_VSCROLL | ES_MULTILINE | ES_READONLY |
                  ES_AUTOVSCROLL,
              0, 0, 10, 10, hwnd,
              reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdDictResult)),
              inst, nullptr);
        }

        // 字体统一
        for (HWND h : {c->dict_lab_word, c->dict_word, c->dict_lab_font,
                       c->dict_font, c->dict_btn_search, c->dict_btn_all,
                       c->dict_btn_none, c->dict_list, c->dict_result})
          SetFont(h, c->font);

        // 关闭按钮也在这儿建，方便一起摆位
        c->dict_btn_close = CreateWindowW(
            L"BUTTON", L"关闭",
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON, 0, 0, 10, 10,
            hwnd, reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdCancel)), inst,
            nullptr);
        SetFont(c->dict_btn_close, c->font);

        // 2026-11-21（用户「加一个隐藏按钮，可以直接显示反查内容」）
        c->dict_btn_side = CreateWindowW(
            L"BUTTON", L"隐藏侧栏",
            WS_CHILD | WS_VISIBLE | WS_TABSTOP, 0, 0, 10, 10, hwnd,
            reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdDictSide)), inst,
            nullptr);
        SetFont(c->dict_btn_side, c->font);

        // 最小化：只收起窗口，不关对话框状态；任务栏可随时点回来。
        c->dict_btn_min = CreateWindowW(
            L"BUTTON", L"最小化", WS_CHILD | WS_VISIBLE | WS_TABSTOP, 0, 0, 10,
            10, hwnd, reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdDictMinimize)),
            inst, nullptr);
        SetFont(c->dict_btn_min, c->font);

        c->dict_btn_del_word = CreateWindowW(
            L"BUTTON", L"删除词条", WS_CHILD | WS_VISIBLE | WS_TABSTOP, 0, 0,
            10, 10, hwnd,
            reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdDictDelWord)), inst,
            nullptr);
        c->dict_btn_del_db = CreateWindowW(
            L"BUTTON", L"移除词典", WS_CHILD | WS_VISIBLE | WS_TABSTOP, 0, 0,
            10, 10, hwnd,
            reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdDictDelDb)), inst,
            nullptr);
        SetFont(c->dict_btn_del_word, c->font);
        SetFont(c->dict_btn_del_db, c->font);

        // 2026-11-13：排序操作改成**按钮**。
        // 右键弹出菜单在"对话框不是前台窗口"时会被系统瞬间关掉（TrackPopupMenu 的
        // 已知限制，SetForegroundWindow 也压不住），实测三次都弹不出来；
        // 按钮点击走的是普通 WM_COMMAND，没有这个问题。
        c->dict_btn_up = CreateWindowW(
            L"BUTTON", L"上移一位", WS_CHILD | WS_VISIBLE | WS_TABSTOP, 0, 0, 10,
            10, hwnd, reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdDictUp)),
            inst, nullptr);
        c->dict_btn_top = CreateWindowW(
            L"BUTTON", L"移到最上面", WS_CHILD | WS_VISIBLE | WS_TABSTOP, 0, 0,
            10, 10, hwnd,
            reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdDictTop)), inst,
            nullptr);
        c->dict_btn_down = CreateWindowW(
            L"BUTTON", L"下移一位", WS_CHILD | WS_VISIBLE | WS_TABSTOP, 0, 0, 10,
            10, hwnd, reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdDictDown)),
            inst, nullptr);
        c->dict_btn_restore = CreateWindowW(
            L"BUTTON", L"恢复全部词典", WS_CHILD | WS_VISIBLE | WS_TABSTOP, 0,
            0, 10, 10, hwnd,
            reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdDictRestore)), inst,
            nullptr);
        // 导入词典：.db 原样装，.txt 转 SQLite；由 dict_tool.exe 完成，
        // 避免把 rusqlite 的 C++ 依赖引进服务端。
        c->dict_btn_import = CreateWindowW(
            L"BUTTON", L"导入词典", WS_CHILD | WS_VISIBLE | WS_TABSTOP, 0, 0,
            10, 10, hwnd,
            reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdDictImport)), inst,
            nullptr);
        for (HWND h : {c->dict_btn_up, c->dict_btn_top, c->dict_btn_down,
                       c->dict_btn_restore, c->dict_btn_import})
          SetFont(h, c->font);

        // 2026-11-12：恢复上次的分栏宽度与窗口位置（pinned 时用记住的位置）
        {
          DictUiCfg ui = LoadDictUiCfg();
          c->list_w = ui.split;
          c->radical_w = ui.radical_w;
          c->hide_side = ui.hide_side;
          if (ui.pinned && ui.x >= 0 && ui.y >= 0)
            SetWindowPos(hwnd, nullptr, ui.x, ui.y, 0, 0,
                         SWP_NOSIZE | SWP_NOZORDER);
        }
        LayoutDictDialog(c, W, H);
        RunDictQueryInDialog(c);
        SetFocus(c->dict_word);
        return 0;
      } else if (c->req.kind == DialogKind::AddWord) {
        const int label_w = 70;
        const int row_h = 34;
        int top = margin + 46;
        static const wchar_t* labels[3] = {L"词条：", L"编码：", L"权重："};
        std::wstring values[3] = {c->req.word, c->req.code, c->req.weight};
        int ids[3] = {kIdEditWord, kIdEditCode, kIdEditWeight};
        for (int i = 0; i < 3; ++i) {
          HWND lab =
              CreateWindowW(L"STATIC", labels[i], WS_CHILD | WS_VISIBLE, margin,
                            top + i * row_h + 4, label_w, 22, hwnd, nullptr,
                            inst, nullptr);
          SetFont(lab, c->font);
          HWND edit = CreateWindowExW(
              WS_EX_CLIENTEDGE, L"EDIT", values[i].c_str(),
              WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL,
              margin + label_w + 8, top + i * row_h,
              W - 2 * margin - label_w - 8, 26, hwnd,
              reinterpret_cast<HMENU>(static_cast<INT_PTR>(ids[i])), inst,
              nullptr);
          SetFont(edit, c->font);
          if (ids[i] == kIdEditWord)
            c->edit_word = edit;
          else if (ids[i] == kIdEditCode)
            c->edit_code = edit;
          else
            c->edit_weight = edit;
        }
        if (c->edit_word) {
          if (GetWindowTextLengthW(c->edit_code) == 0)
            AutoFillCode(hwnd);
          SetFocus(c->edit_word);
        }
      }

      HWND ok = CreateWindowW(
          L"BUTTON", L"确定",
          WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON,
          W - margin - 2 * btn_w - 8, bottom, btn_w, btn_h, hwnd,
          reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdOk)), inst, nullptr);
      HWND cancel = CreateWindowW(
          L"BUTTON", L"取消", WS_CHILD | WS_VISIBLE | WS_TABSTOP,
          W - margin - btn_w, bottom, btn_w, btn_h, hwnd,
          reinterpret_cast<HMENU>(static_cast<INT_PTR>(kIdCancel)), inst,
          nullptr);
      SetFont(ok, c->font);
      SetFont(cancel, c->font);
      SendMessageW(hwnd, DM_SETDEFID, kIdOk, 0);
      return 0;
    }
    case WM_COMMAND: {
      int id = LOWORD(wp);
      int code = HIWORD(wp);
      if (id == kIdOk) {
        if (ctx)
          Finish(ctx, true);
        return 0;
      }
      if (id == kIdCancel) {
        if (ctx)
          Finish(ctx, false);
        return 0;
      }
      if (id == kIdList && code == LBN_DBLCLK) {
        if (ctx)
          Finish(ctx, true);
        return 0;
      }
      if (ctx && ctx->req.kind == DialogKind::AddWord) {
        if (id == kIdEditWord && code == EN_CHANGE) {
          ctx->code_manual = false;  // 换了词条，重新自动生成
          AutoFillCode(hwnd);
          return 0;
        }
        if (id == kIdEditCode && code == EN_CHANGE) {
          if (!ctx->setting_code)
            ctx->code_manual = true;
          return 0;
        }
      }
      if (ctx && ctx->req.kind == DialogKind::DictQuery) {
        if (id == kIdDictSide) {
          ctx->hide_side = !ctx->hide_side;
          DictUiCfg ui = LoadDictUiCfg();
          ui.hide_side = ctx->hide_side;
          ui.split = ctx->list_w;
          ui.radical_w = ctx->radical_w;
          SaveDictUiCfg(ui);
          RECT rcl{};
          GetClientRect(hwnd, &rcl);
          LayoutDictDialog(ctx, rcl.right, rcl.bottom);
          InvalidateRect(hwnd, nullptr, TRUE);
          return 0;
        }
        if (id == kIdDictSearch) {
          RunDictQueryInDialog(ctx);
          return 0;
        }
        if (id == kIdDictAll || id == kIdDictNone) {
          const int n = ListView_GetItemCount(ctx->dict_list);
          for (int i = 0; i < n; ++i)
            ListView_SetCheckState(ctx->dict_list, i,
                                   id == kIdDictAll ? TRUE : FALSE);
          RunDictQueryInDialog(ctx);
          return 0;
        }
        if (id == kIdDictUp || id == kIdDictTop || id == kIdDictDown) {
          int sel = ListView_GetNextItem(ctx->dict_list, -1, LVNI_SELECTED);
          const int total = static_cast<int>(ctx->req.dbs.size());
          // 2026-11-13：按钮"点了没反应"时先看日志，能一次分清是
          // 消息没到、没选中行，还是写盘失败（%TEMP%\weasel_candidate_ops.log）。
          CandidateOpsLog(L"DictOrder cmd id=" + std::to_wstring(id) +
                          L" sel=" + std::to_wstring(sel) +
                          L" total=" + std::to_wstring(total));
          if (sel < 0) {
            CandidateOpsLog(L"DictOrder abort: no row selected");
            MessageBoxW(hwnd, L"先在左边选中一本词典。", L"词典反查",
                        MB_OK | MB_ICONINFORMATION);
            return 0;
          }
          int dest = sel;
          if (id == kIdDictUp && sel > 0)
            dest = sel - 1;
          else if (id == kIdDictTop && sel > 0)
            dest = 0;
          else if (id == kIdDictDown && sel + 1 < total)
            dest = sel + 1;
          if (dest != sel) {
            MoveDictItem(ctx, sel, dest);
            // RebuildDictList 把列表项全删重建，选中态会一起丢掉；
            // 重新选中被移动的那一行，"上移一位"才能连点。
            ListView_SetItemState(ctx->dict_list, dest,
                                  LVIS_SELECTED | LVIS_FOCUSED,
                                  LVIS_SELECTED | LVIS_FOCUSED);
          }
          PersistDictOrder(ctx);
          CandidateOpsLog(L"DictOrder done from=" + std::to_wstring(sel) +
                          L" to=" + std::to_wstring(dest));
          return 0;
        }
        if (id == kIdDictRestore) {
          RestoreAllHiddenDicts(ctx);
          return 0;
        }
        if (id == kIdDictDelWord) {
          DeleteWordFromCheckedDicts(ctx);
          return 0;
        }
        if (id == kIdDictDelDb) {
          HideCheckedDicts(ctx);
          return 0;
        }
        if (id == kIdDictImport) {
          ImportDictionary(hwnd, ctx);
          return 0;
        }
        if (id == kIdDictMinimize) {
          ShowWindow(hwnd, SW_MINIMIZE);
          return 0;
        }
        if (id == kIdDictFont && code == EN_CHANGE) {
          ApplyDictFont(ctx);
          return 0;
        }
      }
      return 0;
    }
    case WM_LBUTTONDOWN: {
      if (ctx && ctx->req.kind == DialogKind::DictQuery && !ctx->hide_side) {
        const int x = GET_X_LPARAM(lp);
        const int y = GET_Y_LPARAM(lp);
        RECT rc{};
        GetClientRect(hwnd, &rc);
        // 2026-12-07：右侧面板滚动条命中——点滑块开始拖动，点轨道上下翻页。
        if (ctx->sb_rect.right > ctx->sb_rect.left &&
            x >= ctx->sb_rect.left - 3 && x <= ctx->sb_rect.right + 3 &&
            y >= ctx->sb_rect.top && y <= ctx->sb_rect.bottom) {
          if (y >= ctx->sb_thumb.top && y <= ctx->sb_thumb.bottom) {
            ctx->dragging_sb = true;
            ctx->sb_drag_start_y = y;
            ctx->sb_drag_start_scroll = ctx->radical_scroll;
          } else if (ctx->radical_max_scroll > 0) {
            const int page = (y < ctx->sb_thumb.top) ? -1 : 1;
            ctx->radical_scroll += page * (ctx->sb_thumb.bottom - ctx->sb_thumb.top);
            if (ctx->radical_scroll < 0) ctx->radical_scroll = 0;
            if (ctx->radical_scroll > ctx->radical_max_scroll)
              ctx->radical_scroll = ctx->radical_max_scroll;
          }
          SetCapture(hwnd);
          InvalidateRect(hwnd, nullptr, FALSE);
          return 0;
        }
        const int edge = 14 + ctx->list_w + 4;
        const int redge = rc.right - ctx->radical_w - 4;  // 右侧分隔条
        if (x >= edge - 6 && x <= edge + 6) {
          ctx->dragging_split = true;
          SetCapture(hwnd);
          SetCursor(LoadCursorW(nullptr, IDC_SIZEWE));
          return 0;
        }
        if (x >= redge - 6 && x <= redge + 6) {
          ctx->dragging_radical = true;
          SetCapture(hwnd);
          SetCursor(LoadCursorW(nullptr, IDC_SIZEWE));
          return 0;
        }
      }
      break;
    }
    case WM_MOUSEMOVE: {
      if (ctx && ctx->req.kind == DialogKind::DictQuery && ctx->drag_item >= 0 &&
          !ctx->dragging_split) {
        POINT p{};
        GetCursorPos(&p);
        ScreenToClient(ctx->dict_list, &p);
        LVHITTESTINFO hti{};
        hti.pt = p;
        int target = ListView_HitTest(ctx->dict_list, &hti);
        const int n = static_cast<int>(ctx->req.dbs.size());
        if (target < 0)
          target = n - 1;
        if (target >= 0 && target != ctx->drag_item) {
          MoveDictItem(ctx, ctx->drag_item, target);
          ctx->drag_item = target;
          RunDictQueryInDialog(ctx);
        }
        return 0;
      }
      if (ctx && ctx->req.kind == DialogKind::DictQuery) {
        // 2026-12-07：拖动右侧滚动条滑块——按鼠标 Y 位移换算滚动量。
        if (ctx->dragging_sb && ctx->radical_max_scroll > 0) {
          const int y = GET_Y_LPARAM(lp);
          const int dy = y - ctx->sb_drag_start_y;
          const int thumb_h = ctx->sb_thumb.bottom - ctx->sb_thumb.top;
          const int span = (ctx->sb_rect.bottom - ctx->sb_rect.top) - thumb_h;
          if (span > 0)
            ctx->radical_scroll = ctx->sb_drag_start_scroll +
                                  dy * ctx->radical_max_scroll / span;
          if (ctx->radical_scroll < 0) ctx->radical_scroll = 0;
          if (ctx->radical_scroll > ctx->radical_max_scroll)
            ctx->radical_scroll = ctx->radical_max_scroll;
          InvalidateRect(hwnd, nullptr, FALSE);
          return 0;
        }
        const int x = GET_X_LPARAM(lp);
        RECT rc{};
        GetClientRect(hwnd, &rc);
        const int edge = 14 + ctx->list_w + 4;
        const int redge = rc.right - ctx->radical_w - 4;
        if (ctx->dragging_split || ctx->dragging_radical) {
          if (ctx->dragging_split) {
            int w = x - 14 - 4;
            const int kMin = 150;
            const int kMax = rc.right - ctx->radical_w - 380;
            if (w < kMin)
              w = kMin;
            if (kMax > kMin && w > kMax)
              w = kMax;
            ctx->list_w = w;
          } else {
            // 右侧向左拖 → 面板变宽；给中间结果区留 360px。
            int w = rc.right - x - 4;
            const int kMin = 300;
            const int kMax = rc.right - ctx->list_w - 380;
            if (w < kMin)
              w = kMin;
            if (kMax > kMin && w > kMax)
              w = kMax;
            ctx->radical_w = w;
          }
          LayoutDictDialog(ctx, rc.right, rc.bottom);
          InvalidateRect(hwnd, nullptr, FALSE);
          return 0;
        }
        if (x >= edge - 6 && x <= edge + 6) {
          SetCursor(LoadCursorW(nullptr, IDC_SIZEWE));
          return 0;
        }
        if (!ctx->hide_side && x >= redge - 6 && x <= redge + 6) {
          SetCursor(LoadCursorW(nullptr, IDC_SIZEWE));
          return 0;
        }
      }
      break;
    }
    case WM_LBUTTONUP: {
      if (ctx && ctx->dragging_sb) {
        ctx->dragging_sb = false;
        ReleaseCapture();
        InvalidateRect(hwnd, nullptr, FALSE);
        return 0;
      }
      if (ctx && ctx->drag_item >= 0) {
        ctx->drag_item = -1;
        ReleaseCapture();
        // 记住新顺序，下次打开还是这个排法
        DictUiCfg cfg = LoadDictUiCfg();
        cfg.font = ctx->font_point;
        cfg.order.clear();
        for (const std::wstring& db : ctx->req.dbs)
          cfg.order.push_back(wtou8(db));
        SaveDictUiCfg(cfg);
        return 0;
      }
      if (ctx && ctx->dragging_split) {
        ctx->dragging_split = false;
        ReleaseCapture();
        // 记住三栏宽度
        {
          DictUiCfg cfg = LoadDictUiCfg();
          cfg.font = ctx->font_point;
          cfg.split = ctx->list_w;
          cfg.radical_w = ctx->radical_w;
          SaveDictUiCfg(cfg);
        }
        return 0;
      }
      if (ctx && ctx->dragging_radical) {
        ctx->dragging_radical = false;
        ReleaseCapture();
        {
          DictUiCfg cfg = LoadDictUiCfg();
          cfg.font = ctx->font_point;
          cfg.split = ctx->list_w;
          cfg.radical_w = ctx->radical_w;
          SaveDictUiCfg(cfg);
        }
        return 0;
      }
      break;
    }
    case WM_MOUSEWHEEL: {
      // 2026-12-07：鼠标在右侧字根面板区域时，滚轮滚动下方口诀/字根内容。
      if (ctx && ctx->req.kind == DialogKind::DictQuery && !ctx->hide_side) {
        POINT pt{GET_X_LPARAM(lp), GET_Y_LPARAM(lp)};
        ScreenToClient(hwnd, &pt);
        RECT rc{};
        GetClientRect(hwnd, &rc);
        const int panel_left = rc.right - ctx->radical_w;
        if (pt.x >= panel_left) {
          int delta = static_cast<short>(HIWORD(wp));  // 120 = 一格
          int step = (delta > 0) ? -60 : 60;
          ctx->radical_scroll += step;
          if (ctx->radical_scroll < 0)
            ctx->radical_scroll = 0;
          // 2026-12-07：上限由绘制时按实际内容高度算出（radical_max_scroll），
          // 不再用硬编码 2600，避免滚过头留一大片空白。
          if (ctx->radical_scroll > ctx->radical_max_scroll)
            ctx->radical_scroll = ctx->radical_max_scroll;
          InvalidateRect(hwnd, nullptr, FALSE);
          return 0;
        }
      }
      break;
    }
    // 2026-12-07 1.0.0：整帧背景已由 WM_PAINT 在内存 DC 里一次画好。
    // 拦掉系统默认擦背景（微软 WM_ERASEBKGND 文档：处理后返回非零），
    // 否则 BeginPaint 前仍可能先 Flash 一下白底，双缓冲就白做了。
    case WM_ERASEBKGND:
      return 1;
    case WM_PAINT: {
      PAINTSTRUCT ps;
      HDC screen_dc = BeginPaint(hwnd, &ps);
      RECT rc;
      GetClientRect(hwnd, &rc);
      // 2026-12-07 18:1x 修复「右侧面板滚动闪烁太厉害」：
      // 双缓冲——先把整帧画在内存 DC，最后一次性 BitBlt 到屏幕，用户看不到
      // 「擦背景→画字」的中间态。之前直接画在屏幕 DC，每帧先 FillRect 清空
      // 再逐行绘制，快速滚动时反复闪烁。
      HDC dc = CreateCompatibleDC(screen_dc);
      HBITMAP buf_bmp = CreateCompatibleBitmap(screen_dc, rc.right, rc.bottom);
      HGDIOBJ old_bmp = SelectObject(dc, buf_bmp);
      // 内存画布先用窗口背景色铺满（等价于系统擦背景，但不闪）。
      {
        HBRUSH bg = GetSysColorBrush(COLOR_WINDOW);
        FillRect(dc, &rc, bg ? bg : reinterpret_cast<HBRUSH>(COLOR_WINDOW + 1));
      }
      // 2026-11-20（A2）：右侧「单键字根图」—— 只高亮当前字首码所在的键。
      if (ctx && ctx->req.kind == DialogKind::DictQuery && ctx->dict_word &&
          !ctx->hide_side) {
        RECT kb;
        kb.left = rc.right - ctx->radical_w;  // 与 LayoutDictDialog 同一宽度
        kb.right = rc.right - 12;
        kb.top = rc.top + 40;   // 顶部留白缩小，给放大的键盘腾高度（原 92）
        kb.bottom = rc.bottom - 40;
        // 2026-12-07：右侧面板内容过多时可滚动。用剪裁矩形限制在面板内，
        // 绘制坐标整体上移 scroll 像素（PaintRadicalKeyboard 内部处理）。
        IntersectClipRect(dc, kb.left, kb.top, kb.right, kb.bottom);
        // 背景擦除已移到上面的双缓冲内存画布（整帧一次性铺满），这里不再
        // 单独 FillRect —— 避免屏幕 DC 上「擦了又画」产生闪烁。
        wchar_t word[64] = {0};
        GetWindowTextW(ctx->dict_word, word, 63);
        PaintRadicalKeyboard(dc, kb,
                             (HFONT)SendMessageW(hwnd, WM_GETFONT, 0, 0),
                             word, ctx->radical_scroll, &ctx->radical_max_scroll);
        // 词条切换后内容变短：把超限的滚动位置拉回，避免停留在空白区。
        if (ctx->radical_scroll > ctx->radical_max_scroll)
          ctx->radical_scroll = ctx->radical_max_scroll;
        // 2026-12-07：画可见的垂直滚动条，用户能看出「可以下滑」。
        // 只在内容超出视口（max_scroll>0）时显示；轨道贴面板右缘、在裁剪区内。
        if (ctx->radical_max_scroll > 0) {
          const int sb_w = 8;
          const int sb_x = kb.right - sb_w - 2;
          const int sb_top = kb.top + 4;
          const int sb_bot = kb.bottom - 4;
          const int sb_h = sb_bot - sb_top;
          if (sb_h > 40) {
            HBRUSH track = CreateSolidBrush(RGB(0xE8, 0xE6, 0xE0));
            RECT tr{sb_x, sb_top, sb_x + sb_w, sb_bot};
            FillRect(dc, &tr, track);
            DeleteObject(track);
            // 滑块高度按视口/内容比例，最小 28px。
            const int viewport_h = sb_h;
            const int content_h = viewport_h + ctx->radical_max_scroll;
            int thumb_h = viewport_h * viewport_h / (content_h > 0 ? content_h : 1);
            if (thumb_h < 28) thumb_h = 28;
            if (thumb_h > sb_h) thumb_h = sb_h;
            const int travel = sb_h - thumb_h;
            int thumb_y = sb_top + (travel * ctx->radical_scroll /
                                    (ctx->radical_max_scroll > 0 ? ctx->radical_max_scroll : 1));
            HBRUSH thumb = CreateSolidBrush(
                ctx->dragging_sb ? RGB(0x85, 0x4F, 0x0B) : RGB(0xB8, 0x8A, 0x4A));
            RECT hr{sb_x, thumb_y, sb_x + sb_w, thumb_y + thumb_h};
            FillRect(dc, &hr, thumb);
            DeleteObject(thumb);
            // 缓存滑块矩形，供点击/拖动命中判断。
            ctx->sb_rect = RECT{sb_x, sb_top, sb_x + sb_w, sb_bot};
            ctx->sb_thumb = hr;
          }
        } else {
          ctx->sb_rect = RECT{0, 0, 0, 0};
          ctx->sb_thumb = RECT{0, 0, 0, 0};
        }
      }
      // 双缓冲提交：整帧一次 BitBlt 到屏幕，无中间态闪烁。
      BitBlt(screen_dc, 0, 0, rc.right, rc.bottom, dc, 0, 0, SRCCOPY);
      SelectObject(dc, old_bmp);
      DeleteObject(buf_bmp);
      DeleteDC(dc);
      EndPaint(hwnd, &ps);
      return 0;
    }

    case WM_SIZE: {
      if (ctx && ctx->req.kind == DialogKind::DictQuery)
        LayoutDictDialog(ctx, LOWORD(lp), HIWORD(lp));
      return 0;
    }
    case WM_GETMINMAXINFO: {
      // 2026-11-17：词典窗口可拖动缩放，但拖太矮会让排序行盖住底部按钮。
      // 给一个下限：足够放下 顶部行 + 结果框 + 排序行 + 底部按钮行。
      if (ctx && ctx->req.kind == DialogKind::DictQuery) {
        auto* mmi = reinterpret_cast<MINMAXINFO*>(lp);
        if (mmi) {
          mmi->ptMinTrackSize.x = 560;
          mmi->ptMinTrackSize.y = 420;
        }
        return 0;
      }
      break;
    }
    case WM_NOTIFY: {
      LPNMHDR nh = reinterpret_cast<LPNMHDR>(lp);
      if (ctx && nh && nh->idFrom == kIdDictList &&
          nh->code == LVN_BEGINDRAG) {
        // 记下要拖的项，鼠标松开时再移动
        const LPNMLISTVIEW nv = reinterpret_cast<LPNMLISTVIEW>(lp);
        ctx->drag_item = nv->iItem;
        SetCapture(hwnd);
        return 0;
      }
      if (ctx && nh && nh->idFrom == kIdDictList && nh->code == NM_RCLICK) {
        ShowDictOrderMenu(ctx);
        return 0;
      }
      if (ctx && nh && nh->idFrom == kIdDictList &&
          nh->code == LVN_ITEMCHANGED) {
        const LPNMLISTVIEW nv = reinterpret_cast<LPNMLISTVIEW>(lp);
        // 只关心「勾选状态」变化，避免选中行也触发重查
        if ((nv->uChanged & LVIF_STATE) &&
            ((nv->uOldState ^ nv->uNewState) & LVIS_STATEIMAGEMASK))
          RunDictQueryInDialog(ctx);
      }
      return 0;
    }
    case WM_CONTEXTMENU: {
      // 双保险：有些情况下 ListView 只把 WM_CONTEXTMENU 转给父窗口，
      // 不一定发 NM_RCLICK。这里判断来源是列表就弹同一个排序菜单。
      if (ctx && ctx->req.kind == DialogKind::DictQuery &&
          reinterpret_cast<HWND>(wp) == ctx->dict_list) {
        ShowDictOrderMenu(ctx);
        return 0;
      }
      break;
    }
    case WM_CLOSE:
      if (ctx) {
        // 2026-11-12：关窗时把分栏宽度和位置记下来（下次原样打开）。
        if (ctx->req.kind == DialogKind::DictQuery && ctx->dict_list) {
          DictUiCfg cfg = LoadDictUiCfg();
          cfg.split = ctx->list_w;
          cfg.radical_w = ctx->radical_w;
          RECT rc{};
          if (GetWindowRect(hwnd, &rc)) {
            cfg.x = rc.left;
            cfg.y = rc.top;
          }
          SaveDictUiCfg(cfg);
        }
        Finish(ctx, false);
      }
      return 0;
    case WM_DESTROY:
      if (ctx) {
        ctx->done = true;
        if (ctx->font)
          DeleteObject(ctx->font);
        ctx->font = nullptr;
      }
      PostQuitMessage(0);
      return 0;
  }
  return DefWindowProcW(hwnd, msg, wp, lp);
}

void DialogThread(DialogContext* ctx) {
  // 先把这个线程的 TSF 拉起来，否则编辑框打不出中文（详见 TsfScope 的注释）。
  // 必须在这个线程里做：ITfThreadMgr 是线程相关的。
  TsfScope tsf;

  HINSTANCE inst = GetModuleHandleW(nullptr);
  WNDCLASSW wc{};
  if (!GetClassInfoW(inst, kWindowClass, &wc)) {
    wc.lpfnWndProc = WindowProc;
    wc.hInstance = inst;
    wc.hCursor = LoadCursorW(nullptr, IDC_ARROW);
    // 注意：COLOR_WINDOW+1 是 int，x64 下直接转成 HBRUSH 会触发 C4312，
  // 先过一道 INT_PTR 再转。
  wc.hbrBackground =
      reinterpret_cast<HBRUSH>(static_cast<INT_PTR>(COLOR_WINDOW + 1));
    wc.lpszClassName = kWindowClass;
    wc.style = CS_HREDRAW | CS_VREDRAW;
    RegisterClassW(&wc);
  }
  int w = 480;
  int h = (ctx->req.kind == DialogKind::Pick)
              ? 420
              : (ctx->req.kind == DialogKind::AddWord ? 300 : 210);
  if (ctx->req.kind == DialogKind::DictQuery) {
    w = (ctx->req.win_w > 400) ? ctx->req.win_w : 1000;
    h = (ctx->req.win_h > 300) ? ctx->req.win_h : 760;
  }
  if (ctx->req.kind == DialogKind::Message) {
    // 词典结果：字越大、行越多，窗口越大（有上限，别超出屏幕）。
    const int pt = ctx->req.font_point > 0 ? ctx->req.font_point : 10;
    const int lines = 1 + static_cast<int>(
                              std::count(ctx->req.message.begin(),
                                         ctx->req.message.end(), L'\n'));
    w = 560 + (pt - 10) * 22;
    h = 150 + (pt - 10) * 26 + (std::min)(lines, 22) * (pt * 2);
    if (h > 760)
      h = 760;
    if (w > 900)
      w = 900;
  }
  // 查词典窗口要能拖动改变大小（内容多、字大可放大看），其余对话框固定大小。
  const DWORD style = (ctx->req.kind == DialogKind::DictQuery)
                          ? (WS_OVERLAPPEDWINDOW | WS_MAXIMIZEBOX)
                          : (WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU);
  ctx->hwnd = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW, kWindowClass,
                              ctx->req.title.c_str(), style, CW_USEDEFAULT,
                              CW_USEDEFAULT, w, h, nullptr, nullptr, inst, ctx);
  if (!ctx->hwnd) {
    ctx->promise.set_value(DialogResult{});
    return;
  }
  Center(ctx->hwnd);
  // 2026-12-07：无参数启动（托盘/右键菜单/直接双击）时窗口创建了却
  // visible=False。根因：窗口样式没有 WS_VISIBLE，全靠 ForceForeground
  // 里的 ShowWindow；而无参数启动时前台窗口恰好就是自己，命中
  // `if (fg == hwnd) { SetFocus(); return; }` 早退分支，ShowWindow 永远
  // 不被调用 —— 表现为「程序打不开但进程在」。这里无条件先显示一次，
  // ForceForeground 只负责抢焦点，显示与焦点解耦。
  ShowWindow(ctx->hwnd, SW_SHOWNORMAL);
  // SetForegroundWindow 在别的进程占着前台时会被系统直接拒绝，
  // 结果就是弹窗弹出来了但打不了字 —— ForceForeground 负责把焦点抢过来。
  ForceForeground(ctx->hwnd);

  MSG msg;
  while (GetMessageW(&msg, nullptr, 0, 0)) {
    // 只把 Tab / 回车 / Esc / 方向键这类导航键交给 IsDialogMessage，
    // 其余消息一律走正常流程，免得在输入法合成状态下把按键吞掉。
    bool navigational = false;
    if (msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN) {
      switch (msg.wParam) {
        case VK_TAB:
        case VK_RETURN:
        case VK_ESCAPE:
        case VK_UP:
        case VK_DOWN:
        case VK_LEFT:
        case VK_RIGHT:
          navigational = true;
          break;
        default:
          break;
      }
    }
    if (!(navigational && IsDialogMessageW(ctx->hwnd, &msg))) {
      TranslateMessage(&msg);
      DispatchMessageW(&msg);
    }
    if (ctx->done)
      break;
  }
  ctx->promise.set_value(ctx->result);
}

DialogResult RunDialog(const DialogRequest& req) {
  std::unique_ptr<DialogContext> ctx(new DialogContext());
  ctx->req = req;
  std::future<DialogResult> fut = ctx->promise.get_future();
  std::thread worker(DialogThread, ctx.get());
  DialogResult r;
  try {
    if (fut.wait_for(std::chrono::minutes(10)) == std::future_status::ready)
      r = fut.get();
  } catch (...) {
    r = DialogResult{};
  }
  worker.join();
  return r;
}

void Notify(const std::wstring& text, const std::wstring& title = L"候选操作") {
  MessageBoxW(nullptr, text.c_str(), title.c_str(),
              MB_OK | MB_ICONINFORMATION | MB_TOPMOST | MB_SETFOREGROUND);
}

// ---------------------------------------------------------------------------
// 小工具
// ---------------------------------------------------------------------------

struct Snapshot {
  std::string input;
  std::vector<std::string> texts;
  int highlighted = -1;
};

bool TakeSnapshot(RimeApi* api, RimeSessionId session, Snapshot& snap) {
  RIME_STRUCT(RimeContext, ctx);
  if (!api->get_context(session, &ctx))
    return false;
  snap.input = ctx.composition.preedit ? ctx.composition.preedit : "";
  snap.highlighted = ctx.menu.highlighted_candidate_index;
  for (int i = 0; i < ctx.menu.num_candidates; ++i) {
    const char* t = ctx.menu.candidates[i].text;
    snap.texts.push_back(t ? t : "");
  }
  api->free_context(&ctx);
  return true;
}

// 2026-11-16：查词典窗口要把「字根拆分」置顶。
// 注释由 new_spelling 滤镜生成；用户按 Ctrl+/ 时该开关可能没开，
// 所以这里临时打开、取当前候选的 comment，再恢复原值（不改变用户设置）。
std::wstring CandidateSplit(RimeApi* api, RimeSessionId session,
                            const std::string& word) {
  if (!api || word.empty())
    return {};
  const bool old = api->get_option(session, "new_spelling") != 0;
  if (!old)
    api->set_option(session, "new_spelling", 1);

  std::wstring raw;
  RIME_STRUCT(RimeContext, ctx);
  if (api->get_context(session, &ctx)) {
    for (int i = 0; i < ctx.menu.num_candidates; ++i) {
      const char* t = ctx.menu.candidates[i].text;
      if (!t || word != t)
        continue;
      const char* c = ctx.menu.candidates[i].comment;
      if (c && *c)
        raw = u8tow(c);
      break;
    }
    api->free_context(&ctx);
  }
  if (!old)
    api->set_option(session, "new_spelling", 0);

  while (!raw.empty() && (raw.front() == L' ' || raw.front() == L'〔'))
    raw.erase(raw.begin());
  while (!raw.empty() && (raw.back() == L' ' || raw.back() == L'〕'))
    raw.pop_back();
  return raw;
}

std::string CurrentSchema(RimeApi* api, RimeSessionId session) {
  char buf[256] = {0};
  if (api->get_current_schema(session, buf, sizeof(buf) - 1))
    return std::string(buf);
  return std::string();
}

// 把 preedit 洗成纯编码：只留字母数字并转小写
std::string ExtractCode(const std::string& preedit) {
  std::string out;
  for (char c : preedit) {
    if ((c >= 'a' && c <= 'z') || (c >= '0' && c <= '9'))
      out.push_back(c);
    else if (c >= 'A' && c <= 'Z')
      out.push_back(static_cast<char>(c - 'A' + 'a'));
  }
  return out;
}

// 把 keycode 还原成「第几个候选」的数字。
//
// 这里有个坑：WeaselTSF/KeyEvent.cpp 的 TranslateKeycode() 根本不处理数字键，
// 数字键会掉到 ToUnicodeEx() 那一段，返回的是「这个键在当前键盘布局下打出的字符」。
// 而那段代码只清掉了 Ctrl / Alt 的状态位，Shift 仍然生效 ——
// 所以在美式键盘上 Ctrl+Shift+4 拿到的 keycode 是 '$'（0x24），不是 '4'（0x34）。
// 只认 L'0'..L'9' 的话，「Ctrl+Shift+数字删除候选」会整体失效。
// 因此这里同时接受 Shift 后的那排符号：)!@#$%^&*(
int DigitFromKeycode(UINT kc) {
  if (kc >= L'0' && kc <= L'9')
    return static_cast<int>(kc - L'0');
  static const char kShifted[10] = {')', '!', '@', '#', '$',
                                    '%', '^', '&', '*', '('};
  for (int i = 0; i < 10; ++i) {
    if (kc == static_cast<UINT>(static_cast<unsigned char>(kShifted[i])))
      return i;
  }
  return -1;
}

std::wstring FileName(const std::wstring& path) {
  return fs::path(path).filename().wstring();
}

std::wstring Describe(const Hit& h) {
  std::wstring out = u8tow(h.entry.text) + L"　[" + u8tow(h.entry.code) + L"]";
  if (h.entry.has_weight)
    out += L"　权重 " + std::to_wstring(h.entry.weight);
  if (!h.group.empty())
    out += L"　分组：" + u8tow(h.group);
  out += L"　" + FileName(h.file);
  return out;
}

// 在整条码表链里找某个词的记录；优先同码，其次同前缀，最后不限码
//
// 走的是 DictEditor 里的惰性接口：命中文件才解析，解析结果按文件缓存，
// 查询走倒排索引（哈希表定位行号），不再逐行扫那 37 万行。
std::vector<Hit> LookupWord(const std::vector<std::wstring>& chain,
                            const std::string& word,
                            const std::string& code) {
  return FindWordInChain(chain, word, code);
}

// 某个编码下的全部记录，按权重降序（≈ 候选栏里的顺序）
std::vector<Hit> LookupByCode(const std::vector<std::wstring>& chain,
                              const std::string& code) {
  return FindCodeInChain(chain, code);
}

// 码表不在用户目录时询问是否复制一份过去
std::wstring EnsureWritableFile(const std::wstring& path) {
  if (IsWritablePath(path))
    return path;
  std::wstring msg = L"「" + FileName(path) +
                     L"」位于安装目录，直接改它会被系统拦下。\n\n"
                     L"是否复制一份到用户目录再改？\n"
                     L"（用户目录里的同名码表会覆盖安装目录的版本）";
  int r = MessageBoxW(nullptr, msg.c_str(), L"候选操作",
                      MB_YESNO | MB_ICONQUESTION | MB_TOPMOST |
                          MB_SETFOREGROUND);
  if (r != IDYES)
    return std::wstring();
  std::wstring err;
  std::wstring copy = MakeWritableCopy(path, &err);
  if (copy.empty()) {
    Notify(L"复制失败：" + err);
    return std::wstring();
  }
  return copy;
}

// ---------------------------------------------------------------------------
// 三个操作
// ---------------------------------------------------------------------------

bool DoDelete(const Params& p,
              const Options& opt,
              const std::string& schema_id,
              const Snapshot& snap,
              int digit) {
  // 按「屏幕上看到的顺序」取第 N 个候选（做过删/调序后与 RIME 原始顺序不同）。
  const std::string cur_code = ExtractCode(snap.input);
  const auto disp = DisplayOrderViews(schema_id, snap.texts, cur_code);
  const int index = digit - 1;
  if (index < 0 || index >= static_cast<int>(disp.size()))
    return false;
  const std::string word = disp[index].text;

  // 如果这条是「新增词」（只存在于覆盖库里的 Action::Add），删除的语义就是
  // 把它从库里摘掉 —— 再写一条 Delete 记录没意义，那条 Add 记录还在，
  // 下次还会被渲染层加回来。
  {
    auto recs = candidate_overrides::OverrideDBInstance().QuerySchema(schema_id);
    for (const auto& r : recs) {
      if (r.action == candidate_overrides::Action::Add && r.text == word) {
        candidate_overrides::OverrideDBInstance().Remove(schema_id, r.text,
                                                         r.code);
        candidate_overrides::OverrideDBInstance().Save();
        CandidateOpsLog(L"DoDelete: removed added word [" + u8tow(word) + L"]");
        return true;
      }
    }
  }

  // 不再弹确认框：删除只隐藏候选、可恢复，且模态框会卡死输入法 IPC 线程。
  // 用户明确要求「更改成功无须确认」，这里直接删。
  candidate_overrides::Record rec;
  rec.schema_id = schema_id;
  rec.text = word;
  rec.code = ExtractCode(snap.input);  // 仅作记录，渲染层按 text 匹配
  rec.action = candidate_overrides::Action::Delete;
  rec.ts = static_cast<int64_t>(time(nullptr));
  candidate_overrides::OverrideDBInstance().Put(rec);
  bool saved = candidate_overrides::OverrideDBInstance().Save();
  CandidateOpsLog(L"DoDelete: wrote Delete [" + u8tow(word) + L"] schema=" +
                  u8tow(schema_id) + L" saved=" + (saved ? L"1" : L"0"));

  // 关键：如果被删的正好是 RIME 当前高亮的那个候选，必须把它「藏起来」的同时
  // 把 RIME 的高亮挪到下一个仍可见的候选上。
  //
  // 否则会出现「候选栏里已经看不到它了，按空格却把它上屏」：
  // 空格提交的是 RIME 自己的 highlighted_candidate_index，而删除只发生在渲染层
  // （RIME 的会话状态没动过），所以它仍然是被选中的那一条。
  if (RimeApi* api = rime_get_api()) {
    if (p.session) {
      std::vector<candidate_overrides::CandView> page;
      page.reserve(snap.texts.size());
      for (size_t i = 0; i < snap.texts.size(); ++i) {
        candidate_overrides::CandView cv;
        cv.text = snap.texts[i];
        cv.rime_index = static_cast<int>(i);
        page.push_back(std::move(cv));
      }
      auto recs = candidate_overrides::OverrideDBInstance().QuerySchema(schema_id);
      auto res = candidate_overrides::ApplyOverrides(page, recs, snap.highlighted);
      if (res.highlighted < 0 && !res.ordered.empty()) {
        const int next = res.ordered.front().rime_index;
        api->highlight_candidate_on_current_page(p.session, next);
        CandidateOpsLog(L"DoDelete: re-highlight to rime_index=" +
                        std::to_wstring(next));
      }
    }
  }
  // 主线程同步完成后，由 ProcessKeyEvent 的 _UpdateUI 立即重画。
  return true;
}

bool DoReorder(const Params& p,
               const Options& opt,
               const std::string& schema_id,
               const Snapshot& snap,
               int digit) {
  // 语义：把「屏幕上第 N 个」候选顶到第一位，其余顺延后移。
  const std::string cur_code = ExtractCode(snap.input);
  const auto disp = DisplayOrderViews(schema_id, snap.texts, cur_code);
  const int index = digit - 1;
  if (index < 0 || index >= static_cast<int>(disp.size()))
    return true;
  if (index == 0)
    return true;  // 已在第一位，无需调整
  const std::string word = disp[index].text;
  const int word_rime_index = disp[index].rime_index;

  // 写一条 Reorder 记录，权重比该方案现有都大 → 渲染层按权重稳定排序后它排最前，
  // 其余候选自然顺延后移。不碰 yaml、不重新部署，毫秒级；不改源码，无需刷新指纹。
  candidate_overrides::Record rec;
  rec.schema_id = schema_id;
  rec.text = word;
  rec.code = ExtractCode(snap.input);  // 仅作记录，渲染层按 text 匹配
  rec.action = candidate_overrides::Action::Reorder;
  rec.weight = NextPromoteWeight(schema_id);
  rec.ts = static_cast<int64_t>(time(nullptr));
  candidate_overrides::OverrideDBInstance().Put(rec);
  bool saved = candidate_overrides::OverrideDBInstance().Save();
  CandidateOpsLog(L"DoReorder: promote [" + u8tow(word) + L"] to top, schema=" +
                  u8tow(schema_id) + L" weight=" + std::to_wstring(rec.weight) +
                  L" saved=" + (saved ? L"1" : L"0"));

  // 调序后高亮跟到第一位。
  //
  // 用户按 Ctrl+数字 把某个候选顶上来，心里认定「它就是当前选中项」，
  // 空格应该上屏它。所以要请求渲染层把高亮放到显示位置 0 —— 但不调用 RIME 的
  // highlight 接口（那会触发 RIME 自己的上下文通知，前端连着重绘两次 → 闪）。
  SetStickyHighlight(p.session, word);

  // 同时把 RIME 自己的高亮也移到被顶上来这条。
  //
  // 只靠渲染层改高亮不够：空格 / 回车最终走的是 RIME 的
  // highlighted_candidate_index，两边不一致就会出现「高亮在这、上屏那」。
  // 之前为了消闪把这一行删了，结果就是用户看到的「高亮还在第二个、空格上屏
  // 第二个」。闪的根源其实是重复重绘，不是这次高亮调用本身。
  if (RimeApi* api = rime_get_api()) {
    if (p.session)
      api->highlight_candidate_on_current_page(p.session, word_rime_index);
  }

  // 不再去挪 RIME 的高亮。
  //
  // 以前为了让「空格提交看到的第一项」而调用 highlight_candidate_on_current_page，
  // 那会触发 RIME 自己的一次 context 通知 → 前端连着重绘两遍，肉眼就是「闪一下」。
  // 现在提交逻辑改在 RimeWithWeaselHandler::ProcessKeyEvent 里按显示位置处理
  // （空格 / 数字 / 分号都走位置映射），这里只负责写记录。
  return true;
}


bool DoAdd(const Params& p,
           const Options& opt,
           const std::string& schema_id,
           const Snapshot& snap) {
  // 默认词条 = 当前高亮候选（用户 Ctrl+= 通常就是给刚打的词加编码）
  std::string def_word;
  {
    const std::string cur_code = ExtractCode(snap.input);
    const auto disp = DisplayOrderViews(schema_id, snap.texts, cur_code);
    int hi = snap.highlighted;
    if (hi < 0)
      hi = 0;
    if (hi < static_cast<int>(disp.size()))
      def_word = disp[hi].text;
  }
  const int step = (opt.weight_step > 0 ? opt.weight_step : 10) * 10;
  RequestAddWord(u8tow(def_word), u8tow(ExtractCode(snap.input)),
                 std::to_wstring(step), schema_id);
  CandidateOpsLog(L"DoAdd: 登记加词请求，交由前端弹窗（服务端不阻塞）");
  return true;
}

// ---------------------------------------------------------------------------
// 词典查询（Ctrl+/）
// ---------------------------------------------------------------------------
//
// 用任意多个 SQLite 词典库（比如极点汉语词典的 .db）查当前高亮的候选。
// 各家库的表结构都不一样，所以不写死列名：运行时枚举表，挑一个「词条列」，
// 其余列当释义拼出来。配置在 %APPDATA%\Rime\dict_query.json：
//   { "dbs": ["D:\\dict\\极点汉语词典.db", "D:\\dict\\成语.db"] }

namespace {

// UTF-8 字符串 → 宽字符路径。MSVC 的 ifstream(char*) / fs::u8path 对中文路径
// 会按 ANSI 解释，直接打不开；统一走 wide 版本。
fs::path WPath(const std::string& u8) {
  return fs::path(u8tow(u8));
}

fs::path DictQueryConfigPath() {
  return WeaselUserDataPath() / L"dict_query.json";
}

std::vector<std::string> LoadDictDbs() {
  std::vector<std::string> out;
  std::ifstream in(DictQueryConfigPath(), std::ios::binary);
  if (!in)
    return out;
  std::string raw((std::istreambuf_iterator<char>(in)),
                  std::istreambuf_iterator<char>());
  Json root;
  if (!JsonParse(raw, root))
    return out;
  const Json* dbs = root.Find("dbs");
  if (!dbs || dbs->type != Json::kArr)
    return out;
  for (const Json& item : dbs->items) {
    if (item.type != Json::kStr || item.text.empty())
      continue;
    // 2026-11-16：相对路径按「用户目录」解析，避免 Ctrl+/ 找不到随包词典。
    fs::path p = WPath(item.text);
    if (p.is_relative())
      p = WeaselUserDataPath() / p;
    out.push_back(p.u8string());
  }
  return out;
}

// 查询结果字号（磅），来自 dict_query.json 的 font_size，默认 13。
int LoadDictQueryFontSize() {
  std::ifstream in(WPath(DictQueryConfigPath().u8string()), std::ios::binary);
  if (!in)
    return 22;
  std::string raw((std::istreambuf_iterator<char>(in)),
                  std::istreambuf_iterator<char>());
  Json root;
  if (!JsonParse(raw, root))
    return 22;
  const int v = static_cast<int>(root.Num("font_size", 22));
  return (v >= 9 && v <= 40) ? v : 22;
}

// 词条列常见的叫法；找不到就跳过这张表。
bool LooksLikeWordColumn(const std::string& col) {
  std::string c;
  for (char ch : col)
    c.push_back(static_cast<char>(::tolower(static_cast<unsigned char>(ch))));
  static const char* kNames[] = {"word", "词", "词条", "词语", "term", "text",
                                 "title", "headword", "ci", "key", "name",
                                 "条目", "汉字", "字"};
  for (const char* n : kNames) {
    if (c == n)
      return true;
  }
  return c.find("word") != std::string::npos;
}

std::string TruncateUtf8(const std::string& s, size_t max_chars) {
  if (s.size() <= max_chars * 3)
    return s;
  size_t n = 0, i = 0;
  while (i < s.size() && n < max_chars) {
    unsigned char c = static_cast<unsigned char>(s[i]);
    i += (c < 0x80) ? 1 : ((c >> 5) == 0x6 ? 2 : ((c >> 4) == 0xE ? 3 : 4));
    ++n;
  }
  return s.substr(0, i) + "…";
}

// 在一个库里查一个词，命中的行拼成可读文本追加到 lines。
void QueryOneDb(const std::string& u8_path,
                const std::string& word,
                std::vector<std::wstring>& lines,
                size_t max_lines) {
  // 先认文件头。极点五笔的「极点汉语词典.db」是 Freewb Dict 2.0 私有格式
  // （内容是压缩的），拿 SQLite 打开只会报一句看不懂的错，不如直接说清楚。
  {
    std::ifstream f(WPath(u8_path), std::ios::binary);
    char hdr[16] = {0};
    if (f)
      f.read(hdr, 16);
    if (std::string(hdr, 15) != "SQLite format 3") {
      std::string name = u8_path;
      const size_t slash = name.find_last_of("\\/");
      if (slash != std::string::npos)
        name = name.substr(slash + 1);
      lines.push_back(L"· 跳过「" + u8tow(name) +
                      L"」：不是 SQLite 词典库");
      return;
    }
  }
  sqlite3* db = nullptr;
  if (sqlite3_open_v2(u8_path.c_str(), &db,
                      SQLITE_OPEN_READONLY | SQLITE_OPEN_NOMUTEX,
                      nullptr) != SQLITE_OK) {
    if (db)
      sqlite3_close(db);
    lines.push_back(L"· 打不开：" + u8tow(u8_path));
    return;
  }

  size_t hits = 0;
  sqlite3_stmt* st = nullptr;
  if (sqlite3_prepare_v2(db, "SELECT name FROM sqlite_master WHERE type='table'",
                         -1, &st, nullptr) == SQLITE_OK) {
    while (sqlite3_step(st) == SQLITE_ROW && hits < max_lines) {
      const unsigned char* tname = sqlite3_column_text(st, 0);
      if (!tname)
        continue;
      const std::string table(reinterpret_cast<const char*>(tname));
      if (table.rfind("sqlite_", 0) == 0)
        continue;

      // 找出词条列
      std::string key_col;
      std::vector<std::string> cols;
      sqlite3_stmt* ci = nullptr;
      const std::string pragma = "PRAGMA table_info(\"" + table + "\");";
      if (sqlite3_prepare_v2(db, pragma.c_str(), -1, &ci, nullptr) ==
          SQLITE_OK) {
        while (sqlite3_step(ci) == SQLITE_ROW) {
          const unsigned char* cn = sqlite3_column_text(ci, 1);
          if (!cn)
            continue;
          const std::string c(reinterpret_cast<const char*>(cn));
          cols.push_back(c);
          if (key_col.empty() && LooksLikeWordColumn(c))
            key_col = c;
        }
      }
      if (ci)
        sqlite3_finalize(ci);
      if (key_col.empty() || cols.empty())
        continue;

      // 先精确匹配，没有再模糊匹配
      for (int pass = 0; pass < 2 && hits < max_lines; ++pass) {
        const std::string sql =
            "SELECT * FROM \"" + table + "\" WHERE \"" + key_col +
            "\" " + (pass == 0 ? "= ?" : "LIKE ?") + " LIMIT 5;";
        sqlite3_stmt* q = nullptr;
        if (sqlite3_prepare_v2(db, sql.c_str(), -1, &q, nullptr) != SQLITE_OK)
          continue;
        const std::string param = (pass == 0) ? word : ("%" + word + "%");
        sqlite3_bind_text(q, 1, param.c_str(), -1, SQLITE_TRANSIENT);
        int rows = 0;
        while (sqlite3_step(q) == SQLITE_ROW && hits < max_lines) {
          ++rows;
          std::wstring line = L"· ";
          bool first = true;
          for (int c = 0; c < sqlite3_column_count(q); ++c) {
            const unsigned char* v = sqlite3_column_text(q, c);
            if (!v)
              continue;
            std::string s(reinterpret_cast<const char*>(v));
            if (s.empty())
              continue;
            if (first) {
              line += u8tow(s);
              first = false;
            } else {
              line += L"：" + u8tow(TruncateUtf8(s, 120));
              break;  // 只取第一段释义，避免一行太长
            }
          }
          lines.push_back(line);
          ++hits;
        }
        sqlite3_finalize(q);
        if (rows > 0)
          break;
      }
    }
  }
  if (st)
    sqlite3_finalize(st);
  sqlite3_close(db);
}

std::wstring TruncateW(const std::wstring& s, size_t max_chars) {
  if (s.size() <= max_chars)
    return s;
  return s.substr(0, max_chars) + L"…";
}

// 极点五笔词典库（Freewb Dict 2.0）解码。
//
// 它其实就是 SQLite：页结构、页大小、格式字段都标准，只是把前 16 字节的魔数
// 改成了 "Freewb Dict 2.0"。表是 Library(code TEXT, content BLOB)，content
// 是 UTF-16LE 每个 16 位单元异或 0x18，内容形如 "\r\n*拼音\r\n释义"。
// 做法：复制一份到临时目录把魔数改回来再读，原件一个字节都不动。
bool PrepareFreewbDb(const std::string& u8_path, std::string* real_path) {
  {
    std::ifstream f(WPath(u8_path), std::ios::binary);
    char hdr[12] = {0};
    if (f)
      f.read(hdr, 11);
    if (std::string(hdr, 11) != "Freewb Dict")
      return false;
  }

  wchar_t tmp[MAX_PATH] = {0};
  if (GetTempPathW(MAX_PATH, tmp) == 0)
    return false;
  static std::atomic<int> counter{0};
  const std::wstring out = std::wstring(tmp) + L"freewb_" +
                           std::to_wstring(GetTickCount64()) + L"_" +
                           std::to_wstring(counter.fetch_add(1)) + L".db";
  std::error_code ec;
  fs::copy_file(WPath(u8_path), fs::path(out),
                fs::copy_options::overwrite_existing, ec);
  if (ec)
    return false;
  {
    std::fstream patch(out, std::ios::binary | std::ios::in | std::ios::out);
    if (!patch)
      return false;
    const char magic[16] = "SQLite format 3";
    patch.seekp(0);
    patch.write(magic, 16);
  }
  *real_path = fs::path(out).u8string();
  return true;
}

bool IsFreewbDb(const std::string& u8_path) {
  std::ifstream f(WPath(u8_path), std::ios::binary);
  char hdr[12] = {0};
  if (f)
    f.read(hdr, 11);
  return std::string(hdr, 11) == "Freewb Dict";
}

std::wstring DecodeFreewbContent(const unsigned char* data, int len) {
  std::wstring w;
  w.reserve(static_cast<size_t>(len) / 2);
  for (int i = 0; i + 1 < len; i += 2) {
    const unsigned int v = static_cast<unsigned int>(data[i]) |
                           (static_cast<unsigned int>(data[i + 1]) << 8);
    w.push_back(static_cast<wchar_t>(v ^ 0x18));
  }
  // 去掉开头的 "\r\n*拼音\r\n"
  if (w.size() > 2 && w[0] == L'\r' && w[1] == L'\n') {
    const size_t next = w.find(L"\r\n", 2);
    if (next != std::wstring::npos)
      w = w.substr(next + 2);
  }
  std::wstring out;
  out.reserve(w.size());
  for (size_t i = 0; i < w.size(); ++i) {
    if (w[i] == L'\r')
      continue;
    // 原库里的换行是「①②③」这种义项分段，保留下来排版更好读
    out.push_back(w[i]);
  }
  return out;
}

void QueryFreewbDb(const std::string& u8_path,
                   const std::string& word,
                   std::vector<std::wstring>& lines,
                   size_t max_lines) {
  std::string real_path;
  if (!PrepareFreewbDb(u8_path, &real_path)) {
    lines.push_back(L"· 打不开：" + u8tow(u8_path));
    return;
  }
  sqlite3* db = nullptr;
  if (sqlite3_open_v2(real_path.c_str(), &db,
                      SQLITE_OPEN_READONLY | SQLITE_OPEN_NOMUTEX,
                      nullptr) != SQLITE_OK) {
    if (db)
      sqlite3_close(db);
    lines.push_back(L"· 打不开：" + u8tow(u8_path));
    return;
  }
  size_t hits = 0;
  for (int pass = 0; pass < 2 && hits < max_lines; ++pass) {
    const std::string sql =
        std::string("SELECT code, content FROM Library WHERE code ") +
        (pass == 0 ? "= ?" : "LIKE ?") + " LIMIT 5;";
    sqlite3_stmt* q = nullptr;
    if (sqlite3_prepare_v2(db, sql.c_str(), -1, &q, nullptr) != SQLITE_OK)
      continue;
    const std::string param = (pass == 0) ? word : ("%" + word + "%");
    sqlite3_bind_text(q, 1, param.c_str(), -1, SQLITE_TRANSIENT);
    int rows = 0;
    while (sqlite3_step(q) == SQLITE_ROW && hits < max_lines) {
      ++rows;
      const unsigned char* code = sqlite3_column_text(q, 0);
      const void* blob = sqlite3_column_blob(q, 1);
      const int len = sqlite3_column_bytes(q, 1);
      std::wstring line = L"· ";
      line += code ? u8tow(reinterpret_cast<const char*>(code)) : L"";
      if (blob && len > 0) {
        std::wstring body = DecodeFreewbContent(
            static_cast<const unsigned char*>(blob), len);
        if (!body.empty())
          line += L"：" + TruncateW(body, 160);
      }
      lines.push_back(line);
      ++hits;
    }
    sqlite3_finalize(q);
    if (rows > 0)
      break;
  }
  sqlite3_close(db);
  std::error_code rmec;
  fs::remove(WPath(real_path), rmec);
}

}  // namespace

// 用 (路径, 是否勾选) 列表重建词典列表控件；拖拽排序后也走这里。
void RebuildDictList(DialogContext* c,
                     const std::vector<std::pair<std::wstring, bool>>& items) {
  if (!c || !c->dict_list)
    return;
  ListView_DeleteAllItems(c->dict_list);
  for (size_t i = 0; i < items.size(); ++i) {
    std::wstring name = items[i].first;
    const size_t slash = name.find_last_of(L"\\/");
    if (slash != std::wstring::npos)
      name = name.substr(slash + 1);
    LVITEMW it{};
    it.mask = LVIF_TEXT;
    it.iItem = static_cast<int>(i);
    it.pszText = const_cast<wchar_t*>(name.c_str());
    SendMessageW(c->dict_list, LVM_INSERTITEMW, 0,
                 reinterpret_cast<LPARAM>(&it));
    ListView_SetCheckState(c->dict_list, static_cast<int>(i),
                           items[i].second ? TRUE : FALSE);
  }
}

// 把第 from 项挪到第 to 项（索引都按移动前的列表算）
// 把当前列表顺序写回配置（拖动排序和右键排序共用）。
void PersistDictOrder(DialogContext* c) {
  if (!c)
    return;
  DictUiCfg cfg = LoadDictUiCfg();
  cfg.order.clear();
  for (const std::wstring& db : c->req.dbs)
    cfg.order.push_back(wtou8(db));
  SaveDictUiCfg(cfg);
  CandidateOpsLog(L"PersistDictOrder: wrote " +
                  std::to_wstring(cfg.order.size()) + L" entries to " +
                  DictQueryConfigPath().wstring());
}

// 把 hidden[] 清空并按目录重新扫描，恢复被「移除词典」隐藏的库。
void RestoreAllHiddenDicts(DialogContext* c) {
  if (!c)
    return;
  DictUiCfg cfg = LoadDictUiCfg();
  if (cfg.hidden.empty()) {
    MessageBoxW(c->hwnd, L"没有被移除的词典。", L"词典反查",
                MB_OK | MB_ICONINFORMATION);
    return;
  }
  cfg.hidden.clear();
  SaveDictUiCfg(cfg);
  // 重新按目录扫描一遍（和首次打开时的逻辑一致）
  std::vector<std::string> dbs = LoadDictDbs();
  std::error_code ec;
  const fs::path dir = WeaselUserDataPath() / L"dicts";
  if (fs::is_directory(dir, ec)) {
    for (auto& e : fs::directory_iterator(dir, ec)) {
      const std::string fn = e.path().filename().u8string();
      if (fn.size() > 3 && fn.substr(fn.size() - 3) == ".db")
        dbs.push_back(e.path().u8string());
    }
  }
  c->req.dbs.clear();
  for (const std::string& db : dbs)
    c->req.dbs.push_back(u8tow(db));
  // 重建列表（全部勾选）
  std::vector<std::pair<std::wstring, bool>> items;
  for (const std::wstring& db : c->req.dbs)
    items.push_back({db, true});
  RebuildDictList(c, items);
  RunDictQueryInDialog(c);
}

// 词典列表右键菜单：上移一位 / 移到最上面 / 下移一位
// （2026-11-12 用户要求；原来这里是「记住窗口位置」，用户反馈没用，已撤掉）
void ShowDictOrderMenu(DialogContext* c) {
  if (!c || !c->dict_list)
    return;
  // 先把光标下那一项选中：用户右键的是哪一行，就该动哪一行。
  POINT cur{};
  GetCursorPos(&cur);
  POINT cli = cur;
  ScreenToClient(c->dict_list, &cli);
  LVHITTESTINFO hti{};
  hti.pt = cli;
  int hit = ListView_HitTest(c->dict_list, &hti);
  if (hit >= 0)
    ListView_SetItemState(c->dict_list, hit,
                          LVIS_SELECTED | LVIS_FOCUSED,
                          LVIS_SELECTED | LVIS_FOCUSED);
  int sel = (hit >= 0) ? hit : ListView_GetNextItem(c->dict_list, -1, LVNI_SELECTED);
  if (sel < 0)
    return;
  const int n = static_cast<int>(c->req.dbs.size());
  HMENU menu = CreatePopupMenu();
  AppendMenuW(menu, MF_STRING | (sel > 0 ? 0 : MF_GRAYED), 1, L"上移一位");
  AppendMenuW(menu, MF_STRING | (sel > 0 ? 0 : MF_GRAYED), 2, L"移到最上面");
  AppendMenuW(menu, MF_STRING | (sel + 1 < n ? 0 : MF_GRAYED), 3, L"下移一位");
  AppendMenuW(menu, MF_SEPARATOR, 0, nullptr);
  // 「移除词典」必须有回头路，否则被隐藏的库就再也找不回来了。
  const DictUiCfg ui_now = LoadDictUiCfg();
  AppendMenuW(menu, MF_STRING | (ui_now.hidden.empty() ? MF_GRAYED : 0), 4,
              L"恢复全部被移除的词典");
  POINT pt{};
  GetCursorPos(&pt);
  // TrackPopupMenu 要求宿主窗口是前台窗口，否则菜单会在下一瞬间被系统关掉
  // （实测：不加这两行，右键"什么也没发生"）。
  SetForegroundWindow(c->hwnd);
  const int cmd = TrackPopupMenu(
      menu, TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN, pt.x, pt.y, 0,
      c->hwnd, nullptr);
  PostMessageW(c->hwnd, WM_NULL, 0, 0);  // 微软文档要求的收尾
  DestroyMenu(menu);
  if (cmd == 4) {
    RestoreAllHiddenDicts(c);
    return;
  }
  if (cmd == 1 && sel > 0)
    MoveDictItem(c, sel, sel - 1);
  else if (cmd == 2 && sel > 0)
    MoveDictItem(c, sel, 0);
  else if (cmd == 3 && sel + 1 < n)
    MoveDictItem(c, sel, sel + 1);
  else
    return;
  PersistDictOrder(c);
}

void MoveDictItem(DialogContext* c, int from, int to) {
  if (!c || from == to)
    return;
  const int n = static_cast<int>(c->req.dbs.size());
  if (from < 0 || from >= n || to < 0 || to >= n)
    return;

  std::vector<std::pair<std::wstring, bool>> items;
  for (int i = 0; i < n; ++i)
    items.push_back({c->req.dbs[i],
                     ListView_GetCheckState(c->dict_list, i) != FALSE});

  const auto moving = items[from];
  items.erase(items.begin() + from);
  items.insert(items.begin() + to, moving);

  c->req.dbs.clear();
  for (auto& it : items)
    c->req.dbs.push_back(it.first);
  RebuildDictList(c, items);
}

// 导入词典：文件对话框选 .db/.txt → 交给 dict_tool.exe 做复制/转化，
// 完成后重建左侧列表（新库立刻出现在末尾，顺序可调）。
void ImportDictionary(HWND hwnd, DialogContext* ctx) {
  // 多选需要足够大的缓冲（各文件全路径拼接，双 \0 结尾）。
  std::vector<wchar_t> files(64 * 1024, 0);
  OPENFILENAMEW ofn{};
  ofn.lStructSize = sizeof(ofn);
  ofn.hwndOwner = hwnd;
  ofn.lpstrFilter =
      L"词典文件 (*.db;*.txt;*.mdx.txt)\0*.db;*.txt;*.mdx.txt\0SQLite 词典 (*.db)\0*.db\0"
      L"文本词库 (*.txt)\0*.txt\0所有文件 (*.*)\0*.*\0\0";
  ofn.lpstrFile = files.data();
  ofn.nMaxFile = static_cast<DWORD>(files.size());
  // OFN_ALLOWMULTISELECT 必须与 OFN_EXPLORER 同用，且 lpstrFile 缓冲要够大。
  ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_EXPLORER |
              OFN_ALLOWMULTISELECT;
  ofn.lpstrTitle = L"批量导入词典（可多选 .db / .txt；.txt 自动转 SQLite）";
  if (!GetOpenFileNameW(&ofn))
    return;

  // 解析多选结果：Explorer 风格下，先是一个目录，随后是若干文件名，
  // 最后双 \0 结束；单选时 lpstrFile 直接是一个完整路径后跟 \0\0。
  std::vector<std::wstring> picked;
  {
    const wchar_t* p = files.data();
    std::wstring first(p);
    const wchar_t* q = p + first.size() + 1;
    if (*q == L'\0') {
      // 单选
      picked.push_back(first);
    } else {
      // 多选：first 是目录，后面是文件名
      std::wstring dir = first;
      if (!dir.empty() && dir.back() != L'\\' && dir.back() != L'/')
        dir += L'\\';
      while (*q != L'\0') {
        std::wstring name(q);
        if (!name.empty())
          picked.push_back(dir + name);
        q += name.size() + 1;
      }
    }
  }
  if (picked.empty())
    return;

  // 找 dict_tool.exe：优先安装目录，其次本 exe 同目录。
  std::wstring tool;
  {
    wchar_t exe[MAX_PATH] = {0};
    GetModuleFileNameW(nullptr, exe, MAX_PATH);
    std::wstring dir(exe);
    const size_t slash = dir.find_last_of(L"\\/");
    if (slash != std::wstring::npos)
      dir = dir.substr(0, slash);
    tool = dir + L"\\dict_tool.exe";
    if (GetFileAttributesW(tool.c_str()) == INVALID_FILE_ATTRIBUTES)
      tool = WeaselSharedDataPath().wstring() + L"\\dict_tool.exe";
  }
  if (GetFileAttributesW(tool.c_str()) == INVALID_FILE_ATTRIBUTES) {
    MessageBoxW(hwnd, L"找不到 dict_tool.exe，无法导入。", L"词典反查",
                MB_OK | MB_ICONERROR);
    return;
  }
  std::wstring cmd = L"\"" + tool + L"\" import";
  for (const std::wstring& f : picked)
    cmd += L" \"" + f + L"\"";
  STARTUPINFOW si{};
  si.cb = sizeof(si);
  PROCESS_INFORMATION pi{};
  std::vector<wchar_t> buf(cmd.begin(), cmd.end());
  buf.push_back(0);
  if (CreateProcessW(nullptr, buf.data(), nullptr, nullptr, FALSE,
                     CREATE_NO_WINDOW, nullptr, nullptr, &si, &pi)) {
    // 批量转化可能超过 30s，给足时间；用户大词库几百 MB 也能跑完。
    WaitForSingleObject(pi.hProcess, 180000);
    CloseHandle(pi.hThread);
    CloseHandle(pi.hProcess);
  }

  // 重建列表：重新读配置（dict_tool 已把新库写进 dbs）。
  std::vector<std::string> dbs = LoadDictDbs();
  std::vector<std::pair<std::wstring, bool>> items;
  for (const std::string& db : dbs)
    items.push_back({u8tow(db), true});
  RebuildDictList(ctx, items);
  RunDictQueryInDialog(ctx);
}

// 在对话框里按「选中的词典 + 当前词条」查询，结果写进右侧只读框。
void RunDictQueryInDialog(DialogContext* ctx) {
  if (!ctx || !ctx->dict_list || !ctx->dict_result)
    return;
  wchar_t wbuf[256] = {0};
  if (ctx->dict_word)
    GetWindowTextW(ctx->dict_word, wbuf, 255);
  // 2026-12-07：命令行/编辑框词条常带首尾空白，导致 rime_phrase_code
  // 取不到整词编码、词典也查不到。这里统一 trim 并写回编辑框，
  // 让词典查询、右侧键盘绘制、整词编码共用同一份干净词条。
  std::wstring word_ws(wbuf);
  {
    auto ws = [](wchar_t c) { return c == L' ' || c == L'\t' || c == L'\r' || c == L'\n'; };
    size_t b = 0, e = word_ws.size();
    while (b < e && ws(word_ws[b])) ++b;
    while (e > b && ws(word_ws[e - 1])) --e;
    word_ws = word_ws.substr(b, e - b);
    if (ctx->dict_word)
      SetWindowTextW(ctx->dict_word, word_ws.c_str());
  }
  const std::string word = wtou8(word_ws);
  if (word.empty()) {
    SetWindowTextW(ctx->dict_result, L"请先填一个词条。");
    return;
  }
  // 2026-12-07：换了词条就从顶部看起，避免停在上一个词的滚动位置。
  ctx->radical_scroll = 0;

  std::wstring text;
  // 2026-11-08 用户要的「增加一个项目」：把当前词条的 98 五笔字根拆分
  // 与取码放在所有词典释义之前，等价于参考图里的蓝色 [拆分结果] 区块。
  text += BuildWubiSplitAnalysis(u8tow(word));
  size_t total = 0;
  int checked = 0;
  const int n = ListView_GetItemCount(ctx->dict_list);
  for (int i = 0; i < n && i < static_cast<int>(ctx->req.dbs.size()); ++i) {
    // 只查「打了勾」的词典 —— 勾哪个看哪个
    if (!ListView_GetCheckState(ctx->dict_list, i))
      continue;
    ++checked;
    if (total >= 60)
      continue;
    const std::string db = wtou8(ctx->req.dbs[i]);
    std::vector<std::wstring> hits;
    if (IsFreewbDb(db))
      QueryFreewbDb(db, word, hits, 60 - total);
    else
      QueryOneDb(db, word, hits, 60 - total);

    std::wstring name = ctx->req.dbs[i];
    const size_t slash = name.find_last_of(L"\\/");
    if (slash != std::wstring::npos)
      name = name.substr(slash + 1);

    // 分节：粗标题 + 序号 + 词条单独一行，释义缩进换行，长句自动折行。
    // 词典小标题：名字 + 条目数，一眼看出这本有多少结果
    text += L"■ " + name;
    if (!hits.empty())
      text += L"    （" + std::to_wstring(hits.size()) + L" 条）";
    text += L"\n\n";
    if (hits.empty()) {
      text += L"    没有匹配\n\n";
      continue;
    }
    size_t shown = 0;
    for (const std::wstring& l : hits) {
      ++shown;
      // Query* 给的是「· 词：释义」，拆成「词」和「释义」两段来排版
      std::wstring body = l;
      if (!body.empty() && body[0] == L'\u00B7')
        body = body.substr(1);
      while (!body.empty() && body[0] == L' ')
        body.erase(body.begin());
      const size_t colon = body.find(L"：");
      std::wstring head = (colon == std::wstring::npos) ? body : body.substr(0, colon);
      std::wstring def =
          (colon == std::wstring::npos) ? std::wstring() : body.substr(colon + 1);

      // 词头：缩进两格，和释义的 6 格缩进拉开层次
      text += L"  " + head + L"\n";
      if (!def.empty()) {
        // 释义按原库里的义项分段（①②③）逐段输出，每段再按 42 字折行
        const size_t kWidth = 42;
        size_t start = 0;
        while (start <= def.size()) {
          size_t nl = def.find(L'\n', start);
          std::wstring para =
              (nl == std::wstring::npos) ? def.substr(start)
                                         : def.substr(start, nl - start);
          // 去掉段首尾空白
          while (!para.empty() && (para.front() == L' ' || para.front() == L'\t'))
            para.erase(para.begin());
          while (!para.empty() && (para.back() == L' ' || para.back() == L'\t'))
            para.pop_back();
          if (!para.empty()) {
            // 折行时别把标点甩到下一行开头（"…研究\n。" 这种很难看）：
            // 到达宽度后，如果下一个字符是收尾标点，就先把它接上再换行。
            const std::wstring kTail = L"，。；：、！？）》」』”’…";
            std::wstring line;
            for (size_t k = 0; k < para.size(); ++k) {
              line.push_back(para[k]);
              if (line.size() >= kWidth) {
                while (k + 1 < para.size() &&
                       kTail.find(para[k + 1]) != std::wstring::npos &&
                       line.size() < kWidth + 3) {
                  line.push_back(para[++k]);
                }
                text += L"      " + line + L"\n";
                line.clear();
              }
            }
            if (!line.empty())
              text += L"      " + line + L"\n";
          }
          if (nl == std::wstring::npos)
            break;
          start = nl + 1;
        }
      }
      text += L"\n";  // 条目之间空一行
    }
    total += shown;
  }
  if (checked == 0) {
    text = L"左边没有勾选任何词典。\n\n点词典名前面的方框勾上要查的词典（可以勾多个），"
           L"或者按左下角「全选」。";
  } else if (total == 0) {
    text += L"以上 " + std::to_wstring(checked) + L" 个词典都没查到「" +
            u8tow(word) + L"」。";
  }

  // 关键：Win32 的 EDIT 控件只认 CRLF，光给 '\n' 不会换行 —— 全挤成一行。
  std::wstring crlf;
  crlf.reserve(text.size() + text.size() / 8);
  for (wchar_t ch : text) {
    if (ch == L'\r')
      continue;
    if (ch == L'\n') {
      crlf.push_back(L'\r');
      crlf.push_back(L'\n');
    } else {
      crlf.push_back(ch);
    }
  }
  // 2026-11-17 用户定案：正文用姑苏行书；结果里含私用区字根字形，
  // 那些区段再单独切回 98WB-2（覆盖字根）。顺序不可颠倒：
  // SetFont → SetWindowText → ApplyRadicalRuns。
  SetFont(ctx->dict_result, MakeDictBodyFont(ctx->font_point));
  SetWindowTextW(ctx->dict_result, crlf.c_str());
  ApplyRichTextSpacing(ctx->dict_result, ctx->font_point);
  ApplyRadicalRuns(ctx->dict_result, ctx->font_point);
}

// 词典窗界面设置见前面的 DictUiCfg 定义

DictUiCfg LoadDictUiCfg() {
  DictUiCfg c;
  std::ifstream in(WPath(DictQueryConfigPath().u8string()), std::ios::binary);
  if (!in)
    return c;
  std::string raw((std::istreambuf_iterator<char>(in)),
                  std::istreambuf_iterator<char>());
  Json root;
  if (!JsonParse(raw, root))
    return c;
  const int f = static_cast<int>(root.Num("font_size", 22));
  c.font = (f >= 9 && f <= 40) ? f : 22;
  const int w = static_cast<int>(root.Num("window_w", 0));
  const int h = static_cast<int>(root.Num("window_h", 0));
  if (w >= 400 && w <= 4000)
    c.w = w;
  if (h >= 300 && h <= 3000)
    c.h = h;
  const int split = static_cast<int>(root.Num("split_w", 240));
  if (split >= 150 && split <= 1200)
    c.split = split;
  const int radw = static_cast<int>(root.Num("radical_w", 640));
  if (radw >= 300 && radw <= 1400)
    c.radical_w = radw;
  const int px = static_cast<int>(root.Num("window_x", -1));
  const int py = static_cast<int>(root.Num("window_y", -1));
  if (px >= 0 && py >= 0) {
    c.x = px;
    c.y = py;
  }
  c.pinned = root.Num("pinned", 0) != 0;
  c.hide_side = root.Num("hide_side", 0) != 0;
  if (const Json* o = root.Find("order"); o && o->type == Json::kArr) {
    for (const Json& it : o->items)
      if (it.type == Json::kStr)
        c.order.push_back(it.text);
  }
  if (const Json* h = root.Find("hidden"); h && h->type == Json::kArr) {
    for (const Json& it : h->items)
      if (it.type == Json::kStr)
        c.hidden.push_back(it.text);
  }
  return c;
}

std::string JsonEscape(const std::string& s) {
  std::string out;
  for (char ch : s) {
    if (ch == '\\' || ch == '"')
      out += '\\';
    out += ch;
  }
  return out;
}

// 写回 dict_query.json（词典列表 + 字号 + 窗口大小 + 顺序）
void SaveDictUiCfg(const DictUiCfg& cfg) {
  std::vector<std::string> dbs = LoadDictDbs();
  if (dbs.empty()) {
    // 没配置过：按当前目录扫描结果落盘，保证 order 有意义
    std::error_code ec;
    const fs::path dir = WeaselUserDataPath() / L"dicts";
    if (fs::is_directory(dir, ec)) {
      for (auto& e : fs::directory_iterator(dir, ec)) {
        const std::string fn = e.path().filename().u8string();
        if (fn.size() > 3 && fn.substr(fn.size() - 3) == ".db")
          dbs.push_back(e.path().u8string());
      }
    }
  }
  std::string out = "{\n  \"font_size\": " + std::to_string(cfg.font) + ",\n";
  if (cfg.w > 0 && cfg.h > 0)
    out += "  \"window_w\": " + std::to_string(cfg.w) +
           ",\n  \"window_h\": " + std::to_string(cfg.h) + ",\n";
  out += "  \"split_w\": " + std::to_string(cfg.split) + ",\n";
  out += "  \"radical_w\": " + std::to_string(cfg.radical_w) + ",\n";
  if (cfg.pinned && cfg.x >= 0 && cfg.y >= 0)
    out += "  \"window_x\": " + std::to_string(cfg.x) +
           ",\n  \"window_y\": " + std::to_string(cfg.y) + ",\n";
  out += std::string("  \"pinned\": ") + (cfg.pinned ? "1" : "0") + ",\n";
  out += std::string("  \"hide_side\": ") + (cfg.hide_side ? "1" : "0") + ",\n";
  out += "  \"hidden\": [";
  for (size_t i = 0; i < cfg.hidden.size(); ++i) {
    if (i)
      out += ", ";
    out += "\"" + JsonEscape(cfg.hidden[i]) + "\"";
  }
  out += "],\n";
  out += "  \"dbs\": [";
  for (size_t i = 0; i < dbs.size(); ++i) {
    if (i)
      out += ", ";
    out += "\"" + JsonEscape(dbs[i]) + "\"";
  }
  out += "],\n  \"order\": [";
  for (size_t i = 0; i < cfg.order.size(); ++i) {
    if (i)
      out += ", ";
    out += "\"" + JsonEscape(cfg.order[i]) + "\"";
  }
  out += "]\n}\n";
  std::ofstream f(WPath(DictQueryConfigPath().u8string()),
                  std::ios::binary | std::ios::trunc);
  if (f) {
    f.write(out.data(), static_cast<std::streamsize>(out.size()));
    f.flush();
  }
  CandidateOpsLog(std::wstring(L"SaveDictUiCfg: ") +
                  (f.good() ? L"ok" : L"FAILED") + L" path=" +
                  DictQueryConfigPath().wstring());
}

// 把字号写回 dict_query.json（词典列表保持不变）。
void SaveDictQueryFont(int font_point) {
  if (font_point < 9 || font_point > 40)
    return;
  std::vector<std::string> dbs = LoadDictDbs();
  std::string out = "{\n  \"font_size\": " + std::to_string(font_point) +
                    ",\n  \"dbs\": [";
  for (size_t i = 0; i < dbs.size(); ++i) {
    if (i)
      out += ", ";
    out += "\"";
    for (char ch : dbs[i]) {
      if (ch == '\\' || ch == '"')
        out += '\\';
      out += ch;
    }
    out += "\"";
  }
  out += "]\n}\n";
  std::ofstream f(WPath(DictQueryConfigPath().u8string()),
                  std::ios::binary | std::ios::trunc);
  if (f)
    f.write(out.data(), static_cast<std::streamsize>(out.size()));
}

// 查词典：把当前高亮候选丢进所有配置好的库里查，结果用弹窗展示。
bool DoDictQuery(const Params& p, const Snapshot& snap) {
  std::vector<std::string> dbs = LoadDictDbs();
  if (dbs.empty()) {
    // 没配置就扫 %APPDATA%\Rime\dicts\*.db —— 让「丢个库进去就能用」成立。
    std::error_code ec;
    const fs::path dir = WeaselUserDataPath() / L"dicts";
    if (fs::is_directory(dir, ec)) {
      for (auto& e : fs::directory_iterator(dir, ec)) {
        const std::string fn = e.path().filename().u8string();
        if (fn.size() > 3 && fn.substr(fn.size() - 3) == ".db")
          dbs.push_back(e.path().u8string());
      }
    }
  }
  // 2026-11-12：面板里点过「移除词典」的，不再参与查询（库文件仍在）。
  {
    DictUiCfg cfg = LoadDictUiCfg();
    if (!cfg.hidden.empty()) {
      std::vector<std::string> kept;
      for (const std::string& db : dbs) {
        bool hidden = false;
        for (const std::string& h : cfg.hidden)
          if (h == db) {
            hidden = true;
            break;
          }
        if (!hidden)
          kept.push_back(db);
      }
      dbs.swap(kept);
    }
  }

  if (dbs.empty()) {
    Notify(L"还没找到词典库。\n\n"
           L"把 .db（SQLite 格式）放进这个目录就行：\n" +
           (WeaselUserDataPath() / L"dicts").wstring() +
           L"\n\n或者用 WeaselDictQuery.exe 添加、保存。");
    return true;
  }

  std::string word;
  if (snap.highlighted >= 0 &&
      snap.highlighted < static_cast<int>(snap.texts.size()))
    word = snap.texts[snap.highlighted];
  else if (!snap.texts.empty())
    word = snap.texts.front();
  if (word.empty()) {
    Notify(L"先输入编码、让候选栏里有词，再按 Ctrl+/ 查词典。");
    return true;
  }
  CandidateOpsLog(L"DoDictQuery: word=" + u8tow(word) + L" dbs=" +
                  std::to_wstring(dbs.size()));

  // 打开查词典对话框：左边勾词典（可多选），右边结果，顶部能改词条和字号。
  // 界面状态（字号 / 窗口大小 / 词典顺序）存在 dict_query.json，下次沿用。
  DictUiCfg ui = LoadDictUiCfg();

  // 按上次拖好的顺序排列，没记录的排在后面
  if (!ui.order.empty()) {
    std::vector<std::string> ordered;
    for (const std::string& want : ui.order) {
      for (const std::string& db : dbs) {
        if (db == want &&
            std::find(ordered.begin(), ordered.end(), db) == ordered.end())
          ordered.push_back(db);
      }
    }
    for (const std::string& db : dbs)
      if (std::find(ordered.begin(), ordered.end(), db) == ordered.end())
        ordered.push_back(db);
    dbs.swap(ordered);
  }

  DialogRequest req;
  req.kind = DialogKind::DictQuery;
  req.title = L"词典反查 · " + u8tow(word);
  req.word = u8tow(word);
  req.font_point = ui.font;
  req.win_w = ui.w;
  req.win_h = ui.h;
  for (const std::string& db : dbs)
    req.dbs.push_back(u8tow(db));

  DialogResult r = RunDialog(req);
  if (r.font_point >= 9 && r.font_point <= 40)
    ui.font = r.font_point;
  if (r.win_w > 400 && r.win_h > 300) {
    ui.w = r.win_w;
    ui.h = r.win_h;
  }
  // 2026-11-13：绝不能用打开面板时读到的旧 ui 直接覆盖写回。
  // 面板里的排序 / 移除词典 / 拖动分栏都会即时 SaveDictUiCfg，
  // 旧 ui 里这些字段还是打开前的快照，一写就把刚排好的顺序抹掉了。
  // 这里只把本次 RunDialog 收集到的字号与窗口尺寸合并到最新配置上。
  DictUiCfg latest = LoadDictUiCfg();
  latest.font = ui.font;
  latest.w = ui.w;
  latest.h = ui.h;
  SaveDictUiCfg(latest);
  return true;
}



}  // namespace

// ---------------------------------------------------------------------------
// 对外接口
// ---------------------------------------------------------------------------

Options LoadOptions() {
  // 每敲一个键都会走到这里，而 config_open("weasel") 要解析一遍 weasel.yaml。
  // 文件不大，但架不住「每个击键一次」，在慢机器上就是肉眼可见的输入延迟。
  // 这里按 1 秒做个小缓存：改完 weasel.yaml 最多 1 秒后生效，够用。
  static Options cached;
  static ULONGLONG cached_at = 0;
  const ULONGLONG now = GetTickCount64();
  if (cached_at != 0 && now - cached_at < 1000)
    return cached;
  cached_at = now;

  Options o;
  RimeApi* api = rime_get_api();
  if (!api)
    return cached = o;
  RimeConfig cfg = {NULL};
  if (!api->config_open("weasel", &cfg))
    return cached = o;

  auto flag = [&](const char* key, bool def) {
    Bool v = False;
    if (api->config_get_bool(&cfg, key, &v))
      return static_cast<bool>(v);
    return def;
  };
  o.enabled = flag("candidate_ops/enabled", o.enabled);
  o.reorder_enabled = flag("candidate_ops/reorder_enabled", o.reorder_enabled);
  o.delete_enabled = flag("candidate_ops/delete_enabled", o.delete_enabled);
  o.add_enabled = flag("candidate_ops/add_enabled", o.add_enabled);
  o.confirm_delete = flag("candidate_ops/confirm_delete", o.confirm_delete);
  o.auto_reload = flag("candidate_ops/auto_reload", o.auto_reload);

  int step = 0;
  if (api->config_get_int(&cfg, "candidate_ops/weight_step", &step) &&
      step > 0 && step <= 100000)
    o.weight_step = step;

  api->config_close(&cfg);
  cached = o;
  return o;
}

// ---------------------------------------------------------------------------
// 延迟部署登记
// ---------------------------------------------------------------------------

namespace {
std::mutex g_pending_mu;
std::string g_pending_schema;
bool g_pending = false;
}  // namespace

void LogLine(const std::wstring& text) {
  CandidateOpsLog(text);
}

void RequestPendingDeploy(const std::string& schema_id) {
  std::lock_guard<std::mutex> lk(g_pending_mu);
  g_pending_schema = schema_id;
  g_pending = true;
  CandidateOpsLog(L"RequestPendingDeploy: schema=" + u8tow(schema_id));
}

bool PeekPendingDeploy(std::string* schema_id) {
  std::lock_guard<std::mutex> lk(g_pending_mu);
  if (schema_id)
    *schema_id = g_pending_schema;
  return g_pending;
}

void ClearPendingDeploy() {
  std::lock_guard<std::mutex> lk(g_pending_mu);
  g_pending = false;
  g_pending_schema.clear();
}

// 调序后「高亮跟到第 N 位」的一次性请求，按会话记。
namespace {
std::mutex g_force_hl_mu;
std::map<RimeSessionId, int> g_force_hl;
}  // namespace

void RequestForceHighlight(RimeSessionId session, int display_index) {
  if (!session)
    return;
  std::lock_guard<std::mutex> lk(g_force_hl_mu);
  g_force_hl[session] = display_index;
}

bool TakeForceHighlight(RimeSessionId session, int* display_index) {
  std::lock_guard<std::mutex> lk(g_force_hl_mu);
  auto it = g_force_hl.find(session);
  if (it == g_force_hl.end())
    return false;
  if (display_index)
    *display_index = it->second;
  g_force_hl.erase(it);
  return true;
}

// 粘性高亮：按会话记住「要让哪个词高亮」，每次生成候选都重新对准。
namespace {
std::mutex g_sticky_mu;
std::map<RimeSessionId, std::string> g_sticky;
}  // namespace

void SetStickyHighlight(RimeSessionId session, const std::string& word) {
  if (!session || word.empty())
    return;
  std::lock_guard<std::mutex> lk(g_sticky_mu);
  g_sticky[session] = word;
}

bool GetStickyHighlight(RimeSessionId session, std::string* word) {
  std::lock_guard<std::mutex> lk(g_sticky_mu);
  auto it = g_sticky.find(session);
  if (it == g_sticky.end())
    return false;
  if (word)
    *word = it->second;
  return true;
}

void ClearStickyHighlight(RimeSessionId session) {
  std::lock_guard<std::mutex> lk(g_sticky_mu);
  g_sticky.erase(session);
}

bool ConsumeClaimedKeyUp(RimeSessionId session, UINT keycode, UINT mask) {
  const int r = claim_detail::Consume(session, keycode, mask);
  if (r == 1) {
    CandidateOpsLog(L"ConsumeClaimedKeyUp: swallow shortcut keyup kc=" +
                    std::to_wstring((unsigned)keycode) + L" release=" +
                    ((mask & ibus::RELEASE_MASK) ? L"1" : L"0"));
    return true;
  }
  if (r < 0)
    CandidateOpsLog(L"ConsumeClaimedKeyUp: stale claim expired, key passed through");
  return false;
}

bool HandleKey(const Params& params) {
  if (!params.session)
    return false;
  const Options opt = LoadOptions();
  if (!opt.enabled)
    return false;
  // 只在按下时处理，抬键不重复触发
  if (params.mask & ibus::RELEASE_MASK)
    return false;

  const bool ctrl = (params.mask & ibus::CONTROL_MASK) != 0;
  if (!ctrl)
    return false;
  const bool shift = (params.mask & ibus::SHIFT_MASK) != 0;
  const bool alt = (params.mask & ibus::ALT_MASK) != 0;

  RimeApi* api = rime_get_api();
  if (!api)
    return false;

  const UINT kc = params.keycode;
  const int raw_digit = DigitFromKeycode(kc);
  const bool is_equals = (kc == L'=' || kc == L'+');
  // Ctrl+/ 查词典；Ctrl+? 就是同一个键加了 Shift，一并接受。
  const bool is_slash = (kc == L'/' || kc == L'?');

  // Ctrl+Alt 组合一律不接管，留给应用 / 系统；
  // 非「数字 / 等号 / 斜杠」白名单键也不接管。
  if (alt)
    return false;
  if (raw_digit < 0 && !is_equals && !is_slash)
    return false;
  CandidateOpsLog(L"HandleKey: ctrl+key kc=" + std::to_wstring((unsigned)kc) +
                  L" raw_digit=" + std::to_wstring(raw_digit) +
                  L" shift=" + (shift ? L"1" : L"0") +
                  L" equals=" + (is_equals ? L"1" : L"0"));

  // 快照必须在当前线程取：session 只在 ProcessKeyEvent 这次调用里保证有效，
  // 后面的活儿全丢到后台，别把 RimeSessionId 带过去。
  Snapshot snap;
  if (!TakeSnapshot(api, params.session, snap)) {
    // 没有候选可操作，把键还给 librime。
    CandidateOpsLog(
        L"HandleKey: TakeSnapshot failed (no candidates on screen?)");
    return false;
  }
  CandidateOpsLog(L"HandleKey: snapshot candidates=" +
                  std::to_wstring(snap.texts.size()) + L" highlighted=" +
                  std::to_wstring(snap.highlighted));
  const std::string schema_id = CurrentSchema(api, params.session);

  OpKind kind;
  int pos = 0;

  if (is_slash) {
    // Ctrl+/ （Ctrl+? 是同键加 Shift）→ 用外部 SQLite 词典库查当前候选
    kind = OpKind::DictQuery;
  } else if (is_equals) {
    if (!opt.add_enabled)
      return false;
    kind = OpKind::Add;
  } else {
    // Ctrl+0 视作「第 10 个」
    pos = (raw_digit == 0) ? 10 : raw_digit;
    // 2026-12-03 修「造的词删不掉」：越界检查必须用【显示顺序】（含 Action::Add
    // 虚拟词），不能用 snap.texts.size()（只含 RIME 原始候选）。
    // 造的词只在覆盖库里、不在 ctx.menu，n<=0 时靠 RimeWithWeasel.cpp:1426-1468
    // 单独渲染出来；旧判据会把它的 Ctrl+Shift+数字 在进 DoDelete 之前就 return false，
    // 于是「原词库词能删、造的词删不掉」。DoDelete 内部也用 DisplayOrderViews，
    // 两处口径一致，一处改动同时覆盖两类词。
    {
      const auto disp_for_bound =
          DisplayOrderViews(schema_id, snap.texts, ExtractCode(snap.input));
      if (pos < 1 || pos > static_cast<int>(disp_for_bound.size()))
        return false;  // 没有这么多候选（含虚拟词），还给 librime / 应用程序
    }
    if (shift) {
      if (!opt.delete_enabled)
        return false;
      kind = OpKind::Delete;
    } else {
      if (!opt.reorder_enabled)
        return false;
      kind = OpKind::Reorder;
    }
  }

  // 删除 / 调序只是往覆盖数据库写一条记录：微秒级、不重新部署、不解析码表、
  // 也不弹「需要输入文字」的窗口。因此直接在**当前（主）线程**同步做完。
  //
  // 为什么必须同步在主线程做：
  //   librime 的 API（get_context / get_option / deploy 之外的一大票同步读）
  //   不是线程安全的，只能在拥有该 session 的线程上调用。早先的版本把删/调序
  //   丢到后台线程、再由后台线程调 _UpdateUI → rime_api->get_context()，
  //   属于跨线程未定义行为，刷新会静默失败，表现为「调整候选完全没效果」。
  //   现在同步写完数据库就返回，ProcessKeyEvent 紧接着的 _UpdateUI 会在主线程
  //   读到刚写入的覆盖记录并立刻重画候选。
  if (kind == OpKind::Delete) {
    CandidateOpsLog(L"HandleKey: Delete pos=" + std::to_wstring(pos) +
                    L" schema=" + u8tow(schema_id));
    DoDelete(params, opt, schema_id, snap, pos);
    ClaimShortcut(params.session, kc);  // 抬键由 ConsumeClaimedKeyUp 吞掉
    return true;
  }
  if (kind == OpKind::Reorder) {
    CandidateOpsLog(L"HandleKey: Reorder pos=" + std::to_wstring(pos) +
                    L" from=" + std::to_wstring(snap.highlighted) +
                    L" schema=" + u8tow(schema_id));
    DoReorder(params, opt, schema_id, snap, pos);
    ClaimShortcut(params.session, kc);  // 抬键由 ConsumeClaimedKeyUp 吞掉
    return true;
  }

  // 其余操作（新增候选要重部署）仍走后台线程。
  // 已经有操作在跑（弹窗多半还开着），别再接管，直接放行给 librime。
  {
    bool expected = false;
    if (!g_busy.compare_exchange_strong(expected, true))
      return false;
  }

  // 真正的活儿（解析码表链 / 查词 / 弹窗 / 落盘 / 重新部署）走后台线程，
  // 这里立刻返回，让调用方把按键响应当场发回去。
  //
  // 为什么必须异步：
  //   1) 主码表 37 万行，同步解析会把处理击键的线程卡住一两秒；
  //   2) 弹窗打开后用户要往输入框里打中文，这次击键的路径是
  //      「输入法前端（在本进程里） → IPC → 服务端」。若服务端线程正阻塞在
  //      「等弹窗返回」上，这次击键永远等不到应答 —— 中文就打不进去。
  //      这不是输入法坏了，是把自己锁死了。
  Params worker_params = params;
  worker_params.session = 0;  // 会话句柄别带进后台
  // 注意：reload_requested 不能指向这里的局部变量 —— 本函数马上就返回了，
  // 指针会悬空。它由 RunOperationAsync 在自己的栈帧上设置，
  // 而 Do* 是在那个栈帧里同步跑完的，所以安全。
  worker_params.reload_requested = nullptr;
  try {
    std::thread worker(RunOperationAsync, worker_params, opt, schema_id,
                       snap.input, snap.texts, snap.highlighted, kind, pos);
    worker.detach();
  } catch (...) {
    g_busy.store(false);
    return false;
  }
  ClaimShortcut(params.session, kc);  // 抬键由 ConsumeClaimedKeyUp 吞掉
  return true;
}

// 把「删除」记录真正从码表文件里删掉。
//
// 渲染层的删除只是隐藏（数据库里记一条 Delete），码表本身没变 —— 这样撤销快，
// 但换台电脑、或把词库导出给别人时，被删的词又会冒出来。
// 重新部署时调用这个函数，把码表里对应的行物理删掉，两边就一致了。
int PurgeDeletedFromDicts(const std::string& schema_id) {
  if (schema_id.empty())
    return 0;
  std::wstring err;
  const std::vector<std::wstring> chain = ResolveDictChain(schema_id, &err);
  if (chain.empty()) {
    CandidateOpsLog(L"PurgeDeleted: 找不到码表链 " + err);
    return 0;
  }

  std::unordered_set<std::string> del;
  auto recs = candidate_overrides::OverrideDBInstance().QuerySchema(schema_id);
  for (const auto& r : recs) {
    if (r.action == candidate_overrides::Action::Delete)
      del.insert(r.text);
  }
  if (del.empty())
    return 0;

  int removed_total = 0;
  for (const std::wstring& file : chain) {
    std::ifstream in(file, std::ios::binary);
    if (!in)
      continue;
    std::string raw((std::istreambuf_iterator<char>(in)),
                    std::istreambuf_iterator<char>());
    in.close();

    // 按行切，保留原始换行符
    std::vector<std::string> lines;
    {
      size_t pos = 0;
      while (pos <= raw.size()) {
        size_t nl = raw.find('\n', pos);
        if (nl == std::string::npos) {
          if (pos < raw.size())
            lines.push_back(raw.substr(pos));
          break;
        }
        lines.push_back(raw.substr(pos, nl - pos + 1));
        pos = nl + 1;
      }
    }

    bool in_body = false;
    int removed = 0;
    std::vector<std::string> out;
    out.reserve(lines.size());
    for (const std::string& line : lines) {
      std::string body = line;
      while (!body.empty() && (body.back() == '\n' || body.back() == '\r'))
        body.pop_back();
      if (!in_body) {
        if (body == "...")
          in_body = true;
        out.push_back(line);
        continue;
      }
      if (body.empty() || body[0] == '#') {
        out.push_back(line);
        continue;
      }
      const size_t tab = body.find('\t');
      if (tab == std::string::npos) {
        out.push_back(line);
        continue;
      }
      const size_t tab2 = body.find('\t', tab + 1);
      const std::string text =
          (tab2 == std::string::npos) ? body.substr(tab + 1)
                                      : body.substr(tab + 1, tab2 - tab - 1);
      if (del.count(text)) {
        ++removed;
        continue;
      }
      out.push_back(line);
    }

    if (removed > 0) {
      const std::wstring bak = file + L".bak-purge";
      CopyFileW(file.c_str(), bak.c_str(), FALSE);
      std::ofstream o(file, std::ios::binary | std::ios::trunc);
      if (o) {
        for (const std::string& l : out)
          o.write(l.data(), static_cast<std::streamsize>(l.size()));
      }
      removed_total += removed;
      CandidateOpsLog(L"PurgeDeleted: " + std::wstring(file) + L" 删除 " +
                      std::to_wstring(removed) + L" 行");
    }
  }

  if (removed_total > 0) {
    // 已经落盘了，删除记录留着也没用；清掉免得每次部署都再扫一遍。
    for (const auto& r : recs) {
      if (r.action == candidate_overrides::Action::Delete)
        candidate_overrides::OverrideDBInstance().Remove(r.schema_id, r.text,
                                                         r.code);
    }
    candidate_overrides::OverrideDBInstance().Save();
    CandidateOpsLog(L"PurgeDeleted: 共删除 " + std::to_wstring(removed_total) +
                    L" 行，删除记录已清理");
  }
  return removed_total;
}

void RunOperationAsync(const Params& p,
                       const Options& opt,
                       const std::string& schema_id,
                       const std::string& input,
                       const std::vector<std::string>& texts,
                       int highlighted,
                       OpKind kind,
                       int digit) {
  Snapshot snap;
  snap.input = input;
  snap.texts = texts;
  snap.highlighted = highlighted;

  // 保证退出时一定把重入锁放开（包括中途抛异常的情况）
  struct BusyGuard {
    ~BusyGuard() { g_busy.store(false); }
  } guard;

  // Do* 会把「需要重新部署」记到这个变量上，它必须在**本函数**的栈帧里，
  // 因为 Do* 是同步跑完才返回的。
  Params local = p;
  bool reload_needed = false;
  local.reload_requested = &reload_needed;

  switch (kind) {
    case OpKind::Delete:
      DoDelete(local, opt, schema_id, snap, digit);
      break;
    case OpKind::Reorder:
      DoReorder(local, opt, schema_id, snap, digit);
      break;
    case OpKind::Add:
      DoAdd(local, opt, schema_id, snap);
      break;
    case OpKind::DictQuery:
      DoDictQuery(local, snap);
      break;
    default:
      return;
  }

  // 走到这里已经在后台线程上，且调用方早就把响应发回客户端了。
  //   * 删除 / 调序已改为在 HandleKey 主线程同步完成，不会再走到这里。
  //   * 加词会改码表，需要重新部署并让调用方清掉缓存的会话。
  if (reload_needed && p.reload) {
    p.reload();
    if (p.reload_done)
      p.reload_done();
  }
}

// ---------------------------------------------------------------------------
// 加词：请求登记 / 取走 / 结果写库（2026-11-17 架构改造）
//
// 必须放在匿名 namespace 之外 —— 服务端 RimeWithWeasel.cpp 要跨 TU 调用。
//
// 旧做法在服务端进程里 RunDialog 弹窗，用 future.wait_for(10min) 同步阻塞了
// 处理按键的线程；用户在框里打中文时按键要经 前端→IPC→服务端 才能出字，
// 而服务端正卡着等弹窗返回 —— 中文永远打不进去（死锁）。
// 现在服务端只登记默认值，随 UI 响应带给前端（ctx.addword），
// 由前端在宿主进程弹窗（输入法天然可用），填完回传 ADD_WORD_COMMIT。
// ---------------------------------------------------------------------------
static std::wstring g_add_word = L"";
static std::wstring g_add_code = L"";
static std::wstring g_add_weight = L"";
static std::string g_add_schema = "";
static bool g_add_pending = false;

void RequestAddWord(const std::wstring& word,
                    const std::wstring& code,
                    const std::wstring& weight,
                    const std::string& schema_id) {
  g_add_word = word;
  g_add_code = code;
  g_add_weight = weight;
  g_add_schema = schema_id;
  g_add_pending = true;
}

bool ConsumeAddWord(std::wstring* word,
                    std::wstring* code,
                    std::wstring* weight,
                    std::string* schema_id) {
  if (!g_add_pending)
    return false;
  if (word)
    *word = g_add_word;
  if (code)
    *code = g_add_code;
  if (weight)
    *weight = g_add_weight;
  if (schema_id)
    *schema_id = g_add_schema;
  g_add_pending = false;
  g_add_word.clear();
  g_add_code.clear();
  g_add_weight.clear();
  return true;
}

// 按词条生成五笔编码（前端加词框实时用）。内部实现是匿名 namespace 里的
// MakeWubiCode，这里包一层供跨 TU 调用。
std::wstring MakeWubiCodeForWord(const std::wstring& word) {
  return MakeWubiCode(word);
}

bool ApplyAddWordResult(const std::string& schema_id,
                        const std::string& word_in,
                        const std::string& code_in,
                        int weight) {
  auto trim = [](std::string s) {
    size_t b = 0, e = s.size();
    while (b < e && (unsigned char)s[b] <= ' ')
      ++b;
    while (e > b && (unsigned char)s[e - 1] <= ' ')
      --e;
    return s.substr(b, e - b);
  };
  std::string word = trim(word_in);
  std::string code = trim(code_in);
  if (word.empty() || code.empty()) {
    CandidateOpsLog(L"ApplyAddWord: 词条或编码为空，放弃");
    return false;
  }
  for (char& ch : code)
    if (ch >= 'A' && ch <= 'Z')
      ch = static_cast<char>(ch - 'A' + 'a');

  std::wstring err;
  std::vector<std::wstring> chain = ResolveDictChain(schema_id, &err);
  if (chain.empty())
    return false;
  if (!LookupWord(chain, word, code).empty()) {
    if (ClearDeleteRecords(schema_id, word)) {
      CandidateOpsLog(L"ApplyAddWord: 「" + u8tow(word) + L"」恢复显示");
      return true;
    }
    CandidateOpsLog(L"ApplyAddWord: 「" + u8tow(word) + L"」已存在");
    return true;
  }

  candidate_overrides::Record rec;
  rec.schema_id = schema_id;
  rec.text = word;
  rec.code = code;
  rec.action = candidate_overrides::Action::Add;
  rec.weight = weight;
  rec.ts = static_cast<int64_t>(time(nullptr));
  candidate_overrides::OverrideDBInstance().Put(rec);
  candidate_overrides::OverrideDBInstance().Save();
  ClearDeleteRecords(schema_id, word);
  CandidateOpsLog(L"ApplyAddWord: db insert [" + u8tow(word) + L"] code=" +
                  u8tow(code) + L" weight=" + std::to_wstring(weight));
  return true;
}

// ---------------------------------------------------------------------------
// 独立词典反查进程入口（2026-12-06）
//
// Rust 服务端接管后，Ctrl+/ 不能再在服务端进程里弹对话框（会阻塞 IPC），
// 改为拉起 WeaselDictQuery.exe 调用本函数。逻辑与 DoDictQuery 完全同源：
// 同一份 LoadDictDbs / LoadDictUiCfg / RunDialog / SaveDictUiCfg，
// 只是词条由命令行传进来而不是从候选快照取。这样勾选/排序/字号/窗口
// 记忆/Freewb 私有库解码/字根拆分置顶全部原样保留。
void ShowDictQueryDialog(const std::wstring& word) {
  std::vector<std::string> dbs = LoadDictDbs();
  if (dbs.empty()) {
    std::error_code ec;
    const fs::path dir = WeaselUserDataPath() / L"dicts";
    if (fs::is_directory(dir, ec)) {
      for (auto& e : fs::directory_iterator(dir, ec)) {
        const std::string fn = e.path().filename().u8string();
        if (fn.size() > 3 && fn.substr(fn.size() - 3) == ".db")
          dbs.push_back(e.path().u8string());
      }
    }
  }
  DictUiCfg cfg = LoadDictUiCfg();
  if (!cfg.hidden.empty()) {
    std::vector<std::string> kept;
    for (const std::string& db : dbs) {
      if (std::find(cfg.hidden.begin(), cfg.hidden.end(), db) == cfg.hidden.end())
        kept.push_back(db);
    }
    dbs.swap(kept);
  }
  if (!cfg.order.empty()) {
    std::vector<std::string> ordered;
    for (const std::string& want : cfg.order) {
      for (const std::string& db : dbs) {
        if (db == want &&
            std::find(ordered.begin(), ordered.end(), db) == ordered.end())
          ordered.push_back(db);
      }
    }
    for (const std::string& db : dbs)
      if (std::find(ordered.begin(), ordered.end(), db) == ordered.end())
        ordered.push_back(db);
    dbs.swap(ordered);
  }

  // 2026-12-07：命令行 lpCmdLine 常带尾空格（如 "可能 "），会让整词编码
  // PhraseCodeFromRust 返回空、词典也查不到。入口处统一 trim。
  std::wstring clean_word = word;
  {
    auto ws = [](wchar_t c) { return c == L' ' || c == L'\t' || c == L'\r' || c == L'\n'; };
    size_t b = 0, e = clean_word.size();
    while (b < e && ws(clean_word[b])) ++b;
    while (e > b && ws(clean_word[e - 1])) --e;
    clean_word = clean_word.substr(b, e - b);
  }
  DialogRequest req;
  req.kind = DialogKind::DictQuery;
  req.title = L"词典反查";
  req.word = clean_word;
  req.font_point = cfg.font;
  req.win_w = cfg.w;
  req.win_h = cfg.h;
  for (const std::string& db : dbs)
    req.dbs.push_back(u8tow(db));

  // 对话框内部自读 LoadDictUiCfg() 拿 split/位置/pinned/hide_side，
  // 按钮改动（排序/隐藏/分栏拖动）也会自己 SaveDictUiCfg 落盘。
  // 这里只按原 DoDictQuery 的口径合并字号与窗口尺寸。
  DialogResult r = RunDialog(req);
  if (r.font_point >= 9 && r.font_point <= 40)
    cfg.font = r.font_point;
  if (r.win_w > 400 && r.win_h > 300) {
    cfg.w = r.win_w;
    cfg.h = r.win_h;
  }
  DictUiCfg latest = LoadDictUiCfg();
  latest.font = cfg.font;
  latest.w = cfg.w;
  latest.h = cfg.h;
  SaveDictUiCfg(latest);
}


}  // namespace candidate_ops
