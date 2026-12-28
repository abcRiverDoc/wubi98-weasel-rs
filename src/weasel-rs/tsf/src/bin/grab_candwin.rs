//! 抓取屏幕区域存 BMP，用于目视检查候选窗边框。
//!
//! ```text
//! grab_candwin.exe [x y w h out.bmp]
//! ```
//! 不带参数默认抓 (600,900) 起 800x400。

#![allow(non_snake_case)]

fn main() {
    unsafe {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Gdi::{
            BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
            GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
            DIB_RGB_COLORS, SRCCOPY,
        };

        let a: Vec<String> = std::env::args().collect();
        let (x, y, w, h, out) = if a.len() >= 6 {
            (
                a[1].parse::<i32>().unwrap_or(600),
                a[2].parse::<i32>().unwrap_or(900),
                a[3].parse::<i32>().unwrap_or(800),
                a[4].parse::<i32>().unwrap_or(400),
                a[5].clone(),
            )
        } else {
            (600, 900, 800, 400, "grab.bmp".to_string())
        };

        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp.into());

        if BitBlt(mem, 0, 0, w, h, Some(screen), x, y, SRCCOPY).is_err() {
            println!("BitBlt 失败");
            return;
        }

        let mut bi = BITMAPINFO::default();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w;
        bi.bmiHeader.biHeight = -h; // 自上而下
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = BI_RGB.0;

        let mut px = vec![0u8; (w * h * 4) as usize];
        let n = GetDIBits(
            mem,
            bmp,
            0,
            h as u32,
            Some(px.as_mut_ptr() as *mut core::ffi::c_void),
            &mut bi,
            DIB_RGB_COLORS,
        );
        println!("GetDIBits 行数: {n}");

        // ---- 写 BMP（BITMAPFILEHEADER 14 + BITMAPINFOHEADER 40 + 像素）----
        let px_size = (w * h * 4) as u32;
        let mut f: Vec<u8> = Vec::with_capacity(54 + px_size as usize);
        f.extend_from_slice(b"BM");
        f.extend_from_slice(&(54 + px_size).to_le_bytes());
        f.extend_from_slice(&0u16.to_le_bytes());
        f.extend_from_slice(&0u16.to_le_bytes());
        f.extend_from_slice(&54u32.to_le_bytes()); // 像素偏移
        // BITMAPINFOHEADER
        f.extend_from_slice(&40u32.to_le_bytes());
        f.extend_from_slice(&(w as i32).to_le_bytes());
        f.extend_from_slice(&(-h).to_le_bytes());
        f.extend_from_slice(&1u16.to_le_bytes());
        f.extend_from_slice(&32u16.to_le_bytes());
        f.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
        f.extend_from_slice(&px_size.to_le_bytes());
        f.extend_from_slice(&2835i32.to_le_bytes());
        f.extend_from_slice(&2835i32.to_le_bytes());
        f.extend_from_slice(&0u32.to_le_bytes());
        f.extend_from_slice(&0u32.to_le_bytes());
        f.extend_from_slice(&px);

        std::fs::write(&out, &f).ok();
        println!("已保存 {out}  ({w}x{h} @ 屏幕 {x},{y})");

        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
}
