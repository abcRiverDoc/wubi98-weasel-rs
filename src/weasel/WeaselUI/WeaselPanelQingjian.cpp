// ============================================================================
// 青简渲染试验分支（WEASEL_BITMAP_BACKEND）。
// 这是 WeaselPanel.cpp 的独立副本，只在 build_ws_qingjian.sh 里被编译；
// 原 WeaselPanel.cpp 保持逐字节不变，以保证默认（GPU D2D）构建完全等价。
// 本 TU 用 WS_EX_LAYERED + UpdateLayeredWindow 分层窗口呈现 CPU 位图，
// D2D 实例仅保留用于 DPI / 字体测量 / Layout 矩形计算，绝不 AttachWindow。
// ============================================================================
#ifndef WEASEL_BITMAP_BACKEND
#error "WeaselPanelQingjian.cpp 只能在 WEASEL_BITMAP_BACKEND 构建中编译"
#endif

#include "WeaselPanel.h"

namespace weasel {
// 见 WeaselPanel.h 说明：跨模块（TSF 统计 → WeaselUI 绘制）共享这一个值。
int g_typing_wpm = 0;
int g_typing_wpm_current = 0;
}  // namespace weasel
#include "FullScreenLayout.h"
#include <fstream>
#include <vector>
#include <cstdlib>
#include <cstring>
#include <shlobj.h>
#include <iterator>
#include <unordered_map>
#include <vector>

// ---------------------------------------------------------------- 悬停显示编码（A3）
//
// 2026-11-20（用户要求 A3）：鼠标停在候选上时，把该候选的**注解区**临时换成它的
// 五笔编码 —— 不额外开窗、也不改窗口高度。分层窗改尺寸会触发整帧重建，
// 那样每移一次鼠标都要重排版，代价远大于收益。
//
// 数据来自 `98单字.txt`（3 万条「字<TAB>全码」），与造词功能共用同一份文件。
// **只对单字生效**：多字词的编码要按构词规则拼（服务端 `MakeWubiCode`），
// 前端再实现一遍不划算 —— 多字词本来就能整词上屏，编码意义不大。
static const std::unordered_map<std::wstring, std::wstring>& HoverCodeTable() {
  static std::unordered_map<std::wstring, std::wstring> table;
  static bool loaded = false;
  if (loaded)
    return table;

  // 前端（WeaselUI）不链接 WeaselUtility.cpp，用不了 WeaselUserDataPath()；
  // 这里直接取 %APPDATA%\Rime（98单字.txt 就部署在那儿）。
  // 前端（WeaselUI）不链接 WeaselUtility.cpp，用不了 WeaselUserDataPath()，
  // 所以自己拼路径。**实测 98单字.txt 在安装目录的 data\ 下**（不是 %APPDATA%\Rime ——
  // 上一版按后者找，表永远是空，用户报「悬停没反应」就是这个原因）。
  std::vector<std::wstring> paths;
  {
    wchar_t self[MAX_PATH] = {0};
    HMODULE hm = nullptr;
    if (GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS |
                               GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                           reinterpret_cast<LPCWSTR>(&HoverCodeTable), &hm) &&
        GetModuleFileNameW(hm, self, MAX_PATH)) {
      std::wstring dir(self);
      const size_t slash = dir.find_last_of(L'\\');
      if (slash != std::wstring::npos) {
        dir = dir.substr(0, slash + 1);
        paths.push_back(dir + L"data\\98单字.txt");
        paths.push_back(dir + L"98单字.txt");
      }
    }
    wchar_t appdata[MAX_PATH] = {0};
    if (SUCCEEDED(SHGetFolderPathW(nullptr, CSIDL_APPDATA, nullptr, 0,
                                   appdata))) {
      std::wstring base(appdata);
      base += L"\\Rime\\";
      paths.push_back(base + L"98单字.txt");
      paths.push_back(base + L"dicts\\98单字.txt");
    }
  }

  for (const std::wstring& path : paths) {
    std::ifstream in(path, std::ios::binary);
    if (!in)
      continue;
    std::string raw((std::istreambuf_iterator<char>(in)),
                    std::istreambuf_iterator<char>());
    if (raw.size() < 3)
      continue;
    // UTF-16LE（可能带 BOM）
    std::wstring w;
    const size_t start = (raw.size() >= 2 && (unsigned char)raw[0] == 0xFF &&
                          (unsigned char)raw[1] == 0xFE)
                             ? 2
                             : 0;
    for (size_t i = start; i + 1 < raw.size(); i += 2)
      w.push_back((wchar_t)((unsigned char)raw[i] |
                            ((unsigned char)raw[i + 1] << 8)));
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
      table.emplace(line.substr(0, tab), line.substr(tab + 1));
    }
  }
  loaded = !table.empty();
  return table;
}

static std::wstring HoverCodeOf(const std::wstring& text) {
  if (text.size() != 1)
    return std::wstring();
  const auto& table = HoverCodeTable();
  auto it = table.find(text);
  return it == table.end() ? std::wstring() : it->second;
}
#include "HorizontalLayout.h"
#include "VHorizontalLayout.h"
#include "VerticalLayout.h"
#include "BitmapRenderer.h"
#include <algorithm>
#include <filesystem>
#include <map>
#include <memory>
#include <vector>
#include <resource.h>
#include <windowsx.h>
#include <wrl/client.h>

namespace fs = std::filesystem;

using namespace weasel;

#define DPI_SCALE(t) (int)(t * m_pD2D->m_dpiScaleLayout)
#define COLORTRANSPARENT(color) ((color & 0xff000000) == 0)
#define COLORNOTTRANSPARENT(color) ((color & 0xff000000) != 0)
#define TRANS_COLOR 0x00000000
#define HALF_ALPHA_COLOR(color) \
  ((((color & 0xff000000) >> 25) & 0xff) << 24) | (color & 0x00ffffff)

// 2026-11-08 视觉改版：第一候选正文的淡黄色。0xAABBGGRR => RGB(245,230,168)。
// 只作用于高亮的第一候选「正文」；label / 注释 / 预编辑编码保持原色。
constexpr uint32_t kFirstCandidatePaleYellow = 0xFFA8E6F5u;
// QingjianFirstBlue (2026-11-09): ABGR for a clear sky blue RGB(100,190,255).
constexpr uint32_t kFirstCandidateBlue = 0xFFFFBE64u;

// 2026-11-08「自适应胶囊」：用真实 HFONT 量出文字宽度，避免每颗候选球
// 都被 Layout 的整行矩形拉成一条长底板。只在 sphere 档调用。
//
// QingjianMeasureCache (2026-11-10, direction 4): 字号拟合与绘制会多次测量
// 同一个 (HFONT, 文本) 组合。缓存只保存测量结果，命中时跳过 GDI 调用，
// 返回值逐字节不变 ⇒ 绘制结果逐像素不变。HFONT 由跨帧字体缓存持有、
// 不会被调用方销毁（b9w）；key 带 HFONT，字体一变自然失效。硬上限 2048
// 条，超过即整表清空，避免候选文本种类长期累积（有界缓存）。
struct QingjianMeasureKey {
  HFONT font;
  std::wstring text;
  bool operator<(const QingjianMeasureKey& o) const {
    if (font != o.font)
      return font < o.font;
    return text < o.text;
  }
};
static std::map<QingjianMeasureKey, int>& QingjianMeasureCache(int kind) {
  static std::map<QingjianMeasureKey, int> extentCache;
  static std::map<QingjianMeasureKey, int> drawTextCache;
  std::map<QingjianMeasureKey, int>& cache =
      (kind == 0) ? extentCache : drawTextCache;
  if (cache.size() > 2048)
    cache.clear();
  return cache;
}

static int MeasureQingjianText(HFONT font, const std::wstring& s) {
  if (!font || s.empty())
    return 0;
  QingjianMeasureKey key = {font, s};
  std::map<QingjianMeasureKey, int>& cache = QingjianMeasureCache(0);
  auto hit = cache.find(key);
  if (hit != cache.end())
    return hit->second;
  HDC dc = GetDC(nullptr);
  HFONT old = static_cast<HFONT>(SelectObject(dc, font));
  SIZE sz = {0, 0};
  GetTextExtentPoint32W(dc, s.c_str(), static_cast<int>(s.size()), &sz);
  SelectObject(dc, old);
  ReleaseDC(nullptr, dc);
  cache[key] = sz.cx;
  return sz.cx;
}

// QingjianCommentFit (2026-11-09): DrawTextGdi() renders with DrawTextW into
// a temporary DIB exactly as wide as the rect. GetTextExtentPoint32W() omits
// glyph overhang, so the trailing pinyin / radical of a long comment was
// clipped. Measure with the SAME DrawTextW flags (DT_CALCRECT) instead.
static int MeasureQingjianDrawText(HFONT font, const std::wstring& s) {
  if (!font || s.empty())
    return 0;
  QingjianMeasureKey key = {font, s};
  std::map<QingjianMeasureKey, int>& cache = QingjianMeasureCache(1);
  auto hit = cache.find(key);
  if (hit != cache.end())
    return hit->second;
  HDC dc = GetDC(nullptr);
  HFONT old = static_cast<HFONT>(SelectObject(dc, font));
  RECT rc = {0, 0, 4096, 4096};
  DrawTextW(dc, s.c_str(), static_cast<int>(s.size()), &rc,
            DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX | DT_CALCRECT);
  SelectObject(dc, old);
  ReleaseDC(nullptr, dc);
  const int width = rc.right - rc.left;
  cache[key] = width;
  return width;
}

// QingjianAdaptiveGapV3 (2026-11-09, 实机截图): 候选球四周间距此前全是
// 写死的 9/4/4/12/24/40 像素, 与字号、球径完全无关; 列步进还沿用
// HorizontalLayout 的 cellW (给整行胶囊准备的 200+px 槽宽)。结果就是
// 三颗小球被摊到整屏宽、两排之间能塞进半个记事本。
// 现在 shadow / gapX / gapY / pad / edge 全部按「球直径」按比例推出,
// 并夹紧在很小的上限内 —— 字号再大也不会把间距同比放大。
struct QingjianGap {
  int shadow = 0;  // 球体阴影预留 (每侧)
  int gapX = 0;    // 球与球的水平净间距
  int gapY = 0;    // 行与行的垂直净间距
  int pad = 0;     // 球内文字边距
  int edge = 0;    // 球组与窗口边缘留白
  int extra = 0;   // 字形下缘补偿
  int pitchExtra() const { return 2 * shadow + gapY; }
};

// 名义球直径: 只依赖字号 / DPI, 不依赖布局结果, 避免几何循环依赖。
static int QingjianNominalSide(int fontPoint, float dpiScale, float dpiY) {
  const int basePx = static_cast<int>(fontPoint * dpiY / 72.0f);
  const int pad = (std::max)(2, (std::min)(6, basePx * 3 / 100));
  return basePx + 2 * pad + static_cast<int>(8 * dpiScale);
}

static QingjianGap QingjianGapOf(int side, float dpiScale) {
  const int s = (std::max)(1, side);
  auto cap = [dpiScale](int v, int lo, int hi) {
    return (std::max)(static_cast<int>(lo * dpiScale),
                      (std::min)(static_cast<int>(hi * dpiScale), v));
  };
  QingjianGap g;
  // **2026-11-26 用户「直接让两个球形相切排列」**：水平净间距归零。
  // 原来 14% 球径（4~20px），球之间明显有缝。
  g.shadow = cap(s * 4 / 100, 2, 6);   // 4% 球径, 2~6px
  g.gapX = 0;                          // 相切
  g.gapY = cap(s * 8 / 100, 3, 12);    // 行距略留，避免两行球视觉粘连
  g.pad = cap(s * 3 / 100, 2, 6);
  g.edge = cap(s * 6 / 100, 3, 12);
  g.extra = static_cast<int>(2 * dpiScale);
  return g;
}

// QingjianSingleCandidateBoost (2026-11-10, user request): 只有一个候选时
// 把基准字号放大 20%, 让唯一的词更醒目。球径 / 窗口宽高 / 正文基准字号
// 全部取自同一个有效值, 否则字放大后会被圆裁掉或造成窗口高度错位。
// 非 sphere 档保持原样。
static int QingjianEffectivePoint(int fontPoint, int count, int lighting) {
  const int base = fontPoint > 0 ? fontPoint : 36;
  if (lighting != 3 || count != 1)
    return base;
  return base * 6 / 5;
}

// QingjianWindowFit (2026-11-09): the same-row push (shadow 9 + scheme-1 gap
// 4) accumulates per row. Widen the layered window and its DIB by that amount
// plus a margin, so the rightmost ball stays inside WITHOUT being clamped
// back onto its neighbour (which had removed the inter-ball gap again).
template <typename GetTop>
static int QingjianExtraWidth(int count, int lighting, float dpiScale,
                              float dpiY, int fontPoint, int contentCx,
                              GetTop getTop) {
  if (lighting != 3 || count <= 0)
    return 0;
  // QingjianDpiFit: the grouped layout puts at most 3 balls on a row, so
  // the widest row is min(3, count). Layout's own row grouping does NOT
  // match ours (it may put every candidate on one row); using it made the
  // window widening depend on host/DPI and desynchronise from the column
  // width in DoPaintBitmap. Both now use the SAME layoutCols expression.
  const int maxCols = (std::min)(3, (std::max)(1, count));
  (void)getTop;
  const int side = QingjianNominalSide(fontPoint, dpiScale, dpiY);
  const QingjianGap g = QingjianGapOf(side, dpiScale);
  // QingjianAdaptiveGapV3: 按最宽的胶囊 (1.7 倍球径) 估算真实需求,
  // 只有真的超出 layout 内容宽才把窗口撑宽; 不再无条件加空带。
  const int unitW = side * 17 / 10;
  const int needed = maxCols * unitW + (maxCols - 1) * g.gapX +
                     2 * g.shadow + 2 * g.edge;
  return (std::max)(0, needed - contentCx);
}

// QingjianAdaptiveBall (2026-11-09; 2026-11-10 定案): sphere 档把候选排成
// 每行最多 3 个等大正圆, 长词在圆内折行(最多 3 行); 字太小 / 极长 / 需要
// 4 行以上才塞得下的候选回退横胶囊。
// HorizontalLayout 只给出「一行」
// 的 content.cy, 过去却要拿它容纳 ceil(n/3) 行, 于是 rowPitch 被压扁
// (字变小), 或窗口偏高时行间出现巨大空带。这里按真实行数 + 字号推算
// 分层窗口该有的高度, _ResizeWindow 与 DoPaintBitmap 必须用同一个值。
// QingjianEqualCircle (2026-11-10 最终定案): 候选默认进等大正圆, 长词靠
// 折行(最多 3 行) + 适当缩字号塞进圆内, 不要求字号一致。但若折行后字号
// 仍低于可读下限, 就放弃正圆回退横胶囊 (用户「字太小没法看清就用长条」)。
// 判定是纯预测函数, 窗口高度计算与实际球排布共用, 避免几何错位。
//   * 手机号 11 位 -> 强制等大圆 + 3/4/4 三段 (用户明确要求)
//   * 预测字号 >= 28% 基准 -> 等大正圆, 逐行换色 (3 行以内保留)
//   * 预测字号 <  28% 基准 -> 横胶囊, 用宽度换可读字号
//   * 需要 4 行以上才塞得下 -> 横胶囊 (用户「最多三行可以保留」)
//   * 视觉宽度 >24       -> 横胶囊 (极端超长兜底)
static const int kQingjianMaxLines = 3;
static const double kQingjianMinPointRatio = 0.28;
// QingjianReversePriority (2026-11-11 用户定案): 反查注释的字号硬下限。
// 旧算法是「正文 45%，再按 60% 宽一路缩」，长编码实测掉到 7pt（约 9px 高），
// 用户两次反馈「反查字体太小、看不清」。注释从此不再参与宽度拟合：宽度不够
// 交给分段 / 折行 / 省略号，字号最少保住这个值。
// 2026-11-21（用户再报「字根部分看不清」）：下限 18 -> 22pt。98WB 字根是
// 私用区字形，笔画密，18pt 实测偏糊；22pt 保住笔画辨识度。宽度不够仍走
// 分段 / 省略号，不会因放大而溢出球边界（DrawTextGdi 硬裁剪）。
static const int kQingjianCmtMinPoint = 22;
static bool QingjianNeedsCapsule(const std::wstring& s);

template <typename GetStr>
static int QingjianGroupedRows(int count, GetStr getStr) {
  int circles = 0, capsules = 0;
  for (int i = 0; i < count; ++i)
    (QingjianNeedsCapsule(getStr(i)) ? capsules : circles)++;
  return (std::max)(1, (circles + 2) / 3 + (capsules + 2) / 3);
}

template <typename GetLen>
static int QingjianGroupedHeight(int count,
                                 int lighting,
                                 float dpiScale,
                                 float dpiY,
                                 int fontPoint,
                                 int originY,
                                 int layoutCy,
                                 GetLen getLen) {
  if (lighting != 3 || count <= 0)
    return layoutCy;
  const int rows = QingjianGroupedRows(count, getLen);
  // QingjianStableSize: ONE nominal diameter for 1..N candidates, so the
  // window never resizes while typing. Long text wraps inside the ball.
  const int side = QingjianNominalSide(fontPoint, dpiScale, dpiY);
  const QingjianGap g = QingjianGapOf(side, dpiScale);
  const int pitch = side + g.pitchExtra();
  // QingjianAdaptiveGapV3: 旧实现用 max(layoutCy, needed), layoutCy 是
  // HorizontalLayout 给单行候选 (甚至 max_height) 算的高度, 多排时窗口被
  // 撑得老高、球却只占顶部一小块 —— 截图里「两排之间能放下记事本」就是
  // 这么来的。现在严格按球组实际高度收缩, originY 之前的输入码区照常保留。
  const int needed = originY + rows * pitch + g.edge;
  return (std::max)(originY + pitch + g.edge, needed);
}

// QingjianPhoneSplit (2026-11-10): 11 位数字候选按 3/4/4 固定分段,
// 例如 00000000000 -> "000" / "0000" / "0000"。只在 sphere 分组档的
// 显示层切分, 上屏仍是完整号码, 不动词库 / schema / 提交行为。
// 2026-11-10 21:10: 允许数字之间夹空格 / 连字符 (用户常见写法), 只抽数字
// 判定, 避免 "000 0000 0000" 这类候选退化成按宽度乱断的一行或 1+3 断法。
static bool QingjianPhoneDigits(const std::wstring& s, std::wstring* digits) {
  digits->clear();
  for (wchar_t c : s) {
    if (c >= L'0' && c <= L'9')
      digits->push_back(c);
    else if (c == L' ' || c == L'-' || c == L'\t')
      continue;
    else
      return false;
  }
  return digits->size() == 11;
}

static bool QingjianIsPhone(const std::wstring& s) {
  std::wstring d;
  return QingjianPhoneDigits(s, &d);
}

static std::vector<std::wstring> QingjianPhoneLines(const std::wstring& s) {
  std::vector<std::wstring> out;
  std::wstring d;
  if (!QingjianPhoneDigits(s, &d))
    return out;
  out.push_back(d.substr(0, 3));   // 155   圆的上部
  out.push_back(d.substr(3, 4));   // 1670  圆的中部
  out.push_back(d.substr(7, 4));   // 8305  圆的下部
  return out;
}

// QingjianEmailTiers (2026-11-11): 邮箱候选也做确定性三段, 与手机号 3/4/4
// 同理。<作者邮箱> -> "lonely" / "@foxmail" / ".com", 三段拼起来
// 仍是完整邮箱, 分别落在圆的上 / 中 / 下; 上屏文本逐字节不变。
// 只认一个 @ + @ 后至少一个点 + 至少两字母 TLD, 且全串是常见邮箱字符,
// 避免把普通长文本误判成邮箱。
static bool QingjianIsEmail(const std::wstring& s) {
  if (s.size() < 6)
    return false;
  for (wchar_t c : s) {
    const bool ok = (c >= L'a' && c <= L'z') || (c >= L'A' && c <= L'Z') ||
                    (c >= L'0' && c <= L'9') || c == L'@' || c == L'.' ||
                    c == L'_' || c == L'-' || c == L'+';
    if (!ok)
      return false;
  }
  const size_t at = s.find(L'@');
  if (at == std::wstring::npos || at == 0 ||
      s.find(L'@', at + 1) != std::wstring::npos)
    return false;
  const size_t dot = s.find(L'.', at + 1);
  if (dot == std::wstring::npos || dot == at + 1 || dot + 2 >= s.size())
    return false;
  for (size_t i = dot + 1; i < s.size(); ++i) {
    const wchar_t c = s[i];
    if (!((c >= L'a' && c <= L'z') || (c >= L'A' && c <= L'Z')))
      return false;
  }
  return true;
}

static std::vector<std::wstring> QingjianEmailTiers(const std::wstring& s) {
  std::vector<std::wstring> out;
  if (!QingjianIsEmail(s))
    return out;
  const size_t at = s.find(L'@');
  const size_t dot = s.find(L'.', at + 1);
  out.push_back(s.substr(0, at));           // lonely     圆的上部
  out.push_back(s.substr(at, dot - at));    // @foxmail   圆的中部
  out.push_back(s.substr(dot));             // .com       圆的下部
  return out;
}

