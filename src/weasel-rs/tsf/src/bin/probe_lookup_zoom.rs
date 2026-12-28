//! 运行时探针：打印查询场景（z 反查 / 以形查音）球与字的放大实测值。
//! 用法：cargo run --release --target x86_64-pc-windows-msvc --bin probe_lookup_zoom
//! 只读：不连管道、不改配置、不发按键。对照 WEASEL_LOOKUP_ZOOM=0 可关放大。
use weasel_tsf_rs::candidate_window as cw;

fn main() {
    // candidate_window 的计算函数多为私有，这里只暴露的 lookup_zoom 可外部调用；
    // 字号/行高由单测 query_scene_scales_font_and_line_height_together 覆盖。
    cw::set_lookup_active(false);
    let normal = cw::lookup_zoom();
    cw::set_lookup_active(true);
    let lookup = cw::lookup_zoom();
    cw::set_lookup_active(false);
    let ab_off = std::env::var("WEASEL_LOOKUP_ZOOM").ok().as_deref() == Some("0");
    println!("normal_zoom={normal}  lookup_zoom={lookup}  ab_off={ab_off}");
    assert_eq!(normal, 1.0, "普通输入不得放大");
    if ab_off {
        assert_eq!(lookup, 1.0, "A/B 关闭时查询也不放大");
    } else {
        assert_eq!(lookup, 1.7, "查询场景须 ×1.7");
    }
}
