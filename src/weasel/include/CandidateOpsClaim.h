#pragma once

// 候选操作快捷键「按下认领 → 抬键吞掉」的纯状态机。
//
// 单独成头文件是为了能被 bench/claim_probe.exe 直接编译、做真实行为断言；
// 服务端 CandidateOps.cpp 与探针用的是同一份代码，不是抄一遍逻辑。
// 这里不写日志、不碰 Rime API、不依赖任何 UI，只有 (session, keycode, tick)。
//
// 背景见 CandidateOps.h 里 ConsumeClaimedKeyUp 的注释：调序快捷键的抬键若
// 退化成裸数字，会被 speller 当选词键提交，组字结束、候选窗隐藏。

#include <windows.h>

#include <mutex>

#include <KeyEvent.h>
#include <rime_api.h>

namespace candidate_ops {
namespace claim_detail {

struct ClaimedShortcut {
  RimeSessionId session = 0;
  UINT keycode = 0;
  DWORD tick = 0;
};

// 带 Release 位的抬键可以慢一点（弹窗 / 负载高的机器）；不带 Release 位的
// 「裸键」只在极短窗口内当作抬键，避免把用户紧接着按下的同数字选词键吞掉。
inline DWORD TtlReleaseMs() { return 3000; }
inline DWORD TtlBareMs() { return 350; }

inline ClaimedShortcut& Slot() {
  static ClaimedShortcut s;
  return s;
}
inline std::mutex& Mutex() {
  static std::mutex m;
  return m;
}

inline void ClaimAt(RimeSessionId session, UINT keycode, DWORD tick) {
  std::lock_guard<std::mutex> lk(Mutex());
  ClaimedShortcut s;
  s.session = session;
  s.keycode = keycode;
  s.tick = tick;
  Slot() = s;
}
inline void Claim(RimeSessionId session, UINT keycode) {
  ClaimAt(session, keycode, GetTickCount());
}

// 返回：1 = 这是认领过的快捷键抬键，应吞掉；
//       0 = 不相关，交回正常击键链；
//      -1 = 认领已过期（已清掉），同样不吞，供调用方打诊断日志。
inline int Consume(RimeSessionId session, UINT keycode, UINT mask) {
  if (!session)
    return 0;
  const bool is_release = (mask & ibus::RELEASE_MASK) != 0;
  const UINT mods =
      ibus::CONTROL_MASK | ibus::SHIFT_MASK | ibus::ALT_MASK;

  // 带 Ctrl 又不是抬键 ⇒ 一次新的快捷键按下，别拿旧认领去吞它。
  if (!is_release && (mask & ibus::CONTROL_MASK) != 0) {
    std::lock_guard<std::mutex> lk(Mutex());
    Slot() = ClaimedShortcut{};
    return 0;
  }
  // 仍按着 Shift/Alt 的按键是别的操作，不吞。
  if (!is_release && (mask & mods) != 0)
    return 0;

  std::lock_guard<std::mutex> lk(Mutex());
  if (!Slot().session || Slot().session != session ||
      Slot().keycode != keycode)
    return 0;
  const DWORD ttl = is_release ? TtlReleaseMs() : TtlBareMs();
  if (GetTickCount() - Slot().tick > ttl) {
    Slot() = ClaimedShortcut{};
    return -1;
  }
  Slot() = ClaimedShortcut{};
  return 1;
}

}  // namespace claim_detail
}  // namespace candidate_ops
