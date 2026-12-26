//! 球状候选的 Rust 渲染实验：**真法线 + 兰伯特/布林-冯光照 + 边缘光**。
//!
//! 运行：
//!   cargo run --release --example sphere_probe
//!
//! 输出：`%TEMP%\weasel_sphere_rust.bmp`（24 位 BMP，无依赖、可直接看）+ 控制台耗时。
//!
//! # 为什么要做这个实验
//!
//! 现有青简球状效果走 `BitmapRenderer`（C++ CPU 逐像素），光照是近似做法：
//! 中心到边缘的径向渐变 + 一个高光点。看起来像球，但缺乏"光源方向感"。
//!
//! 这里换成**真几何法线**：球面上每点的法线 `n = (x/r, y/r, z/r)`，
//! 其中 `z = sqrt(1 - x² - y²)`。有了法线就能做：
//!
//! * **兰伯特漫反射**：`max(0, n·l)` —— 明暗随光源方向连续变化
//! * **布林-冯高光**：`max(0, n·h)^shininess`（h = 半程向量）—— 高光位置物理正确
//! * **边缘光**：`(1 - n·v)^p` —— 球体轮廓有轻微透光感，更像实体
//! * **环境光遮蔽（近似）**：越靠球心越亮，模拟互相反射
//!
//! 抗锯齿用 4×4 超采样（每个像素采 16 次），这也是 Rust 能扛住的——
//! 逐像素 16 次开方在 C++ 里会很喘，Rust 优化后足够快。

use std::io::Write;

#[derive(Clone, Copy)]
struct Vec3 {
    x: f32,
    y: f32,
    z: f32,
}

impl Vec3 {
    fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }
    fn dot(self, o: Vec3) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }
    fn add(self, o: Vec3) -> Vec3 {
        Vec3::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
    fn mul(self, s: f32) -> Vec3 {
        Vec3::new(self.x * s, self.y * s, self.z * s)
    }
    fn normalize(self) -> Vec3 {
        let len = (self.dot(self)).sqrt().max(1e-6);
        self.mul(1.0 / len)
    }
}

struct Image {
    w: usize,
    h: usize,
    /// RGB8
    px: Vec<u8>,
}

impl Image {
    fn new(w: usize, h: usize, bg: [u8; 3]) -> Self {
        let mut px = Vec::with_capacity(w * h * 3);
        for _ in 0..w * h {
            px.extend_from_slice(&bg);
        }
        Self { w, h, px }
    }
    fn set(&mut self, x: usize, y: usize, c: [f32; 3]) {
        // BMP 的像素字节序是 **BGR**，不是 RGB —— 第一版按 RGB 写导致
        // 蓝球渲染成了棕褐色（R/B 互换）。
        let i = (y * self.w + x) * 3;
        self.px[i] = (c[2].clamp(0.0, 1.0) * 255.0).round() as u8;
        self.px[i + 1] = (c[1].clamp(0.0, 1.0) * 255.0).round() as u8;
        self.px[i + 2] = (c[0].clamp(0.0, 1.0) * 255.0).round() as u8;
    }
    /// 24 位 BMP（自下而上，行按 4 字节对齐）。
    fn save_bmp(&self, path: &str) -> std::io::Result<()> {
        let row_raw = self.w * 3;
        let pad = (4 - row_raw % 4) % 4;
        let row = row_raw + pad;
        let data_size = row * self.h;
        let file_size = 54 + data_size;

        let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
        f.write_all(b"BM")?;
        f.write_all(&(file_size as u32).to_le_bytes())?;
        f.write_all(&0u16.to_le_bytes())?;
        f.write_all(&0u16.to_le_bytes())?;
        f.write_all(&54u32.to_le_bytes())?;
        f.write_all(&40u32.to_le_bytes())?;
        f.write_all(&(self.w as i32).to_le_bytes())?;
        f.write_all(&(self.h as i32).to_le_bytes())?;
        f.write_all(&1u16.to_le_bytes())?;
        f.write_all(&24u16.to_le_bytes())?;
        f.write_all(&0u32.to_le_bytes())?;
        f.write_all(&(data_size as u32).to_le_bytes())?;
        f.write_all(&2835i32.to_le_bytes())?;
        f.write_all(&2835i32.to_le_bytes())?;
        f.write_all(&0u32.to_le_bytes())?;
        f.write_all(&0u32.to_le_bytes())?;
        for y in (0..self.h).rev() {
            let start = y * self.w * 3;
            f.write_all(&self.px[start..start + row_raw])?;
            for _ in 0..pad {
                f.write_all(&[0u8])?;
            }
        }
        Ok(())
    }
}

