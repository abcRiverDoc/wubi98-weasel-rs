#pragma once
// ============================================================================
// 青简渲染试验后端（WEASEL_BITMAP_BACKEND）
// 纯 Win32 GDI 的 32bpp 预乘 alpha CPU 位图渲染器。
// 颜色沿用 UIStyle 的 0xAABBGGRR 语义（A=alpha, B=blue, G=green, R=red）。
// 本文件只在带 WEASEL_BITMAP_BACKEND 的构建中被包含，默认分支逐字节不受影响。
// ============================================================================
#ifdef WEASEL_BITMAP_BACKEND

#include <windows.h>
#include <cstdint>

namespace weasel {

class BitmapRenderer {
 public:
  BitmapRenderer() = default;
  ~BitmapRenderer();

  BitmapRenderer(const BitmapRenderer&) = delete;
  BitmapRenderer& operator=(const BitmapRenderer&) = delete;

  // 保证 DIB 尺寸为物理像素 w x h；尺寸不变时复用，避免逐帧重建。
  bool Begin(int w, int h);
  bool IsSized(int w, int h) const {
    return hdc_ != nullptr && width_ == w && height_ == h;
  }
  int width() const { return width_; }
  int height() const { return height_; }

  // Read-only pixel access for offline probes (BGRA, premultiplied, top-down).
  const uint8_t* Pixels() const {
    return reinterpret_cast<const uint8_t*>(bits_);
  }

  // 全清为透明（预乘 alpha 全 0）。
  void Clear();

  // 预乘 alpha 圆角矩形。bottom_color != 0 时做 top->bottom 竖向渐变。
  // radius 为物理像素半径。
  void FillRoundedRect(const RECT& rc,
                       int radius,
                       uint32_t color,
                       uint32_t bottom_color = 0);

  // 3D lighting for a rounded rect, computed in ONE SDF pass (no blur layers).
  // lighting: 0=off (plain vertical gradient), 1=glass, 2=neon.
  // top_color -> bottom_color is the vertical gradient; glow_color is used by
  // neon for the inner rim glow. highlight/shade control the top white sheen
  // and the bottom dark edge. All colors use 0xAABBGGRR.
  void FillRoundedLighting(const RECT& rc,
                           int radius,
                           uint32_t top_color,
                           uint32_t bottom_color,
                           uint32_t glow_color,
                           int lighting,
                           float highlight,
                           float shade);

  // 用 GDI DrawTextW 抗锯齿覆盖度合成彩色文字到预乘缓冲。
  // 方法名避开 windows.h 的 DrawText 宏（UNICODE 下 DrawText -> DrawTextW）。
  // font 需为 ANTIALIASED_QUALITY 字体（灰度 AA，避免 ClearType 彩色边缘）。
  void DrawTextGdi(const RECT& rc,
                   const wchar_t* text,
                   int cch,
                   uint32_t color,
                   HFONT font);

  // 2026-11-21「发光层回烤」：把 D2D 在小图上模糊得到的 BGRA（预乘）放大
  // 映射回全尺寸 DIB，以加色方式叠回。glowW/glowH 是小图尺寸（全图 1/4）。
  // 辉光是"增亮"而非覆盖，绝不降低原有候选文字的对比度。
  void BlendGlowBGRA(const uint8_t* bgra, int glowW, int glowH);

  // 提交位图到分层窗口（UpdateLayeredWindow / ULW_ALPHA）。
  void Present(HWND hwnd);

 private:
  void Free();
  bool EnsureTextSurface(int w, int h);
  // 将 unpremultiplied (r,g,b) 以有效 alpha a(0..255) 源-覆盖合成到 (x,y)。
  void BlendPixel(int x, int y, int r, int g, int b, int a);

  HDC hdc_ = nullptr;
  HBITMAP hbmp_ = nullptr;
  HBITMAP hbmpOld_ = nullptr;
  void* bits_ = nullptr;
  int width_ = 0;
  int height_ = 0;

  // 文本覆盖度用的临时 DIB（黑底白字，读 R 通道作为覆盖度）。
  HDC textDC_ = nullptr;
  HBITMAP textBmp_ = nullptr;
  HBITMAP textBmpOld_ = nullptr;
  void* textBits_ = nullptr;
  int textW_ = 0;
  int textH_ = 0;
};

}  // namespace weasel

#endif  // WEASEL_BITMAP_BACKEND
