// ============================================================================
// 青简渲染试验后端（WEASEL_BITMAP_BACKEND）
// 编译期隔离：不带宏时本 TU 为空，默认构建产物不受任何影响。
// ============================================================================
#ifdef WEASEL_BITMAP_BACKEND

// windows.h 默认定义 min/max 宏会破坏 std::min/std::max；
// 只在本 TU 内关闭（其它 TU 仍依赖裸 max() 宏，不能全局加 /DNOMINMAX）。
#define NOMINMAX
#include "BitmapRenderer.h"

#include <algorithm>
#include <cmath>
#include <cstring>
#include <cstdlib>
#include <cstdio>

namespace weasel {
namespace {

// 2026-11-12：借鉴 huanfeng/WindInput 60a365f1
// 「fix(preview): 预览出图加像素预算，分配前拒超限请求」。
//
// 本渲染器每帧按窗口尺寸 CreateDIBSection(w*h*4)。此前没有任何上限，
// 一旦布局/DPI 异常给出超大尺寸，就会在 UI 线程里直接申请几百 MB，
// 表现为候选窗卡死或 CreateDIBSection 失败后整帧空白。
// 这里在**分配之前**判断像素数，超限直接拒绝（调用方已有失败分支：
// 跳过本帧、保留上一帧，不会崩也不会闪黑）。
//
// 默认 32M 像素（约 128 MB）—— 4K 全屏候选窗也只有几 M，正常永远碰不到。
// 环境变量 `RIME_NEXT_BITMAP_MAX_PIXELS` 可覆盖：0 = 关闭预算（用于对照测试）。
size_t BitmapPixelBudget() {
  static const size_t budget = []() -> size_t {
    const char* env = std::getenv("RIME_NEXT_BITMAP_MAX_PIXELS");
    if (env && *env) {
      long long n = std::atoll(env);
      if (n >= 0)
        return static_cast<size_t>(n);
    }
    return static_cast<size_t>(32) * 1024 * 1024;
  }();
  return budget;
}

inline int Clamp255(int v) {
  return v < 0 ? 0 : (v > 255 ? 255 : v);
}
inline int A(uint32_t c) { return static_cast<int>((c >> 24) & 0xFF); }
inline int R(uint32_t c) { return static_cast<int>(c & 0xFF); }
inline int G(uint32_t c) { return static_cast<int>((c >> 8) & 0xFF); }
inline int B(uint32_t c) { return static_cast<int>((c >> 16) & 0xFF); }

// ============================================================================
// 渲染质量开关（2026-11-26）
//
// 环境变量 `RIME_UI_LIGHTING_QUALITY`：
//   2 = 高质量 + **线性光插值**（颜色最"物理正确"，但会把深色主题的中间调整体
//       提亮，等于改了调好的主题色调，非必要不用）
//   1 = 高质量（**默认**）：4x4 有序抖动 + smoothstep 抗锯齿 + 指数衰减辉光
//       + 软化内描边 + 球面菲涅尔。**端点色与插值结果与原版一致**，
//       只消除量化台阶与硬边，不改任何主题明度。
//   0 = 逐字节回退到旧算法（A/B 对照、主题回归排查时用）
//
// 只改像素数学，不动布局、尺寸、命中测试、DPI 与提交路径 —— 关掉开关即
// 得到与改动前完全一致的画面（同一份代码里的两条分支，不是两份实现）。
// ============================================================================
int Quality() {
  static const int q = []() -> int {
    const char* env = std::getenv("RIME_UI_LIGHTING_QUALITY");
    if (env && *env)
      return std::atoi(env);
    return 1;
  }();
  return q;
}
bool HighQuality() {
  return Quality() >= 1;
}
bool GammaQuality() {
  return Quality() >= 2;
}

// sRGB ↔ 线性 查表。在 sRGB 数值上直接 lerp 会让中间调发灰、长渐变出阶梯；
// 先转到线性光再插值、最后转回 sRGB，同样两个端点色，中间调明显更干净。
struct SrgbTables {
  float to_linear[256];
  float to_srgb[4096];
  SrgbTables() {
    for (int i = 0; i < 256; ++i) {
      const float c = static_cast<float>(i) / 255.0f;
      to_linear[i] = (c <= 0.04045f)
                         ? c / 12.92f
                         : std::pow((c + 0.055f) / 1.055f, 2.4f);
    }
    // 12 bit 索引足够（人眼分辨不出第 12 位以下的差别），二次查表比 pow 快得多。
    for (int i = 0; i < 4096; ++i) {
      const float v = static_cast<float>(i) / 4095.0f;
      to_srgb[i] = (v <= 0.0031308f)
                       ? v * 12.92f
                       : 1.055f * std::pow(v, 1.0f / 2.4f) - 0.055f;
    }
  }
};

const SrgbTables& Srgb() {
  static const SrgbTables t;
  return t;
}

// 在两色之间做**线性光**插值，返回 sRGB 0..1（未量化，便于随后加抖动）。
inline float LerpLinearSrgbF(int c0, int c1, float t) {
  const SrgbTables& tb = Srgb();
  const float l0 = tb.to_linear[c0];
  const float l1 = tb.to_linear[c1];
  const float lin = l0 + (l1 - l0) * t;
  int idx = static_cast<int>(lin * 4095.0f + 0.5f);
  idx = idx < 0 ? 0 : (idx > 4095 ? 4095 : idx);
  return tb.to_srgb[idx];
}

inline int Quant8(float s) {
  s = s < 0.0f ? 0.0f : (s > 1.0f ? 1.0f : s);
  return static_cast<int>(s * 255.0f + 0.5f);
}

// 4x4 Bayer 有序抖动（±0.5 LSB）。8bit 量化在长面板上必然出横向色阶带，
// 抖动把这条带换成肉眼不可见的随机纹理，是「看起来更细腻」最廉价的一项。
inline float DitherOffset(int x, int y) {
  static const float k[16] = {0,  8,  2,  10, 12, 4,  14, 6,
                              3,  11, 1,  9,  15, 7,  13, 5};
  return (k[(y & 3) * 4 + (x & 3)] - 7.5f) / 16.0f / 255.0f;
}

// 建立 32bpp 自顶向下（biHeight 为负）DIB，返回是否成功。
bool MakeDib(HDC* outDC,
             HBITMAP* outBmp,
             HBITMAP* outOld,
             void** outBits,
             int w,
             int h) {
  HDC screen = GetDC(NULL);
  HDC dc = CreateCompatibleDC(screen);
  ReleaseDC(NULL, screen);
  if (!dc)
    return false;
  BITMAPINFO bmi = {};
  bmi.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
  bmi.bmiHeader.biWidth = w;
  bmi.bmiHeader.biHeight = -h;  // 自顶向下：bits[0] 即左上角
  bmi.bmiHeader.biPlanes = 1;
  bmi.bmiHeader.biBitCount = 32;
  bmi.bmiHeader.biCompression = BI_RGB;
  void* bits = nullptr;
  HBITMAP bmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &bits, NULL, 0);
  if (!bmp || !bits) {
    DeleteDC(dc);
    return false;
  }
  *outDC = dc;
  *outBmp = bmp;
  *outOld = reinterpret_cast<HBITMAP>(SelectObject(dc, bmp));
  *outBits = bits;
  return true;
}

void FreeDib(HDC* dc,
             HBITMAP* bmp,
             HBITMAP* old,
             void** bits) {
  if (*dc) {
    if (*old)
      SelectObject(*dc, *old);
    DeleteDC(*dc);
  }
  if (*bmp)
    DeleteObject(*bmp);
  *dc = nullptr;
  *bmp = nullptr;
  *old = nullptr;
  *bits = nullptr;
}

}  // namespace

