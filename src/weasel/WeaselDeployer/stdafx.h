// stdafx.h : include file for standard system include files,
// or project specific include files that are used frequently, but
// are changed infrequently
//

#pragma once

#include "targetver.h"

#define WIN32_LEAN_AND_MEAN             // Exclude rarely-used stuff from Windows headers
// Windows Header Files:
#include <windows.h>
#include <ShellAPI.h>

#include <atlbase.h>
#include <atlwin.h>
#include <atlimage.h>

#include <wtl/atlapp.h>
#include <wtl/atlctrls.h>
#include <wtl/atlctrlx.h>
#include <wtl/atlmisc.h>
#include <wtl/atldlgs.h>

// 2026-11-24：本项目没有 glog，LOG/DLOG 宏由 WeaselUtility.h:336 提供
// （`#define LOG(x) DEBUG << #x << ": "`）。上游 stdafx.h 的这行是历史遗留，
// 留着会让 Deployer 因找不到 logging.h 而编不出来。
// #include <logging.h>
#ifdef _UNICODE
#pragma comment(linker,"/manifestdependency:\"type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'\"")
#endif
