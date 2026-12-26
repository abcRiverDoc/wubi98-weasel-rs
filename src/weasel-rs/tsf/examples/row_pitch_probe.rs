//! 离线验证球形候选「上下行空隙」修复（2026-12-06）。
//! 不改运行中的输入法：直接用布局纯函数算多行球的 y 坐标，对比新旧行推进。

use weasel_tsf_rs::sphere::{row_pitch_of, SPHERE_GAP, SPHERE_COMMENT_H};

fn main() {
    // 用户截图场景：2 字候选、两行、每行 3 个、无注释。
    // font=56pt → line_h≈2.4*56+gap≈154；球径公式 base=lh*0.92、scale(2字)=0.79。
    let lh = 154.0f32;
    let font_px = 56.0f32;
    let base = (lh * 0.92).clamp((lh * 0.78).max(font_px * 1.25), lh * 2.6);
    let ball_d = base * 0.79f32; // 2 字球径
    let old_pitch = lh;
    let new_pitch = row_pitch_of(&[ball_d], SPHERE_GAP);

    println!("场景：2字候选两行，line_h={lh:.1} 球径={ball_d:.1}");
    println!("旧行推进={old_pitch:.1} → 行间空隙={:.1}px", old_pitch - ball_d);
    println!("新行推进={new_pitch:.1} → 行间空隙={:.1}px", new_pitch - ball_d);
    println!("左右球间距={SPHERE_GAP:.1}px（目标：上下空隙与左右同级）");

    // 两行球的 y 起点（球顶），验证第二行不会被推那么远。
    let pad_y = 5.0 + 44.0 + 7.0; // PAD_Y + HUD_H + GLOW_PAD
    let old_row1_top = pad_y + old_pitch;
    let new_row1_top = pad_y + new_pitch;
    println!("第二行球顶 y：旧={old_row1_top:.1} 新={new_row1_top:.1}（上移 {:.1}px）",
             old_row1_top - new_row1_top);

    // 有注释时（z 反查）行高含 20px 注释带，行距仍按球径收紧。
    let lh_cm = lh + SPHERE_COMMENT_H;
    let base_cm = (lh_cm * 0.92).clamp((lh_cm * 0.78).max(font_px * 1.25), lh_cm * 2.6);
    let ball_cm = base_cm * 0.79;
    let new_pitch_cm = row_pitch_of(&[ball_cm], SPHERE_GAP);
    println!("带注释场景：球径={ball_cm:.1} 新行距={new_pitch_cm:.1} 空隙={:.1}px",
             new_pitch_cm - ball_cm);

    let ok = (new_pitch - ball_d) <= 12.0 && (old_pitch - ball_d) > 30.0;
    println!("RESULT: {}", if ok { "PASS" } else { "FAIL" });
    if !ok {
        std::process::exit(1);
    }
}