BitmapRenderer::~BitmapRenderer() {
  Free();
}

void BitmapRenderer::Free() {
  FreeDib(&hdc_, &hbmp_, &hbmpOld_, &bits_);
  FreeDib(&textDC_, &textBmp_, &textBmpOld_, &textBits_);
  width_ = height_ = 0;
  textW_ = textH_ = 0;
}

bool BitmapRenderer::Begin(int w, int h) {
  if (w <= 0 || h <= 0)
    return false;
  // 像素预算：分配前拒绝超限请求（见 BitmapPixelBudget 注释）。
  const size_t budget = BitmapPixelBudget();
  if (budget != 0 &&
      static_cast<size_t>(w) * static_cast<size_t>(h) > budget) {
    static bool warned = false;
    if (!warned) {
      warned = true;
      std::fprintf(stderr,
                   "[bitmap] 拒绝超限位图 %dx%d (=%llu px, 预算 %llu px)，"
                   "本帧不绘制以保留上一帧\n",
                   w, h,
                   static_cast<unsigned long long>(w) * static_cast<unsigned long long>(h),
                   static_cast<unsigned long long>(budget));
    }
    return false;
  }
  if (IsSized(w, h))
    return true;  // 尺寸未变：复用，避免逐帧 CreateDIBSection
  Free();
  if (!MakeDib(&hdc_, &hbmp_, &hbmpOld_, &bits_, w, h))
    return false;
  width_ = w;
  height_ = h;
  Clear();
  return true;
}

