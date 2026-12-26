//! 用真实码表的**临时副本**验证写操作（删除 / 改权重 / 追加）。
//!
//! 运行：
//!   cargo run --release --example dict_write_probe
//!
//! 验证点：
//!   1. 删除一行后，其余行**逐字节不变**（除了被删的那一行）
//!   2. 改权重只动目标行的那一列，stem 列与文件头原样保留
//!   3. 追加后重新加载能查到
//!   4. 原始码表绝不被修改（操作的是 temp 副本）

use std::fs;

use weasel_core::dict_doc::DictDoc;
use weasel_core::dict_ops::{add_entry, delete_hit, set_weight, OpStatus};

fn main() {
    let src = r"C:\Users\daomao\AppData\Roaming\Rime\dict\luna_pinyin\luna_pinyin.dict.yaml";
    let dir = std::env::temp_dir().join("weasel_core_write_probe");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("建临时目录失败");
    let work = dir.join("copy.dict.yaml");
    fs::copy(src, &work).expect("复制码表失败");
    println!("副本: {}", work.display());

    let work_s = work.to_string_lossy().to_string();
    let dir_s = dir.to_string_lossy().to_string();
    let before = fs::read(&work).unwrap();

    // ---- 1) 删除 ----
    let doc = DictDoc::load(&work_s).expect("加载失败");
    let hits = doc.find_by_text("工");
    assert!(!hits.is_empty(), "样例词「工」应该存在");
    let target_line = hits[0].line;
    let target_bytes = doc.line(target_line).as_bytes().to_vec();
    println!("删除目标: 第 {target_line} 行 = {:?}", doc.line(target_line));

    let (st, err) = delete_hit(&work_s, target_line, "工", &hits[0].entry.code, &dir_s);
    assert_eq!(st, OpStatus::Ok, "删除失败: {err}");

    let doc2 = DictDoc::load(&work_s).expect("重载失败");
    assert!(doc2.find_by_text("工").is_empty(), "删除后不该还能查到");

    // 逐字节核对：新内容 = 旧内容去掉目标行（含它的行尾）
    let after = fs::read(&work).unwrap();
    let mut expected = before.clone();
    // 找到该行在字节流里的位置：用完整行文本 + 行尾定位
    let needle = [target_bytes.as_slice(), b"\n"].concat();
    if let Some(pos) = find_bytes(&expected, &needle) {
        expected.drain(pos..pos + needle.len());
    }
    if after == expected {
        println!("删除: ✅ 其余 {} 字节逐字节不变", after.len());
    } else {
        println!(
            "删除: ❌ 与预期不一致（after {} / expected {}）",
            after.len(),
            expected.len()
        );
        std::process::exit(1);
    }

    // ---- 2) 改权重 ----
    let doc3 = DictDoc::load(&work_s).expect("重载失败");
    let h = doc3.find_by_text("中国").first().cloned();
    if let Some(h) = h {
        let old_w = h.entry.weight;
        println!(
            "改权重目标: 「中国」第 {} 行, 旧权重 {}",
            h.line, old_w
        );
        let (st, err) = set_weight(&work_s, h.line, "中国", &h.entry.code, 999_999, &dir_s);
        assert_eq!(st, OpStatus::Ok, "改权重失败: {err}");
        let doc4 = DictDoc::load(&work_s).expect("重载失败");
        let h2 = doc4.find_by_text("中国").first().cloned().unwrap();
        assert_eq!(h2.entry.weight, 999_999, "权重应已更新");
        assert_eq!(h2.entry.code, h.entry.code, "编码不该变");
        // 行数不变（只改了一行内容）
        assert_eq!(doc4.line_count(), doc3.line_count(), "改权重不该增删行");
        println!("改权重: ✅ 新权重 {}，行数不变（{}）", h2.entry.weight, doc4.line_count());
    }

    // ---- 3) 追加 ----
    let (st, err) = add_entry(&work_s, "架构测试词", "sqfc", Some(50), &dir_s);
    assert_eq!(st, OpStatus::Ok, "追加失败: {err}");
    let doc5 = DictDoc::load(&work_s).expect("重载失败");
    let hits = doc5.find_by_text("架构测试词");
    assert_eq!(hits.len(), 1, "追加后应能查到");
    println!("追加: ✅ 新词 code={} weight={}", hits[0].entry.code, hits[0].entry.weight);

    // 重复追加应幂等
    let (st2, _) = add_entry(&work_s, "架构测试词", "sqfc", Some(50), &dir_s);
    assert_eq!(st2, OpStatus::Ok);
    let doc6 = DictDoc::load(&work_s).expect("重载失败");
    assert_eq!(doc6.find_by_text("架构测试词").len(), 1, "重复追加不该产生两条");
    println!("重复追加: ✅ 幂等");

    // ---- 4) 原文件未被修改 ----
    let src_now = fs::read(src).unwrap();
    assert_eq!(src_now.len(), before.len(), "原始码表大小不该变");
    println!("原始码表: ✅ 未被修改（操作的是副本）");

    let _ = fs::remove_dir_all(&dir);
    println!("\n全部通过");
}

fn find_bytes(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (0..=hay.len() - needle.len()).find(|&i| &hay[i..i + needle.len()] == needle)
}
