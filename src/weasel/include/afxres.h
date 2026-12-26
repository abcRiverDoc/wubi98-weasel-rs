// ---------------------------------------------------------------------------
// afxres.h 兼容头（补丁自带，非上游文件）
//
// weasel 的 WeaselTSF.rc / WeaselServer.rc 会 #include "afxres.h"，
// 这个头文件来自 MFC 组件（VS 安装器里是可选勾选项）。
// 若没装 MFC，rc.exe 会报：
//     fatal error RC1015: cannot open include file 'afxres.h'
//
// 好消息是：weasel 的 C++ 代码**完全不链接 MFC 库**，
// .rc 引用它只是为了 winres.h 里的资源常量和 IDC_STATIC。
// 因此这里给出等价的最小实现即可，无需装几百 MB 的 MFC。
//
// 仅在系统里找不到真正的 MFC 时才会安装本文件（见 apply_patch）。
// ---------------------------------------------------------------------------
#pragma once

#include <winres.h>

#ifndef IDC_STATIC
#define IDC_STATIC (-1)
#endif