/// 单个球体：真法线光照，4×4 超采样。
fn render_sphere(w: usize, h: usize) -> Image {
    let mut img = Image::new(w, h, [245, 245, 247]); // 近白背景，模拟候选窗底色
    let cx = w as f32 / 2.0;
    let cy = h as f32 / 2.0;
    let r = (w.min(h) as f32) / 2.0 * 0.92;

    // 光源：左上前方 —— 让球体有明确的方向感
    let light = Vec3::new(-0.45, -0.65, 0.62).normalize();
    let view = Vec3::new(0.0, 0.0, 1.0);
    let half = light.add(view).normalize();

    // 球体本色（青简偏冷的浅蓝灰）
    let base = Vec3::new(0.42, 0.58, 0.86);
    let spec_color = Vec3::new(1.0, 1.0, 1.0);
    let rim_color = Vec3::new(0.70, 0.86, 1.0);

    const SS: usize = 4; // 超采样倍数（4×4 = 16 次/像素）

    for y in 0..h {
        for x in 0..w {
            let mut acc = [0f32; 3];
            let mut covered = 0;

            for sy in 0..SS {
                for sx in 0..SS {
                    let px = x as f32 + (sx as f32 + 0.5) / SS as f32;
                    let py = y as f32 + (sy as f32 + 0.5) / SS as f32;
                    let dx = (px - cx) / r;
                    let dy = (py - cy) / r;
                    let d2 = dx * dx + dy * dy;
                    if d2 > 1.0 {
                        continue;
                    }
                    covered += 1;

                    // 真几何法线：z = sqrt(1 - x² - y²)
                    let dz = (1.0 - d2).max(0.0).sqrt();
                    let n = Vec3::new(dx, dy, dz);

                    let ndl = n.dot(light).max(0.0);
                    let ndh = n.dot(half).max(0.0);
                    let ndv = n.dot(view).max(0.0);

                    // 布林-冯高光：指数越大高光越集中
                    let spec = ndh.powf(48.0);
                    // 边缘光：轮廓处微微发亮，像有透光
                    let rim = (1.0 - ndv).powf(3.0);
                    // 环境光遮蔽近似：越靠球心越亮（模拟内部互反射）
                    let ao = 0.55 + 0.45 * ndv;

                    let ambient = 0.28;
                    let diffuse = 0.78 * ndl;
                    let mut c = [
                        base.x * (ambient + diffuse) * ao,
                        base.y * (ambient + diffuse) * ao,
                        base.z * (ambient + diffuse) * ao,
                    ];
                    // 高光（能量守恒式叠加，避免过曝死白）
                    for k in 0..3 {
                        c[k] += spec_color.x * spec * 0.9 * (1.0 - c[k]);
                        c[k] += rim_color.x * rim * 0.35 * (1.0 - c[k]);
                    }
                    for k in 0..3 {
                        acc[k] += c[k];
                    }
                }
            }

            if covered > 0 {
                let inv = 1.0 / (SS * SS) as f32;
                // 未覆盖的采样点按背景计，天然得到边缘抗锯齿
                let bg = [0.96f32, 0.96, 0.97];
                let mut c = [0f32; 3];
                for k in 0..3 {
                    c[k] = acc[k] * inv + bg[k] * (1.0 - covered as f32 * inv);
                }
                img.set(x, y, c);
            }
        }
    }
    img
}

fn main() {
    let w = 200;
    let h = 200;
    let t0 = std::time::Instant::now();
    let img = render_sphere(w, h);
    let dt = t0.elapsed();

    let path = std::env::temp_dir().join("weasel_sphere_rust.bmp");
    match img.save_bmp(&path.to_string_lossy()) {
        Ok(()) => {
            println!("已输出: {}", path.display());
            println!("尺寸 {w}x{h}，4x4 超采样，耗时 {:.2} ms", dt.as_secs_f64() * 1000.0);
            println!("（单帧预算参考：60fps 每帧 16.7ms，30fps 33ms）");
        }
        Err(e) => {
            eprintln!("写入失败: {e}");
            std::process::exit(1);
        }
    }
}
