//! 离线渲染诊断：不看屏幕，直接算 `render_panel` 出来的像素。
//!
//! 用途：用户报「候选全白」时，区分是**球底色算错了**还是**根本没画上去**。
//! 跑法：`cargo run --release --example dump_px`

fn main() {
    let st = weasel_tsf_rs::style::Style::default();
    let (w, h) = (765, 203);
    let cv = weasel_tsf_rs::sphere::render_panel(
        w, h, 3, 0,
        135.0,      // line_h
        135.0,      // row_pitch：普通档传 line_h 即等价旧行为（sphere.rs 签名新增）
        10.0,       // pad_x
        54.0,       // pad_y = PAD_Y + HUD_H
        3,          // cols
        &st, 0.0, 0.0,
        412.0,      // pad_right = GLOW_PAD*2 + HUD_W
    );
    let bgra = cv.to_bgra();
    let px = |x: i32, y: i32| {
        let o = ((y * w + x) as usize) * 4;
        (bgra[o], bgra[o + 1], bgra[o + 2], bgra[o + 3])
    };
    // 第 1 颗球中心 / 球外空白 / 第 3 颗球中心
    println!("球1中心 (97,120) BGRA={:?}", px(97, 120));
    println!("球2中心 (222,120) BGRA={:?}", px(222, 120));
    println!("球3中心 (347,120) BGRA={:?}", px(347, 120));
    println!("球外空白 (600,60) BGRA={:?}", px(600, 60));
    let opaque = bgra.chunks(4).filter(|c| c[3] > 0).count();
    println!("非透明像素 {opaque} / {}", w * h);
}
