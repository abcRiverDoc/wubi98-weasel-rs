#pragma once
#ifndef D2D_H
#define D2D_H

#include <atltypes.h>
#include <WeaselIPCData.h>
#include <cstdint>
#include <d2d1.h>
#include <d2d1_2.h>
#include <d2d1_2helper.h>
#include <d3d11_2.h>
#include <dcomp.h>
#include <dwrite.h>
#include <dwrite_2.h>
#include <dxgi1_3.h>
#include <map>
#include <mutex>
#include <string>
#include <utility>
#include <vector>
#include <WeaselUtility.h>

namespace weasel {

typedef ComPtr<IDWriteTextFormat1> PtTextFormat;

template <typename T>
void SafeRelease(ComPtr<T>& t) {
  if (t) {
    t.Reset();
    t = nullptr;
  }
}

template <typename... Ts>
void SafeReleaseAll(Ts&&... args) {
  (SafeRelease(std::forward<Ts>(args)), ...);
}

template <typename T>
T MAX(T a) {
  return a;
}
template <typename T, typename... Args>
T MAX(T a, Args... args) {
  T max_rest = MAX(args...);
  return a > max_rest ? a : max_rest;
}
template <typename T>
T MIN(T a) {
  return a;
}
template <typename T, typename... Args>
T MIN(T a, Args... args) {
  T min_rest = MIN(args...);
  return a < min_rest ? a : min_rest;
}

// Shared device resources for Direct2D/Direct3D/DComposition/DWrite
class DeviceResources {
 public:
  static DeviceResources& Get();

  HRESULT EnsureInitialized();
  // release and reinitialize device resources (used on device lost)
  void Reset();

  ComPtr<ID3D11Device> direct3dDevice;
  ComPtr<IDXGIDevice> dxgiDevice;
  ComPtr<IDXGIFactory2> dxFactory;
  ComPtr<ID2D1Factory2> d2Factory;
  ComPtr<ID2D1Device1> d2Device;
  ComPtr<IDCompositionDevice> dcompDevice;
  ComPtr<IDWriteFactory2> m_pWriteFactory;
  ComPtr<IWICImagingFactory> wicFactory;

 private:
  DeviceResources();
  bool initialized;
};

struct IsToRoundStruct {
  bool IsTopLeftNeedToRound;
  bool IsBottomLeftNeedToRound;
  bool IsTopRightNeedToRound;
  bool IsBottomRightNeedToRound;
  bool Hemispherical;
  IsToRoundStruct()
      : IsTopLeftNeedToRound(true),
        IsTopRightNeedToRound(true),
        IsBottomLeftNeedToRound(true),
        IsBottomRightNeedToRound(true),
        Hemispherical(false) {}
};

struct D2D {
  // Construct without window; call AttachWindow when HWND is ready.
  D2D(UIStyle& style);
  // Allow constructing before window exists; attach window later to finish
  // init.
  void AttachWindow(HWND hwnd);
  ~D2D();
  void InitDirect2D();
  void InitDirectWriteResources();
  void InitDpiInfo();
  void InitFontFormats();
  PtTextFormat GetOrCreateTextFormat(const std::wstring& face,
                                     int point,
                                     DWRITE_WORD_WRAPPING wrap);
  void InitFontFormats(const wstring& label_font_face,
                       const int label_font_point,
                       const wstring& font_face,
                       const int font_point,
                       const wstring& comment_font_face,
                       const int comment_font_point);
  void OnResize(UINT width, UINT height);
  void SetBrushColor(uint32_t color);
  void GetTextSize(const wstring& text,
                   size_t nCount,
                   PtTextFormat& pTextFormat,
                   LPSIZE lpSize);
  void SetFontFallback(PtTextFormat textFormat,
                       const std::vector<std::wstring>& fontVector);
  void ParseFontFace(const std::wstring& fontFaceStr,
                     DWRITE_FONT_WEIGHT& fontWeight,
                     DWRITE_FONT_STYLE& fontStyle,
                     DWRITE_FONT_STRETCH& fontStretch);
  HRESULT GetBmpFromIcon(HICON hIcon, ComPtr<ID2D1Bitmap1>& pBitmap);
  HRESULT GetCachedBmpFromIcon(HICON hIcon, ComPtr<ID2D1Bitmap1>& pBitmap);