static bool QingjianIsCJK(wchar_t c) {
  return c >= 0x4E00 && c <= 0x9FFF;
}

// QingjianTierSplit (2026-11-10 21:10 用户定案): 圆内文字的确定性分层。
// 返回空 vector 表示「沿用宽度折行」; 非空则字号拟合与绘制一律使用这些段,
// 保证分行不受字号 / DPI / 字体度量影响。上屏文本逐字节不变。
//   * 11 位手机号       -> 155 / 1670 / 8305 三段, 圆的上 / 中 / 下三个部位
//   * 邮箱 (local@dom.tld) -> local / @dom / .tld 三段, 上 / 中 / 下
//   * 四字成语 (4 汉字) -> 前 2 / 后 2 两段, 圆的上 / 下两层
static std::vector<std::wstring> QingjianFixedTiers(const std::wstring& s) {
  std::vector<std::wstring> out = QingjianPhoneLines(s);
  if (!out.empty())
    return out;
  out = QingjianEmailTiers(s);
  if (!out.empty())
    return out;
  if (s.size() == 4 && QingjianIsCJK(s[0]) && QingjianIsCJK(s[1]) &&
      QingjianIsCJK(s[2]) && QingjianIsCJK(s[3])) {
    out.push_back(s.substr(0, 2));   // 上层
    out.push_back(s.substr(2, 2));   // 下层
  }
  return out;
}

// QingjianEqualCircle: 视觉宽度 (中文=1, 数字/字母≈0.55~0.6) 用来预测
// 候选在等大正圆里折行后还能保住多大字号。产品球内框 ≈ basePx, 汉字宽
// ≈ r*basePx (r = 最终字号/基准字号): 折 lines 行时「宽约束」r <= lines/w,
// 「高约束」r <= 1/lines; 取 1..3 行里最大的可行 r 即最佳相对字号。
// 该比值与绝对字号/DPI 无关, 因此窗口高度计算与实际绘制能共用同一判定。
static double QingjianVisualWidth(const std::wstring& s) {
  double w = 0.0;
  for (wchar_t c : s) {
    if (c >= 0x4E00 && c <= 0x9FFF)            w += 1.0;    // CJK 汉字
    else if (c >= L'0' && c <= L'9')           w += 0.55;   // 数字
    else if ((c >= L'A' && c <= L'Z') ||
             (c >= L'a' && c <= L'z'))         w += 0.60;   // 拉丁字母
    else if (c >= 0x3000 && c <= 0x303F)      { /* 中文标点: 不计宽 */ }
    else                                       w += 0.55;   // 其它按半角
  }
  return w;
}

// 返回「最佳行数 + 能保住的相对字号」。判定 / 字号自适应 / 绘制三处共用,
// 保证「算出来几行」和「画出来几行」永远一致。宽约束按 ceil(w/lines)
// 个视觉字算 (不能用 w/lines, 那会低估最挤那一行); 高约束 r <= 1/lines。
struct QingjianCirclePlan {
  int lines = 1;
  double ratio = 0.0;
};
static QingjianCirclePlan QingjianMakePlan(double w) {
  QingjianCirclePlan plan;
  for (int lines = 1; lines <= kQingjianMaxLines; ++lines) {
    const double need = w / static_cast<double>(lines);
    int perLine = static_cast<int>(need);
    if (need > perLine + 1e-9)
      ++perLine;
    if (perLine < 1)
      perLine = 1;
    const double r = (std::min)(1.0 / static_cast<double>(perLine),
                                1.0 / static_cast<double>(lines));
    if (r > plan.ratio) {
      plan.ratio = r;
      plan.lines = lines;
    }
  }
  return plan;
}
static double QingjianBestPointRatio(double w) {
  return QingjianMakePlan(w).ratio;
}

static bool QingjianNeedsCapsule(const std::wstring& s) {
  if (QingjianIsPhone(s) || QingjianIsEmail(s))
    return false;                 // 手机号 3/4/4、邮箱 三段都强制等大圆
  const double w = QingjianVisualWidth(s);
  if (w > 24.0)
    return true;                  // 极端超长兜底, 防止折行后被裁切
  // 折到 3 行仍保不住 28% 基准字号 (~16pt @56pt) -> 字太小, 用长条。
  return QingjianBestPointRatio(w) < kQingjianMinPointRatio;
}

// QingjianAdaptiveBall: 把字符串按测量宽度切成最多 maxLines 行。
// 每一行随后都会在球内的 inner box 里绘制 (DrawTextGdi 用等宽临时 DIB
// 硬裁剪), 所以「候选超过圆圈界限」在渲染层被彻底杜绝。
static std::vector<std::wstring> QingjianWrapLines(HFONT font,
                                                   const std::wstring& s,
                                                   int maxW,
                                                   int maxLines) {
  std::vector<std::wstring> out;
  if (s.empty())
    return out;
  if (maxW <= 0)
    maxW = 1;
  if (maxLines <= 0)
    maxLines = 1;
  if (MeasureQingjianDrawText(font, s) <= maxW || s.size() < 2) {
    out.push_back(s);
    return out;
  }
  size_t start = 0;
  for (int line = 0; line < maxLines && start < s.size(); ++line) {
    if (line == maxLines - 1) {
      out.push_back(s.substr(start));
      break;
    }
    size_t lo = start + 1, hi = s.size(), best = start + 1;
    while (lo <= hi) {
      const size_t mid = (lo + hi) / 2;
      const int w = MeasureQingjianDrawText(
          font, s.substr(start, mid - start));
      if (w <= maxW) {
        best = mid;
        lo = mid + 1;
      } else {
        if (mid == 0)
          break;
        hi = mid - 1;
      }
    }
    if (best <= start)
      best = start + 1;
    // 不要劈开 UTF-16 代理对（98WB-V 的部件字形是 U+F0xxx 私用区）。
    if (best > start && best < s.size() &&
        s[best - 1] >= 0xD800 && s[best - 1] <= 0xDBFF &&
        s[best] >= 0xDC00 && s[best] <= 0xDFFF)
      --best;
    out.push_back(s.substr(start, best - start));
    start = best;
  }
  return out;
}

// QingjianReversePriority (2026-11-11 用户定案「仿照电话号码 / 邮箱的处理方式」):
// 反查注释不是普通词，而是 new_spelling 拼出来的复合串，例如
//   "[abcd · hào · 号]" / "〔五笔滤镜〕abcd·hào"
// 手机号用 3/4/4、邮箱用 local/@dom/.tld 的**确定性分段**落行；注释照这个
// 思路办：先按分隔符切段，再贪心拼行，单段仍超宽才折行，最后一格放不下用
// 省略号收尾。字号因此不必为了塞下长串而缩小 —— 这正是「看清」的关键。
static std::vector<std::wstring> QingjianAnnotSegments(const std::wstring& s) {
  std::vector<std::wstring> out;
  std::wstring cur;
  auto flush = [&]() {
    while (!cur.empty() && (cur.front() == L' ' || cur.front() == L'\t'))
      cur.erase(cur.begin());
    while (!cur.empty() && (cur.back() == L' ' || cur.back() == L'\t'))
      cur.pop_back();
    if (!cur.empty())
      out.push_back(cur);
    cur.clear();
  };
  for (wchar_t c : s) {
    // 括号只作装饰，丢掉可以省出宽度；分隔符直接断段。
    if (c == L'[' || c == L']' || c == L'(' || c == L')' || c == L'【' ||
        c == L'】' || c == L'〔' || c == L'〕') {
      flush();
      continue;
    }
    if (c == L'·' || c == L'|' || c == L'/' || c == L',' || c == L';' ||
        c == L'，' || c == L'、') {
      flush();
      // 分隔符本身用中点保留，读起来仍是一串编码而不是两个词
      if (c == L'·' || c == L'|')
        cur.push_back(L'·');
      continue;
    }
    cur.push_back(c);
  }
  flush();
  if (out.empty())
    out.push_back(s);
  return out;
}

// 放不下就用省略号收尾（邮箱/长编码的常规做法），绝不靠缩字号硬塞。
static std::wstring QingjianEllipsize(HFONT font,
                                      const std::wstring& s,
                                      int maxW) {
  if (s.empty() || maxW <= 0 || !font)
    return s;
  if (MeasureQingjianDrawText(font, s) <= maxW)
    return s;
  const std::wstring dots = L"…";
  size_t lo = 0, hi = s.size(), best = 0;
  while (lo <= hi) {
    const size_t mid = (lo + hi) / 2;
    if (MeasureQingjianDrawText(font, s.substr(0, mid) + dots) <= maxW) {
      best = mid;
      lo = mid + 1;
    } else {
      if (mid == 0)
        break;
      hi = mid - 1;
    }
  }
  return s.substr(0, best) + dots;
}

// 注释落行：确定性分段优先，装得下就整段上；单段超宽才按宽度折；
// 超过 maxLines 的尾巴并进最后一行再省略，保证不丢主干编码。
static std::vector<std::wstring> QingjianWrapAnnot(HFONT font,
                                                   const std::wstring& s,
                                                   int maxW,
                                                   int maxLines) {
  std::vector<std::wstring> out;
  if (s.empty() || maxW <= 0 || !font)
    return out;
  if (maxLines <= 0)
    maxLines = 1;
  const std::vector<std::wstring> segs = QingjianAnnotSegments(s);
  std::wstring line;
  for (const std::wstring& seg : segs) {
    const std::wstring probe = line.empty() ? seg : line + L" " + seg;
    if (MeasureQingjianDrawText(font, probe) <= maxW) {
      line = probe;
      continue;
    }
    if (!line.empty()) {
      out.push_back(line);
      line.clear();
      if (static_cast<int>(out.size()) >= maxLines)
        break;
    }
    // 单段本身超宽：按宽度折成若干片
    std::vector<std::wstring> pieces = QingjianWrapLines(font, seg, maxW, 2);
    for (size_t k = 0; k + 1 < pieces.size(); ++k) {
      out.push_back(pieces[k]);
      if (static_cast<int>(out.size()) >= maxLines)
        break;
    }
    line = pieces.empty() ? std::wstring() : pieces.back();
    if (static_cast<int>(out.size()) >= maxLines)
      break;
  }
  if (!line.empty() && static_cast<int>(out.size()) < maxLines)
    out.push_back(line);
  if (out.empty())
    out.push_back(s);
  // 最后一行超宽 → 省略号
  if (static_cast<int>(out.size()) >= maxLines)
    out.back() = QingjianEllipsize(font, out.back(), maxW);
  return out;
}