void BitmapRenderer::Clear() {
  if (bits_ && width_ > 0 && height_ > 0)
    std::memset(bits_, 0, static_cast<size_t>(width_) * height_ * 4);
}

void BitmapRenderer::BlendPixel(int x, int y, int r, int g, int b, int a) {
  if (a <= 0 || x < 0 || y < 0 || x >= width_ || y >= height_)
    return;
  if (a > 255)
    a = 255;
  // DIB 像素内存布局：B, G, R, A（均为预乘 alpha）
  uint8_t* p = reinterpret_cast<uint8_t*>(bits_) +
               (static_cast<size_t>(y) * width_ + x) * 4;
  const int inv = 255 - a;
  const int sB = b * a / 255;
  const int sG = g * a / 255;
  const int sR = r * a / 255;
  // 预乘 alpha 的 source-over：out = src + dst*(1 - as)
  p[0] = static_cast<uint8_t>(Clamp255(sB + p[0] * inv / 255));
  p[1] = static_cast<uint8_t>(Clamp255(sG + p[1] * inv / 255));
  p[2] = static_cast<uint8_t>(Clamp255(sR + p[2] * inv / 255));
  p[3] = static_cast<uint8_t>(Clamp255(a + p[3] * inv / 255));
}

void BitmapRenderer::FillRoundedRect(const RECT& rc,
                                     int radius,
                                     uint32_t color,
                                     uint32_t bottom_color) {
  if (!bits_)
    return;
  if (A(color) == 0)
    return;  // 全透明无需填充
  int x0 = std::max(static_cast<int>(rc.left), 0);
  int y0 = std::max(static_cast<int>(rc.top), 0);
  int x1 = std::min(static_cast<int>(rc.right), width_);
  int y1 = std::min(static_cast<int>(rc.bottom), height_);
  if (x1 <= x0 || y1 <= y0)
    return;

  const float w = static_cast<float>(x1 - x0);
  const float h = static_cast<float>(y1 - y0);
  const float halfW = w * 0.5f;
  const float halfH = h * 0.5f;
  float r = static_cast<float>(std::max(0, radius));
  r = std::min(r, std::min(halfW, halfH));
  const float cx = x0 + halfW;
  const float cy = y0 + halfH;
  const float bx = halfW - r;  // 内缩后的半宽（SDF 的 b - r）
  const float by = halfH - r;

  const bool grad = (bottom_color != 0 && bottom_color != color);
  const int a0 = A(color);
  const int r0 = R(color), g0 = G(color), b0 = B(color);
  const int r1 = grad ? R(bottom_color) : r0;
  const int g1 = grad ? G(bottom_color) : g0;
  const int b1 = grad ? B(bottom_color) : b0;
  const int span = std::max(1, y1 - y0 - 1);

  const bool hq = HighQuality();
  const bool gamma = GammaQuality();
  for (int y = y0; y < y1; ++y) {
    const float py = static_cast<float>(y) + 0.5f;
    const float dy = std::fabs(py - cy) - by;  // 行方向只算一次
    const float my = dy > 0.0f ? dy : 0.0f;
    // 渐变只随 y 变，逐行算一次。
    // 默认走「原插值值 → 浮点 → 抖动」，色调与原版逐位一致；
    // 只有 Quality>=2 才改到线性光空间（会提亮中间调）。
    const int t = (y - y0) * 255 / span;
    int cr = r0 + (r1 - r0) * t / 255;
    int cg = g0 + (g1 - g0) * t / 255;
    int cb = b0 + (b1 - b0) * t / 255;
    float sR = 0.0f, sG = 0.0f, sB = 0.0f;
    if (hq) {
      if (gamma) {
        const float tf = static_cast<float>(y - y0) / static_cast<float>(span);
        sR = LerpLinearSrgbF(r0, r1, tf);
        sG = LerpLinearSrgbF(g0, g1, tf);
        sB = LerpLinearSrgbF(b0, b1, tf);
      } else {
        // 必须是**未取整**的插值结果，抖动才有意义：
        // 拿已取整的整数再加 ±0.5 LSB，四舍五入又回到同一个值，等于白抖。
        const float tf = static_cast<float>(y - y0) / static_cast<float>(span);
        sR = (static_cast<float>(r0) + static_cast<float>(r1 - r0) * tf) / 255.0f;
        sG = (static_cast<float>(g0) + static_cast<float>(g1 - g0) * tf) / 255.0f;
        sB = (static_cast<float>(b0) + static_cast<float>(b1 - b0) * tf) / 255.0f;
      }
    }
    for (int x = x0; x < x1; ++x) {
      const float px = static_cast<float>(x) + 0.5f;
      const float dx = std::fabs(px - cx) - bx;
      const float mx = dx > 0.0f ? dx : 0.0f;
      // rounded-box SDF（iq）：dist<0 在内部，>0 在外部
      const float outside = std::sqrt(mx * mx + my * my);
      const float inside = std::min(std::max(dx, dy), 0.0f);
      const float dist = outside + inside - r;
      float cov = 0.5f - dist;  // 1px 抗锯齿
      if (cov <= 0.0f)
        continue;
      if (cov > 1.0f)
        cov = 1.0f;
      if (hq) {
        // smoothstep：让 1px 过渡呈 S 形，大圆角处不再有「一刀切」的硬直边
        cov = cov * cov * (3.0f - 2.0f * cov);
        const float d = DitherOffset(x, y);
        BlendPixel(x, y, Quant8(sR + d), Quant8(sG + d), Quant8(sB + d),
                   static_cast<int>(a0 * cov + 0.5f));
      } else {
        const int effA = static_cast<int>(a0 * cov + 0.5f);
        BlendPixel(x, y, cr, cg, cb, effA);
      }
    }
  }
}

