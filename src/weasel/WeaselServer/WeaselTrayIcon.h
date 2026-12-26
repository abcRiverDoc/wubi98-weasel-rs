#pragma once
#include <WeaselUI.h>
#include <WeaselIPC.h>
#include "SystemTraySDK.h"

#include <condition_variable>
#include <mutex>

#define WM_WEASEL_TRAY_NOTIFY (WEASEL_IPC_LAST_COMMAND + 100)

// Snapshot of the tray-relevant UI state, computed on the pipe worker thread
// and applied on the server message thread. Keeps Shell_NotifyIcon off the
// pipe worker threads (and away from g_api_mutex), avoiding the deadlock loop
// where the taskbar UI thread waits on the pipe while the server waits for the
// taskbar UI thread inside Shell_NotifyIcon.
struct WeaselTrayIconState {
  WeaselTrayIconState()
      : valid(false),
        display_tray_icon(false),
        disabled(false),
        ascii_mode(false) {}

  static WeaselTrayIconState From(const weasel::UIStyle& style,
                                  const weasel::Status& status) {
    WeaselTrayIconState state;
    state.valid = true;
    state.display_tray_icon = style.display_tray_icon;
    state.disabled = status.disabled;
    state.ascii_mode = status.ascii_mode;
    state.current_zhung_icon = style.current_zhung_icon;
    state.current_ascii_icon = style.current_ascii_icon;
    // 2026-11-23：带上当前方案显示名，供托盘 tooltip 显示「五笔 / 拼音 / 英文」。
    // Status 本身已随 IPC 到达服务端，这里只是拷进托盘快照，不新增 IPC 字段。
    state.schema_name = status.schema_name;
    state.schema_id = status.schema_id;
    return state;
  }

  bool operator==(const WeaselTrayIconState& rhs) const {
    return valid == rhs.valid && display_tray_icon == rhs.display_tray_icon &&
           disabled == rhs.disabled && ascii_mode == rhs.ascii_mode &&
           current_zhung_icon == rhs.current_zhung_icon &&
           current_ascii_icon == rhs.current_ascii_icon &&
           schema_name == rhs.schema_name && schema_id == rhs.schema_id;
  }

  bool operator!=(const WeaselTrayIconState& rhs) const {
    return !(*this == rhs);
  }

  bool valid;
  bool display_tray_icon;
  bool disabled;
  bool ascii_mode;
  std::wstring current_zhung_icon;
  std::wstring current_ascii_icon;
  std::wstring schema_name;
  std::wstring schema_id;
};

class WeaselTrayIcon : public CSystemTray {
 public:
  enum WeaselTrayMode {
    INITIAL,
    ZHUNG,
    ASCII,
    DISABLED,
  };

  WeaselTrayIcon(weasel::UI& ui);

  BOOL Create(HWND hTargetWnd);

  // Captures the tray-relevant state and posts a refresh request to the server
  // message thread. Never calls Shell_NotifyIcon itself.
  void RequestRefresh();
  void DisableRefresh();

  // Runs on the server message thread (no g_api_mutex held).
  void ApplyRefresh();

 protected:
  virtual void CustomizeMenu(HMENU hMenu);

  void Refresh(const WeaselTrayIconState& state);

  /// 用运行时画出来的字形图标（五/拼/英）替换资源图标。
  /// 旧的那张在这里销毁 —— 不销毁的话每切一次方案漏一个 HICON。
  void UseGlyphIcon(const wchar_t* glyph, bool light);

  weasel::UIStyle& m_style;
  weasel::Status& m_status;
  WeaselTrayMode m_mode;
  std::wstring m_schema_zhung_icon;
  std::wstring m_schema_ascii_icon;
  std::wstring m_schema_name;
  bool m_disabled;
  /// 运行时画出来的「五/拼/英」图标（2026-11-27）。资源里没有这些字形，
  /// 用 GDI 直接画一个 16×16 的 HICON，切方案时重建、旧的销毁。
  /// 0 表示当前用的是资源图标（IDI_ZH / IDI_EN）。
  HICON m_glyph_icon = nullptr;

  // Guarded by m_state_mutex.
  bool m_refresh_enabled = true;
  bool m_refresh_pending = false;
  bool m_refresh_in_progress = false;
  WeaselTrayIconState m_pending_state;
  std::mutex m_state_mutex;
  std::condition_variable m_state_cv;
};
