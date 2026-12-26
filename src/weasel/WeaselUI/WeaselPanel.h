#include <WeaselUI.h>

#include "Layout.h"
#include "d2d.h"
#ifdef WEASEL_BITMAP_BACKEND
#include "BitmapRenderer.h"
#endif
#include <WeaselUtility.h>

namespace weasel {

// 2026-11-20（A4 可视化）：当前打字速度（WPM），由 KeyEventSink 更新、
// 候选窗绘制时读取。放全局是因为统计在新端 TSF 模块、绘制在 WeaselUI 模块，
// 两者编进同一个 DLL，共享一个变量最省事（服务端进程也有一份但不更新，
// 它不画候选窗，无影响）。
extern int g_typing_wpm;          // 平均速度（全程活跃时长）
extern int g_typing_wpm_current;  // 当前速度（最近一小段时间滑动窗口）

class WeaselPanel {
 public:
  WeaselPanel(UI& ui);
  ~WeaselPanel() {
    if (!m_current_zhung_icon.empty())
      DestroyIcon(m_iconEnabled);
    if (!m_current_ascii_icon.empty())
      DestroyIcon(m_iconAlpha);
    if (!m_current_half_icon.empty())
      DestroyIcon(m_iconHalf);
    if (!m_current_full_icon.empty())
      DestroyIcon(m_iconFull);
  }
  void MoveTo(RECT rc);
  void Refresh();
  void RepositionPreview();

  BOOL IsWindow() const;
  void ShowWindow(int nCmdShow);
  void DestroyWindow();
  // release all resources associated with this panel (window + shared devices)
  void ReleaseAllResources();
  BOOL Create(HWND parent, bool preview_mode = false);
  void SetPreviewMode(bool enabled) { m_preview_mode = enabled; }
  bool GetIsReposition() { return m_istorepos; }

  static const int AUTOREV_TIMER = 20241209;
  static const int AUTOHIDE_TIMER = 20241107;

  HWND hwnd() const;

 private:
  // 2026-11-17 修候选窗闪烁：原先 InvalidateRect(...,TRUE) 每个按键都先擦背景
  // 再重画。青简分支是 WS_EX_LAYERED 窗口，像素由 UpdateLayeredWindow(Present)
  // 整帧提交，擦背景纯属多余，用户看到的就是那一下闪。
  void RedrawWindow() { InvalidateRect(m_hWnd, nullptr, false); }
  void _CreateLayout();
  bool _DrawPreedit(const Text& text, bool isPreedit);
  bool _DrawCandidates();
  void _ResizeWindow();
  void _Reposition(bool adj = false);
  void _TextOut(CRect& rc,
                const wstring& text,
                size_t cch,
                uint32_t color,
                ComPtr<IDWriteTextFormat1>& pTextFormat);
  void _HighlightRect(const RECT& rect,
                      float radius,
                      uint32_t border,
                      uint32_t back_color,
                      uint32_t shadow_color,
                      uint32_t border_color,
                      const IsToRoundStruct& roundInfo);
  CRect _GetInflatedCandRect(int i);
  void _CaptureRect(CRect& rect);
  void _UpdateHideCandidates();

  void _UpdateOffsetY(CRect& arc, CRect& prc);

  void DoPaint();
#ifdef WEASEL_BITMAP_BACKEND
  // 青简位图后端：DoPaint() 直接早退到这里，用 GDI 重画并 UpdateLayeredWindow 提交。
  void DoPaintBitmap();
#endif
  void OnDestroy();
  HRESULT OnScroll(UINT uMsg, WPARAM wParam, LPARAM lParam);
  LRESULT OnMouseMove(UINT uMsg, WPARAM wParam, LPARAM lParam);
  LRESULT OnMouseActive(UINT uMsg, WPARAM wParam, LPARAM lParam);
  LRESULT OnLeftClickUp(UINT uMsg, WPARAM wParam, LPARAM lParam);
  LRESULT OnLeftClickDown(UINT uMsg, WPARAM wParam, LPARAM lParam);

  LRESULT MsgHandler(HWND hwnd, UINT uMsg, WPARAM wParam, LPARAM lParam);
  static LRESULT CALLBACK WindowProc(HWND hwnd,
                                     UINT uMsg,
                                     WPARAM wParam,
                                     LPARAM lParam);

  // helper to clear any active timers
  void _ClearTimers();

  RECT m_inputPos{0, 0, 0, 0};
  CPoint m_lastCursorPos = {-1, -1};

  Context& m_ctx;
  Status& m_status;
  const bool& m_in_server;
  UIStyle& m_style;
  UIStyle& m_ostyle;

  int m_candidateCount;
  int m_lastCandidateCount = 0;
  int m_hoverIndex = -1;
  // 2026-11-20（A3）：悬停显示编码专用的索引。
  // 不能复用 m_hoverIndex —— 默认配置 hover_type=NONE 时鼠标处理会直接返回，
  // m_hoverIndex 永远是 -1。
  int m_radicalHover = -1;
  bool hide_candidates;

  int m_offsetys[MAX_CANDIDATES_COUNT];  // offset y for candidates when
                                         // vertical layout over bottom
  int m_offsety_preedit = 0;
  int m_offsety_aux = 0;
  bool m_istorepos = false;
  bool m_sticky = false;
  float m_bar_scale = 1.0f;
  HMONITOR m_hMonitor = NULL;
  bool m_redraw_by_monitor_change = false;
  // 2026-11-23（用户「候选窗口晃动厉害」）：定位方向锁定。
  // -1 = 未定（新窗口 / 光标移动后），0 = 固定贴光标下沿，1 = 固定翻到光标上方。
  // 光标矩形不变就一直用同一方向 —— 否则「候选数变化 → 窗高变化 → 下方放不下 →
  // 翻到上方」会在同一光标下反复跳 200 多像素（pos_diag 实证 1212/1002/1012/971）。
  int m_reposDir = -1;
  RECT m_reposAnchor{0, 0, 0, 0};
  // ------------------------------------------------------------
  an<D2D> m_pD2D;
  the<Layout> m_layout;
#ifdef WEASEL_BITMAP_BACKEND
  // 青简渲染后端专用：CPU 位图（分层窗口 UpdateLayeredWindow 呈现）。
  // 只在带 WEASEL_BITMAP_BACKEND 的构建里声明，默认 GPU 构建逐字节不受影响。
  BitmapRenderer m_bitmap;
#endif
  HICON m_iconAlpha;
  HICON m_iconEnabled;
  HICON m_iconFull;
  HICON m_iconHalf;
  HICON m_iconDisabled;
  wstring m_current_zhung_icon;
  wstring m_current_ascii_icon;
  wstring m_current_half_icon;
  wstring m_current_full_icon;
  UICallbackFunc& m_uiCallback;
  // window handle and per-instance click timer
  HWND m_hWnd;
  HWND m_parent = nullptr;
  bool m_preview_mode = false;
  bool m_preview_positioned = false;
  bool m_preview_detached = false;
  bool m_dragging = false;
  POINT m_drag_start{0, 0};
  RECT m_drag_window{0, 0, 0, 0};
  UINT_PTR m_clickTimer = 0;
  UINT_PTR m_autoHideTimer = 0;
  int m_lastWindowWidth = -1;
  int m_lastWindowHeight = -1;

 public:
  void ShowWithTimeout(size_t millisec);
  bool IsCountingDown() const;
};
}  // namespace weasel