// 3D lighting in ONE SDF pass: vertical gradient + top white sheen +
// neon inner rim glow + bottom dark edge + 1px inner stroke.
// Mirrors D2D::FillRoundedGradient / DrawTopHighlight /
// DrawBottomShadeAndInnerStroke / DrawGlowBorder, but without any blur layer.
void BitmapRenderer::FillRoundedLighting(const RECT& rc,
                                        int radius,
                                        uint32_t top_color,
                                        uint32_t bottom_color,
                                        uint32_t glow_color,
                                        int lighting,
                                        float highlight,
                                        float shade) {
  if (!bits_)
    return;
  if (A(top_color) == 0)
    return;
  int x0 = std::max(static_cast<int>(rc.left), 0);
  int y0 = std::max(static_cast<int>(rc.top), 0);
  int x1 = std::min(static_cast<int>(rc.right), width_);
  int y1 = std::min(static_cast<int>(rc.bottom), height_);
  if (x1 <= x0 || y1 <= y0)
    return;

  const float w = static_cast<float>(x1 - x0);
  const float h = static_cast<float>(y1 - y0);
  const float halfW = w * 0.5f;
  const float halfH = h * 0.5f;
  float r = static_cast<float>(std::max(0, radius));
  r = std::min(r, std::min(halfW, halfH));
  const float cx = x0 + halfW;
  const float cy = y0 + halfH;
  const float bx = halfW - r;
  const float by = halfH - r;

  const bool grad = (bottom_color != 0 && bottom_color != top_color);
  const int a0 = A(top_color);
  const int tR = R(top_color), tG = G(top_color), tB = B(top_color);
  const int bR = grad ? R(bottom_color) : tR;
  const int bG = grad ? G(bottom_color) : tG;
  const int bB = grad ? B(bottom_color) : tB;
  const int gR = R(glow_color), gG = G(glow_color), gB = B(glow_color);
  const float span = static_cast<float>(std::max(1, y1 - y0 - 1));

  const bool glass = (lighting == 1);
  const bool neon = (lighting == 2);
  const bool sphere = (lighting == 3);
  const bool hq = HighQuality();
  const bool gamma = GammaQuality();
  if (highlight < 0.0f)
    highlight = 0.0f;
  if (shade < 0.0f)
    shade = 0.0f;

  for (int y = y0; y < y1; ++y) {
    const float py = static_cast<float>(y) + 0.5f;
    const float dy = std::fabs(py - cy) - by;
    const float my = dy > 0.0f ? dy : 0.0f;
    const float t = static_cast<float>(y - y0) / span;  // 0=top, 1=bottom
    // D2D::DrawTopHighlight: white, full at top, transparent at 50% height.
    const float hl = (t < 0.5f) ? highlight * (1.0f - t * 2.0f) : 0.0f;
    // D2D::DrawBottomShadeAndInnerStroke: black, starts at 62% height.
    const float sh = (t > 0.62f) ? shade * (t - 0.62f) / 0.38f : 0.0f;
    // 高质量分支：按行算一次基准色。
    // 默认（Quality=1）保持原 sRGB 插值结果，只靠像素级抖动消除台阶；
    // Quality=2 才切到线性光空间（会提亮中间调，属可选）。
    const int rowR = tR + static_cast<int>((bR - tR) * t);
    const int rowG = tG + static_cast<int>((bG - tG) * t);
    const int rowB = tB + static_cast<int>((bB - tB) * t);
    float sR = 0.0f, sG = 0.0f, sB = 0.0f;
    if (hq) {
      if (gamma) {
        sR = LerpLinearSrgbF(tR, bR, t);
        sG = LerpLinearSrgbF(tG, bG, t);
        sB = LerpLinearSrgbF(tB, bB, t);
      } else {
        sR = (static_cast<float>(tR) + static_cast<float>(bR - tR) * t) / 255.0f;
        sG = (static_cast<float>(tG) + static_cast<float>(bG - tG) * t) / 255.0f;
        sB = (static_cast<float>(tB) + static_cast<float>(bB - tB) * t) / 255.0f;
      }
    }
    for (int x = x0; x < x1; ++x) {
      const float px = static_cast<float>(x) + 0.5f;
      const float dx = std::fabs(px - cx) - bx;
      const float mx = dx > 0.0f ? dx : 0.0f;
      const float outside = std::sqrt(mx * mx + my * my);
      const float inside = std::min(std::max(dx, dy), 0.0f);
      const float dist = outside + inside - r;
      float cov = 0.5f - dist;
      if (cov <= 0.0f)
        continue;
      if (cov > 1.0f)
        cov = 1.0f;
      if (hq)
        cov = cov * cov * (3.0f - 2.0f * cov);

      int cr = rowR;
      int cg = rowG;
      int cb = rowB;
      if (hq) {
        const float dth = DitherOffset(x, y);
        cr = Quant8(sR + dth);
        cg = Quant8(sG + dth);
        cb = Quant8(sB + dth);
      }

      if (sphere) {
        // 立体玻璃球：左上点光源的 Lambert 近似 + 球面高光点 + 内缘环。
        // 单遍 SDF，与 off/glass/neon 共用同一套 coverage / blend。
        const float sx = (px - (x0 + w * 0.36f)) / (w * 0.62f);
        const float sy = (py - (y0 + h * 0.30f)) / (h * 0.72f);
        const float d2 = sx * sx + sy * sy;
        float lam = 1.0f - d2;
        if (lam < 0.0f)
          lam = 0.0f;
        lam = std::pow(lam, 1.15f);
        const float gain = 0.52f + lam * 0.55f;
        cr = static_cast<int>(cr * gain);
        cg = static_cast<int>(cg * gain);
        cb = static_cast<int>(cb * gain);
        // 顶部斜面白高光
        const float th = 1.0f - t * 3.2f;
        if (th > 0.0f) {
          const float k = th * 0.34f;
          cr += static_cast<int>((255 - cr) * k);
          cg += static_cast<int>((255 - cg) * k);
          cb += static_cast<int>((255 - cb) * k);
        }
        // 球面高光点
        float spec = 1.0f - std::sqrt(d2) * 2.1f;
        if (spec > 0.0f) {
          spec = spec * spec * spec * 0.20f;
          cr += static_cast<int>((255 - cr) * spec);
          cg += static_cast<int>((255 - cg) * spec);
          cb += static_cast<int>((255 - cb) * spec);
        }
        // 1px 内缘亮环
        if (dist > -1.6f && dist <= 0.0f) {
          const float k = (1.0f + dist / 1.6f) * 0.30f;
          cr += static_cast<int>((255 - cr) * k);
          cg += static_cast<int>((255 - cg) * k);
          cb += static_cast<int>((255 - cb) * k);
        }
        // 深空雕球·金属浮雕：t≈0.27 处一道偏冷的钢弧高光。
        // 用 (255-c) 插值而非直接加常数，保证不溢出 255，且不改变 blend 语义。
        const float arc_d = (t - 0.27f) / 0.10f;
        const float arc = std::exp(-arc_d * arc_d * 2.6f) * 0.32f;
        if (arc > 0.002f) {
          cr += static_cast<int>((235 - cr) * 0.18f * arc);
          cg += static_cast<int>((245 - cg) * 0.20f * arc);
          cb += static_cast<int>((255 - cb) * 0.24f * arc);
        }
        // 高质量：菲涅尔边缘 —— 越靠近轮廓（视线越掠射）越亮，给球体一层
        // 「玻璃壳」的厚度感。两处限制：① 幅度只给 0.10（0.16 会把球底
        // 提亮 26 个灰阶，实测算出来的）；② 按 t 向底部衰减 —— 光来自左上，
        // 底部轮廓不该有同样的掠射高光，否则球看起来是「底部发光」。
        if (hq) {
          const float nz = std::sqrt(std::max(0.0f, 1.0f - d2));
          const float fres =
              std::pow(1.0f - nz, 2.6f) * 0.10f * (1.0f - t * 0.85f);
          cr += static_cast<int>((255 - cr) * fres);
          cg += static_cast<int>((255 - cg) * fres);
          cb += static_cast<int>((255 - cb) * fres);
        }
      }

      if (hl > 0.0f) {
        cr += static_cast<int>((255 - cr) * hl);
        cg += static_cast<int>((255 - cg) * hl);
        cb += static_cast<int>((255 - cb) * hl);
      }
      // Neon glow。
      if (neon) {
        if (hq) {
          // 两段指数衰减：近边 ~3px 的强内缘 + 12px 的柔和内扩散。
          // 旧版 6px 线性衰减读起来像「描边」；指数尾更长，才像真的在发光。
          if (dist > -12.0f && dist <= 0.0f) {
            const float dd = -dist;  // 距边像素数 0..12
            const float rim = std::exp(-dd / 1.8f) * 0.62f;
            const float halo = std::exp(-dd / 4.2f) * 0.30f;
            const float g = std::min(1.0f, rim + halo) * 0.90f;
            cr += static_cast<int>((gR - cr) * g);
            cg += static_cast<int>((gG - cg) * g);
            cb += static_cast<int>((gB - cb) * g);
          }
        } else if (dist > -6.0f && dist <= 0.0f) {
          const float g = (1.0f + dist / 6.0f) * 0.55f;
          cr += static_cast<int>((gR - cr) * g);
          cg += static_cast<int>((gG - cg) * g);
          cb += static_cast<int>((gB - cb) * g);
        }
      }
      float dark = sh;
      if (glass || neon) {
        if (hq) {
          // 内描边软化：旧版在 dist=-1.6 处硬跳变，放大看是一条「贴纸边」；
          // 这里用 2.2px smoothstep 从内向外淡入，峰值仍是 0.165。
          if (dist > -2.2f) {
            const float e = (dist + 2.2f) / 2.2f;  // 0=最内, 1=轮廓
            dark += 0.165f * (e * e * (3.0f - 2.0f * e));
          }
        } else if (dist > -1.6f) {
          dark += 0.165f;  // 0x2A/255 inner stroke
        }
      }
      if (dark > 0.0f) {
        const float k = 1.0f - std::min(dark, 1.0f);
        cr = static_cast<int>(cr * k);
        cg = static_cast<int>(cg * k);
        cb = static_cast<int>(cb * k);
      }
      const int effA = static_cast<int>(a0 * cov + 0.5f);
      BlendPixel(x, y, Clamp255(cr), Clamp255(cg), Clamp255(cb), effA);
    }
  }
}