namespace {
class ThreadDpiAwarenessScope {
 public:
  ThreadDpiAwarenessScope() {
    using SetThreadDpiAwarenessContextFunc =
        DPI_AWARENESS_CONTEXT(WINAPI*)(DPI_AWARENESS_CONTEXT);
    const auto pSetThreadDpiAwarenessContext =
        reinterpret_cast<SetThreadDpiAwarenessContextFunc>(GetProcAddress(
            GetModuleHandleW(L"user32.dll"), "SetThreadDpiAwarenessContext"));
    if (pSetThreadDpiAwarenessContext) {
      old_context_ = pSetThreadDpiAwarenessContext(
          DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
      setter_ = pSetThreadDpiAwarenessContext;
    }
  }

  ~ThreadDpiAwarenessScope() {
    if (setter_) {
      setter_(old_context_);
    }
  }

 private:
  DPI_AWARENESS_CONTEXT old_context_ = nullptr;
  DPI_AWARENESS_CONTEXT(WINAPI* setter_)(DPI_AWARENESS_CONTEXT) = nullptr;
};

wstring FormatCandidateLabel(const wstring& label, const wchar_t* format) {
  wchar_t buffer[128];
  swprintf_s<128>(buffer, format, label.c_str());
  return wstring(buffer);
}

// 用 UIStyle 的字体名/字号创建灰度抗锯齿 HFONT。
// D2D 用 point * m_dpiScaleFontPoint(=dpiY/72) 作为 DIP 字号；
// GDI 用 -MulDiv(point, dpiY, 72) 作为像素字高，两者一致。
// QingjianFontCache: HFONT is a stateless GDI handle and all drawing is
// serialised on the UI thread, so reusing fonts across frames is safe and
// avoids CreateFontIndirectW / DeleteObject on every keystroke. Key includes
// dpiY so a DPI / font-face / point change simply creates a new entry.
struct QingjianFontKey {
  std::wstring face;
  int point;
  int dpi;
  bool operator<(const QingjianFontKey& o) const {
    if (face != o.face) return face < o.face;
    if (point != o.point) return point < o.point;
    return dpi < o.dpi;
  }
};
static std::map<QingjianFontKey, HFONT>& QingjianFontCache() {
  static std::map<QingjianFontKey, HFONT> cache;
  return cache;
}

HFONT MakeQingjianFont(const std::wstring& face,
                       int point,
                       float dpiY) {
  if (face.empty() || point <= 0)
    return nullptr;
  QingjianFontKey key{face, point, static_cast<int>(dpiY * 100)};
  auto& fontCache = QingjianFontCache();
  auto cached = fontCache.find(key);
  if (cached != fontCache.end())
    return cached->second;
  std::wstring f = face;
  const auto comma = f.find(L',');
  if (comma != std::wstring::npos)
    f = f.substr(0, comma);
  const auto colon = f.find(L':');
  if (colon != std::wstring::npos)
    f = f.substr(0, colon);
  int px = static_cast<int>(point * dpiY / 72.0f);
  if (px <= 0)
    px = 16;
  LOGFONTW lf = {};
  lf.lfHeight = -px;
  lf.lfWeight = FW_NORMAL;
  lf.lfCharSet = DEFAULT_CHARSET;
  lf.lfOutPrecision = OUT_DEFAULT_PRECIS;
  lf.lfClipPrecision = CLIP_DEFAULT_PRECIS;
  lf.lfQuality = ANTIALIASED_QUALITY;  // 灰度 AA，避免 ClearType 彩色边缘
  lf.lfPitchAndFamily = DEFAULT_PITCH;
  size_t n = f.size();
  if (n >= LF_FACESIZE)
    n = LF_FACESIZE - 1;
  for (size_t i = 0; i < n; ++i)
    lf.lfFaceName[i] = f[i];
  lf.lfFaceName[n] = L'\0';
  HFONT font = CreateFontIndirectW(&lf);
  if (font)
    fontCache.emplace(key, font);
  return font;
}
}  // namespace

void LoadIconIfNeed(wstring& oicofile,
                    const wstring& icofile,
                    HICON& hIcon,
                    UINT id) {
  if (oicofile == icofile)
    return;
  if (!oicofile.empty() && hIcon)
    DestroyIcon(hIcon);
  oicofile = icofile;
  const int STATUS_ICON_SIZE = GetSystemMetrics(SM_CXICON);
  HINSTANCE hInstance = GetModuleHandle(NULL);
  if (!icofile.empty() && fs::exists(fs::path(icofile)))
    hIcon =
        (HICON)LoadImage(hInstance, icofile.c_str(), IMAGE_ICON,
                         STATUS_ICON_SIZE, STATUS_ICON_SIZE, LR_LOADFROMFILE);
  else
    hIcon = (HICON)LoadImage(hInstance, MAKEINTRESOURCE(id), IMAGE_ICON,
                             STATUS_ICON_SIZE, STATUS_ICON_SIZE, LR_SHARED);
}

WeaselPanel::WeaselPanel(UI& ui)
    : m_hWnd(nullptr),
      m_ctx(ui.ctx()),
      m_layout(nullptr),
      m_pD2D(nullptr),
      m_status(ui.status()),
      m_in_server(ui.InServer()),
      m_style(ui.style()),
      m_uiCallback(ui.uiCallback()),
      m_ostyle(ui.ostyle()),
      m_candidateCount(0),
      m_lastCandidateCount(0),
      hide_candidates(false) {
  // Prepare shared graphics resources early to reduce first paint latency.
  m_pD2D = std::make_shared<D2D>(m_style);
  auto hInstance = GetModuleHandle(nullptr);
  m_iconAlpha = (HICON)LoadImage(hInstance, MAKEINTRESOURCE(IDI_EN), IMAGE_ICON,
                                 STATUS_ICON_SIZE, STATUS_ICON_SIZE, LR_SHARED);
  m_iconEnabled =
      (HICON)LoadImage(hInstance, MAKEINTRESOURCE(IDI_ZH), IMAGE_ICON,
                       STATUS_ICON_SIZE, STATUS_ICON_SIZE, LR_SHARED);
  m_iconFull =
      (HICON)LoadImage(hInstance, MAKEINTRESOURCE(IDI_FULL_SHAPE), IMAGE_ICON,
                       STATUS_ICON_SIZE, STATUS_ICON_SIZE, LR_SHARED);
  m_iconHalf =
      (HICON)LoadImage(hInstance, MAKEINTRESOURCE(IDI_HALF_SHAPE), IMAGE_ICON,
                       STATUS_ICON_SIZE, STATUS_ICON_SIZE, LR_SHARED);
  m_iconDisabled =
      (HICON)LoadImage(hInstance, MAKEINTRESOURCE(IDI_RELOAD), IMAGE_ICON,
                       STATUS_ICON_SIZE, STATUS_ICON_SIZE, LR_SHARED);
}

BOOL WeaselPanel::IsWindow() const {
  return ::IsWindow(m_hWnd);
}

HWND WeaselPanel::hwnd() const {
  return m_hWnd;
}

void WeaselPanel::_ClearTimers() {
  if (!m_hWnd)
    return;
  if (m_clickTimer) {
    ::KillTimer(m_hWnd, AUTOREV_TIMER);
    m_clickTimer = 0;
  }
  if (m_autoHideTimer) {
    ::KillTimer(m_hWnd, AUTOHIDE_TIMER);
    m_autoHideTimer = 0;
  }
}

void WeaselPanel::ShowWithTimeout(size_t millisec) {
  if (!m_hWnd)
    return;
  ShowWindow(SW_SHOWNA);
  // cancel existing auto-hide timer if any
  if (m_autoHideTimer) {
    ::KillTimer(m_hWnd, m_autoHideTimer);
    m_autoHideTimer = 0;
  }
  m_autoHideTimer =
      ::SetTimer(m_hWnd, AUTOHIDE_TIMER, static_cast<UINT>(millisec), NULL);
}

bool WeaselPanel::IsCountingDown() const {
  return m_autoHideTimer != 0;
}

void WeaselPanel::ShowWindow(int nCmdShow) {
  // QingjianKeepAlive: a notification's ShowWithTimeout leaves an AUTOHIDE
  // timer behind. A plain Show() used to leave it running, so the timer
  // closed the candidate window a moment later ("reorder -> window gone").
  // Any non-hide Show cancels that stale countdown first.
  if (nCmdShow != SW_HIDE && m_autoHideTimer) {
    ::KillTimer(m_hWnd, m_autoHideTimer);
    m_autoHideTimer = 0;
  }
  const bool was_visible = ::IsWindowVisible(m_hWnd) != FALSE;
  ::ShowWindow(m_hWnd, nCmdShow);
  // 2026-11-17 修复「首键候选窗看不见」（实机定位）：
  // 本分支是 WS_EX_LAYERED 窗口，像素全靠 UpdateLayeredWindow 提交；
  // ShowWindow(SW_SHOWNA) 之后，部分宿主（记事本 UWP / Chromium 类）
  // 不会立刻派发 WM_PAINT，于是窗口 IsWindowVisible=1、尺寸也对，
  // 但屏幕上一个像素都没有 —— 用户看到的就是「没有候选窗」。
  // 2026-11-17 修闪烁：只在「由隐藏变可见」时补这一次重绘，且不带 RDW_ERASE。
  // 带 ERASE 会在每个按键刷新时先擦成空白再重画，表现为候选窗闪烁；
  // 已可见时内容更新由 Refresh -> RedrawWindow -> DoPaintBitmap -> Present 负责。
  // 2026-11-21 修「Chromium 宿主里候选窗无像素」：原来只在「由隐藏变可见」
  // 时补这次立即重绘。但 StartUI/EndUI 重建窗口时，新窗是 1x1 占位且
  // IsWindowVisible 一直为 true（用缩尺寸代替 SW_HIDE），was_visible 恒真，
  // 补绘永远不触发 —— 分层窗(WS_EX_LAYERED) 没有任何 UpdateLayeredWindow
  // 提交新像素，于是「有 hwnd、有候选、屏幕上一个字都没有」。
  // 尺寸异常（<=1x1）时同样补一次立即重绘；_ResizeWindow 已先把窗口撑开，
  // 这里 RDW_UPDATENOW 会同步跑完 WM_PAINT -> DoPaint -> Present。
  // 仍不带 RDW_ERASE，避免每键擦背景造成闪烁。
  RECT rcNow{};
  const bool tiny_window =
      ::GetWindowRect(m_hWnd, &rcNow) &&
      ((rcNow.right - rcNow.left) <= 1 || (rcNow.bottom - rcNow.top) <= 1);
  if (nCmdShow != SW_HIDE && (!was_visible || tiny_window)) {
    ::RedrawWindow(m_hWnd, nullptr, nullptr,
                   RDW_INVALIDATE | RDW_UPDATENOW | RDW_ALLCHILDREN);
  }
  // 青简位图分支：绝不能 AttachWindow / InitDirect2D
  //（CreateTargetForHwnd 在 WS_EX_LAYERED 窗口上会失败）。
  // 呈现统一由 Refresh -> RedrawWindow -> DoPaintBitmap -> Present 完成。
}

void WeaselPanel::DestroyWindow() {
  // clear timers before releasing window resources
  _ClearTimers();

  if (m_pD2D) {
    m_pD2D->ReleaseWindowResources();
    // mark D2D as detached from any window
    m_pD2D->m_hWnd = nullptr;
  }
  ::DestroyWindow(m_hWnd);
  m_hWnd = nullptr;
}

void WeaselPanel::ReleaseAllResources() {
  // ensure timers are killed before releasing window/device resources
  _ClearTimers();

  if (m_pD2D) {
    m_pD2D->ReleaseWindowResources();
    // 发光层的 dc/bitmap 依赖共享 d2Device，必须在 Reset 之前释放，
    // 否则设备重置后这些句柄悬空，下一帧 RenderGlow 会拿到失效设备。
    m_pD2D->ReleaseGlowResources();
    // explicitly reset shared devices
    DeviceResources::Get().Reset();
    m_pD2D.reset();
  }
}


// ---------------------------------------------------------------- 位置诊断（临时）
//
// 2026-11-20（用户要求「加日志」）：把每次定位的输入矩形、最终窗口矩形、
// 候选窗自身 rect 都写进 `%TEMP%\weasel_pos_diag.log`。
//
// 为什么单开一个文件：`weasel_ts_diag.log` 已经有 2.6 MB 且混了按键/UI 更新，
// 位置问题需要看「前后两次定位的差值」，单独一份最好读。
// 用 `static bool` 只在前 600 次记录，避免长期写盘。
// 2026-11-23：定位日志默认关闭（WEASEL_POS_DBG=1 才写）。
//
// 排查「候选窗晃动」那几轮里它是开着的（每键 open/write/close 一次），
// 定位完必须关掉 —— 这正是「打字发涩」的那类固定成本。
// 值 "0" 也算关（与其它开关一致）。
static bool PosDbgOn() {
  static const bool on = [] {
    wchar_t buf[8] = {0};
    const DWORD n = ::GetEnvironmentVariableW(L"WEASEL_POS_DBG", buf, 8);
    return n > 0 && !(n == 1 && buf[0] == L'0');
  }();
  return on;
}

static void DiagPos(const wchar_t* stage, const RECT& input, int x, int y,
                    int w, int h, const RECT& win, HWND hwnd, size_t nCand) {
  if (!PosDbgOn())
    return;
  // 需要排查时设 WEASEL_POS_DBG=1，会记 400 条（含 hwnd 与候选数）。
  // 2026-11-23：加 hwnd 与候选数，并去掉 static 去重。
  //
  // 原实现用 `static int budget` + `static RECT last` 做去重，但服务端与前端
  // 各有一个 WeaselPanel 实例、**共享这两个 static** —— 两个实例交替写入时，
  // 日志里就出现「同一光标下 80 宽 / 723 宽交替」，无法判断到底是
  //   ① 同一个 hwnd 被两次更新抢（真晃动），还是
  //   ② 两个 hwnd 各写各的（只是日志混在一起）。
  // 带 hwnd 后一眼可分。预算 400 条，够抓一次完整的按键序列。
  static int budget = 400;
  if (budget <= 0)
    return;
  --budget;
  wchar_t tmp[MAX_PATH] = {0};
  if (!GetTempPathW(MAX_PATH, tmp))
    return;
  std::wstring path(tmp);
  path += L"weasel_pos_diag.log";
  FILE* f = _wfopen(path.c_str(), L"a, ccs=UTF-8");
  if (!f)
    return;
  SYSTEMTIME st;
  GetLocalTime(&st);
  fwprintf(f,
           L"[%02d:%02d:%02d] %ls hwnd=%p nCand=%zu in=(%ld,%ld,%ld,%ld) "
           L"calc=(%d,%d %dx%d) win=(%ld,%ld,%ld,%ld)" L"\r\n",
           st.wHour, st.wMinute, st.wSecond, stage, (void*)hwnd, nCand,
           input.left, input.top, input.right, input.bottom, x, y, w, h,
           win.left, win.top, win.right, win.bottom);
  fclose(f);
}

void WeaselPanel::MoveTo(RECT rc) {
  if (!m_hWnd || !m_layout)
    return;
  // 2026-11-20（用户要求）：位置诊断。记录 TSF 给的输入矩形。
  {
    RECT wr;
    ::GetWindowRect(m_hWnd, &wr);
    DiagPos(L"MoveTo", rc, 0, 0, 0, 0, wr, m_hWnd,
            m_ctx.cinfo.candies.size());
  }
  // 2026-11-20 **已回退**：曾在这里对「全零坐标」做兜底（沿用上次位置/干脆不动），
  // 结果在 WorkBuddy（Electron）里出现「无法打字、z 反查候选离光标很远」——
  // 宿主给的不一定是 0，而是**别的无效值**，按全零判据拦不住，还把正常定位一起带歪了。
  // 结论：坐标问题必须在源头（TSF 取文本位置）解决，不能在这个层面对值做猜测。
  m_redraw_by_monitor_change = false;
  bool should_reset_sticky =
      (m_ctx.empty() || (abs(rc.left - m_inputPos.left) > 50) ||
       (abs(rc.top - m_inputPos.top) > 50));
  if (should_reset_sticky && m_sticky) {
    m_sticky = false;
    m_inputPos = rc;
    m_inputPos.bottom += 6;
    _Reposition(true);
    RedrawWindow();
    return;
  }
  if (m_style.ascii_tip_follow_cursor && m_ctx.empty() &&
      (!m_status.composing) && m_layout->ShouldDisplayStatusIcon()) {
    POINT p;
    ::GetCursorPos(&p);
    RECT irc{p.x - STATUS_ICON_SIZE, p.y - STATUS_ICON_SIZE, p.x, p.y};
    m_inputPos = irc;
    _Reposition(true);
    RedrawWindow();
  } else if (!(rc.left == m_inputPos.left && rc.top == m_inputPos.top &&
               rc.right == m_inputPos.right &&
               abs((rc.bottom + 6) - m_inputPos.bottom) < 6) ||
             m_layout->ShouldDisplayStatusIcon()) {
    // 2026-11-21 修「候选窗闪」：原判据只比 left + bottom，且 m_inputPos.bottom
    // 会被 _Reposition 回写成窗口 y（本轮已删除该回写）。这里改为比对完整的
    // 光标矩形（bottom 用「TSF 原值 +6」对齐 MoveTo 里存的定位基准），
    // 光标没动就直接跳过重定位 + RedrawWindow，避免同一候选状态被反复重绘。
    m_inputPos = rc;
    m_inputPos.bottom += 6;
    bool m_istorepos_buf = m_istorepos;
    _Reposition(true);
    if (m_redraw_by_monitor_change) {
      Refresh();
      return;
    }
    if (m_istorepos != m_istorepos_buf || !m_ctx.aux.empty() ||
        m_layout->ShouldDisplayStatusIcon()) {
      RedrawWindow();
    }
  }
}

void WeaselPanel::_ResizeWindow() {
  const CSize& size = m_layout->GetContentSize();  // 物理像素
  // QingjianWindowFit: leave room for the same-row ball push so no ball has
  // to be clamped back into the window (which used to erase the ball gap).
  const float dpiScale = m_pD2D ? m_pD2D->m_dpiScaleLayout : 1.0f;
  const int width = size.cx + QingjianExtraWidth(
      m_candidateCount, m_style.lighting, dpiScale,
      m_pD2D ? m_pD2D->m_dpiY : 96.0f,
      QingjianEffectivePoint(m_style.font_point, m_candidateCount, m_style.lighting), size.cx,
      [&](int i) { return m_layout->GetCandidateRect(i).top; });
  // QingjianAdaptiveBall: sphere 档按真实分组行数撑开窗口高度。
  // 继续用 Layout 的单行高度会把每一行的球压扁 (字号变小)。
  auto getStr = [&](int i) -> std::wstring {
    return (i >= 0 && i < static_cast<int>(m_ctx.cinfo.candies.size()))
               ? m_ctx.cinfo.candies[i].str
               : std::wstring();
  };
  const int originY =
      m_candidateCount > 0 ? m_layout->GetCandidateRect(0).top : 0;
  const int height = QingjianGroupedHeight(
      m_candidateCount, m_style.lighting, dpiScale,
      m_pD2D ? m_pD2D->m_dpiY : 96.0f,
      QingjianEffectivePoint(m_style.font_point, m_candidateCount, m_style.lighting), originY, size.cy,
      getStr);
  // QingjianNonNegativeHeight: Layout may still yield <=0 for exotic
  // styles / DPI combinations; never hand an invalid size to USER32 or the
  // DIB (bench/negative_height_probe.cpp shows -1 becoming a 14x0 window).
  const int safeWidth = (std::max)(1, width);
  const int safeHeight = (std::max)(1, height);
  // 2026-11-21 修「WorkBuddy(Chromium) 里候选窗完全不出现，只有字母」：
  // 原来只比缓存，会漏掉「HWND 被销毁重建」的情形 —— StartUI/EndUI 每次
  // 输入串都会重建候选窗，新窗口初始只有 1x1 占位，而 m_lastWindowWidth/
  // Height 与 m_bitmap 仍是上一窗口的 723x225，于是这里直接 return，
  // SetWindowPos 永远不执行，窗口一直停在 1x1（pos_diag 实证：15:47 切到
  // WorkBuddy 后 calc 全是 1x1，而 15:46 别的程序是 723x225）。
  // 补一条对 HWND 真实尺寸的检查：只要窗口没到期望尺寸就强制撑开。
  // 正常路径下两个条件都成立，仍走原来的零开销短路。
  RECT rcReal{};
  const bool hwnd_sized =
      ::GetWindowRect(m_hWnd, &rcReal) &&
      (rcReal.right - rcReal.left) == safeWidth &&
      (rcReal.bottom - rcReal.top) == safeHeight;
  if (m_lastWindowWidth == safeWidth && m_lastWindowHeight == safeHeight &&
      m_bitmap.IsSized(safeWidth, safeHeight) && hwnd_sized) {
    return;
  }
  SetWindowPos(m_hWnd, 0, 0, 0, safeWidth, safeHeight,
               SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOZORDER | SWP_NOREDRAW);
  // 位图分支：绝不调 D2D::OnResize（会碰 swapChain），改为确保 DIB 尺寸。
  m_bitmap.Begin(safeWidth, safeHeight);
  m_lastWindowWidth = safeWidth;
  m_lastWindowHeight = safeHeight;
}
void WeaselPanel::_CreateLayout() {
  the<Layout> layout;
  if (m_style.layout_type == UIStyle::LAYOUT_VERTICAL_TEXT ||
      m_style.layout_type == UIStyle::LAYOUT_VERTICAL_TEXT_FULLSCREEN) {
    layout =
        std::make_unique<VHorizontalLayout>(m_style, m_ctx, m_status, m_pD2D);
  } else {
    if (m_style.layout_type == UIStyle::LAYOUT_VERTICAL ||
        m_style.layout_type == UIStyle::LAYOUT_VERTICAL_FULLSCREEN) {
      layout =
          std::make_unique<VerticalLayout>(m_style, m_ctx, m_status, m_pD2D);
    } else if (m_style.layout_type == UIStyle::LAYOUT_HORIZONTAL ||
               m_style.layout_type == UIStyle::LAYOUT_HORIZONTAL_FULLSCREEN) {
      layout =
          std::make_unique<HorizontalLayout>(m_style, m_ctx, m_status, m_pD2D);
    }
  }
  if (IS_FULLSCREENLAYOUT(m_style)) {
    layout = std::make_unique<FullScreenLayout>(
        m_style, m_ctx, m_status, m_inputPos, std::move(layout), m_pD2D);
  }
  m_layout = std::move(layout);
}

void WeaselPanel::_UpdateHideCandidates() {
  bool should_show_icon =
      (m_status.ascii_mode || !m_status.composing || !m_ctx.aux.empty());
  m_candidateCount = MIN((int)m_ctx.cinfo.candies.size(), MAX_CANDIDATES_COUNT);
  // When candidate list vanishes, release sticky top/bottom placement state.
  if (m_lastCandidateCount > 0 && m_candidateCount == 0) {
    m_sticky = false;
  }
  m_lastCandidateCount = m_candidateCount;
  // check if to hide candidates window
  // show tips status, two kind of situation: 1) only aux strings, don't care
  // icon status; 2)only icon(ascii mode switching)
  bool show_tips =
      m_in_server &&
      ((!m_ctx.aux.empty() && m_ctx.cinfo.empty() && m_ctx.preedit.empty()) ||
       (m_ctx.empty() && should_show_icon));
  // show schema menu status: schema_id == L".default"
  bool show_schema_menu = m_status.schema_id == L".default";
  bool margin_negative =
      (DPI_SCALE(m_style.margin_x) < 0 || DPI_SCALE(m_style.margin_y) < 0);
  // when to hide_cadidates?
  // 1. margin_negative, and not in show tips mode( ascii switching /
  // half-full switching / simp-trad switching / error tips), and not in
  // schema menu
  // 2. inline preedit without candidates
  bool inline_no_candidates =
      (m_style.inline_preedit && m_candidateCount == 0) && !show_tips;
  hide_candidates = inline_no_candidates ||
                    (margin_negative && !show_tips && !show_schema_menu);
}

void WeaselPanel::Refresh() {
  if (!m_hWnd)
    return;
  if (!m_pD2D)
    m_pD2D = std::make_shared<D2D>(m_style);
  // 青简位图分支：不 AttachWindow（会 InitDirect2D 并在分层窗口失败）。
  // 只保留与窗口无关的 DPI / DWrite 资源，供 Layout::GetTextSize 测量用。
  m_pD2D->m_hWnd = m_hWnd;  // 让 InitDpiInfo 能按本窗口 DPI 取物理缩放
  m_pD2D->InitDpiInfo();
  if (!m_style.font_face.empty() &&
      (m_ostyle != m_style || !m_pD2D->pTextFormat))
    m_pD2D->InitDirectWriteResources();
  m_ostyle = m_style;
  _UpdateHideCandidates();
  // 位图分支没有 D3D 设备，跳过 device-removed 检测（否则会误 Reset 共享设备）。
  _CreateLayout();
  m_layout->DoLayout();
  _ResizeWindow();
  if (m_preview_mode) {
    if (!m_preview_positioned && !m_preview_detached)
      RepositionPreview();
  } else {
    // 2026-11-21（候选跳动第 3 次修正，pos_diag 日志实证）：
    // MoveTo 里调的是 _Reposition(true)，Refresh 这里原本是默认 false。
    // adj 唯一的作用就是「y 要不要减去阴影偏移」——
    //   if (adj) y -= (shadow_offset_y>0 ? offsetY : offsetY/2);
    // 于是两条入口算出的 y 差一个 offsetY（实测 30px）：
    //   同一光标 982,1044 下 win.top 在 1083 / 1053 反复出现 = 用户看到的跳。
    // 只去掉 m_sticky 分支不够，必须让两个入口用同一个 adj。
    _Reposition(true);
  }
  RedrawWindow();
}

void WeaselPanel::RepositionPreview() {
  if (!m_hWnd || !m_preview_mode || m_preview_detached || !m_parent ||
      !m_layout)
    return;
  RECT parent_rect{};
  if (!GetWindowRect(m_parent, &parent_rect))
    return;
  const int width = m_layout->GetContentSize().cx;
  const int height = m_layout->GetContentSize().cy;
  const int x =
      parent_rect.left + (parent_rect.right - parent_rect.left - width) / 2;
  const int y = parent_rect.top - height;
  SetWindowPos(m_hWnd, HWND_TOP, x, y, 0, 0,
               SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
  m_preview_positioned = true;
}

BOOL WeaselPanel::Create(HWND parent, bool preview_mode) {
  if (m_hWnd)
    return !!m_hWnd;
  m_parent = parent;
  m_preview_mode = preview_mode;
  m_preview_positioned = false;
  m_preview_detached = false;
  m_hoverIndex = -1;
  POINT cursor_pos = {0, 0};
  if (::GetCursorPos(&cursor_pos)) {
    m_lastCursorPos = CPoint(cursor_pos.x, cursor_pos.y);
  } else {
    m_lastCursorPos = CPoint(-1, -1);
  }
  HINSTANCE hInstance = GetModuleHandle(nullptr);
  WNDCLASS wc = {};
  wc.lpfnWndProc = WeaselPanel::WindowProc;
  wc.hInstance = hInstance;
  wc.hCursor = LoadCursor(NULL, IDC_ARROW);
  wc.lpszClassName = L"WeaselPanel";
  ATOM atom = RegisterClass(&wc);
  if (!atom && GetLastError() != ERROR_CLASS_ALREADY_EXISTS) {
    return FALSE;
  }
  ThreadDpiAwarenessScope dpi_scope;
  // 青简位图分支：WS_EX_LAYERED（UpdateLayeredWindow 必需）与
  // WS_EX_NOREDIRECTIONBITMAP（DComp 必需）互斥，二选一。
  // 不加 WS_EX_TRANSPARENT（否则候选点击会被穿透）。
  const DWORD ex_style = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE |
                         (m_preview_mode ? 0 : WS_EX_TOPMOST) |
                         WS_EX_LAYERED;
  m_hWnd = CreateWindowEx(
      ex_style, L"WeaselPanel", L"WeaselPanel", WS_POPUP | WS_CLIPSIBLINGS,
      CW_USEDEFAULT, CW_USEDEFAULT, 10, 10, parent, nullptr, hInstance, this);
  if (m_hWnd) {
    if (!m_pD2D) {
      DEBUG << "m_style.font_face: " << m_style.font_face;
      m_pD2D = std::make_shared<D2D>(m_style);
    }
    // 不 AttachWindow：只做 DPI / DWrite 初始化（设备无关，分层窗口安全）。
    m_pD2D->m_hWnd = m_hWnd;
    m_pD2D->InitDpiInfo();
    if (!m_style.font_face.empty())
      m_pD2D->InitDirectWriteResources();
    m_ostyle = m_style;
  }
  return !!m_hWnd;
}

void WeaselPanel::_UpdateOffsetY(CRect& arc, CRect& prc) {
  if (m_istorepos) {
    std::vector<CRect> rects(m_candidateCount);
    std::vector<int> btmys(m_candidateCount);
    for (int i = 0; i < m_candidateCount && i < MAX_CANDIDATES_COUNT; ++i) {
      rects[i] = m_layout->GetCandidateRect(i);
      btmys[i] = rects[i].bottom;
    }
    m_offsety_preedit = m_candidateCount && !m_layout->IsInlinePreedit() &&
                                !m_ctx.preedit.str.empty()
                            ? rects.back().bottom - prc.bottom
                            : 0;
    m_offsety_aux = m_candidateCount && !m_ctx.aux.str.empty()
                        ? rects.back().bottom - arc.bottom
                        : 0;
    int base_gap =
        !m_ctx.aux.str.empty()
            ? arc.Height() + DPI_SCALE(m_style.spacing)
            : (!m_layout->IsInlinePreedit() && !m_ctx.preedit.str.empty()
                   ? prc.Height() + DPI_SCALE(m_style.spacing)
                   : 0);
    for (int i = 0; i < m_candidateCount && i < MAX_CANDIDATES_COUNT; ++i) {
      m_offsetys[i] = i == 0 ? btmys.back() - base_gap - rects[i].bottom
                             : rects[i - 1].top + m_offsetys[i - 1] -
                                   DPI_SCALE(m_style.candidate_spacing) -
                                   rects[i].bottom;
    }
  }
}

void WeaselPanel::DoPaint() {
  // 青简位图分支：早退到 CPU 位图绘制 + UpdateLayeredWindow 提交，
  // 绝不触碰 D2D 的 dc->BeginDraw() / swapChain->Present()。
  DoPaintBitmap();
  return;
#if 0  // 原始 GPU D2D 绘制仅作存档，位图分支不编译、不执行
  if (!m_pD2D || !m_layout || !m_pD2D->dc || !m_pD2D->swapChain)
    return;
  auto hr = m_pD2D->direct3dDevice
                ? m_pD2D->direct3dDevice->GetDeviceRemovedReason()
                : DXGI_ERROR_DEVICE_REMOVED;
  if (FAILED(hr)) {
    DEBUG << HRESULTToString(hr);
    m_pD2D->InitDirect2D();
    if (!m_pD2D->dc || !m_pD2D->swapChain)
      return;
  }
  m_pD2D->dc->BeginDraw();
  m_pD2D->dc->Clear(D2D1::ColorF({0.0f, 0.0f, 0.0f, 0.0f}));
  if (!hide_candidates) {
    const bool should_draw_background =
        ((!m_ctx.empty() && !m_style.inline_preedit) ||
         (m_style.inline_preedit && (m_candidateCount || !m_ctx.aux.empty())));
    if (should_draw_background) {
      CRect& rc = m_layout->GetContentRect();
      IsToRoundStruct roundInfo;
      _HighlightRect(rc, DPI_SCALE(m_style.round_corner_ex),
                     DPI_SCALE(m_style.border), m_style.back_color,
                     m_style.shadow_color, m_style.border_color, roundInfo);
    }
    CRect& prc = m_layout->GetPreeditRect();
    CRect& arc = m_layout->GetAuxiliaryRect();
    // if vertical auto reverse triggered
    _UpdateOffsetY(arc, prc);
    if (!m_layout->IsInlinePreedit() && !m_ctx.preedit.empty()) {
      _DrawPreedit(m_ctx.preedit, true);
    }
    if (!m_ctx.aux.empty()) {
      _DrawPreedit(m_ctx.aux, false);
    }
    if (m_candidateCount) {
      _DrawCandidates();
    }
    if (m_layout->ShouldDisplayStatusIcon()) {
      ComPtr<ID2D1Bitmap1> pBitmap;
#define LOADICON(x, icon, id) LoadIconIfNeed(m_##x, m_style.##x, icon, id)
      LOADICON(current_ascii_icon, m_iconAlpha, IDI_EN);
      LOADICON(current_zhung_icon, m_iconEnabled, IDI_ZH);
      LOADICON(current_full_icon, m_iconFull, IDI_FULL_SHAPE);
      LOADICON(current_half_icon, m_iconHalf, IDI_HALF_SHAPE);
#undef LOADICON

      HICON& ico =
          m_status.disabled ? m_iconDisabled
          : m_status.ascii_mode
              ? m_iconAlpha
              : (m_status.type == SCHEMA
                     ? m_iconEnabled
                     : (m_status.full_shape ? m_iconFull : m_iconHalf));
      HRESULT hrIcon = m_pD2D->GetCachedBmpFromIcon(ico, pBitmap);
      // Draw the bitmap
      if (SUCCEEDED(hrIcon) && pBitmap) {
        auto iconRect = m_layout->GetStatusIconRect();
        if (m_istorepos)
          iconRect.OffsetRect(0, m_offsety_preedit);
        D2D1_RECT_F iconRectf = D2D1::RectF(iconRect.left, iconRect.top,
                                            iconRect.right, iconRect.bottom);
        m_pD2D->dc->DrawBitmap(pBitmap.Get(), iconRectf);
      }
    }
  }

  auto hrEnd = m_pD2D->dc->EndDraw();
  if (FAILED(hrEnd)) {
    DEBUG << "EndDraw failed: " << HRESULTToString(hrEnd);
    DeviceResources::Get().Reset();
    m_pD2D->InitDirect2D();
    return;
  }
  // Make the swap chain available to the composition engine
  HRESULT hrPresent = m_pD2D->swapChain->Present(1, 0);  // sync
  if (hrPresent == DXGI_ERROR_DEVICE_REMOVED ||
      hrPresent == DXGI_ERROR_DEVICE_RESET) {
    DEBUG << "Device lost during Present: " << HRESULTToString(hrPresent);
    DeviceResources::Get().Reset();
    m_pD2D->InitDirect2D();
  } else if (FAILED(hrPresent)) {
    DEBUG << "Present failed: " << HRESULTToString(hrPresent);
    DeviceResources::Get().Reset();
    m_pD2D->InitDirect2D();
  }
#endif  // #if 0 存档结束
}

// ---------------------------------------------------------------------------
// 青简 CPU 位图绘制：复用 Layout 算出的矩形 + UIStyle 的颜色，用 GDI 重画一遍，
// 最后 UpdateLayeredWindow 提交。3D 光影（off/glass/neon）由 BitmapRenderer
// 单遍 SDF 完成，不叠多层模糊以避免输入延迟；lighting=0 完整保留原平面路径。
// 完全立体模式绘制三层渐晕外投影；状态图标位图仍不绘制。
// ---------------------------------------------------------------------------
void WeaselPanel::DoPaintBitmap() {
  if (!m_hWnd || !m_layout || !m_pD2D)
    return;
  const CSize& content = m_layout->GetContentSize();  // 物理像素
  if (content.cx <= 0 || content.cy <= 0)
    return;
  // QingjianWindowFit: keep the DIB exactly as wide as the layered window.
  const float dpiScale = m_pD2D ? m_pD2D->m_dpiScaleLayout : 1.0f;
  const float dpiY = m_pD2D->m_dpiY;
  const int bitmapWidth = content.cx + QingjianExtraWidth(
      m_candidateCount, m_style.lighting, dpiScale, dpiY,
      QingjianEffectivePoint(m_style.font_point, m_candidateCount, m_style.lighting), content.cx,
      [&](int i) { return m_layout->GetCandidateRect(i).top; });
  // QingjianAdaptiveBall: 与 _ResizeWindow 用同一套公式算 DIB 高度，
  // 保证 UpdateLayeredWindow 提交的尺寸和球的行数匹配。
  auto getStrForHeight = [&](int i) -> std::wstring {
    return (i >= 0 && i < static_cast<int>(m_ctx.cinfo.candies.size()))
               ? m_ctx.cinfo.candies[i].str
               : std::wstring();
  };
  const int originForHeight =
      m_candidateCount > 0 ? m_layout->GetCandidateRect(0).top : 0;
  const int bitmapHeight = QingjianGroupedHeight(
      m_candidateCount, m_style.lighting, dpiScale, dpiY,
      QingjianEffectivePoint(m_style.font_point, m_candidateCount, m_style.lighting), originForHeight,
      content.cy, getStrForHeight);
  if (!m_bitmap.Begin(bitmapWidth, bitmapHeight))
    return;
  m_bitmap.Clear();

  // QingjianEqualCircle (2026-11-10 FINAL): every candidate that can keep a
  // readable font inside an equal circle goes there; long text wraps up to
  // 3 lines with per-line palette colors, font size is NOT forced equal.
  // If even 3 lines would shrink the font below 28% of the base point, the
  // candidate falls back to the wide capsule ("字太小就用长条").
  // Phone numbers are always circles with the fixed 3/4/4 split.
  // Max 3 shapes per row; number labels keep their original order.
  const int gLighting =
      (m_style.lighting >= 0 && m_style.lighting <= 3) ? m_style.lighting : 2;
  const bool grouped = (gLighting == 3 && m_candidateCount > 0);
  // QingjianAdaptiveGapV3: 所有间距由球直径自适应, 并夹紧上限。
  const int nominalSide = QingjianNominalSide(
      QingjianEffectivePoint(m_style.font_point, m_candidateCount, m_style.lighting), dpiScale, dpiY);
  const QingjianGap gGapM = QingjianGapOf(nominalSide, dpiScale);
  const int gShadow = gGapM.shadow;
  const int gGap = gGapM.gapX;
  const int gPad = gGapM.pad;
  struct GSlot {
    int x = 0, y = 0, w = 0, h = 0;
  };
  std::vector<GSlot> gSlots(m_candidateCount);
  int gSide = 0;
  int gRectW = 0;
  int gPoint = QingjianEffectivePoint(m_style.font_point, m_candidateCount, m_style.lighting);
  // QingjianAdaptiveBall: 每颗球单独的字号; gPoint 只作基准与非 sphere 回退。
  // QingjianAdaptiveBallV2: 正文/注释两套独立字号。
  std::vector<int> ballPoint(m_candidateCount, gPoint);
  std::vector<int> ballCmtPoint(m_candidateCount,
                                (std::max)(8, gPoint * 45 / 100));
  const std::wstring cmtFace = m_style.comment_font_face.empty()
                                   ? m_style.font_face
                                   : m_style.comment_font_face;
  const std::wstring labelFace = m_style.label_font_face.empty()
                                     ? m_style.font_face
                                     : m_style.label_font_face;
  if (grouped) {
    const bool singleBall = (m_candidateCount == 1);
    std::vector<int> circles, rects;
    for (int i = 0; i < m_candidateCount; ++i) {
      const std::wstring t =
          (i < static_cast<int>(m_ctx.cinfo.candies.size()))
              ? m_ctx.cinfo.candies[i].str
              : std::wstring();
      // QingjianEqualCircle (最终定案): 能保住可读字号的候选进等大正圆,
      // 折行后字号过小 / 极端超长的回退横胶囊。与 QingjianGroupedRows /
      // 窗口高度共用同一判定, 保证几何不错位。
      if (QingjianNeedsCapsule(t))
        rects.push_back(i);
      else
        circles.push_back(i);
    }
    const int rowsC = (static_cast<int>(circles.size()) + 2) / 3;
    const int rowsR = (static_cast<int>(rects.size()) + 2) / 3;
    const int totalRows = (std::max)(1, rowsC + rowsR);

    const CRect firstRect = m_layout->GetCandidateRect(0);
    const int originX = firstRect.left;   // caret-relative left edge
    const int originY = firstRect.top;
    // QingjianAdaptiveGapV3: 列宽不再取 HorizontalLayout 的 cellW (那是给
    // 整行胶囊准备的 200+px 槽宽, 小球摊进去就是截图里的左右大空带)。
    // 改按窗口可用宽度 / 3 列算, 球与球之间只留 gapX。
    const int usableW =
        (std::max)(DPI_SCALE(60), bitmapWidth - 2 * gGapM.edge);
    // QingjianDpiFit: dividing by 3 even for ONE candidate clamped the ball
    // to ~half its nominal diameter (45px vs 102px at font_point=66), which
    // made the unique-candidate ball tiny and broke wrapped-text fitting.
    // Match the column count used when widening the window.
    const int layoutCols = (std::min)(3, (std::max)(1, m_candidateCount));
    const int colW = (std::max)(
        DPI_SCALE(24),
        (usableW - (layoutCols - 1) * gGapM.gapX) / layoutCols);
    int sideCapW = colW - 2 * gShadow;
    if (sideCapW < DPI_SCALE(24))
      sideCapW = DPI_SCALE(24);
    const int basePx = static_cast<int>(gPoint * dpiY / 72.0f);
    const int wantedSide = basePx + 2 * gPad + DPI_SCALE(8);
    // The window was widened for layoutCols columns, so the ball must never
    // be clamped below its nominal diameter (stable at 100/125/150% DPI).
    if (sideCapW < wantedSide)
      sideCapW = wantedSide;
    gSide = (std::min)(wantedSide, sideCapW);
    if (gSide < DPI_SCALE(24))
      gSide = DPI_SCALE(24);
    // QingjianAdaptiveGapV3: 行距严格 = 球高 + 阴影 + 自适应行间净距,
    // 不再按窗口高度均分 (那会制造上下大空带)。
    int rowPitch = gSide + gGapM.pitchExtra();
    gRectW = (std::min)(colW - 2 * gShadow,
                        (std::max)(gSide + 2 * gGapM.gapX,
                                   gSide * 17 / 10));
    if (gRectW < gSide)
      gRectW = gSide;

    // QingjianStableSize: keep the SAME gSide / rowPitch for one candidate
    // as for many. Enlarging it made the ball oversized and made the whole
    // window jump each time the candidate count changed while typing.
    // Long candidates wrap to multiple lines inside this fixed ball instead.
    (void)singleBall;

    // QingjianAdaptiveGapV3: 每行按【实际球数】紧凑排列并在窗口里水平居中。
    // 列步进 = 球宽 + gapX, 而不是 layout 的 cellW; 两侧留白自动对称。
    auto placeGroup = [&](const std::vector<int>& idxs, int rowBase, int w,
                          int h) {
      const int n = static_cast<int>(idxs.size());
      const int groupRows = (n + 2) / 3;
      for (int r = 0; r < groupRows; ++r) {
        const int cnt = (std::min)(3, n - r * 3);
        // QingjianCursorAlign: centering the row in the widened window pushed
        // the balls far to the right of the caret. Keep them aligned to the
        // Layout's first candidate rect (which follows the caret).
        const int startX = originX;
        for (int c = 0; c < cnt; ++c) {
          GSlot slot;
          slot.x = startX + gShadow + c * (w + gGapM.gapX);
          slot.y = originY + (rowBase + r) * rowPitch + (rowPitch - h) / 2;
          slot.w = w;
          slot.h = h;
          gSlots[idxs[r * 3 + c]] = slot;
        }
      }
    };
    placeGroup(circles, 0, gSide, gSide);
    placeGroup(rects, rowsC, gRectW, gSide);

    // QingjianAdaptiveBallV2: 正文优先。
    // 注释绝不参与正文缩放 —— 它改用独立小字号占球的右下角分区,
    // 因此带长编码注释的单字候选仍能保持配置的 66pt 大字。
    for (int i = 0; i < m_candidateCount; ++i) {
      const GSlot& s = gSlots[i];
      const int innerW = s.w - 2 * (gPad + gGapM.extra);
      const int innerH = s.h - 2 * (gPad + gGapM.extra);
      if (innerW <= 0 || innerH <= 0)
        continue;
      const std::wstring body =
          (i < static_cast<int>(m_ctx.cinfo.candies.size()))
              ? m_ctx.cinfo.candies[i].str
              : std::wstring();
      std::wstring cmt =
          (i < static_cast<int>(m_ctx.cinfo.comments.size()))
              ? m_ctx.cinfo.comments[i].str
              : std::wstring();
      // 2026-11-20（A3）**已回退**：原来这里把悬停那一条的注解换成「码 xxxx」，
      // 但候选高度是按注解高度算的 —— 注解变短，候选就跟着变矮且不还原
      // （用户实测「鼠标放第一个候选上，它变小了」）。
      // 悬停显示编码这条路在**候选窗内**走不通，已改到反查窗里（Ctrl+/ 看编码）。
      // QingjianReversePriority (2026-11-11 用户最终定案，方向已按用户更正):
      //   **反查注释占大头，候选文字落到下部窄带，但保底可读。**
      // 旧代码正好相反：注释按正文 45% 再按 60% 宽限一路缩，长编码实测掉到
      // 7pt（约 9px 高），反查真正要看的信息反而看不清。
      // 新几何：注释吃上部（最多两行、整幅内框宽、字号拟合 + 确定性分段 +
      // 省略号收尾），候选吃底部窄带（= 注释字号 55%，16pt 硬下限）。
      if (!cmt.empty()) {
        const int cmtAvailH = (std::max)(DPI_SCALE(12), innerH * 68 / 100);
        int cp = (std::max)(10, gPoint);
        for (int pass = 0; pass < 3; ++pass) {
          HFONT fc = MakeQingjianFont(cmtFace, cp, dpiY);
          // QingjianFontCache: `fc` 由跨帧字体缓存持有，不要 delete。
          const int step =
              static_cast<int>(cp * dpiY / 72.0f) + DPI_SCALE(2);
          const std::vector<std::wstring> parts =
              QingjianWrapAnnot(fc, cmt, innerW, 2);
          const int usedH =
              static_cast<int>(parts.size()) * (std::max)(1, step);
          int np = cp;
          if (usedH > cmtAvailH && usedH > 0)
            np = (std::min)(np, cp * cmtAvailH / usedH);
          for (const std::wstring& part : parts) {
            const int w = MeasureQingjianDrawText(fc, part);
            if (w > innerW && w > 0)
              np = (std::min)(np, cp * innerW / w);
          }
          if (np < kQingjianCmtMinPoint)
            np = kQingjianCmtMinPoint;
          if (np >= cp)
            break;
          cp = np;
        }
        // 候选是右下角的小锚点，反查注释才是主角。
        int bp = (std::max)(16, cp * 55 / 100);
        if (bp > cp)
          bp = cp;
        ballPoint[i] = bp;
        ballCmtPoint[i] = cp;
        continue;   // 反查球到此为止：正文拟合不再参与（避免覆盖字号）
      }
      // QingjianCirclePlan: 字号与行数由同一个预测模型一次给定, 不再从
      // gPoint 起步迭代 —— 旧做法 WrapLines 会把剩余字符全塞进最后一行,
      // 那一行的超宽把字号一路压到 10pt, 折行等于白做 (final_verify 实测)。
      const QingjianCirclePlan plan =
          QingjianMakePlan(QingjianVisualWidth(body));
      int p = (std::max)(10, static_cast<int>(gPoint * plan.ratio));
      // QingjianWrapFit: fit the point size against the WRAPPED candidate,
      // not its single-line width. A long candidate can use 2-3 short lines
      // at a larger point size instead of being shrunk to ~10pt, which keeps
      // the ball visually balanced. Inner-box clipping still guarantees that
      // no glyph escapes the ball.
      for (int pass = 0; pass < 3; ++pass) {
        HFONT fb = MakeQingjianFont(m_style.font_face, p, dpiY);
        // QingjianFontCache: `fb` is owned by the cross-frame font cache.
        // Deleting it invalidates the handle reused by ballFonts() in this
        // very frame and by every later frame, which breaks adaptive sizing
        // (measure falls back to the default font). See font_cache_probe.cpp.
        const int bodyPx = static_cast<int>(p * dpiY / 72.0f);
        // GDI 单行实际略高于 lfHeight, 留 4px 给下缘/拼音尾字母。
        const int bodyStep = bodyPx + DPI_SCALE(4);
        // QingjianTierSplit (2026-11-10 21:10): 确定性分层的候选, 字号拟合
        // 与绘制必须用【同一组分段】, 否则算出来的字号配不上画出来的行数。
        // 手机号 3/4/4、四字成语 2+2; 其余按预测模型行数做宽度折行。
        // QingjianWrapFirst: 折行先于缩字, 下面 3-pass 只做真实 GDI 测量
        // 的安全收敛 (DPI / 字体与模型有偏差时再微调), 不再决定分几行。
        const std::vector<std::wstring> fixedTiers = QingjianFixedTiers(body);
        const int maxLines = fixedTiers.empty()
            ? plan.lines : static_cast<int>(fixedTiers.size());
        const std::vector<std::wstring> parts = fixedTiers.empty()
            ? QingjianWrapLines(fb, body, innerW, maxLines)
            : fixedTiers;
        const int usedH = static_cast<int>(parts.size()) *
                          (std::max)(1, bodyStep);
        int np = p;
        if (usedH > innerH && usedH > 0)
          np = (std::min)(np, p * innerH / usedH);
        // 逐段检宽: 手机号每段都要量, 不能只看最后一段。
        for (const std::wstring& part : parts) {
          const int w = MeasureQingjianDrawText(fb, part);
          if (w > innerW && w > 0)
            np = (std::min)(np, p * innerW / w);
        }
        if (np < 10)
          np = 10;
        if (np >= p)
          break;
        p = np;
      }
      // 无注释的球：注释字号位只作占位（不会被绘制）。
      ballPoint[i] = p;
      ballCmtPoint[i] = (std::max)(kQingjianCmtMinPoint, p * 55 / 100);
    }
  }
  const int mainPoint =
      grouped ? gPoint : (QingjianEffectivePoint(m_style.font_point, m_candidateCount, m_style.lighting));
  const int labelPoint =
      grouped ? gPoint
              : (m_style.label_font_point > 0 ? m_style.label_font_point
                                              : m_style.font_point);
  const int groupedCmtPoint =
      grouped ? gPoint
              : (m_style.comment_font_point > 0 ? m_style.comment_font_point
                                                : m_style.font_point);

  HFONT hMain =
      MakeQingjianFont(m_style.font_face, mainPoint, dpiY);
  HFONT hLabel = MakeQingjianFont(
      m_style.label_font_face.empty() ? m_style.font_face
                                      : m_style.label_font_face,
      labelPoint, dpiY);
  HFONT hCmt = MakeQingjianFont(
      m_style.comment_font_face.empty() ? m_style.font_face
                                        : m_style.comment_font_face,
      groupedCmtPoint, dpiY);

  // QingjianSplitBottomRight (2026-11-09 user screenshots): the 98WB radical
  // string used to be 32pt and sat inline with the candidate body, which made
  // every ball too long and clipped the trailing code letters. Draw it smaller
  // in the ball's bottom-right corner instead of competing with the body.
  const int cmtPoint = m_style.comment_font_point > 0
                           ? m_style.comment_font_point
                           : m_style.font_point;
  int smallCmtPoint = cmtPoint * 60 / 100;
  if (smallCmtPoint < 8)
    smallCmtPoint = 8;
  const int smallCmtPx = static_cast<int>(smallCmtPoint * dpiY / 72.0f);
  HFONT hCmtSmall = MakeQingjianFont(
      m_style.comment_font_face.empty() ? m_style.font_face
                                        : m_style.comment_font_face,
      grouped ? gPoint : smallCmtPoint, dpiY);

  // QingjianTopLeftNumber: a small, separate font for the candidate number
  // pinned to the ball's top-left corner, leaving the whole ball to the body.
  const int numPoint =
      grouped ? (std::max)(10, gPoint * 45 / 100) : labelPoint;
  HFONT hNum = MakeQingjianFont(
      m_style.label_font_face.empty() ? m_style.font_face
                                      : m_style.label_font_face,
      numPoint, dpiY);

  // QingjianAdaptiveBall: 逐球字号 -> HFONT 缓存。key 是 point, 同一帧里
  // 相同字号的球共用句柄, 帧末统一释放。lighting != 3 时不会命中。
  struct BallFonts {
    HFONT body = nullptr;
    HFONT cmt = nullptr;
    HFONT num = nullptr;
  };
  std::map<int, BallFonts> ballFontCache;
  auto ballFonts = [&](int p, int cp) -> BallFonts& {
    const int key = p * 512 + cp;
    auto it = ballFontCache.find(key);
    if (it != ballFontCache.end())
      return it->second;
    BallFonts f;
    f.body = MakeQingjianFont(m_style.font_face, p, dpiY);
    f.cmt = MakeQingjianFont(cmtFace, cp, dpiY);
    f.num = MakeQingjianFont(labelFace, (std::max)(10, p * 35 / 100), dpiY);
    return ballFontCache.emplace(key, f).first->second;
  };

  // 颜色推导（与 D2D::LightenColor / DarkenColor 同公式；只改 RGB，保留 alpha）。
  auto lighten = [](uint32_t c, float amt) -> uint32_t {
    const int a = static_cast<int>((c >> 24) & 0xFF);
    const int b = static_cast<int>((c >> 16) & 0xFF);
    const int g = static_cast<int>((c >> 8) & 0xFF);
    const int r = static_cast<int>(c & 0xFF);
    auto L = [amt](int v) {
      const int nv = static_cast<int>(v + (255 - v) * amt);
      return nv > 255 ? 255 : nv;
    };
    return static_cast<uint32_t>((a << 24) | (L(b) << 16) | (L(g) << 8) |
                                 L(r));
  };
  auto darken = [](uint32_t c, float amt) -> uint32_t {
    const int a = static_cast<int>((c >> 24) & 0xFF);
    const int b = static_cast<int>((c >> 16) & 0xFF);
    const int g = static_cast<int>((c >> 8) & 0xFF);
    const int r = static_cast<int>(c & 0xFF);
    auto D = [amt](int v) {
      return static_cast<int>(v * (1.0f - amt) + 0.5f);
    };
    return static_cast<uint32_t>((a << 24) | (D(b) << 16) | (D(g) << 8) |
                                 D(r));
  };

  // 青简试验包默认 neon；m_style.lighting 由 RimeWithWeasel 按配置填充。
  const int lighting =
      (m_style.lighting >= 0 && m_style.lighting <= 3) ? m_style.lighting : 2;

  // 高亮表面判定：对齐 WeaselPanel::_HighlightRect 的 RGB 比较（忽略 alpha）。
  auto isEmphasized = [&](uint32_t back) -> bool {
    const uint32_t rgb = back & 0x00FFFFFF;
    return (COLORNOTTRANSPARENT(m_style.hilited_candidate_back_color) &&
            rgb == (m_style.hilited_candidate_back_color & 0x00FFFFFF)) ||
           (COLORNOTTRANSPARENT(m_style.hilited_back_color) &&
            rgb == (m_style.hilited_back_color & 0x00FFFFFF)) ||
           (COLORNOTTRANSPARENT(m_style.hilited_mark_color) &&
            rgb == (m_style.hilited_mark_color & 0x00FFFFFF)) ||
           (COLORNOTTRANSPARENT(m_style.hilited_candidate_border_color) &&
            rgb == (m_style.hilited_candidate_border_color & 0x00FFFFFF));
  };

  // 3D 光影：把 D2D 版 _HighlightRect 的算法接到 CPU 位图后端（单遍 SDF）。
  auto fillLighting = [&](CRect rc, int radius, uint32_t back) {
    if (COLORTRANSPARENT(back) || rc.IsRectNull())
      return;
    if (lighting == 0) {  // off：逐字节保留改造前的平面路径
      m_bitmap.FillRoundedRect(rc, radius, back);
      return;
    }
    const bool em = isEmphasized(back);
    uint32_t top, bottom, glow = 0;
    float hl, sh;
    if (lighting == 3) {  // sphere：立体玻璃球（每个候选一颗球）
      // 旧写法 a = min(alpha + 0x28, 0x60) 会把 0xFF 不透明底也钳到 0x60：
      // 深空雕球·金属浮雕这类不透明方案被 DWM 与桌面混合成浅灰，桌面文字
      // 透出、深色球体消失（2026-11-08 真实分层窗截图 + alpha 直方图定位）。
      // 现在只对近乎透明的底抬到可见区间；不透明方案原样保留 0xFF。
      // windows.h defines min/max macros; A() lives only in BitmapRenderer.cpp.
      const uint32_t a0 = (back >> 24) & 0xFFu;
      const uint32_t a = (a0 >= 0x28u)
                             ? a0
                             : ((a0 + 0x28u > 0x60u) ? 0x60u : (a0 + 0x28u));
      const uint32_t opaque = (back & 0x00FFFFFFu) | (a << 24);
      top = lighten(opaque, 0.30f);
      bottom = darken(opaque, 0.16f);
      hl = 0.18f;
      sh = 0.26f;
      glow = 0;
    } else if (lighting == 1) {  // glass：玻璃浮雕·柔光
      top = lighten(back, em ? 0.30f : 0.16f);
      bottom = darken(back, em ? 0.22f : 0.14f);
      hl = em ? 0.78f : 0.5f;
      sh = em ? 0.5f : 0.34f;
    } else {  // neon：竹林墨绿 · 完全立体加强版
      // 旧参数把底色压暗 45~70%，渐变层次几乎消失 —— 这是「立体感不强」的
      // 根因。现在保留墨绿本色，用更宽的竖向渐变、3px 加厚斜面、更强的
      // 内缘发光、5 层渐晕投影和逐行凸起建立明确景深。
      top = lighten(darken(back, 0.02f), 0.30f);
      bottom = darken(back, 0.48f);
      hl = em ? 1.0f : 0.92f;
      sh = 0.78f;
      glow = lighten(back, em ? 0.80f : 0.70f);
    }
    m_bitmap.FillRoundedLighting(rc, radius, top, bottom, glow, lighting, hl,
                                 sh);
    if (lighting == 2) {
      // 3px 顶部白高光 + 3px 底部暗边，形成可辨认的斜面厚度。
      const int inset = radius + 2;
      if (rc.right - rc.left > inset * 2 && rc.bottom - rc.top > 10) {
        m_bitmap.FillRoundedRect(
            CRect(rc.left + inset, rc.top + 1, rc.right - inset, rc.top + 4),
            1, 0xB0FFFFFFu);
        m_bitmap.FillRoundedRect(
            CRect(rc.left + inset, rc.bottom - 4, rc.right - inset,
                  rc.bottom - 1),
            1, 0x960C1E10u);
      }
    }
  };

  // 5 层渐晕 —— **2026-11-26 用户要求：边缘发光、高斯模糊拉到最大**。
  //
  // 原来是「暗色外投影」（0x0A081A0E…），现在改成**白色发光**：
  // 亮色 + 更大的扩散半径（24/18/12/6/2），alpha 由外向内递增，
  // 叠起来就是一圈柔和的辉光，视觉上等价于高斯模糊。
  auto drawShadow = [&](CRect rc, int radius) {
    if (lighting < 2)
      return;
    const int blur[5] = {24, 18, 12, 6, 2};
    const uint32_t layer[5] = {0x14FFFFFFu, 0x1EFFFFFFu, 0x2AFFFFFFu,
                               0x38FFFFFFu, 0x46FFFFFFu};
    for (int k = 0; k < 5; ++k) {
      CRect s = rc;
      s.InflateRect(blur[k], blur[k]);
      m_bitmap.FillRoundedRect(s, radius + blur[k], layer[k]);
    }
  };

  // 文字：Layout 矩形 + UIStyle 颜色 -> 预乘 alpha GDI 文字
  auto drawText = [&](CRect rc, const std::wstring& s, uint32_t color,
                      HFONT font) {
    if (COLORTRANSPARENT(color) || rc.IsRectNull() || s.empty() || !font)
      return;
    m_bitmap.DrawTextGdi(rc, s.c_str(), static_cast<int>(s.size()), color,
                         font);
  };
  // Qingjian3DText: dark drop shadow + light bevel highlight + body.
  // Three GDI passes make the glyph read as embossed on the sphere.
  auto drawText3D = [&](CRect rc, const std::wstring& s, uint32_t color,
                        HFONT font) {
    if (s.empty() || !font || rc.IsRectNull())
      return;
    CRect shadow = rc;
    shadow.OffsetRect(0, DPI_SCALE(1));
    drawText(shadow, s, 0x28000000u, font);
    CRect bevel = rc;
    bevel.OffsetRect(0, -DPI_SCALE(1));
    drawText(bevel, s, 0x18FFFFFFu, font);
    drawText(rc, s, color, font);
  };
  auto fillRound = [&](CRect rc, int radius, uint32_t color) {
    fillLighting(rc, radius, color);
  };

  if (!hide_candidates) {
    // ---- 背景（圆角 + 3D 光影 + 可选边框），无外阴影 ----
    // 2026-11-08「只保留圆」：sphere(3) 档不画整窗底板与 5 层全窗投影，
    // 圆与圆之间保持 alpha=0 直接透出桌面；每颗候选仍画自己的球，
    // 预编辑在下面单独补一颗胶囊。off/glass/neon 三档保持原样。
    const bool balls_only = (lighting == 3);
    const bool should_draw_background =
        ((!m_ctx.empty() && !m_style.inline_preedit) ||
         (m_style.inline_preedit && (m_candidateCount || !m_ctx.aux.empty())));
    if (should_draw_background && !balls_only) {
      CRect rc = m_layout->GetContentRect();
      drawShadow(rc, DPI_SCALE(m_style.round_corner_ex));
      const int radius = DPI_SCALE(m_style.round_corner_ex);
      const int borderPx = DPI_SCALE(m_style.border);
      const uint32_t backTop = lighten(m_style.back_color, 0.12f);
      if (COLORNOTTRANSPARENT(m_style.border_color) && borderPx > 0) {
        m_bitmap.FillRoundedRect(rc, radius, m_style.border_color);
        CRect inner = rc;
        inner.DeflateRect(borderPx, borderPx);
        const int innerRadius = radius > borderPx ? radius - borderPx : 0;
        if (lighting == 0)
          m_bitmap.FillRoundedRect(inner, innerRadius, m_style.back_color,
                                   backTop);
        else
          fillLighting(inner, innerRadius, m_style.back_color);
      } else {
        if (lighting == 0)
          m_bitmap.FillRoundedRect(rc, radius, m_style.back_color, backTop);
        else
          fillLighting(rc, radius, m_style.back_color);
      }
    }

    // ---- preedit / aux 文本（含高亮段与翻页箭头）----
    auto drawTextField = [&](const Text& text, bool isPreedit, HFONT font) {
      const std::wstring& t = text.str;
      if (t.empty())
        return;
      const TextRange& range = m_layout->GetPreeditRange();
      const int offY = m_istorepos
                           ? (isPreedit ? m_offsety_preedit : m_offsety_aux)
                           : 0;
      // 只保留圆时没有整窗底板，预编辑/辅助文字必须自带一颗胶囊，
      // 否则编码会直接浮在桌面上看不清（与效果图一致）。
      if (balls_only) {
        CRect pill = isPreedit ? m_layout->GetPreeditRect()
                               : m_layout->GetAuxiliaryRect();
        if (offY)
          pill.OffsetRect(0, offY);
        pill.InflateRect(DPI_SCALE(m_style.hilite_padding_x),
                         DPI_SCALE(m_style.hilite_padding_y));
        fillRound(pill, DPI_SCALE(m_style.round_corner),
                  m_style.candidate_back_color);
      }
      if (range.start < range.end && range.end <= static_cast<int>(t.size())) {
        const std::wstring before = t.substr(0, range.start);
        const std::wstring hi =
            t.substr(range.start, range.end - range.start);
        const std::wstring after = t.substr(range.end);
        CRect rcBefore = isPreedit ? m_layout->GetPreeditBeforeRect()
                                   : m_layout->GetAuxBeforeRect();
        CRect rcHi = isPreedit ? m_layout->GetPreeditHiliteRect()
                               : m_layout->GetAuxHiliteRect();
        CRect rcAfter = isPreedit ? m_layout->GetPreeditAfterRect()
                                  : m_layout->GetAuxAfterRect();
        if (offY) {
          rcBefore.OffsetRect(0, offY);
          rcHi.OffsetRect(0, offY);
          rcAfter.OffsetRect(0, offY);
        }
        if (!before.empty())
          drawText(rcBefore, before, m_style.text_color, font);
        if (!rcHi.IsRectNull()) {
          CRect hib = rcHi;
          hib.InflateRect(DPI_SCALE(m_style.hilite_padding_x),
                          DPI_SCALE(m_style.hilite_padding_y));
          fillRound(hib, DPI_SCALE(m_style.round_corner),
                    m_style.hilited_back_color);
          drawText(rcHi, hi, m_style.hilited_text_color, font);
        }
        if (!after.empty())
          drawText(rcAfter, after, m_style.text_color, font);
      } else {
        CRect rcText = isPreedit ? m_layout->GetPreeditRect()
                                 : m_layout->GetAuxiliaryRect();
        if (offY)
          rcText.OffsetRect(0, offY);
        drawText(rcText, t, m_style.text_color, font);
      }
      if (isPreedit && m_candidateCount && !m_style.inline_preedit &&
          COLORNOTTRANSPARENT(m_style.prevpage_color) &&
          COLORNOTTRANSPARENT(m_style.nextpage_color)) {
        CRect prc = m_layout->GetPrepageRect();
        CRect nrc = m_layout->GetNextpageRect();
        if (m_istorepos) {
          prc.OffsetRect(0, m_offsety_preedit);
          nrc.OffsetRect(0, m_offsety_preedit);
        }
        drawText(prc, std::wstring(L"<"),
                 m_ctx.cinfo.currentPage ? m_style.prevpage_color
                                         : m_style.text_color,
                 font);
        drawText(nrc, std::wstring(L">"),
                 m_ctx.cinfo.is_last_page ? m_style.text_color
                                          : m_style.nextpage_color,
                 font);
      }
    };
    if (!m_layout->IsInlinePreedit() && !m_ctx.preedit.empty())
      drawTextField(m_ctx.preedit, true, hMain);
    if (!m_ctx.aux.empty())
      drawTextField(m_ctx.aux, false, hMain);

    // ---- 候选列表（背景 + 序号 + 文字 + 注释）----
    if (m_candidateCount > 0) {
      const int highlighted =
          (m_ctx.cinfo.highlighted >= 0 &&
           m_ctx.cinfo.highlighted < m_candidateCount)
              ? m_ctx.cinfo.highlighted
              : -1;
      const std::vector<Text>& candidates = m_ctx.cinfo.candies;
      const std::vector<Text>& comments = m_ctx.cinfo.comments;
      const std::vector<Text>& labels = m_ctx.cinfo.labels;
      const int padx = DPI_SCALE(m_style.hilite_padding_x);
      const int pady = DPI_SCALE(m_style.hilite_padding_y);
      int rr = DPI_SCALE(m_style.round_corner);
      // QingjianBallGap: sphere(3) balls are laid out at HorizontalLayout's
      // candidate rectangles. candidate_spacing is clamped to
      // 2*hilite_padding_x (24) and the 3-layer outer shadow expands each
      // ball by up to 9px, so adjacent shadows overlap. Scheme 1 (user pick)
      // pushes the NEXT ball right by (shadow + 4px); the text follows fitX.
      // Wrapped rows / vertical layouts reset via prev_ball_top.
      // QingjianBallClip: the layered-window width comes from Layout, so a
      // pushed ball must never cross it (3rd column was cut in half).
      const int contentRight = bitmapWidth - gGapM.edge;
      // QingjianSlotWidth: each ball MUST stay inside the horizontal slot
      // that HorizontalLayout assigned to it. The sphere shadow inflates the
      // visible silhouette by 9px on each side, so reserve exactly that.
      const int ballShadow = gGapM.shadow;
      const int ballClearGap = gGapM.gapX;
      const int ballPad = gPad;   // QingjianAdaptiveGapV3: 随球径自适应
      const int textPad = balls_only ? ballPad : padx;
      for (int i = 0; i < m_candidateCount; ++i) {
        const bool hilited = (i == highlighted);
        const int offY = m_istorepos ? m_offsetys[i] : 0;
        // QingjianAdaptiveBall: 本球专用字号/字体, 不拖累旁边的候选。
        HFONT fMain = hMain, fCmtSmall = hCmtSmall, fLabel = hLabel,
              fNum = hNum;
        int ballPt = gPoint;
        if (grouped) {
          ballPt = ballPoint[i];
          BallFonts& bf = ballFonts(ballPt, ballCmtPoint[i]);
          if (bf.body) fMain = bf.body;
          if (bf.cmt) fCmtSmall = bf.cmt;
          if (bf.num) { fLabel = bf.num; fNum = bf.num; }
        }

        // 选中项 / 普通项背景
        const uint32_t back = hilited
                                  ? m_style.hilited_candidate_back_color
                                  : m_style.candidate_back_color;
        CRect hrc = m_layout->GetCandidateRect(i);
        if (offY)
          hrc.OffsetRect(0, offY);
        hrc.InflateRect(textPad, pady);

        // 2026-11-08「自适应胶囊」：sphere 档不再把每颗球拉满整行。
        // 用真实 HFONT 量出 序号 + 正文 + 注释 的宽度并收缩球宽；
        // 三段文字随后紧凑重排，垂直位置仍沿用 Layout 算好的矩形。
        const int fitGap = DPI_SCALE(2);
        std::wstring fitLabel, fitComment;
        int wL = 0, wC = 0, wM = 0;
        int gL = fitGap, gM = fitGap;
        if (balls_only) {
          if (i < static_cast<int>(labels.size()))
            fitLabel = FormatCandidateLabel(
                labels[i].str, m_style.label_text_format.c_str());
          if (i < static_cast<int>(candidates.size()))
            wC = MeasureQingjianText(fMain, candidates[i].str);
          if (i < static_cast<int>(comments.size())) {
            fitComment = comments[i].str;
            // QingjianAdaptiveBall: 注释现在用 55% 字号并独占下方区域,
            // 不再和正文并排, 也不再按正文宽度测量。
            wM = MeasureQingjianDrawText(fCmtSmall, fitComment) +
                 DPI_SCALE(6);
          }
          wL = MeasureQingjianText(fLabel, fitLabel);
          gL = wL ? fitGap : 0;
          gM = wM ? fitGap : 0;

          // QingjianBallGap / QingjianBallClip / QingjianSlotWidth:
          // do NOT push balls right (that only moves the overlap to the
          // window edge and QingjianBallClip then clamps them back).
          // Instead fit every ball inside its own layout slot, leaving
          // room for the 9px shadow on both sides + a 4px clear gap.
          // QingjianGroupedLayout: use the slot computed for this candidate
          // (grouped by length, max 3 per row). No per-ball width fitting,
          // no right-edge fallback => 2, 3, 5 or 9 candidates all consistent.
          const GSlot& slot = gSlots[i];
          hrc.left = slot.x;
          hrc.right = slot.x + slot.w;
          hrc.top = slot.y;
          hrc.bottom = slot.y + slot.h;
          if (hrc.right > contentRight) {
            const int shift = hrc.right - contentRight;
            hrc.left -= shift;
            hrc.right -= shift;
          }
        }

        if (lighting == 2) {
          CRect shrc = hrc;
          shrc.OffsetRect(0, 3);
          m_bitmap.FillRoundedRect(shrc, rr, 0x38081A0Eu);
        }
        if (lighting == 3) {
          // 球体底部厚度 + 3 层柔和外投影（单遍位图，不新增 DIB）。
          const int half_h = hrc.Height() / 2;
          const int sphere_r = rr < half_h ? rr : half_h;
          CRect thick = hrc;
          thick.OffsetRect(0, 4);
          m_bitmap.FillRoundedRect(thick, sphere_r, 0x900B0C0Eu);
          const int blur[3] = {9, 5, 2};
          const uint32_t layer[3] = {0x18000000u, 0x28000000u,
                                    0x38000000u};
          for (int k = 0; k < 3; ++k) {
            CRect s = hrc;
            s.InflateRect(blur[k], blur[k]);
            s.OffsetRect(0, blur[k] / 2 + 2);
            m_bitmap.FillRoundedRect(s, sphere_r + blur[k], layer[k]);
          }
          rr = sphere_r;  // 半径 clamp 到行高一半 ⇒ 圆形/胶囊，不会是方块
        }
        if (COLORTRANSPARENT(back) && lighting == 2) {
          fillRound(hrc, rr, m_style.candidate_back_color);
        } else {
          fillRound(hrc, rr, back);
        }

        uint32_t labelColor = hilited ? m_style.hilited_label_text_color
                                      : m_style.label_text_color;
        uint32_t candColor = hilited ? m_style.hilited_candidate_text_color
                                     : m_style.candidate_text_color;
        // 多彩候选：非高亮项按调色板循环取色
        if (!hilited && !m_style.candidate_palette.empty()) {
          const int n = static_cast<int>(m_style.candidate_palette.size());
          candColor = m_style.candidate_palette[i % n];
        }
        // 2026-11-08：只把第一候选「正文」改为淡黄。label / 注释 / 预编辑
        // 编码全部保持原色，因此不需要改四处配置的
        // hilited_candidate_text_color，也不影响多彩候选调色板。
        if (balls_only && hilited && i == 0)
          candColor = kFirstCandidateBlue;

        uint32_t cmtColor = hilited ? m_style.hilited_comment_text_color
                                    : m_style.comment_text_color;

        // QingjianAdaptiveBallV2: 球内三区。
        //   * 序号: 左上角小字 (42%);
        //   * 正文: 球内居中, 保持配置字号, 太宽时最多折两行;
        //   * 注释: 独立小字号 (45%), 右下角 60% 宽的小区域,
        //           最多两行、右对齐, 不占正文宽度也不压正文字号。
        // 所有绘制矩形都收在 inner box 内, DrawTextGdi 用等宽临时 DIB
        // 硬裁剪, 字形不可能越出圆/胶囊边界。
        const int ballCy = (hrc.top + hrc.bottom) / 2;
        if (grouped) {
          const int insetX = gPad + gGapM.extra;
          const int insetY = gPad + gGapM.extra;
          CRect inner(hrc.left + insetX, hrc.top + insetY,
                      hrc.right - insetX, hrc.bottom - insetY);
          if (inner.right > hrc.right)
            inner.right = hrc.right;
          if (inner.bottom > hrc.bottom)
            inner.bottom = hrc.bottom;
          if (inner.Width() > 0 && inner.Height() > 0) {
            const int bodyPx = static_cast<int>(ballPt * dpiY / 72.0f);
            const int cmtPt = ballCmtPoint[i];
            const int cmtPx = static_cast<int>(cmtPt * dpiY / 72.0f);
            const int bodyStep = bodyPx + DPI_SCALE(4);
            const int cmtStep = cmtPx + DPI_SCALE(2);
            const int maxW = inner.Width();
            // QingjianReversePriority: 注释改用整幅内框宽（旧版只给 60% 宽，
            // 长编码必然挤成两行再缩字）。窄带在底部，宽度不妨碍候选。
            const int cmtW = (std::max)(DPI_SCALE(16), maxW);
            // 序号
            if (i < static_cast<int>(labels.size()) && !fitLabel.empty()) {
              const int nW = MeasureQingjianDrawText(fNum, fitLabel);
              const int nH = static_cast<int>(
                  (std::max)(10, ballPt * 35 / 100) * dpiY / 72.0f);
              CRect nrc(inner.left, inner.top,
                        (std::min)(static_cast<int>(inner.right),
                                   static_cast<int>(inner.left) + nW +
                                       DPI_SCALE(4)),
                        (std::min)(static_cast<int>(inner.bottom),
                                   static_cast<int>(inner.top) + nH +
                                       DPI_SCALE(2)));
              drawText3D(nrc, fitLabel, labelColor, fNum);
            }
            const std::wstring body =
                (i < static_cast<int>(candidates.size()))
                    ? candidates[i].str
                    : std::wstring();
            // QingjianTierSplit: 手机号 3/4/4、四字成语 2+2 走确定性分层,
            // 其余候选按预测模型行数折行 (最多 3 行)。与字号拟合共用同一组段。
            const std::vector<std::wstring> fixedTiers = QingjianFixedTiers(body);
            const QingjianCirclePlan drawPlan =
                QingjianMakePlan(QingjianVisualWidth(body));
            std::vector<std::wstring> bodyParts = fixedTiers.empty()
                ? QingjianWrapLines(fMain, body, maxW, drawPlan.lines)
                : fixedTiers;
            // QingjianReversePriority (2026-11-11 用户更正后定案):
            // 反查注释吃上部**大头**，候选文字落到下部窄带（保底可读）。
            std::vector<std::wstring> cmtParts =
                fitComment.empty()
                    ? std::vector<std::wstring>()
                    : QingjianWrapAnnot(fCmtSmall, fitComment, cmtW, 2);
            const int cmtH = static_cast<int>(cmtParts.size()) * cmtStep;
            // 候选窄带：注释下沿到内框下沿。无注释时整球仍归候选。
            const int bodyBandTop =
                static_cast<int>(inner.top) +
                (cmtParts.empty() ? 0 : cmtH + DPI_SCALE(2));
            int bodyBandBot = static_cast<int>(inner.bottom);
            if (bodyBandBot < bodyBandTop + bodyStep)
              bodyBandBot = bodyBandTop + bodyStep;
            if (bodyBandBot > static_cast<int>(inner.bottom))
              bodyBandBot = static_cast<int>(inner.bottom);
            const int bodyH = static_cast<int>(bodyParts.size()) * bodyStep;
            // 窄带里放不下就省略号收尾（编码本身才是反查要看的东西）。
            if (!fitComment.empty()) {
              for (std::wstring& part : bodyParts)
                part = QingjianEllipsize(fMain, part, maxW);
            }
            // QingjianTierBands (2026-11-10 21:10 用户定案): 多行文字按等分带
            // 铺满【候选自己的区域】—— 反查时该区域就是底部窄带。
            const int nLines = static_cast<int>(bodyParts.size());
            std::vector<int> lineTops(nLines, 0);
            if (nLines > 1) {
              const int bandH = (bodyBandBot - bodyBandTop) / nLines;
              for (int k = 0; k < nLines; ++k) {
                int t = bodyBandTop + k * bandH + (bandH - bodyStep) / 2;
                if (t < bodyBandTop)
                  t = bodyBandTop;
                if (t + bodyStep > bodyBandBot)
                  t = bodyBandBot - bodyStep;
                lineTops[k] = t;
              }
            } else {
              // QingjianReversePriority: 反查时候选只是「锚点」——贴右下角，
              // 上部整块留给反查注释（用户 2026-11-11 19:32 实机截图定案）。
              int t = fitComment.empty()
                          ? bodyBandTop + ((bodyBandBot - bodyBandTop) - bodyH) / 2
                          : (bodyBandBot - bodyH);
              if (t < bodyBandTop)
                t = bodyBandTop;
              lineTops[0] = t;
            }
            // 注释贴内框上沿起排，逐行下移。
            const int cmtTop = static_cast<int>(inner.top);
            // 单行绘制: 量真实宽度后定位, right/bottom 一律夹在 inner 内。
            auto drawLine = [&](const std::wstring& s, HFONT font,
                                uint32_t color, int top, int h,
                                int boxLeft, int boxW, bool center) {
              if (s.empty() || !font || h <= 0 || top >= inner.bottom)
                return;
              const int lw = MeasureQingjianDrawText(font, s);
              int left = center ? boxLeft + (boxW - lw) / 2
                                : boxLeft + boxW - lw;
              if (left < inner.left)
                left = inner.left;
              const int rightEdge =
                  (std::min)(static_cast<int>(inner.right), left + lw + 2);
              const int bottomEdge =
                  (std::min)(static_cast<int>(inner.bottom), top + h);
              CRect rc(left, top, rightEdge, bottomEdge);
              if (rc.Width() > 0 && rc.Height() > 0)
                drawText3D(rc, s, color, font);
            };
            // QingjianLinePalette (2026-11-10): 折行候选逐行换色, 让分行
            // 一眼可辨 (用户参考图「你们 / 好啊」上行绿、下行粉)。高亮项
            // 保持单色, 免得选中态和相邻候选混在一起。
            const size_t palN = m_style.candidate_palette.size();
            for (size_t k = 0; k < bodyParts.size(); ++k) {
              uint32_t lineColor = candColor;
              if (!hilited && bodyParts.size() > 1 && palN > 0)
                lineColor = m_style.candidate_palette[
                    (i + static_cast<int>(k)) % static_cast<int>(palN)];
              // 反查球：候选右对齐（右下角）；无注释的普通球仍居中。
              drawLine(bodyParts[k], fMain, lineColor,
                       lineTops[static_cast<int>(k)], bodyStep,
                       static_cast<int>(inner.left), maxW,
                       fitComment.empty());
            }
            for (size_t k = 0; k < cmtParts.size(); ++k)
              drawLine(cmtParts[k], fCmtSmall, cmtColor,
                       cmtTop + static_cast<int>(k) * cmtStep, cmtStep,
                       static_cast<int>(inner.left), maxW, true);
          }
        } else {
          // ---- 原平面/玻璃/霓虹路径, 行为逐字节保持 ----
          int fitX = hrc.left + textPad;
          const int ballCy2 = (hrc.top + hrc.bottom) / 2;
          const int uniTextH = 0;
          if (balls_only) {
            const int totalW = wL + gL + wC + gM + wM;
            const int spare =
                (hrc.right - hrc.left) - 2 * textPad - totalW;
            if (spare > 0)
              fitX += spare / 2;
          }
          if (i < static_cast<int>(labels.size())) {
            CRect lrc = m_layout->GetCandidateLabelRect(i);
            if (offY)
              lrc.OffsetRect(0, offY);
            const std::wstring label =
                balls_only ? fitLabel
                           : FormatCandidateLabel(
                                 labels[i].str,
                                 m_style.label_text_format.c_str());
            if (balls_only && wL > 0) {
              lrc.left = fitX;
              lrc.right = fitX + wL + DPI_SCALE(2);
              // 2026-11-26 用户「序号放到球内部左上，不要放到球外面」：
              // 原来 top = ballCy2 - uniTextH/2 是垂直居中，现在贴到球顶内侧。
              lrc.top = hrc.top + DPI_SCALE(3);
              lrc.bottom = lrc.top + uniTextH;
              fitX += wL + gL;
            }
            drawText(lrc, label, labelColor, fLabel);
          }
          if (i < static_cast<int>(candidates.size())) {
            CRect crc = m_layout->GetCandidateTextRect(i);
            if (offY)
              crc.OffsetRect(0, offY);
            if (balls_only) {
              crc.left = fitX;
              crc.right = fitX + wC + DPI_SCALE(2);
              // **2026-11-26 移植 Rust 的球内布局**：汉字挪到**下半区**，
              // 拼音/字根占上半区（原来是三者横向并排，球内挤不下）。
              crc.top = ballCy2 + DPI_SCALE(1);
              crc.bottom = crc.top + uniTextH;
              fitX += wC + gM;
            }
            drawText(crc, candidates[i].str, candColor, fMain);
          }
          if (i < static_cast<int>(comments.size())) {
            CRect mrc = m_layout->GetCandidateCommentRect(i);
            if (offY)
              mrc.OffsetRect(0, offY);
            if (balls_only && wM > 0) {
              mrc.left = fitX;
              mrc.right = fitX + wM + DPI_SCALE(2);
              // 拼音/字根：**上半区**，紧贴球顶内侧
              mrc.top = ballCy2 - uniTextH - DPI_SCALE(1);
              mrc.bottom = mrc.top + uniTextH;
              drawText(mrc, fitComment, cmtColor, fCmtSmall);
            } else {
              drawText(mrc, comments[i].str, cmtColor, hCmt);
            }
          }
        }
      }
    }
  }

  // 提交到分层窗口（物理像素）。
  // 2026-11-20（A4 可视化）：把打字速度画在**第一个候选上方**的空白带里。
  //
  // 为什么画在这里：候选窗是分层窗，加一行要改 DIB 高度、所有绘制坐标跟着偏移，
  // 每改一次布局都是回归风险。而第一个候选上方本来就有阴影/球体留白（top >= 16），
  // 直接画进去是零布局改动。
  // 没有空间就不画 —— 宁可少显示，也不要压住候选。
  if ((g_typing_wpm > 0 || g_typing_wpm_current > 0) && m_candidateCount > 0) {
    {
      // 2026-11-21（用户再报「离候选还是远 + 要平均/当前双速」）：
      // ① 位置：上一版把速度钉在窗口最顶 sr.top=1，而球体候选中心在下方，
      //    看着离候选很远。改成**紧贴第一个候选球上缘**：以 first_top 为
      //    基准往上排文字底边，让速度就在候选头顶，不再飘在窗口顶端。
      // ② 水平：仍右对齐窗口右缘 —— inline_preedit 时编码从左缘起画，
      //    右边是空的，速度放右侧既不压编码又离候选更近（候选球横跨窗口）。
      // ③ 内容：显示「当前/平均」两个值，如 "62/48 WPM"（前=当前 后=平均）。
      wchar_t speed[40];
      wsprintfW(speed, L"%d/%d WPM",
                g_typing_wpm_current > 0 ? g_typing_wpm_current : g_typing_wpm,
                g_typing_wpm);
      const int first_top = m_layout->GetCandidateRect(0).top;
      // 2026-11-21（用户「速度显示的字体用红色，字号再加大些」）：20 -> 28。
      const int want_px = DPI_SCALE(28);
      const int edge = DPI_SCALE(8);
      const int text_w = DPI_SCALE(210);  // 28px 下 "123/123 WPM" 留足
      RECT sr;
      sr.right = bitmapWidth - edge;
      sr.left = sr.right - text_w;
      // 紧贴候选球上缘：文字底边 = first_top - 2，往上抬一个字高。
      sr.bottom = first_top - DPI_SCALE(2);
      sr.top = sr.bottom - (want_px + DPI_SCALE(2));
      // 若上方留白不够（first_top 很小），退到窗口顶端，但绝不压住候选。
      if (sr.top < 1) {
        sr.top = 1;
        sr.bottom = (std::min)(static_cast<int>(sr.top) + want_px + DPI_SCALE(2),
                               first_top - DPI_SCALE(2));
      }
      const bool fits = (sr.left >= DPI_SCALE(8)) &&
                        (sr.bottom - sr.top >= want_px) &&
                        (sr.bottom <= first_top);
      if (fits) {
        // 字体缓存（见下方说明）：字号变了才重建，避免每帧建字体的开销。
        static HFONT s_speed_font = nullptr;
        static int s_speed_font_px = 0;
        if (!s_speed_font || s_speed_font_px != want_px) {
          if (s_speed_font)
            DeleteObject(s_speed_font);
          s_speed_font = CreateFontW(-want_px, 0, 0, 0, FW_NORMAL, 0, 0, 0,
                                     DEFAULT_CHARSET, OUT_DEFAULT_PRECIS,
                                     CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY,
                                     DEFAULT_PITCH, L"Microsoft YaHei");
          s_speed_font_px = want_px;
        }
        m_bitmap.DrawTextGdi(sr, speed, static_cast<int>(wcslen(speed)),
                             // 2026-11-21 修正：BitmapRenderer 的通道宏是
                             // R=c&0xFF / G=(c>>8)&0xFF / B=(c>>16)&0xFF，
                             // 即参数格式为 0xAABBGGRR（不是 ARGB）。
                             // 原来的 0xF0C02020 实际是 B=C0 → 蓝色；
                             // 0xFFFF2418 更蓝。要红色必须把 FF 放在最低字节。
                             0xFF1824FFu,
                             s_speed_font ? s_speed_font
                                          : (HFONT)GetStockObject(DEFAULT_GUI_FONT));
      }
    }
  }

  // ---- 2026-11-21「发光字/光刻」：D2D 发光层离屏渲染 + 回烤到 CPU DIB ----
  // 把上面已经画好的整张候选窗（球体+文字）作为辉光源，经 D2D GaussianBlur
  // 模糊后读回，以加色方式叠回 DIB —— 字形天然对齐，对任意字体/私用区字根通用。
  // 开关：WEASEL_GLOW=0 关闭（性能回退）；RADIUS/INTENSITY 可调。
  // WEASEL_GLOW_QUALITY=auto(默认)/1/2/3/4/6/8：按性能自动选降采样档位或手动锁定。
  // WEASEL_GLOW_DBG=1 时升降档写 %TEMP%\weasel_glow_diag.log。
  // 只在 neon(2)/sphere(3) 档启用；off/glass 保持原样。失败时静默跳过。
  {
    static int s_glowEnabled = -1;
    static float s_glowRadius = 0.0f;
    static float s_glowIntensity = 0.0f;
    static int s_glowQualityManual = 0;  // 0=自适应；>0=锁定的降采样档位
    if (s_glowEnabled < 0) {
      const char* e = std::getenv("WEASEL_GLOW");
      s_glowEnabled = (e && (strcmp(e, "0") == 0 || _stricmp(e, "off") == 0)) ? 0 : 1;
      const char* r = std::getenv("WEASEL_GLOW_RADIUS");
      s_glowRadius = (r && atof(r) > 0) ? static_cast<float>(atof(r)) : 6.0f;
      const char* it = std::getenv("WEASEL_GLOW_INTENSITY");
      s_glowIntensity = (it && atof(it) > 0) ? static_cast<float>(atof(it)) : 0.55f;
      if (it && atof(it) == 0.0)
        s_glowIntensity = 0.0f;
      // 2026-11-21 按性能自动选精度：默认 0=自适应；设 1/2/3/4/6/8 可锁定
      // 降采样档位（1=全尺寸最细腻最慢，8=最省最快），便于在慢机器上手动兜底。
      const char* q = std::getenv("WEASEL_GLOW_QUALITY");
      if (q && *q) {
        const int v = atoi(q);
        if (v == 1 || v == 2 || v == 3 || v == 4 || v == 6 || v == 8)
          s_glowQualityManual = v;
      }
    }
    if (s_glowEnabled && s_glowIntensity > 0.0f && m_style.lighting >= 2 &&
        m_bitmap.width() > 0 && m_bitmap.height() > 0 && m_pD2D) {
      // 手动档位只需要在 D2D 实例上设置一次；放在判空之后，避免首帧 m_pD2D
      // 尚未就绪时解引用崩溃。若设备重置重建过，glowDownManual 成员仍在，无需重设。
      if (m_pD2D->glowDownManual != s_glowQualityManual) {
        m_pD2D->glowDownManual = s_glowQualityManual;
        m_pD2D->ResetGlowAdaptation();
      }
      static std::vector<uint8_t> s_glowOut;
      int glowW = 0, glowH = 0;
      HRESULT hrGlow = m_pD2D->RenderGlowFromBGRA(
          m_bitmap.Pixels(), m_bitmap.width(), m_bitmap.height(),
          s_glowRadius, s_glowIntensity, s_glowOut, glowW, glowH);
      if (SUCCEEDED(hrGlow) && !s_glowOut.empty() && glowW > 0 && glowH > 0)
        m_bitmap.BlendGlowBGRA(s_glowOut.data(), glowW, glowH);
    }
  }

  m_bitmap.Present(m_hWnd);

  // QingjianFontCache: all HFONTs (hMain/hLabel/hCmt/hCmtSmall/hNum and
  // the per-ball fonts) are owned by the cross-frame cache now. Deleting
  // them here would invalidate handles still referenced next frame.
  // GDI releases them automatically when the process exits.
}

bool WeaselPanel::_DrawPreedit(const Text& text, bool isPreedit) {
  bool drawn = false;
  wstring const& t = text.str;
  PtTextFormat& pTextFormat = m_pD2D->pPreeditFormat;

  if (!t.empty()) {
    const TextRange& range = m_layout->GetPreeditRange();
    if (range.start < range.end) {
      auto before_str = t.substr(0, range.start);
      auto hilited_str = t.substr(range.start, range.end - range.start);
      auto after_str = t.substr(range.end);

      // Use precomputed rectangles - make copies when we need to modify them
      CRect rc_before = isPreedit ? m_layout->GetPreeditBeforeRect()
                                  : m_layout->GetAuxBeforeRect();
      CRect rc_hi = isPreedit ? m_layout->GetPreeditHiliteRect()
                              : m_layout->GetAuxHiliteRect();
      CRect rc_after = isPreedit ? m_layout->GetPreeditAfterRect()
                                 : m_layout->GetAuxAfterRect();

      // Apply m_istorepos offset if needed
      if (m_istorepos) {
        int offsetY = isPreedit ? m_offsety_preedit : m_offsety_aux;
        rc_before.OffsetRect(0, offsetY);
        rc_hi.OffsetRect(0, offsetY);
        rc_after.OffsetRect(0, offsetY);
      }

      // Use DPI_SCALE macro for consistency with other code
      auto padx = DPI_SCALE(m_style.hilite_padding_x);
      auto pady = DPI_SCALE(m_style.hilite_padding_y);

      if (range.start > 0 && !rc_before.IsRectNull()) {
        _TextOut(rc_before, before_str, before_str.length(), m_style.text_color,
                 pTextFormat);
      }
      if (!rc_hi.IsRectNull()) {
        // zzz[yyy]
        CRect rc_hib = rc_hi;
        rc_hib.InflateRect(padx, pady);
        const IsToRoundStruct& roundInfo = m_layout->GetTextRoundInfo();
        _HighlightRect(rc_hib, DPI_SCALE(m_style.round_corner),
                       DPI_SCALE(m_style.border), m_style.hilited_back_color,
                       m_style.hilited_shadow_color, 0, roundInfo);
        _TextOut(rc_hi, hilited_str, hilited_str.length(),
                 m_style.hilited_text_color, pTextFormat);
      }
      if (range.end < static_cast<int>(t.length()) && !rc_after.IsRectNull()) {
        // zzz[yyy]xxx
        _TextOut(rc_after, after_str, after_str.length(), m_style.text_color,
                 pTextFormat);
      }
    } else {
      // No highlighted text, use the base rectangle from layout
      CRect rcText =
          isPreedit ? m_layout->GetPreeditRect() : m_layout->GetAuxiliaryRect();

      // Apply m_istorepos offset if needed
      if (m_istorepos) {
        int offsetY = isPreedit ? m_offsety_preedit : m_offsety_aux;
        rcText.OffsetRect(0, offsetY);
      }

      _TextOut(rcText, t.c_str(), t.length(), m_style.text_color, pTextFormat);
    }
    if (m_candidateCount && !m_style.inline_preedit &&
        COLORNOTTRANSPARENT(m_style.prevpage_color) &&
        COLORNOTTRANSPARENT(m_style.nextpage_color)) {
      const std::wstring pre = L"<";
      const std::wstring next = L">";
      CRect prc = m_layout->GetPrepageRect();
      if (m_istorepos)
        prc.OffsetRect(0, m_offsety_preedit);
      // clickable color / disabled color
      int color =
          m_ctx.cinfo.currentPage ? m_style.prevpage_color : m_style.text_color;
      _TextOut(prc, pre.c_str(), pre.length(), color, pTextFormat);

      CRect nrc = m_layout->GetNextpageRect();
      if (m_istorepos)
        nrc.OffsetRect(0, m_offsety_preedit);
      // clickable color / disabled color
      color = m_ctx.cinfo.is_last_page ? m_style.text_color
                                       : m_style.nextpage_color;
      _TextOut(nrc, next.c_str(), next.length(), color, pTextFormat);
    }
    drawn = true;
  }
  return drawn;
}

CRect WeaselPanel::_GetInflatedCandRect(int i) {
  CRect rc;
  if (!m_layout || i < 0 || i >= m_candidateCount ||
      i >= MAX_CANDIDATES_COUNT) {
    rc.SetRectEmpty();
    return rc;
  }
  rc = m_layout->GetCandidateRect(i);
  if (m_istorepos)
    rc.OffsetRect(0, m_offsetys[i]);
  const auto padx = DPI_SCALE(m_style.hilite_padding_x);
  const auto pady = DPI_SCALE(m_style.hilite_padding_y);
  rc.InflateRect(padx, pady);
  return rc;
}

bool WeaselPanel::_DrawCandidates() {
  bool drawn = false;
  if (m_candidateCount <= 0)
    return false;
  const int highlighted = (m_ctx.cinfo.highlighted >= 0 &&
                           m_ctx.cinfo.highlighted < m_candidateCount)
                              ? m_ctx.cinfo.highlighted
                              : -1;
  const vector<Text>& candidates(m_ctx.cinfo.candies);
  const vector<Text>& comments(m_ctx.cinfo.comments);
  const vector<Text>& labels(m_ctx.cinfo.labels);
  PtTextFormat& txtFormat = m_pD2D->pTextFormat;
  PtTextFormat& labeltxtFormat = m_pD2D->pLabelFormat;
  PtTextFormat& commenttxtFormat = m_pD2D->pCommentFormat;
  auto padx = DPI_SCALE(m_style.hilite_padding_x);
  auto pady = DPI_SCALE(m_style.hilite_padding_y);
  const auto hilitefunc = [&](int i, uint32_t back_color, uint32_t shadow_color,
                              uint32_t border_color, uint32_t border = 0) {
    auto rect = _GetInflatedCandRect(i);
    const IsToRoundStruct& roundInfo = m_layout->GetRoundInfo(i);
    _HighlightRect(rect, DPI_SCALE(m_style.round_corner), DPI_SCALE(border),
                   back_color, shadow_color, border_color, roundInfo);
  };
  for (auto i = 0; i < m_candidateCount; i++) {
    if (i == m_hoverIndex)
      continue;
    bool hilited = (i == highlighted);
    int shadow_color = hilited ? m_style.hilited_candidate_shadow_color
                               : m_style.candidate_shadow_color;
    if (COLORNOTTRANSPARENT(shadow_color))
      hilitefunc(i, 0, shadow_color, 0);
    drawn = true;
  }
  if (m_hoverIndex >= 0 && m_hoverIndex < m_candidateCount) {
    hilitefunc(m_hoverIndex,
               HALF_ALPHA_COLOR(m_style.hilited_candidate_back_color),
               HALF_ALPHA_COLOR(m_style.hilited_candidate_shadow_color),
               HALF_ALPHA_COLOR(m_style.hilited_candidate_border_color));
  }
  // draw highlighted background and text
  const auto drawText = [&](int i, const vector<Text>& texts, int color,
                            PtTextFormat& textFormat, CRect rc) {
    if (i < 0 || i >= (int)texts.size())
      return;
    const auto& text = texts[i].str;
    if (COLORTRANSPARENT(color) || rc.IsRectNull() || text.empty() ||
        !textFormat.Get())
      return;
    if (m_istorepos)
      rc.OffsetRect(0, m_offsetys[i]);
    _TextOut(rc, text, text.length(), color, textFormat);
  };
  for (auto i = 0; i < m_candidateCount; i++) {
    bool hilited = (i == highlighted);
    int label_text_color =
        hilited ? m_style.hilited_label_text_color : m_style.label_text_color;
    int candidate_text_color = hilited ? m_style.hilited_candidate_text_color
                                       : m_style.candidate_text_color;
    // 多彩候选：皮肤里配了 candidate_color_1..8 就按顺序每条一个颜色。
    // 高亮那条仍然用 hilited_candidate_text_color，否则高亮项会被自己的颜色
    // 盖掉，看不出选中状态。
    if (!hilited && !m_style.candidate_palette.empty()) {
      const int n = static_cast<int>(m_style.candidate_palette.size());
      candidate_text_color = m_style.candidate_palette[i % n];
    }
    int comment_text_color = hilited ? m_style.hilited_comment_text_color
                                     : m_style.comment_text_color;
    int back_color = hilited ? m_style.hilited_candidate_back_color
                             : m_style.candidate_back_color;
    int border_color = hilited ? m_style.hilited_candidate_border_color
                               : m_style.candidate_border_color;
    hilitefunc(i, back_color, 0, border_color, m_style.border);
    if (i >= 0 && i < (int)labels.size()) {
      auto rc = m_layout->GetCandidateLabelRect(i);
      auto label = FormatCandidateLabel(labels[i].str,
                                        m_style.label_text_format.c_str());
      if (!COLORTRANSPARENT(label_text_color) && !rc.IsRectNull() &&
          !label.empty() && labeltxtFormat.Get()) {
        if (m_istorepos)
          rc.OffsetRect(0, m_offsetys[i]);
        _TextOut(rc, label, label.length(), label_text_color, labeltxtFormat);
      }
    }
    drawText(i, candidates, candidate_text_color, txtFormat,
             m_layout->GetCandidateTextRect(i));
    drawText(i, comments, comment_text_color, commenttxtFormat,
             m_layout->GetCandidateCommentRect(i));
    drawn = true;
  }
  // draw highlight mark
  if (COLORNOTTRANSPARENT(m_style.hilited_mark_color) && highlighted >= 0) {
    CRect rc = _GetInflatedCandRect(highlighted);
    if (!m_style.mark_text.empty()) {
      int vgap =
          m_layout->mark_height ? (rc.Height() - m_layout->mark_height) / 2 : 0;
      int hgap =
          m_layout->mark_width ? (rc.Width() - m_layout->mark_width) / 2 : 0;
      CRect hlRc;
      if (m_style.layout_type == UIStyle::LAYOUT_VERTICAL_TEXT ||
          m_style.layout_type == UIStyle::LAYOUT_VERTICAL_TEXT_FULLSCREEN)
        hlRc = CRect(rc.left + hgap, rc.top + pady,
                     rc.left + hgap + m_layout->mark_width,
                     rc.top + pady + m_layout->mark_height);
      else
        hlRc = CRect(rc.left + padx, rc.top + vgap,
                     rc.left + padx + m_layout->mark_width, rc.bottom - vgap);
      _TextOut(hlRc, m_style.mark_text.c_str(), m_style.mark_text.length(),
               m_style.hilited_mark_color, txtFormat);
    } else {
      int height = MIN(rc.Height() - pady * 2,
                       rc.Height() - DPI_SCALE(m_style.round_corner) * 2);
      int width = MIN(rc.Width() - padx * 2,
                      rc.Width() - DPI_SCALE(m_style.round_corner) * 2);
      width = MIN(width, static_cast<int>(rc.Width() * 0.618));
      height = MIN(height, static_cast<int>(rc.Height() * 0.618));
      if (m_bar_scale != 1.0f) {
        width = static_cast<int>(width * m_bar_scale);
        height = static_cast<int>(height * m_bar_scale);
      }

      CRect mkrc;
      int mark_radius;
      if (m_style.layout_type == UIStyle::LAYOUT_VERTICAL_TEXT ||
          m_style.layout_type == UIStyle::LAYOUT_VERTICAL_TEXT_FULLSCREEN) {
        int x = rc.left + (rc.Width() - width) / 2;
        mkrc = CRect(x, rc.top, x + width, rc.top + m_layout->mark_height);
        mark_radius = mkrc.Height() / 2;
      } else {
        int y = rc.top + (rc.Height() - height) / 2;
        mkrc = CRect(rc.left, y, rc.left + m_layout->mark_width, y + height);
        mark_radius = mkrc.Width() / 2;
      }
      IsToRoundStruct roundInfo;
      _HighlightRect(mkrc, mark_radius, 0, m_style.hilited_mark_color, 0, 0,
                     roundInfo);
    }
  }
  return drawn;
}

void WeaselPanel::_TextOut(CRect& rc,
                           const wstring& text,
                           size_t cch,
                           uint32_t color,
                           PtTextFormat& pTextFormat) {
  if (!pTextFormat.Get() || !m_pD2D || !m_pD2D->m_pWriteFactory)
    return;
  m_pD2D->SetBrushColor(color);

  ComPtr<IDWriteTextLayout> pTextLayout;
  HRESULT hr = m_pD2D->m_pWriteFactory->CreateTextLayout(
      text.c_str(), cch, pTextFormat.Get(), rc.Width(), rc.Height(),
      reinterpret_cast<IDWriteTextLayout**>(pTextLayout.GetAddressOf()));
  if (FAILED(hr) || !pTextLayout)
    return;
  if (m_style.layout_type == UIStyle::LAYOUT_VERTICAL_TEXT ||
      m_style.layout_type == UIStyle::LAYOUT_VERTICAL_TEXT_FULLSCREEN) {
    DWRITE_FLOW_DIRECTION flow = m_style.vertical_text_left_to_right
                                     ? DWRITE_FLOW_DIRECTION_LEFT_TO_RIGHT
                                     : DWRITE_FLOW_DIRECTION_RIGHT_TO_LEFT;
    pTextLayout->SetReadingDirection(DWRITE_READING_DIRECTION_TOP_TO_BOTTOM);
    pTextLayout->SetFlowDirection(flow);
  } else {
    pTextLayout->SetReadingDirection(DWRITE_READING_DIRECTION_LEFT_TO_RIGHT);
    pTextLayout->SetFlowDirection(DWRITE_FLOW_DIRECTION_TOP_TO_BOTTOM);
  }
  float offsetx = (float)rc.left;
  float offsety = (float)rc.top;

  DWRITE_OVERHANG_METRICS omt;
  pTextLayout->GetOverhangMetrics(&omt);
  if (m_style.layout_type != UIStyle::LAYOUT_VERTICAL_TEXT &&
      m_style.layout_type != UIStyle::LAYOUT_VERTICAL_TEXT_FULLSCREEN &&
      omt.left > 0)
    offsetx += omt.left;
  if ((m_style.layout_type == UIStyle::LAYOUT_VERTICAL_TEXT ||
       m_style.layout_type == UIStyle::LAYOUT_VERTICAL_TEXT_FULLSCREEN) &&
      omt.top > 0)
    offsety += omt.top;

  m_pD2D->DrawTextLayout(pTextLayout, offsetx, offsety, color);
  // draw rectangle for debug
  // m_pD2D->dc->DrawRectangle(
  //     D2D1::RectF((float)rc.left, (float)rc.top, (float)rc.right,
  //                 (float)rc.bottom),
  //     m_pD2D->m_pBrush.Get(), 1.0f); // 1.0f is the border width
}

void WeaselPanel::_HighlightRect(const RECT& rect,
                                 float radius,
                                 uint32_t border,
                                 uint32_t back_color,
                                 uint32_t shadow_color,
                                 uint32_t border_color,
                                 const IsToRoundStruct& roundInfo) {
  if (roundInfo.Hemispherical)
    radius = DPI_SCALE(m_style.round_corner_ex) - DPI_SCALE(border) / 2.0f;

  const int lighting = m_style.lighting;

  // ===== off(0)：完整保留改造前的平面绘制路径（逐字节等价，一键回退）=====
  if (lighting == 0) {
    // draw shadow
    if (COLORNOTTRANSPARENT(shadow_color) && DPI_SCALE(m_style.shadow_radius))
      m_pD2D->FillGeometry(rect, shadow_color, radius, roundInfo, true);
    // draw back color
    if (COLORNOTTRANSPARENT(back_color))
      m_pD2D->FillGeometry(rect, back_color, radius, roundInfo);
    // draw border
    if (COLORNOTTRANSPARENT(border_color) && border) {
      float hb = -(float)border / 2;
      ComPtr<ID2D1PathGeometry> pGeometry;
      HR(m_pD2D->CreateRoundedRectanglePath(rect, radius + hb, roundInfo,
                                            pGeometry));
      m_pD2D->SetBrushColor(border_color);
      m_pD2D->dc->DrawGeometry(pGeometry.Get(), m_pD2D->m_pBrush.Get(), border);
    }
    return;
  }

  // ===== glass(1) / neon(2)：光影立体风格 =====
  // 单次外阴影，与原逻辑一致（不叠加多层高斯模糊）
  if (COLORNOTTRANSPARENT(shadow_color) && DPI_SCALE(m_style.shadow_radius))
    m_pD2D->FillGeometry(rect, shadow_color, radius, roundInfo, true);

  if (COLORNOTTRANSPARENT(back_color)) {
    // 是否为高亮表面：比较 RGB（忽略 alpha），自动覆盖 HALF_ALPHA 的 hover 变体。
    // 高亮候选/编码/标记再加强亮度与高光。
    const uint32_t rgb = back_color & 0x00ffffff;
    const bool emphasize =
        (COLORNOTTRANSPARENT(m_style.hilited_candidate_back_color) &&
         rgb == (m_style.hilited_candidate_back_color & 0x00ffffff)) ||
        (COLORNOTTRANSPARENT(m_style.hilited_back_color) &&
         rgb == (m_style.hilited_back_color & 0x00ffffff)) ||
        (COLORNOTTRANSPARENT(m_style.hilited_mark_color) &&
         rgb == (m_style.hilited_mark_color & 0x00ffffff)) ||
        (COLORNOTTRANSPARENT(m_style.hilited_candidate_border_color) &&
         rgb == (m_style.hilited_candidate_border_color & 0x00ffffff));

    if (lighting == 1) {  // glass：玻璃浮雕·柔光
      // 顶部提亮、底部压暗（颜色由 back_color 自动推导）
      const uint32_t top =
          D2D::LightenColor(back_color, emphasize ? 0.30f : 0.16f);
      const uint32_t bottom =
          D2D::DarkenColor(back_color, emphasize ? 0.22f : 0.14f);
      m_pD2D->FillRoundedGradient(rect, top, bottom, radius, roundInfo);
      m_pD2D->DrawTopHighlight(rect, radius, roundInfo,
                               emphasize ? 0.78f : 0.5f);
      m_pD2D->DrawBottomShadeAndInnerStroke(rect, radius, roundInfo,
                                            emphasize ? 0.5f : 0.34f);
    } else {  // neon(2)：霓虹发光·深空
      const uint32_t top =
          D2D::LightenColor(D2D::DarkenColor(back_color, 0.45f), 0.12f);
      const uint32_t bottom = D2D::DarkenColor(back_color, 0.70f);
      m_pD2D->FillRoundedGradient(rect, top, bottom, radius, roundInfo);
      // 更明显的斜面明暗
      m_pD2D->DrawTopHighlight(rect, radius, roundInfo,
                               emphasize ? 0.9f : 0.62f);
      m_pD2D->DrawBottomShadeAndInnerStroke(rect, radius, roundInfo, 0.6f);
      // 发光描边：用现有高亮色/候选色调出光晕色（无高斯模糊叠层）
      const uint32_t glow =
          D2D::LightenColor(back_color, emphasize ? 0.58f : 0.42f);
      m_pD2D->DrawGlowBorder(rect, glow, radius, roundInfo,
                             border > 0 ? (float)border : 2.0f);
    }
  }

  // 边框：与改造前一致
  if (COLORNOTTRANSPARENT(border_color) && border) {
    float hb = -(float)border / 2;
    ComPtr<ID2D1PathGeometry> pGeometry;
    HR(m_pD2D->CreateRoundedRectanglePath(rect, radius + hb, roundInfo,
                                          pGeometry));
    m_pD2D->SetBrushColor(border_color);
    m_pD2D->dc->DrawGeometry(pGeometry.Get(), m_pD2D->m_pBrush.Get(), border);
  }
}

void WeaselPanel::_Reposition(bool adj) {
  if (!m_layout || !m_hWnd)
    return;
  RECT rcWorkArea;
  memset(&rcWorkArea, 0, sizeof(rcWorkArea));
  HMONITOR hMonitor = MonitorFromRect(&m_inputPos, MONITOR_DEFAULTTONEAREST);
  if (hMonitor) {
    MONITORINFO info;
    info.cbSize = sizeof(MONITORINFO);
    if (GetMonitorInfo(hMonitor, &info)) {
      rcWorkArea = info.rcWork;
    }
    if (hMonitor != m_hMonitor) {
      m_hMonitor = hMonitor;
      m_redraw_by_monitor_change = true;
    }
  }
  CRect rcWindow;
  GetWindowRect(m_hWnd, &rcWindow);
  int width = rcWindow.Width();
  int height = rcWindow.Height();
  // 2026-11-21（用户「第一个键的候选位置会跳一下」）：
  // StartUI 会重建候选窗，新窗尺寸是 1x1。此时 TSF 先把光标位置送进来触发
  // MoveTo → _Reposition，算出来的是「按 1x1 贴在光标下方」；等候选到达，
  // _ResizeWindow 变成大窗，大窗分支又要翻转一次 → 肉眼就是「先出现、再跳」。
  // 尺寸还没定就跳过这次定位，交给 Refresh() 里 _ResizeWindow → _Reposition
  // 那唯一一次定位。注意别用 ==0，分层窗最小是 1x1。
  if (width <= 1 || height <= 1) {
    // 新窗（StartUI 重建出来是 1x1）→ 下一个输入串重新决定方向。
    m_reposDir = -1;
    return;
  }
  rcWorkArea.right -= width;
  rcWorkArea.bottom -= height;
  int x = m_inputPos.left;
  int y = m_inputPos.bottom;
  // 2026-11-20（用户要求）：记录最终计算位置，和 MoveTo 的入参对比即可看出
  // 偏差是「TSF 给的坐标就不对」还是「我们算歪了」。
  {
    RECT wr = {0, 0, 0, 0};
    ::GetWindowRect(m_hWnd, &wr);
    DiagPos(L"Repos", m_inputPos, x, y, width, height, wr, m_hWnd,
            m_ctx.cinfo.candies.size());
  }
  if (DPI_SCALE(m_style.shadow_radius)) {
    x -= (DPI_SCALE(m_style.shadow_offset_x) >= 0 ||
          COLORTRANSPARENT(m_style.shadow_color))
             ? m_layout->offsetX
             : (m_layout->offsetX / 2);
    if (adj)
      y -= (DPI_SCALE(m_style.shadow_offset_y) > 0 ||
            COLORTRANSPARENT(m_style.shadow_color))
               ? m_layout->offsetY
               : (m_layout->offsetY / 2);
  }
  if (m_style.layout_type == UIStyle::LAYOUT_VERTICAL_TEXT &&
      !m_style.vertical_text_left_to_right) {
    x += m_layout->offsetX - width;
    if (DPI_SCALE(m_style.shadow_offset_x) < 0)
      x += m_layout->offsetX;
  }
  if (adj)
    m_istorepos = false;
  if (x > rcWorkArea.right)
    x = rcWorkArea.right;
  if (x < rcWorkArea.left)
    x = rcWorkArea.left;
  if (y > rcWorkArea.bottom || m_sticky) {
    if (!m_sticky)
      m_sticky = true;
    // 2026-11-21（用户第 4 次反馈 z 反查大窗「离输入点太远/在左上」）：
    // 根因是上一版的「智能翻转」——当光标在屏幕中上部（如 y=567）而窗口高
    // 690px 时，下方空间 513px < 窗高 698px，就整窗翻到光标上方：
    //   y = 光标top - height - 6 = 567 - 690 - 6 = -129
    // 再被 2863 行的 `if (y < rcWorkArea.top) y = rcWorkArea.top` 钳到 0，
    // 窗口左上角被钉死在屏幕最左上角——这就是「跑到左上、离输入点太远」。
    //
    // 最终定案（第 4 次修正）：**大窗顶边贴光标行，但保证底边不超出工作区**。
    //   y = min(光标top, 工作区底 - 窗高)
    // 光标在中上部时顶边正好贴光标（距 0px）；光标太靠底时顶边上移到刚好
    // 完整显示（此时距光标几百 px，但这是"完整可见 + 尽量靠近"的物理最优）。
    // 关键：二者都不会把窗口钉到屏幕左上角（旧版 y=cursorTop-height-6 被
    // 2863 行钳到 0 就是"跑到左上"的根因）。
    // 工作区底部 = rcWorkArea.bottom(已减 height) + height，即原始 rcWork.bottom。
    // 2026-11-21（用户「候选还是在跳」）：真凶是 m_sticky 在
    // 「连续输入」与「新输入串首键」之间翻转 —— 首键时 m_ctx 为空会把
    // m_sticky 复位，定位就从「贴光标上沿(1047)」切回「贴光标下沿(1083)」，
    // 同一光标下窗口 y 跳 36px。%TEMP%\weasel_pos_diag.log 实证：
    //   22:00:12 calc=(1134,1083 723x225) win=(1110,1047,...)
    //   22:00:12 calc=(1134,1083 723x225) win=(1110,1083,...)
    // 修法：只要**下方真的放得下**，就一律用「贴光标下沿」这一个解，
    // 与 sticky / bigWindow 无关；只有下方放不下时才走翻转或大窗贴顶。
    const int workH = (rcWorkArea.bottom + height) - rcWorkArea.top;
    const bool bigWindow = height > workH * 40 / 100;
    const int workBottomRaw = rcWorkArea.bottom + height;
    // 2026-11-23（第三次修正，基于带 hwnd 的日志）：用「见过的最大窗高」
    // 判断，而不是当前窗高。
    //
    // 日志实证（带 hwnd 后终于能分清）：
    //   nCand=0 / 1 → 窗高 104，贴光标下方 y=1212，同一 hwnd 内稳定
    //   nCand=3     → 窗高 225，翻到上方   y=1002，同一 hwnd 内也稳定
    // 所以「晃」不是同一个窗口在抖，而是**每个输入串开头先贴下方、候选一多
    // 就整窗翻到上方**（下方 1242+225 已超出工作区底）。
    // 现在按历史最大高度一次定方向：第一次可能仍跳一下，之后同侧稳定。
    static int s_maxSeenHeight = 0;
    if (height > s_maxSeenHeight)
      s_maxSeenHeight = height;
    const int estHeight = (std::max)(height, s_maxSeenHeight);
    const bool fits_below = (m_inputPos.bottom + estHeight) <= workBottomRaw;
    // 2026-11-23（用户「候选窗口晃动厉害」）：
    // 原来 `fits_below` 每次按键都按**当前窗高**重算 —— 1 个候选（高 104）在下方，
    // 9 个候选（高 225）下方放不下就翻到上方，y 在 1212 / 1002 之间跳 210px。
    // pos_diag 实证：同一光标 y=1209 下 win.top 出现 1212/1002/1012/971 四个值。
    // 现在按「光标矩形」锁方向：光标不动就一直是同一方向；
    // 放不下时贴工作区底，不再翻到上方（幅度从 210px 降到几十 px）。
    // 只比较 bottom（光标所在行）。
    // 2026-11-23 修正：第一版还比较了 left，但打字时光标每键右移 → left 每键都变
    // → 方向每键重置，锁定等于没做。实测装第一版后同一光标 1207 下仍出现
    // 1212 / 1000 两种 top（差 212px）。只比 bottom 后，同一行内方向稳定，
    // 换行/换应用才重新决定。
    if (m_inputPos.bottom != m_reposAnchor.bottom) {
      m_reposDir = -1;
      m_reposAnchor = m_inputPos;
    }
    if (m_reposDir < 0)
      m_reposDir = fits_below ? 0 : 1;
    if (m_reposDir == 0) {
      y = m_inputPos.bottom;
      if (y + height > workBottomRaw)
        y = workBottomRaw - height;
    } else if (bigWindow) {
      // 水平：大窗左上角贴光标左侧，向右展开（普通小窗保持原样不动）。
      x = m_inputPos.left;
      // 垂直：顶边贴光标，但上界钳到"底边不超工作区"的最大值。
      y = (std::min)(static_cast<int>(m_inputPos.top), workBottomRaw - height);
      if (y < rcWorkArea.top)
        y = rcWorkArea.top;
      // 钳制（上面的钳制在 bigWindow 分支之前，这里按新算的 x/y 补一次）。
      if (x > rcWorkArea.right)
        x = rcWorkArea.right;
      if (x < rcWorkArea.left)
        x = rcWorkArea.left;
    } else {
      y = m_inputPos.top - height - 6;
    }
    if (DPI_SCALE(m_style.shadow_radius) &&
        DPI_SCALE(m_style.shadow_offset_y) > 0)
      y -= DPI_SCALE(m_style.shadow_offset_y);
    m_istorepos = (m_style.vertical_auto_reverse &&
                   m_style.layout_type == UIStyle::LAYOUT_VERTICAL);
    if (DPI_SCALE(m_style.shadow_radius) > 0)
      y += (DPI_SCALE(m_style.shadow_offset_y) < 0 ||
            COLORTRANSPARENT(m_style.shadow_color))
               ? m_layout->offsetY
               : (m_layout->offsetY / 2);
  }
  if (y < rcWorkArea.top)
    y = rcWorkArea.top;
  // 2026-11-21 修「候选窗闪 + 位置跳动」（根因就在这行）：
  // 原来此处把窗口最终 y 写回 m_inputPos.bottom，把「TSF 光标矩形」与
  // 「窗口位置」两个状态混进同一字段，形成位置反馈自激：
  //   ① 下次 _Reposition 从 y = m_inputPos.bottom 起算，用的是上次窗口坐标
  //      而不是光标坐标，算完再写回 → y 在「光标下方」(≈1099) 与「大窗贴光标/
  //      翻转」(≈1063) 两个解之间震荡。%TEMP%\weasel_pos_diag.log 实证同一
  //      光标 (351,1092) 下 in.bottom 出现 1099/1063 倒挂、win.top 在
  //      1063/1081/1083 间跳，就是用户说的「有动」。
  //   ② MoveTo 的 abs(rc.bottom - m_inputPos.bottom) < 6 判据因此恒不成立，
  //      每键无条件重定位 + RedrawWindow，分层窗反复 UpdateLayeredWindow = 闪。
  // 现在 m_inputPos 严格只存光标矩形（bottom 为 +6 的定位基准），窗口位置
  // 不再回写；且目标位置与当前窗口一致时连 SetWindowPos 都跳过，彻底切断自激。
  // 注意：定位语义（大窗左上角贴光标 / 小窗在光标下方）完全不变。
  if (rcWindow.left != x || rcWindow.top != y) {
    SetWindowPos(m_hWnd, HWND_TOPMOST, x, y, 0, 0,
                 SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOREDRAW);
  }
}

static HBITMAP CopyDCToBitmap(HDC hDC, LPRECT lpRect) {
  if (!hDC || !lpRect || IsRectEmpty(lpRect))
    return NULL;
  int nWidth = lpRect->right - lpRect->left;
  int nHeight = lpRect->bottom - lpRect->top;
  HDC hMemDC = CreateCompatibleDC(hDC);
  if (!hMemDC)
    return NULL;
  HBITMAP hBitmap = CreateCompatibleBitmap(hDC, nWidth, nHeight);
  if (!hBitmap) {
    DeleteDC(hMemDC);
    return NULL;
  }
  HBITMAP hOldBitmap = (HBITMAP)SelectObject(hMemDC, hBitmap);
  StretchBlt(hMemDC, 0, 0, nWidth, nHeight, hDC, lpRect->left, lpRect->top,
             nWidth, nHeight, SRCCOPY);
  SelectObject(hMemDC, hOldBitmap);
  DeleteDC(hMemDC);
  return hBitmap;
}

void WeaselPanel::_CaptureRect(CRect& rect) {
  HDC ScreenDC = ::GetDC(NULL);
  RECT rc_screen = rect;
  ::MapWindowPoints(m_hWnd, HWND_DESKTOP, reinterpret_cast<LPPOINT>(&rc_screen),
                    2);
  // capture input window
  if (::OpenClipboard(m_hWnd)) {
    HBITMAP bmp = CopyDCToBitmap(ScreenDC, &rc_screen);
    EmptyClipboard();
    HANDLE result = SetClipboardData(CF_BITMAP, bmp);
    CloseClipboard();
    if (!result && bmp) {
      DeleteObject(bmp);
    }
  }
  ::ReleaseDC(NULL, ScreenDC);
}

void WeaselPanel::OnDestroy() {
  // ensure timers are cleared and then reset state
  _ClearTimers();
  if (GetCapture() == m_hWnd)
    ReleaseCapture();

  m_hoverIndex = -1;
  m_layout.reset();
  // The next HWND starts with a small placeholder size.
  m_lastWindowWidth = -1;
  m_lastWindowHeight = -1;
  m_sticky = false;
  m_dragging = false;
}

HRESULT WeaselPanel::OnScroll(UINT uMsg, WPARAM wParam, LPARAM lParam) {
  if (m_preview_mode)
    return 0;
  int delta = GET_WHEEL_DELTA_WPARAM(wParam);
  if (m_uiCallback && delta != 0) {
    bool scroll_down = delta < 0;
    m_uiCallback(NULL, NULL, NULL, &scroll_down);
  }
  return 0;
}

LRESULT WeaselPanel::OnMouseMove(UINT uMsg, WPARAM wParam, LPARAM lParam) {
  if (m_preview_mode) {
    if (m_dragging) {
      POINT point{};
      GetCursorPos(&point);
      const int dx = point.x - m_drag_start.x;
      const int dy = point.y - m_drag_start.y;
      SetWindowPos(m_hWnd, nullptr, m_drag_window.left + dx,
                   m_drag_window.top + dy, 0, 0,
                   SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER);
    }
    return 0;
  }
  // 2026-11-20（A3 修正）：悬停显示编码**不依赖 hover_type**。
  // 默认配置是 hover_type = NONE，下面的 `return 0` 会让整个鼠标处理失效 ——
  // 原来靠 m_hoverIndex 的做法因此永远不会触发（用户实测「悬停没反应」就是这个）。
  {
    CPoint hp(GET_X_LPARAM(lParam), GET_Y_LPARAM(lParam));
    int hidx = -1;
    for (int i = 0; i < m_candidateCount; i++) {
      CRect r = _GetInflatedCandRect(i);
      if (r.PtInRect(hp)) {
        hidx = i;
        break;
      }
    }
    // 2026-11-20（用户报「悬停后第一个候选变小且不恢复」）：
    // 原来在这里调 RedrawWindow()，它会走进重绘路径并连带重算布局，
    // 实测把候选缩水且不还原。改为**只记录**索引，等下一次自然重绘
    // （按键 / 窗口刷新）时生效 —— 悬停反馈会慢一点，但绝不破坏布局。
    if (hidx != m_radicalHover)
      m_radicalHover = hidx;
  }
  if (m_style.hover_type == UIStyle::NONE)
    return 0;
  CPoint point(GET_X_LPARAM(lParam), GET_Y_LPARAM(lParam));
  bool hovered = false;
  bool hover_index_change = false;
  CPoint ptScreen = point;
  ClientToScreen(m_hWnd, &ptScreen);
  if (ptScreen == m_lastCursorPos)
    return 0;
  m_lastCursorPos = ptScreen;
  for (int i = 0; i < m_candidateCount; i++) {
    CRect rect = _GetInflatedCandRect(i);
    if (rect.PtInRect(point)) {
      hovered = true;
      if (i != m_ctx.cinfo.highlighted) {
        if (m_style.hover_type == UIStyle::HoverType::HILITE) {
          if (m_uiCallback) {
            size_t hover_index = i;
            m_uiCallback(nullptr, &hover_index, nullptr, nullptr);
          }
        } else if (m_hoverIndex != i) {
          m_hoverIndex = i;
          hover_index_change = true;
        }
      } else if (m_style.hover_type == UIStyle::HoverType::SEMI_HILITE &&
                 m_hoverIndex != -1) {
        m_hoverIndex = -1;
        hover_index_change = true;
      }
    }
  }
  if (!hovered && m_hoverIndex >= 0) {
    m_hoverIndex = -1;
    hover_index_change = true;
  }
  if (hover_index_change)
    RedrawWindow();
  return 0;
}

LRESULT WeaselPanel::OnMouseActive(UINT uMsg, WPARAM wParam, LPARAM lParam) {
  return MA_NOACTIVATE;
}

LRESULT WeaselPanel::OnLeftClickUp(UINT uMsg, WPARAM wParam, LPARAM lParam) {
  if (m_preview_mode) {
    if (m_dragging) {
      m_dragging = false;
      ReleaseCapture();
      // A click without a drag reattaches the preview to its parent dialog.
      POINT point{};
      GetCursorPos(&point);
      const int dx = point.x - m_drag_start.x;
      const int dy = point.y - m_drag_start.y;
      const int cx = GetSystemMetrics(SM_CXDRAG);
      const int cy = GetSystemMetrics(SM_CYDRAG);
      if (dx > -cx && dx < cx && dy > -cy && dy < cy) {
        m_preview_detached = false;
        RepositionPreview();
      }
    }
    return 0;
  }
  if (hide_candidates || m_candidateCount <= 0)
    return 0;
  const int highlighted = (m_ctx.cinfo.highlighted >= 0 &&
                           m_ctx.cinfo.highlighted < m_candidateCount)
                              ? m_ctx.cinfo.highlighted
                              : -1;
  if (highlighted < 0)
    return 0;
  CPoint point(GET_X_LPARAM(lParam), GET_Y_LPARAM(lParam));

  ::KillTimer(m_hWnd, AUTOREV_TIMER);
  m_bar_scale = 1.0;
  m_clickTimer = 0;

  auto rect = _GetInflatedCandRect(highlighted);
  if (rect.PtInRect(point)) {
    size_t i = (size_t)highlighted;
    if (m_uiCallback) {
      m_uiCallback(&i, nullptr, nullptr, nullptr);
      if (!m_status.composing)
        DestroyWindow();
    }
  } else {
    RedrawWindow();
  }
  return 0;
}

LRESULT WeaselPanel::OnLeftClickDown(UINT uMsg, WPARAM wParam, LPARAM lParam) {
  if (m_preview_mode) {
    GetCursorPos(&m_drag_start);
    GetWindowRect(m_hWnd, &m_drag_window);
    m_dragging = true;
    m_preview_detached = true;
    SetCapture(m_hWnd);
    return 0;
  }
  if (hide_candidates || m_candidateCount <= 0)
    return 0;
  const int highlighted = (m_ctx.cinfo.highlighted >= 0 &&
                           m_ctx.cinfo.highlighted < m_candidateCount)
                              ? m_ctx.cinfo.highlighted
                              : -1;
  CPoint point(GET_X_LPARAM(lParam), GET_Y_LPARAM(lParam));
  auto padx = DPI_SCALE(m_style.hilite_padding_x);
  auto pady = DPI_SCALE(m_style.hilite_padding_y);
  // capture
  if (m_style.click_to_capture) {
    CRect rcw;
    GetClientRect(m_hWnd, &rcw);
    auto recth = highlighted >= 0 ? _GetInflatedCandRect(highlighted) : CRect();
    if (recth.PtInRect(point))
      _CaptureRect(recth);
    else {
      CRect crc(rcw);
      // if shadow_color transparent, decrease the capture rectangle size
      if (COLORTRANSPARENT(m_style.shadow_color) &&
          DPI_SCALE(m_style.shadow_radius) != 0) {
        int shadow_gap =
            (m_style.shadow_offset_x == 0 && m_style.shadow_offset_y == 0)
                ? 2 * DPI_SCALE(m_style.shadow_radius)
                : DPI_SCALE(m_style.shadow_radius) +
                      DPI_SCALE(m_style.shadow_radius) / 2;
        int ofx = padx + abs(DPI_SCALE(m_style.shadow_offset_x)) + shadow_gap >
                          abs(DPI_SCALE(m_style.margin_x))
                      ? padx + abs(DPI_SCALE(m_style.shadow_offset_x)) +
                            shadow_gap - abs(DPI_SCALE(m_style.margin_x))
                      : 0;
        int ofy = pady + abs(DPI_SCALE(m_style.shadow_offset_y)) + shadow_gap >
                          abs(DPI_SCALE(m_style.margin_y))
                      ? pady + abs(DPI_SCALE(m_style.shadow_offset_y)) +
                            shadow_gap - abs(DPI_SCALE(m_style.margin_y))
                      : 0;
        crc.DeflateRect(m_layout->offsetX - ofx, m_layout->offsetY - ofy);
      }
      _CaptureRect(crc);
    }
  }
  // page buttons, and click to select
  {
    if (!m_style.inline_preedit && m_candidateCount != 0 &&
        COLORNOTTRANSPARENT(m_style.prevpage_color) &&
        COLORNOTTRANSPARENT(m_style.nextpage_color)) {
      // click prepage
      if (m_ctx.cinfo.currentPage != 0) {
        CRect prc = m_layout->GetPrepageRect();
        if (m_istorepos)
          prc.OffsetRect(0, m_offsety_preedit);
        if (prc.PtInRect(point)) {
          bool nextPage = false;
          if (m_uiCallback)
            m_uiCallback(NULL, NULL, &nextPage, NULL);
          return 0;
        }
      }
      // click nextpage
      if (!m_ctx.cinfo.is_last_page) {
        CRect prc = m_layout->GetNextpageRect();
        if (m_istorepos)
          prc.OffsetRect(0, m_offsety_preedit);
        if (prc.PtInRect(point)) {
          bool nextPage = true;
          if (m_uiCallback)
            m_uiCallback(NULL, NULL, &nextPage, NULL);
          return 0;
        }
      }
    }
    // select by click relative actions
    for (size_t i = 0; i < m_candidateCount && i < MAX_CANDIDATES_COUNT; ++i) {
      auto rect = _GetInflatedCandRect(i);
      if (rect.PtInRect(point)) {
        m_bar_scale = 0.8f;
        //  modify highlighted
        if (i != m_ctx.cinfo.highlighted) {
          if (m_uiCallback)
            m_uiCallback(NULL, &i, NULL, NULL);
        } else {
          RedrawWindow();
        }
        m_clickTimer = ::SetTimer(m_hWnd, AUTOREV_TIMER, 1000, NULL);
        return 0;
      }
    }
  }
  return 0;
}

LRESULT CALLBACK WeaselPanel::WindowProc(HWND hwnd,
                                         UINT uMsg,
                                         WPARAM wParam,
                                         LPARAM lParam) {
  if (uMsg == WM_NCCREATE) {
    auto self = static_cast<WeaselPanel*>(
        reinterpret_cast<LPCREATESTRUCT>(lParam)->lpCreateParams);
    SetWindowLongPtr(hwnd, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(self));
  }
  auto self =
      reinterpret_cast<WeaselPanel*>(GetWindowLongPtr(hwnd, GWLP_USERDATA));
  if (self)
    return self->MsgHandler(hwnd, uMsg, wParam, lParam);
  return DefWindowProc(hwnd, uMsg, wParam, lParam);
}

LRESULT WeaselPanel::MsgHandler(HWND hwnd,
                                UINT uMsg,
                                WPARAM wParam,
                                LPARAM lParam) {
  switch (uMsg) {
    case WM_PAINT:
      DoPaint();
      break;
    case WM_DESTROY:
      OnDestroy();
      return 0;
    case WM_NCDESTROY:
      SetWindowLongPtr(hwnd, GWLP_USERDATA, 0);
      return DefWindowProc(hwnd, uMsg, wParam, lParam);
    case WM_MOUSEMOVE:
      OnMouseMove(uMsg, wParam, lParam);
      break;
    case WM_MOUSEACTIVATE:
      return OnMouseActive(uMsg, wParam, lParam);
    case WM_MOUSEWHEEL:
      return OnScroll(uMsg, wParam, lParam);
    case WM_LBUTTONUP:
      return OnLeftClickUp(uMsg, wParam, lParam);
    case WM_LBUTTONDOWN:
      return OnLeftClickDown(uMsg, wParam, lParam);
    case WM_DPICHANGED:
      if (lParam) {
        const auto* rc = reinterpret_cast<const RECT*>(lParam);
        ::SetWindowPos(hwnd, nullptr, rc->left, rc->top, rc->right - rc->left,
                       rc->bottom - rc->top,
                       SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOREDRAW);
      }
      if (m_pD2D) {
        m_pD2D->InitDpiInfo();
        if (!m_style.font_face.empty())
          m_pD2D->InitDirectWriteResources();
      }
      Refresh();
      return 0;
    case WM_TIMER:
      if (wParam == AUTOREV_TIMER) {
        ::KillTimer(m_hWnd, AUTOREV_TIMER);
        m_clickTimer = 0;
        m_bar_scale = 1.0f;
        InvalidateRect(m_hWnd, nullptr, FALSE);
        return 0;
      } else if (wParam == AUTOHIDE_TIMER) {
        ::KillTimer(m_hWnd, AUTOHIDE_TIMER);
        m_autoHideTimer = 0;
        // hide the panel on auto-hide
        ShowWindow(SW_HIDE);
        return 0;
      }
  }
  return DefWindowProc(hwnd, uMsg, wParam, lParam);
}
