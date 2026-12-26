//! 只读文件映射（Windows `CreateFileMapping` / `MapViewOfFile`）。
//!
//! # 为什么要这一层
//!
//! C++ librime 用 `mmap` 把 `.table.bin` 映进地址空间：多个组件读同一份文件时，
//! 操作系统只保留**一份**页缓存，进程的 private commit 几乎不增长，加载耗时也只
//! 是建映射（微秒级）。
//!
//! 本仓库原先为了"零依赖"用 `fs::read` 整份读成 `Vec<u8>`，于是 98 五笔方案的
//! `pinyin_simp.table.bin`（约 152 MB）被主 translator、`rvlk1`、`rvlk2` 各读一遍，
//! 打字后工作集 420 MB、选方案 207 ms —— 与 C++ 的 15 MB / 9.8 ms 差了一个量级。
//!
//! 这里直接调 kernel32，不引第三方 crate：
//!
//! ```text
//! CreateFileW(GENERIC_READ)
//!   → CreateFileMappingW(PAGE_READONLY)
//!   → MapViewOfFile(FILE_MAP_READ)
//! ```
//!
//! 三者用 `Drop` 逆序释放。映射出来的内存是**只读、文件后备**的：进程被换页时
//! 直接丢弃，不需要回写，也不会污染 pagefile。
//!
//! # 安全边界
//!
//! [`MmapRegion`] 持有一个指向映射区的裸指针。只要对象活着，指针就有效；
//! 映射是只读的，且不随文件后续修改而移动（同一 inode 的原地改写会影响可见内容，
//! 这一点与 `mmap` 语义一致，也正因如此上层按 `(长度, mtime)` 做缓存键）。
//! `Send`/`Sync` 手工实现：只读字节切片本身没有内部可变性。

use std::ffi::c_void;
use std::io;
use std::path::Path;

type Handle = *mut c_void;

const GENERIC_READ: u32 = 0x8000_0000;
const FILE_SHARE_READ: u32 = 0x0000_0001;
const FILE_SHARE_WRITE: u32 = 0x0000_0002;
const FILE_SHARE_DELETE: u32 = 0x0000_0004;
const OPEN_EXISTING: u32 = 3;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
const PAGE_READONLY: u32 = 0x02;
const FILE_MAP_READ: u32 = 0x0004;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileW(
        lp_file_name: *const u16,
        dw_desired_access: u32,
        dw_share_mode: u32,
        lp_security_attributes: *mut c_void,
        dw_creation_disposition: u32,
        dw_flags_and_attributes: u32,
        h_template_file: Handle,
    ) -> Handle;
    fn CreateFileMappingW(
        h_file: Handle,
        lp_file_mapping_attributes: *mut c_void,
        fl_protect: u32,
        dw_maximum_size_high: u32,
        dw_maximum_size_low: u32,
        lp_name: *const u16,
    ) -> Handle;
    fn MapViewOfFile(
        h_file_mapping_object: Handle,
        dw_desired_access: u32,
        dw_file_offset_high: u32,
        dw_file_offset_low: u32,
        dw_number_of_bytes_to_map: usize,
    ) -> *mut c_void;
    fn UnmapViewOfFile(lp_base_address: *const c_void) -> i32;
    fn CloseHandle(h_object: Handle) -> i32;
}

fn invalid_handle() -> Handle {
    -1isize as Handle
}

/// 一块只读的文件映射。
pub struct MmapRegion {
    base: *const u8,
    len: usize,
    mapping: Handle,
    file: Handle,
}

// 只读映射区没有内部可变性，跨线程共享是安全的。
unsafe impl Send for MmapRegion {}
unsafe impl Sync for MmapRegion {}

impl MmapRegion {
    /// 映射整个文件。空文件返回长度为 0 的区域（`CreateFileMapping` 对 0 长度会失败，
    /// 所以这里直接构造一个空切片，不建映射）。
    pub fn open(path: &Path) -> io::Result<Self> {
        use std::os::windows::ffi::OsStrExt; // 提供 encode_wide

        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        wide.push(0);

        // SAFETY: 传入的路径是 NUL 结尾的合法 UTF-16；其余参数都是只读常量。
        let file = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if file == invalid_handle() {
            return Err(io::Error::last_os_error());
        }

        let len = match std::fs::metadata(path) {
            Ok(m) => m.len() as usize,
            Err(e) => {
                // SAFETY: file 是刚拿到的有效句柄。
                unsafe { CloseHandle(file) };
                return Err(e);
            }
        };
        if len == 0 {
            // SAFETY: 同上。
            unsafe { CloseHandle(file) };
            return Ok(Self {
                base: std::ptr::NonNull::<u8>::dangling().as_ptr(),
                len: 0,
                mapping: std::ptr::null_mut(),
                file: std::ptr::null_mut(),
            });
        }

        // SAFETY: file 有效；不指定名字 → 私有映射；大小 0/0 = 取文件实际大小。
        let mapping = unsafe {
            CreateFileMappingW(
                file,
                std::ptr::null_mut(),
                PAGE_READONLY,
                0,
                0,
                std::ptr::null(),
            )
        };
        if mapping.is_null() {
            let err = io::Error::last_os_error();
            // SAFETY: file 有效。
            unsafe { CloseHandle(file) };
            return Err(err);
        }

        // SAFETY: mapping 有效，从偏移 0 映射 len 字节。
        let base = unsafe {
            MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, len)
        } as *const u8;
        if base.is_null() {
            let err = io::Error::last_os_error();
            // SAFETY: 两个句柄都有效。
            unsafe {
                CloseHandle(mapping);
                CloseHandle(file);
            }
            return Err(err);
        }

        Ok(Self {
            base,
            len,
            mapping,
            file,
        })
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        if self.len == 0 {
            return &[];
        }
        // SAFETY: base 在 Drop 之前一直有效，长度为 len，只读。
        unsafe { std::slice::from_raw_parts(self.base, self.len) }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }
}

impl Drop for MmapRegion {
    fn drop(&mut self) {
        // SAFETY: 句柄只在构造成功后写入，且只在这里释放一次。
        unsafe {
            if !self.base.is_null() && self.len > 0 {
                UnmapViewOfFile(self.base as *const c_void);
            }
            if !self.mapping.is_null() {
                CloseHandle(self.mapping);
            }
            if !self.file.is_null() {
                CloseHandle(self.file);
            }
        }
    }
}

/// 当前进程的私有提交字节数（`GetProcessMemoryInfo`）。
///
/// 用于装配期逐组件打印内存增量：定位「哪个组件吃了多少」比总量更有用。
pub fn private_bytes() -> Option<usize> {
    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn K32GetProcessMemoryInfo(
            process: Handle,
            counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
        fn GetCurrentProcess() -> Handle;
    }
    let mut c = ProcessMemoryCounters {
        cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
        ..Default::default()
    };
    // SAFETY: 结构体大小按 Windows 定义填好 cb；句柄是伪句柄，不需要释放。
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    (ok != 0).then_some(c.private_usage)
}
