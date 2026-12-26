#include "stdafx.h"
#include "WeaselTrayIcon.h"
#include <atlstr.h>

// nasty
#include <resource.h>

static UINT mode_icon[] = {IDI_ZH, IDI_ZH, IDI_EN, IDI_RELOAD};
static const WCHAR* mode_label[] = {NULL, /*L"中文"*/ NULL, /*L"西文"*/ NULL,
                                    L"Under maintenance"};

WeaselTrayIcon::WeaselTrayIcon(weasel::UI& ui)
    : m_style(ui.style()),
      m_status(ui.status()),
      m_mode(INITIAL),
      m_schema_zhung_icon(),
      m_schema_ascii_icon(),
      m_schema_name(),
      m_disabled(false) {}

void WeaselTrayIcon::CustomizeMenu(HMENU hMenu) {}

// ---------------------------------------------------------------------------
// 运行时画托盘图标：把「五 / 拼 / 英」画成 HICON（2026-11-27 用户要求）
//
// 为什么不加 .ico 资源：
//   1) 资源里的 IDI_ZH / IDI_EN 是整只图标，改不了字；要显示方案名就得多套资源，
//      以后每加一个方案都要重新编译资源。
//   2) 托盘图标只有 16×16，一个汉字用 GDI 画出来足够清楚，且颜色/状态可随时改。
//
// 做法：建一块 32bpp 的 DIB，画圆角底 + 居中单字，再把「非纯黑」的像素 alpha 置 255
// （DIB 初始全 0，GDI 只写 RGB 不写 alpha），最后 CreateIconIndirect。
// ---------------------------------------------------------------------------
static HICON MakeGlyphIcon(const wchar_t* glyph, bool light) {
  const int size = GetSystemMetrics(SM_CXSMICON);

  BITMAPV5HEADER bi = {};
  bi.bV5Size = sizeof(bi);
  bi.bV5Width = size;
  bi.bV5Height = -size;  // 负数 = 自上而下
  bi.bV5Planes = 1;
  bi.bV5BitCount = 32;
  bi.bV5Compression = BI_BITFIELDS;
  bi.bV5RedMask = 0x00FF0000;
  bi.bV5GreenMask = 0x0000FF00;
  bi.bV5BlueMask = 0x000000FF;
  bi.bV5AlphaMask = 0xFF000000;

  HDC hdcScreen = GetDC(NULL);
  void* bits = nullptr;
  HBITMAP bmp = CreateDIBSection(hdcScreen, (BITMAPINFO*)&bi, DIB_RGB_COLORS, &bits,
                                 NULL, 0);
  if (!bmp || !bits) {
    ReleaseDC(NULL, hdcScreen);
    return nullptr;
  }
  memset(bits, 0, (size_t)size * size * 4);

  HDC hdc = CreateCompatibleDC(hdcScreen);
  HBITMAP oldBmp = (HBITMAP)SelectObject(hdc, bmp);
  SetBkMode(hdc, TRANSPARENT);

  // 底：中文用深蓝黑底，英文用浅灰底（和候选球的高明度风格一致）
  const COLORREF bg = light ? RGB(0xEC, 0xEF, 0xF3) : RGB(0x1B, 0x2A, 0x3A);
  // 2026-12-07：中文五笔态「貓」试过红色，用户反馈「红色看不清楚」，18:0x
  // 恢复原配色（浅底深蓝黑 / 深底白字）。字形仍保留繁体「貓」。
  const COLORREF fg = light ? RGB(0x1B, 0x2A, 0x3A) : RGB(0xFF, 0xFF, 0xFF);
  HBRUSH br = CreateSolidBrush(bg);
  HBRUSH oldBr = (HBRUSH)SelectObject(hdc, br);
  HPEN pen = CreatePen(PS_NULL, 0, bg);
  HPEN oldPen = (HPEN)SelectObject(hdc, pen);
  RoundRect(hdc, 0, 0, size, size, size / 3, size / 3);
  SelectObject(hdc, oldPen);
  SelectObject(hdc, oldBr);
  DeleteObject(pen);
  DeleteObject(br);

  // 字：占高度的 82%，垂直稍上（汉字基线偏低）
  LOGFONTW lf = {};
  lf.lfHeight = -(int)(size * 0.82f);
  lf.lfWeight = FW_BOLD;
  lf.lfCharSet = DEFAULT_CHARSET;
  lf.lfQuality = CLEARTYPE_QUALITY;
  wcscpy_s(lf.lfFaceName, L"Microsoft YaHei UI");
  HFONT font = CreateFontIndirectW(&lf);
  HFONT oldFont = (HFONT)SelectObject(hdc, font);
  SetTextColor(hdc, fg);
  RECT rc = {0, -size / 12, size, size - size / 12};
  DrawTextW(hdc, glyph, -1, &rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
  SelectObject(hdc, oldFont);
  DeleteObject(font);

  // GDI 不写 alpha：把画过的地方置为不透明
  const DWORD* px = (const DWORD*)bits;
  BYTE* raw = (BYTE*)bits;
  for (int i = 0; i < size * size; ++i) {
    if (px[i] & 0x00FFFFFF) raw[i * 4 + 3] = 0xFF;
  }

  SelectObject(hdc, oldBmp);
  DeleteDC(hdc);
  ReleaseDC(NULL, hdcScreen);

  // 掩码位图：全不透明交给 alpha 通道即可，仍需给一张 1bpp
  HBITMAP mask = CreateBitmap(size, size, 1, 1, NULL);
  ICONINFO ii = {};
  ii.fIcon = TRUE;
  ii.hbmColor = bmp;
  ii.hbmMask = mask;
  HICON icon = CreateIconIndirect(&ii);
  DeleteObject(mask);
  DeleteObject(bmp);
  return icon;
}

/// 当前该显示哪个字（2026-11-29 用户定案「把五换成猫」）：
///   英文态「英」、拼音态「拼」、中文五笔态「猫」。
/// 为什么要改掉按方案名首字的旧逻辑：当前方案名是「标准98五笔」，
///   旧逻辑既不匹配「五」也不匹配「拼」，直接取首字画出无关字形——
///   用户看到的就是「托盘上没有正确的标识」。改为**按模式固定字形**，
///   不再依赖方案名，任何方案都显示正确。
static const wchar_t* GlyphFor(WeaselTrayIcon::WeaselTrayMode mode,
                              const std::wstring& schema_name) {
  if (mode == WeaselTrayIcon::ASCII) return L"英";
  if (schema_name.find(L"拼") != std::wstring::npos) return L"拼";
  // 中文态（含五笔/大字集等）统一用繁体「貓」——2026-12-07 用户定案
  return L"貓";
}

BOOL WeaselTrayIcon::Create(HWND hTargetWnd) {
  HMODULE hModule = GetModuleHandle(NULL);
  CIcon icon;
  icon.LoadIconW(IDI_ZH);
  BOOL bRet =
      CSystemTray::Create(hModule, NULL, WM_WEASEL_TRAY_NOTIFY,
                          get_weasel_ime_name().c_str(), icon, IDR_MENU_POPUP);
  if (hTargetWnd) {
    SetTargetWnd(hTargetWnd);
  }
  if (!m_style.display_tray_icon) {
    RemoveIcon();
  } else {
    AddIcon();
  }
  return bRet;
}

void WeaselTrayIcon::UseGlyphIcon(const wchar_t* glyph, bool light) {
  HICON icon = MakeGlyphIcon(glyph, light);
  if (!icon) {  // 画失败就退回资源图标，至少不会变空白
    SetIcon(mode_icon[light ? ASCII : ZHUNG]);
    return;
  }
  SetIcon(icon);
  if (m_glyph_icon) DestroyIcon(m_glyph_icon);
  m_glyph_icon = icon;
}

void WeaselTrayIcon::RequestRefresh() {
  std::lock_guard<std::mutex> lock(m_state_mutex);
  if (!m_refresh_enabled) {
    return;
  }
  m_pending_state = WeaselTrayIconState::From(m_style, m_status);
  if (m_refresh_pending) {
    return;
  }
  m_refresh_pending = true;
  if (!::PostMessage(GetTargetWnd(), WM_WEASEL_SERVICE_NOTIFY, 0, 0)) {
    m_refresh_pending = false;
  }
}

void WeaselTrayIcon::ApplyRefresh() {
  WeaselTrayIconState state;
  {
    std::lock_guard<std::mutex> lock(m_state_mutex);
    if (!m_refresh_pending || !m_refresh_enabled) {
      return;
    }
    state = m_pending_state;
    m_refresh_pending = false;
    m_refresh_in_progress = true;
  }
  Refresh(state);
  {
    std::lock_guard<std::mutex> lock(m_state_mutex);
    m_refresh_in_progress = false;
  }
  m_state_cv.notify_all();
}

void WeaselTrayIcon::DisableRefresh() {
  std::unique_lock<std::mutex> lock(m_state_mutex);
  m_refresh_enabled = false;
  m_refresh_pending = false;
  m_state_cv.wait(lock, [this] { return !m_refresh_in_progress; });
}

void WeaselTrayIcon::Refresh(const WeaselTrayIconState& state) {
  if (!state.display_tray_icon &&
      !state.disabled)  // display notification when deploying
  {
    if (m_mode != INITIAL) {
      RemoveIcon();
      m_mode = INITIAL;
    }
    m_disabled = false;
    return;
  }
  WeaselTrayMode mode = state.disabled     ? DISABLED
                        : state.ascii_mode ? ASCII
                                           : ZHUNG;
  /* change icon, when
          1,mode changed
          2,icon changed
          3,both m_schema_zhung_icon and state.current_zhung_icon empty(for
     initialize) 4,both m_schema_ascii_icon and state.current_ascii_icon
     empty(for initialize)
  */
  if (mode != m_mode || m_schema_zhung_icon != state.current_zhung_icon ||
      (m_schema_zhung_icon.empty() && state.current_zhung_icon.empty()) ||
      m_schema_ascii_icon != state.current_ascii_icon ||
      (m_schema_ascii_icon.empty() && state.current_ascii_icon.empty()) ||
      m_schema_name != state.schema_name) {
    ShowIcon();
    m_mode = mode;
    m_schema_zhung_icon = state.current_zhung_icon;
    m_schema_ascii_icon = state.current_ascii_icon;
    m_schema_name = state.schema_name;
    // 2026-11-23：tooltip 显示「输入法名 · 当前方案」，鼠标悬停即可看到是
    // 五笔 / 拼音 / 英文。与图标的三态提示互为补充（图标看状态，tip 看方案名）。
    if (!state.disabled) {
      std::wstring tip = get_weasel_ime_name();
      if (!state.schema_name.empty()) {
        tip += L" · ";
        tip += state.schema_name;
      }
      SetTooltipText(tip.c_str());
    }
    if (mode == ASCII) {
      if (m_schema_ascii_icon.empty())
        UseGlyphIcon(GlyphFor(mode, state.schema_name), true);
      else
        SetIcon(m_schema_ascii_icon.c_str());
    } else if (mode == ZHUNG) {
      if (m_schema_zhung_icon.empty())
        UseGlyphIcon(GlyphFor(mode, state.schema_name), false);
      else
        SetIcon(m_schema_zhung_icon.c_str());
    } else
      SetIcon(mode_icon[mode]);

    if (mode_label[mode] && m_disabled == false) {
      CString info;
      info.LoadStringW(IDS_STR_UNDER_MAINTENANCE);
      ShowBalloon(info, get_weasel_ime_name().c_str());
      m_disabled = true;
    }
    if (m_mode != DISABLED)
      m_disabled = false;
  } else if (!Visible()) {
    ShowIcon();
  }
}