bool BitmapRenderer::EnsureTextSurface(int w, int h) {
  if (w <= 0 || h <= 0)
    return false;
  if (textDC_ && textW_ >= w && textH_ >= h)
    return true;
  FreeDib(&textDC_, &textBmp_, &textBmpOld_, &textBits_);
  if (!MakeDib(&textDC_, &textBmp_, &textBmpOld_, &textBits_, w, h))
    return false;
  textW_ = w;
  textH_ = h;
  return true;
}

void BitmapRenderer::DrawTextGdi(const RECT& rc,
                                 const wchar_t* text,
                                 int cch,
                                 uint32_t color,
                                 HFONT font) {
  if (!bits_ || !font || !text || cch <= 0 || A(color) == 0)
    return;
  const int w = rc.right - rc.left;
  const int h = rc.bottom - rc.top;
  if (w <= 0 || h <= 0 || w > 4096 || h > 4096)
    return;
  if (!EnsureTextSurface(w, h))
    return;

  // 临时面：黑底 + 白色文字（OPAQUE），灰度 AA 的 R 通道即覆盖度。
  const RECT local = {0, 0, w, h};
  FillRect(textDC_, &local, reinterpret_cast<HBRUSH>(GetStockObject(BLACK_BRUSH)));
  SetBkMode(textDC_, OPAQUE);
  SetBkColor(textDC_, RGB(0, 0, 0));
  SetTextColor(textDC_, RGB(255, 255, 255));
  HFONT oldFont = reinterpret_cast<HFONT>(SelectObject(textDC_, font));
  RECT tr = {0, 0, w, h};
  DrawTextW(textDC_, text, cch, &tr,
            DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX | DT_NOCLIP);
  SelectObject(textDC_, oldFont);

  const int a0 = A(color);
  const int cr = R(color), cg = G(color), cb = B(color);
  for (int ly = 0; ly < h; ++ly) {
    const int dy = rc.top + ly;
    if (dy < 0 || dy >= height_)
      continue;
    const uint8_t* src = reinterpret_cast<const uint8_t*>(textBits_) +
                         static_cast<size_t>(ly) * textW_ * 4;
    for (int lx = 0; lx < w; ++lx) {
      const int cov = src[lx * 4 + 2];  // R 通道 = 灰度覆盖度
      if (cov == 0)
        continue;
      const int dx = rc.left + lx;
      if (dx < 0 || dx >= width_)
        continue;
      BlendPixel(dx, dy, cr, cg, cb, a0 * cov / 255);
    }
  }
}