  HRESULT CreateRoundedRectanglePath(const RECT& rc,
                                     float radius,
                                     const IsToRoundStruct& roundInfo,
                                     ComPtr<ID2D1PathGeometry>& pPathGeometry);
  HRESULT FillGeometry(const CRect& rect,
                       uint32_t color,
                       uint32_t radius,
                       IsToRoundStruct roundInfo,
                       bool to_blur = false);
  // ---- 3D 光影/立体绘制能力（颜色均为 0xAABBGGRR，与 SetBrushColor 一致）----
  // 0xAABBGGRR -> D2D1_COLOR_F
  static D2D1_COLOR_F ToColorF(uint32_t color);
  // 向白/向黑插值提亮或压暗（只改 RGB，保留原 alpha）
  static uint32_t LightenColor(uint32_t color, float amount);
  static uint32_t DarkenColor(uint32_t color, float amount);
  // 替换 alpha 通道，返回 0xAABBGGRR
  static uint32_t SetColorAlpha(uint32_t color, uint8_t alpha);
  // 竖向线性渐变填充圆角路径：CreateLinearGradientBrush +
  // ID2D1GradientStopCollection（top_color -> bottom_color）
  HRESULT FillRoundedGradient(const CRect& rect,
                              uint32_t top_color,
                              uint32_t bottom_color,
                              float radius,
                              const IsToRoundStruct& roundInfo);
  // 顶部高光条：在圆角路径内叠半透明白色渐变（顶部 -> 中部透明）
  HRESULT DrawTopHighlight(const CRect& rect,
                           float radius,
                           const IsToRoundStruct& roundInfo,
                           float intensity);
  // 底部暗边 + 内描边：半透明深色细线，制造厚度
  HRESULT DrawBottomShadeAndInnerStroke(const CRect& rect,
                                        float radius,
                                        const IsToRoundStruct& roundInfo,
                                        float intensity);
  // 发光描边：neon 用，两次不同宽度/透明度的 DrawGeometry（禁止叠高斯模糊）
  HRESULT DrawGlowBorder(const CRect& rect,
                         uint32_t glow_color,
                         float radius,
                         const IsToRoundStruct& roundInfo,
                         float border);
  HRESULT DrawTextLayout(ComPtr<IDWriteTextLayout> pTextLayout,
                         float x,
                         float y,
                         uint32_t color);

  // ---------------------------------------------------------------------------
  // 2026-11-21（用户要做「发光字/光刻」）：D2D 发光层离屏渲染 + 回拷 CPU。
  // 青简分支的主绘制是 CPU 位图 + UpdateLayeredWindow，dc 恒为 nullptr，
  // 因此这里用一条**不依赖 HWND/swapchain** 的独占 device context（从共享
  // d2Device 创建），把已经画好的候选窗 BGRA 上传成纹理 → GaussianBlur →
  // Map 读回 BGRA。字形直接用画好的位图做辉光源，避免 DWrite/GDI 字体度量
  // 不一致导致辉光与字错位。失败时返回 HRESULT!=S_OK，调用方安全跳过。
  // 2026-11-21 性能优化：辉光在 1/4 降采样的小图上做（像素量 1/16），
  // 输出也是小图（outW×outH），由 BlendGlowBGRA 叠加时放大映射回全尺寸。
  // WARP 软件光栅化下，全尺寸 GaussianBlur + Map 读回要几十 ms，会堵死
  // 宿主 UI 线程导致候选画不出来；小图则只需几 ms。
  HRESULT RenderGlowFromBGRA(const uint8_t* srcBGRA,
                             int w,
                             int h,
                             float blurPx,
                             float intensity,
                             std::vector<uint8_t>& outBGRA,
                             int& outW,
                             int& outH);
  void ReleaseGlowResources();

