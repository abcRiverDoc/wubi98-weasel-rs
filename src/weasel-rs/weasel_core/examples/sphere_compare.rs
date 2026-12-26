//! 球状候选「旧算法 vs 真法线」并排对比图（给实机验收用）。
//!
//! 运行：cargo run --release --example sphere_compare
//! 输出：%TEMP%\weasel_sphere_compare.bmp
//!
//! 逐行复刻 BitmapRenderer::FillRoundedLighting 的 sphere 分支
//! （src/weasel/WeaselUI/BitmapRenderer.cpp:234-455），配色用
//! WeaselPanelQingjian.cpp:1555-1564 的 graphite 球参数。左 = 旧 lam=1-d2，
//! 右 = WEASEL_SPHERE_TRUENORMAL 真法线。这样不用装包即可判断视觉差异。

use std::io::Write;

fn clamp255(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

struct Img {
    w: usize,
    h: usize,
    px: Vec<u8>, // RGB8
}
impl Img {
    fn new(w: usize, h: usize, bg: [u8; 3]) -> Self {
        let mut px = Vec::with_capacity(w * h * 3);
        for _ in 0..w * h {
            px.extend_from_slice(&bg);
        }
        Self { w, h, px }
    }
    fn set(&mut self, x: usize, y: usize, r: u8, g: u8, b: u8) {
        let i = (y * self.w + x) * 3;
        // BMP 像素是 BGR
        self.px[i] = b;
        self.px[i + 1] = g;
        self.px[i + 2] = r;
    }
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

/// 在 img 的 (ox,oy) 处画一个 wxh 的球，truenormal 选择新旧算法。
fn draw_sphere(img: &mut Img, ox: usize, oy: usize, w: usize, h: usize, truenormal: bool) {
    // 候选窗底色（graphite 深色方案，不透明球）
    let back: [u8; 3] = [0x2B, 0x2E, 0x3A];
    // lighten(back, 0.30) / darken(back, 0.16)
    let lighten = |c: u8, k: f32| -> i32 { (c as f32 + (255.0 - c as f32) * k).round() as i32 };
    let darken = |c: u8, k: f32| -> i32 { (c as f32 * (1.0 - k)).round() as i32 };
    let tR = lighten(back[0], 0.30);
    let tG = lighten(back[1], 0.30);
    let tB = lighten(back[2], 0.30);
    let bR = darken(back[0], 0.16);
    let bG = darken(back[1], 0.16);
    let bB = darken(back[2], 0.16);
    let hl = 0.18f32;
    let sh = 0.26f32;

    let radius = (h as f32 * 0.42) as i32;
    let x0 = ox as i32;
    let y0 = oy as i32;
    let x1 = x0 + w as i32;
    let y1 = y0 + h as i32;
    let wf = (x1 - x0) as f32;
    let hf = (y1 - y0) as f32;
    let halfW = wf * 0.5;
    let halfH = hf * 0.5;
    let r = (radius as f32).min(halfW).min(halfH);
    let cx = x0 as f32 + halfW;
    let cy = y0 as f32 + halfH;
    let bx = halfW - r;
    let by = halfH - r;
    let span = (y1 - y0 - 1).max(1) as f32;

    for y in y0..y1 {
        let py = y as f32 + 0.5;
        let dy = (py - cy).abs() - by;
        let my = dy.max(0.0);
        let t = (y - y0) as f32 / span;
        let hltop = if t < 0.5 { hl * (1.0 - t * 2.0) } else { 0.0 };
        let shbot = if t > 0.62 { sh * (t - 0.62) / 0.38 } else { 0.0 };
        for x in x0..x1 {
            let px = x as f32 + 0.5;
            let dx = (px - cx).abs() - bx;
            let mx = dx.max(0.0);
            let outside = (mx * mx + my * my).sqrt();
            let inside = dx.max(dy).min(0.0);
            let dist = outside + inside - r;
            let mut cov = 0.5 - dist;
            if cov <= 0.0 {
                continue;
            }
            if cov > 1.0 {
                cov = 1.0;
            }

            let mut cr = tR + ((bR - tR) as f32 * t) as i32;
            let mut cg = tG + ((bG - tG) as f32 * t) as i32;
            let mut cb = tB + ((bB - tB) as f32 * t) as i32;

            let sx = (px - (x0 as f32 + wf * 0.36)) / (wf * 0.62);
            let sy = (py - (y0 as f32 + hf * 0.30)) / (hf * 0.72);
            let d2 = sx * sx + sy * sy;

            if !truenormal {
                let mut lam = (1.0 - d2).max(0.0).powf(1.15);
                let gain = 0.52 + lam * 0.55;
                cr = (cr as f32 * gain) as i32;
                cg = (cg as f32 * gain) as i32;
                cb = (cb as f32 * gain) as i32;
                let th = 1.0 - t * 3.2;
                if th > 0.0 {
                    let k = th * 0.34;
                    cr += ((255 - cr) as f32 * k) as i32;
                    cg += ((255 - cg) as f32 * k) as i32;
                    cb += ((255 - cb) as f32 * k) as i32;
                }
                let mut spec0 = (1.0 - d2.sqrt() * 2.1).max(0.0);
                spec0 = spec0 * spec0 * spec0 * 0.20;
                cr += ((255 - cr) as f32 * spec0) as i32;
                cg += ((255 - cg) as f32 * spec0) as i32;
                cb += ((255 - cb) as f32 * spec0) as i32;
                if dist > -1.6 && dist <= 0.0 {
                    let k = (1.0 + dist / 1.6) * 0.30;
                    cr += ((255 - cr) as f32 * k) as i32;
                    cg += ((255 - cg) as f32 * k) as i32;
                    cb += ((255 - cb) as f32 * k) as i32;
                }
                lam = 0.0;
                let _ = lam;
            } else {
                let mut nz = (1.0 - d2).max(0.0).sqrt();
                let mut nx = sx;
                let mut ny = sy;
                let len = (nx * nx + ny * ny + nz * nz).sqrt();
                if len > 1e-6 {
                    nx /= len;
                    ny /= len;
                    nz /= len;
                }
                let (lx, ly, lz) = (-0.45f32, -0.55f32, 0.70f32);
                let ndl = (nx * lx + ny * ly + nz * lz).max(0.0);
                let hx = lx;
                let hy = ly;
                let hz = lz + 1.0;
                let hlen = (hx * hx + hy * hy + hz * hz).sqrt();
                let ndh = ((nx * hx + ny * hy + nz * hz) / hlen).max(0.0);
                let spec = ndh.powf(48.0);
                let rim = (1.0 - nz).powf(3.0);
                let ao = 0.55 + 0.45 * nz;
                let gain = (0.30 + 0.72 * ndl) * ao;
                cr = (cr as f32 * gain) as i32;
                cg = (cg as f32 * gain) as i32;
                cb = (cb as f32 * gain) as i32;
                let ks = spec * 0.62;
                cr += ((255 - cr) as f32 * ks) as i32;
                cg += ((255 - cg) as f32 * ks) as i32;
                cb += ((255 - cb) as f32 * ks) as i32;
                let kr = rim * 0.24;
                cr += ((200 - cr) as f32 * kr * 0.6) as i32;
                cg += ((225 - cg) as f32 * kr * 0.8) as i32;
                cb += ((255 - cb) as f32 * kr) as i32;
                if dist > -1.6 && dist <= 0.0 {
                    let k = (1.0 + dist / 1.6) * 0.26;
                    cr += ((255 - cr) as f32 * k) as i32;
                    cg += ((255 - cg) as f32 * k) as i32;
                    cb += ((255 - cb) as f32 * k) as i32;
                }
            }

            // 深空雕球·金属浮雕弧
            let arc_d = (t - 0.27) / 0.10;
            let arc = (-arc_d * arc_d * 2.6f32).exp() * 0.32;
            if arc > 0.002 {
                cr += ((235 - cr) as f32 * 0.18 * arc) as i32;
                cg += ((245 - cg) as f32 * 0.20 * arc) as i32;
                cb += ((255 - cb) as f32 * 0.24 * arc) as i32;
            }

            if hltop > 0.0 {
                cr += ((255 - cr) as f32 * hltop) as i32;
                cg += ((255 - cg) as f32 * hltop) as i32;
                cb += ((255 - cb) as f32 * hltop) as i32;
            }
            let mut dark = shbot;
            if dark > 0.0 {
                let k = 1.0 - dark.min(1.0);
                cr = (cr as f32 * k) as i32;
                cg = (cg as f32 * k) as i32;
                cb = (cb as f32 * k) as i32;
            }
            // alpha 混合到候选窗底色
            let a = a0_mul_cov(cov);
            let rr = (back[0] as f32 + (cr as f32 - back[0] as f32) * a) as u8;
            let gg = (back[1] as f32 + (cg as f32 - back[1] as f32) * a) as u8;
            let bb = (back[2] as f32 + (cb as f32 - back[2] as f32) * a) as u8;
            img.set(x as usize, y as usize, rr, gg, bb);
        }
    }
}

fn a0_mul_cov(cov: f32) -> f32 {
    // 不透明球 a0=255
    cov
}

fn main() {
    let bw = 200usize; // 单球宽
    let bh = 120usize; // 单球高（候选条比例）
    let gap = 40usize;
    let pad = 30usize;
    let w = pad * 2 + bw * 2 + gap;
    let h = bh + pad * 2;

    // 桌面灰蓝背景，模拟候选窗浮在编辑器上
    let mut img = Img::new(w, h, [0xE8, 0xEA, 0xEE]);

    // 候选窗底（深色 graphite）作为球所在的条
    let bar_top = pad;
    let bar_h = bh;
    for y in bar_top..bar_top + bar_h {
        for x in pad..w - pad {
            img.set(x, y, 0x2B, 0x2E, 0x3A);
        }
    }

    let t0 = std::time::Instant::now();
    draw_sphere(&mut img, pad, pad, bw, bh, false); // 左：旧
    draw_sphere(&mut img, pad + bw + gap, pad, bw, bh, true); // 右：真法线
    let dt = t0.elapsed();

    let path = std::env::temp_dir().join("weasel_sphere_compare.bmp");
    match img.save_bmp(&path.to_string_lossy()) {
        Ok(()) => {
            println!("已输出: {}", path.display());
            println!("左=旧算法(lam=1-d2)  右=真法线  尺寸 {w}x{h}  耗时 {:.2} ms", dt.as_secs_f64() * 1000.0);
        }
        Err(e) => {
            eprintln!("写入失败: {e}");
            std::process::exit(1);
        }
    }
}