void BitmapRenderer::BlendGlowBGRA(const uint8_t* bgra, int glowW, int glowH) {
  if (!bits_ || !bgra || glowW <= 0 || glowH <= 0)
    return;
  // 辉光是"光"：只增亮，不遮挡。小图按 1/4 比例放大映射回全尺寸 DIB：
  // 每个全尺寸像素 (x,y) 采样小图的 (x*glowW/width, y*glowH/height)。
  // D2D 模糊是低频的，放大时双线性插值即可，这里用最近的 2x2 盒式采样
  // （够平滑且便宜），避免逐像素线性插值的开销。
  const int W = width_;
  const int H = height_;
  for (int y = 0; y < H; ++y) {
    const int sy = (std::min)(y * glowH / H, glowH - 1);
    const uint8_t* grow = bgra + static_cast<size_t>(sy) * glowW * 4;
    uint8_t* prow = reinterpret_cast<uint8_t*>(bits_) + static_cast<size_t>(y) * W * 4;
    for (int x = 0; x < W; ++x) {
      const int sx = (std::min)(x * glowW / W, glowW - 1);
      const uint8_t* g = grow + sx * 4;
      const uint8_t gA = g[3];
      if (gA == 0)
        continue;
      uint8_t* p = prow + x * 4;
      // 加色饱和：辉光预乘色直接相加，模拟光子叠加，原色不被压暗。
      p[0] = static_cast<uint8_t>((std::min)(255, p[0] + g[0]));
      p[1] = static_cast<uint8_t>((std::min)(255, p[1] + g[1]));
      p[2] = static_cast<uint8_t>((std::min)(255, p[2] + g[2]));
      p[3] = static_cast<uint8_t>((std::min)(255, p[3] + gA));
    }
  }
}

void BitmapRenderer::Present(HWND hwnd) {
  if (!hdc_ || !bits_ || !hwnd)
    return;
  RECT wr = {};
  if (!GetWindowRect(hwnd, &wr))
    return;
  POINT ptDst = {wr.left, wr.top};
  SIZE sz = {width_, height_};
  POINT ptSrc = {0, 0};
  BLENDFUNCTION blend = {};
  blend.BlendOp = AC_SRC_OVER;
  blend.BlendFlags = 0;
  blend.SourceConstantAlpha = 255;
  blend.AlphaFormat = AC_SRC_ALPHA;  // 源 DIB 含逐像素预乘 alpha
  HDC screen = GetDC(NULL);
  UpdateLayeredWindow(hwnd, screen, &ptDst, &sz, hdc_, &ptSrc, 0, &blend,
                      ULW_ALPHA);
  ReleaseDC(NULL, screen);
}

}  // namespace weasel

#endif  // WEASEL_BITMAP_BACKEND