  // 2026-11-21「按电脑性能自动选绘制精度」：发光层自适应降采样。
  // 曲线：本机强制 WARP 软件光栅化，无法靠 GPU 型号区分机器快慢，故以
  // 「实测单帧发光耗时」为性能信号——快机器升档（kDown 更小=更细腻），
  // 慢机器降档（kDown 更大=更流畅）。只影响辉光精度，不改候选布局/字形，
  // 因此任何档位都不会破坏候选显示。
  // 档位 = 降采样倍率 {1,2,3,4,6,8}；kDown=1 是全尺寸（最细腻，最慢）。
  // 决策用耗时 EMA + 滞回带 + 冷却帧，避免档位来回抖动。
  // 外部可用 WEASEL_GLOW_QUALITY=1/2/3/4/6/8 锁定档位（auto 为默认自适应），
  // WEASEL_GLOW_DBG=1 把每次升降档写 %TEMP%\weasel_glow_diag.log。
  int AdaptGlowDown(double lastMs);            // 依据本帧耗时返回应使用的 kDown
  void ResetGlowAdaptation();                  // 设备重置/资源释放时复位自适应状态

  // 自适应状态（每个 D2D 实例一份，通常是单例 panel）。
  int glowDown = 4;              // 当前降采样倍率
  int glowDownManual = 0;        // 0=自动；>0=锁定的 kDown
  int glowCooldown = 0;          // 升降档后的冷却帧数，抑制抖动
  int glowWarmup = 3;            // 前 N 帧只采样不决策（首帧含纹理创建，耗时虚高）
  double glowEmaMs = 0.0;        // 耗时指数滑动平均
  double glowEmaInit = 0.0;      // EMA 是否已初始化

  // 发光层专用（独占 dc + 可 CPU 读回的 bitmap），跨帧按尺寸缓存复用。
  ComPtr<ID2D1DeviceContext> glowDc;
  ComPtr<ID2D1Bitmap1> glowSource;    // 上传 CPU 候选位图的源纹理
  ComPtr<ID2D1Bitmap1> glowReadback;  // TARGET | CPU_READ 的模糊结果
  ComPtr<ID2D1Effect> glowBlur;
  int glowW = 0;
  int glowH = 0;

  ComPtr<ID3D11Device> direct3dDevice;
  ComPtr<IDXGIDevice> dxgiDevice;
  ComPtr<IDXGIFactory2> dxFactory;
  ComPtr<IDXGISwapChain1> swapChain;
  ComPtr<ID2D1Factory2> d2Factory;
  ComPtr<ID2D1Device1> d2Device;
  ComPtr<ID2D1DeviceContext> dc;
  ComPtr<IDXGISurface2> surface;
  ComPtr<ID2D1Bitmap1> bitmap;
  ComPtr<IDCompositionDevice> dcompDevice;
  ComPtr<IDCompositionTarget> target;
  ComPtr<IDCompositionVisual> visual;
  PtTextFormat pPreeditFormat;
  PtTextFormat pTextFormat;
  PtTextFormat pLabelFormat;
  PtTextFormat pCommentFormat;
  ComPtr<IDWriteFactory2> m_pWriteFactory;
  ComPtr<ID2D1SolidColorBrush> m_pBrush;
  HICON cachedIcon = nullptr;
  ComPtr<ID2D1Bitmap1> cachedIconBitmap;
  struct CachedTextFormat {
    PtTextFormat format;
    uint64_t last_used;
  };

  static constexpr size_t kMaxTextFormatCacheEntries = 32;
  std::map<std::wstring, CachedTextFormat> textFormatCache;
  uint64_t textFormatCacheClock = 0;
  std::mutex cacheMutex;
  // clear caches that depend on device/context
  void ClearDeviceDependentCaches();
  // release per-window resources (swapchain/visual/bitmap/dc) without touching
  // shared devices if keepResourcesOnHide is true, ReleaseWindowResources will
  // be a no-op
  void ReleaseWindowResources();
  UIStyle& m_style;
  HWND m_hWnd;
  float m_dpiX;
  float m_dpiY;
  float m_dpiScaleFontPoint;
  float m_dpiScaleLayout;
};
}  // namespace weasel
#endif
