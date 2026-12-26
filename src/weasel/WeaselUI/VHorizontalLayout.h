#pragma once

#include "StandardLayout.h"

namespace weasel {
class VHorizontalLayout : public StandardLayout {
 public:
  VHorizontalLayout(const UIStyle& style,
                    const Context& context,
                    const Status& status,
                    an<D2D>& pD2D)
      : StandardLayout(style, context, status, pD2D) {}
  virtual void DoLayout();

 private:
  void DoLayoutWithWrap();
  // 2026-11-23（5b 主路径）：整段竖排换行布局交给 Rust，成功返回 true。
  // DoLayoutWithWrap 开头调用，成功即 return —— C++ 实现只剩兜底。
  bool TryWrapLayoutWithRust();
};
};  // namespace weasel
