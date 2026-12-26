# weasel_core.h —— 五笔98 Rust 核心的 C 接口
#
# 这是**手写**头文件（不用 cbindgen），因为本机 Rust host 是
# x86_64-pc-windows-gnu、C++ 用 MSVC，走的是 cdylib + LoadLibrary 路线，
# 没有编译期的头文件生成环节。函数原型必须与 src/lib.rs 一一对应，
# 改任何一边都要同步改这里，并递增 ABI_VERSION。
#
# 约定：
#   * 入参字符串一律 UTF-8、NUL 结尾。
#   * 返回值字符串由本 DLL 分配，调用方用完必须调用 weasel_core_string_free()。
#     绝不能用 C++ 侧的 free()/delete 释放 —— 两边 CRT 堆不同，会崩。

#ifndef WEASEL_CORE_H_
#define WEASEL_CORE_H_

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* ABI 版本；与 DLL 内 ABI_VERSION 不一致说明新旧混用，应拒绝调用。 */
uint32_t weasel_core_abi_version(void);

/* 释放本库返回的字符串。传 NULL 安全。 */
void weasel_core_string_free(char* p);

/* 加载字根表（98单字.txt，UTF-16LE）。返回条目数，0 表示失败。 */
uint32_t weasel_wubi_load_table(const char* path_utf8);

/* 当前已加载条目数。 */
uint32_t weasel_wubi_table_size(void);

/* 按五笔规则生成编码；返回需释放的字符串，失败返回 NULL。 */
char* weasel_wubi_make_code(const char* word_utf8);

#ifdef __cplusplus
}
#endif

#endif  /* WEASEL_CORE_H_ */
