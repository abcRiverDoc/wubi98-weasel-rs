; weasel installation script
!include FileFunc.nsh
!include LogicLib.nsh
!include MUI2.nsh
!include x64.nsh
!include winVer.nsh
!include WinMessages.nsh
!include "StrFunc.nsh"
${Using:StrFunc} StrRep
; 第143次：更新式安装需要四元组版本比较（借鉴外部输入法 setup.nsi 的机制，
; 只学机制不抄代码）。WordFunc 的 ${VersionCompare} 返回 0=相等 / 1=前者新 / 2=后者新。
!include "WordFunc.nsh"

Unicode true

;--------------------------------
; General

; 版本号随版本管理更新（2026-11-30 用户定案：不再固定 1.0.0）
!ifndef WEASEL_VERSION
!define WEASEL_VERSION 888
!endif

!ifndef WEASEL_BUILD
!define WEASEL_BUILD 1
!endif

!define WEASEL_ROOT $INSTDIR\weasel-${WEASEL_VERSION}
!define REG_UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Weasel"

; The name of the installer
Name "五笔98 · 安装/更新 ${WEASEL_VERSION}.${WEASEL_BUILD}"

; The file to write
; 2026-11-16：输出改到工程根的 out\，stage\ 里保持"只有待打包素材"。
; 原先 OutFile 就在 stage\ 内，上一版 58MB 的成品混在素材里，
; 既容易看错版本，也让 makensis 的工作目录显得脏。
; 2026-12-19 用户定案：同步生成两个安装包 —— 含 AI 版（默认）与不含 AI 版。
; 含 AI 版带 5.7GB 模型，超过 Windows exe 4GiB 硬上限，走 NSISBI stub（exe + setup1.bin）；
; 不含 AI 版（/DNO_AI）约 70MB，单 exe 即可（aio 默认）。
; 模型未更新（默认）：AI 版只含运行时不含 GGUF，沿用已安装模型；模型更新用 /DBUNDLE_MODEL。
; 2026-12-20 用户定案：模型没更新时安装包不再包含 GGUF 模型（沿用已安装模型），
; 只有模型更新时才用 makensis /DBUNDLE_MODEL 把新模型打进包（stub 双文件）。
!ifdef NO_AI
OutFile "..\out\wubi98-weasel-noai.exe"
!else
  !ifdef BUNDLE_MODEL
OutFile "..\out\wubi98-weasel-fresh.exe"
OutFileMode stub
  !else
OutFile "..\out\wubi98-weasel-ai.exe"
  !endif
!endif

VIProductVersion "1.0.0.0"
VIAddVersionKey /LANG=2052 "ProductName" "五笔98"
VIAddVersionKey /LANG=2052 "Comments" "Powered by RIME | 中州韻輸入法引擎"
VIAddVersionKey /LANG=2052 "CompanyName" "式恕堂"
VIAddVersionKey /LANG=2052 "LegalCopyright" "Copyleft RIME Developers"
VIAddVersionKey /LANG=2052 "FileDescription" "五笔98输入法"
VIAddVersionKey /LANG=2052 "FileVersion" "${WEASEL_VERSION}.${WEASEL_BUILD}.0.0"

!define MUI_ICON data\icons\wubi.ico
SetCompressor /SOLID lzma


; Request application privileges for Windows Vista
RequestExecutionLevel admin

;--------------------------------
; 四文件硬替换（2026-11-17 用户定案：WeaselServer.exe / weaselx64.dll /
; weasel.dll / rime.dll 四文件必须完全一致，任何一个没换掉 = 功能静默故障）。
; 旧逻辑 Rename + File /nonfatal 在文件被占用时**静默跳过**：装完看似成功、
; 实际旧件仍在跑（实锤：装完重启后 weaselx64.dll 仍是旧版）。
; 2026-11-17 二次修订：第一版「替换失败就 Abort」过于激进 —— 实测 weasel.dll
; 无人占用、只是刚写完 .new 时被杀软/文件系统短暂持有，一个文件就把整个安装
; 中断了。现改为**绝不中断安装**，逐级降级：
;   1) 写 <name>.new（绝不与占用冲突）
;   2) MoveFileEx(REPLACE_EXISTING) 立即替换，失败重试 3 次（每次间隔 300ms）
;   3) 仍失败 → MoveFileEx(REPLACE_EXISTING|DELAY_UNTIL_REBOOT) 登记重启替换
;   4) 连登记都失败 → 保留 .new，交给重启后的 RunOnce（replace_core.bat）补完
; 三种降级都算「已安排替换」，只记 pending 数并提示重启，绝不 Abort。
Var /GLOBAL PendingReboot
Var /GLOBAL RunOnceNeeded
; 第143次：更新式安装标志与已装版本四元组（由 install_stamp.txt 的 version= 行读出）
Var /GLOBAL UpdateMode
Var /GLOBAL InstalledVersion
Var /GLOBAL VersionRelation

; 2026-12-07：WER「程序错误」模态框会在 nsExec::ExecToLog 同步等待时卡死安装。
; 必须在 .onInit 最开始就静默——旧版 WeaselSetup.exe /u 正是在 .onInit 里被调用的，
; 放在主 Section 里太晚（1.0.0 的弹窗就是这个时序问题）。
!macro SuppressWerUi
  ReadRegDWORD $2 HKCU "Software\Microsoft\Windows\Windows Error Reporting" "DontShowUI"
  WriteRegDWORD HKCU "Software\Microsoft\Windows\Windows Error Reporting" "DontShowUI" 1
!macroend
!macro RestoreWerUi
  ${If} $2 == ""
    DeleteRegValue HKCU "Software\Microsoft\Windows\Windows Error Reporting" "DontShowUI"
  ${Else}
    WriteRegDWORD HKCU "Software\Microsoft\Windows\Windows Error Reporting" "DontShowUI" $3
  ${EndIf}
!macroend

!macro HardReplace NAME
  File "/oname=${NAME}.new" "${NAME}"
  ; 2026-11-23：原来这里无条件 `Sleep 150`，5 个文件固定等 750ms。
  ; 那个等待的理由是「刚写完的 .new 可能被文件系统/安全软件短暂持有」，
  ; 只有**替换失败**时才成立。现在改成首次直接试、仅重试时等，
  ; 无人占用的情况下省掉全部固定等待，被占用时的总重试预算不变。
  StrCpy $R9 0
  ${Do}
    ${If} $R9 > 0
      Sleep 150
    ${EndIf}
    System::Call 'kernel32::MoveFileExW(w "$INSTDIR\${NAME}.new", w "$INSTDIR\${NAME}", i 1) i .r0'
    ${If} $R0 == 1
      DetailPrint "${NAME}: 已替换为新版"
      ${ExitDo}
    ${EndIf}
    IntOp $R9 $R9 + 1
    ${If} $R9 >= 3
      ${ExitDo}
    ${EndIf}
    Sleep 300
  ${Loop}
  ${If} $R0 <> 1
    ; 第 3 步：登记重启替换
    System::Call 'kernel32::MoveFileExW(w "$INSTDIR\${NAME}.new", w "$INSTDIR\${NAME}", i 5) i .r0'
    ${If} $R0 == 1
      IntOp $PendingReboot $PendingReboot + 1
      DetailPrint "${NAME}: 正被占用，已登记重启时替换"
    ${Else}
      ; 第 4 步：保留 .new，重启后由 RunOnce 补完（绝不 Abort）
      IntOp $PendingReboot $PendingReboot + 1
      StrCpy $RunOnceNeeded 1
      DetailPrint "${NAME}: 立即与登记均失败，已交给重启后自动补完"
    ${EndIf}
  ${EndIf}
!macroend

;--------------------------------
; 版本管理借鉴 §5.4（2026-11-28）：精确结束「本安装」的服务端进程。
; 原实现直接 `taskkill /F /IM WeaselServer.exe` 按映像名杀——本产品单版本时安全，
; 但若将来与其它 Weasel 版本/独立托盘程序共存，会误杀别人的进程。
; 改进：先对本安装目录下那一个 WeaselServer.exe 发 `/quit`（优雅、只作用于自身），
; 再保留按映像名的兜底（单版本场景仍需它确保旧进程真退出）。
; 注：Windows 的 taskkill /FI 不支持 PATH 过滤，wmic 已在新系统弃用，
; 故「先精确 /quit + 后兜底」是当前最稳的最小改动。
; 2026-12-06 修复安装卡死：必须用 Exec（异步）而不是 ExecWait。
; 旧 Rust 服务端（1.0.0/89）不认 /quit，会当成普通启动进入影子管道并常驻；
; ExecWait 会永远等它退出 → 安装程序卡死、桌面留下影子黑窗。
; 现在 /quit 只发关闭命令且立即返回，后面按名 taskkill 负责兜底。
!macro KillOwnServer
  ${If} ${FileExists} "$INSTDIR\WeaselServer.exe"
    Exec '"$INSTDIR\WeaselServer.exe" /quit'
  ${EndIf}
  ; 2026-12-03：渲染进程 candhost64.exe 常驻且持有 TSF DLL 的映射，
  ; 不先停它，HardReplace 换 weaselx64_rs.dll 必然失败 → 新电脑装完跑旧热键。
  nsExec::Exec 'taskkill /F /IM candhost64.exe'
  nsExec::Exec 'taskkill /F /IM candhost32.exe'
  ; 2026-12-24 fix33: MSAA caret helper is on-demand and exits after 2s idle;
  ; kill it anyway so HardReplace can rename weasel-carethelp.exe without a reboot.
  nsExec::Exec 'taskkill /F /IM weasel-carethelp.exe'
  nsExec::Exec 'taskkill /F /IM WeaselServer.exe'
  ; 宿主进程（WPS/浏览器/记事本）以 in-process COM 方式加载 TSF DLL，
  ; 逐个 kill 宿主代价太大且会丢用户文档 —— 不动它们，改由 .new 自检 +
  ; RunOnce 补完兜底（见下方 8 文件清单）。
!macroend

;--------------------------------

; Pages

!insertmacro MUI_PAGE_LICENSE "LICENSE.txt"
; 更新式安装沿用已装目录，不再让用户选（对应外部输入法 bUpdate 跳过组件页/目录页的机制）
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipPageInUpdate
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_UNPAGE_FINISH

;--------------------------------

; Languages

!insertmacro MUI_LANGUAGE "TradChinese"
LangString DISPLAYNAME ${LANG_TRADCHINESE} "五筆98輸入法"
LangString LNKFORMANUAL ${LANG_TRADCHINESE} "【小狼毫】說明書"
LangString LNKFORSETTING ${LANG_TRADCHINESE} "【小狼毫】輸入法設定"
LangString LNKFORDICT ${LANG_TRADCHINESE} "【小狼毫】用戶詞典管理"
LangString LNKFORSYNC ${LANG_TRADCHINESE} "【小狼毫】用戶資料同步"
LangString LNKFORDEPLOY ${LANG_TRADCHINESE} "【小狼毫】重新部署"
LangString LNKFORSERVER ${LANG_TRADCHINESE} "五筆98算法服務"
LangString LNKFORUSERFOLDER ${LANG_TRADCHINESE} "【小狼毫】用戶文件夾"
LangString LNKFORAPPFOLDER ${LANG_TRADCHINESE} "【小狼毫】程序文件夾"
LangString LNKFORUPDATER ${LANG_TRADCHINESE} "【小狼毫】檢查新版本"
LangString LNKFORSETUP ${LANG_TRADCHINESE} "【小狼毫】安裝選項"
LangString LNKFORUNINSTALL ${LANG_TRADCHINESE} "卸載小狼毫"
LangString CONFIRMATION ${LANG_TRADCHINESE} "安裝前，請先卸載舊版本的小狼毫。$\n$\n按下「確定」移除舊版本，按下「取消」放棄本次安裝。"
LangString SYSTEMVERSIONNOTOK ${LANG_TRADCHINESE} "您的系统不被支持，最低系統要求:Windows 8.1!"
LangString AUTOCHKUPDATE ${LANG_TRADCHINESE} "自動檢查版本更新？"

!insertmacro MUI_LANGUAGE "SimpChinese"
LangString DISPLAYNAME ${LANG_SIMPCHINESE} "五笔98输入法"
LangString LNKFORMANUAL ${LANG_SIMPCHINESE} "【小狼毫】说明书"
LangString LNKFORSETTING ${LANG_SIMPCHINESE} "【小狼毫】输入法设定"
LangString LNKFORDICT ${LANG_SIMPCHINESE} "【小狼毫】用户词典管理"
LangString LNKFORSYNC ${LANG_SIMPCHINESE} "【小狼毫】用户资料同步"
LangString LNKFORDEPLOY ${LANG_SIMPCHINESE} "【小狼毫】重新部署"
LangString LNKFORSERVER ${LANG_SIMPCHINESE} "五笔98算法服务"
LangString LNKFORUSERFOLDER ${LANG_SIMPCHINESE} "【小狼毫】用户文件夹"
LangString LNKFORAPPFOLDER ${LANG_SIMPCHINESE} "【小狼毫】程序文件夹"
LangString LNKFORUPDATER ${LANG_SIMPCHINESE} "【小狼毫】检查新版本"
LangString LNKFORSETUP ${LANG_SIMPCHINESE} "【小狼毫】安装选项"
LangString LNKFORUNINSTALL ${LANG_SIMPCHINESE} "卸载小狼毫"
LangString CONFIRMATION ${LANG_SIMPCHINESE} '安装前，请先卸载旧版本的小狼毫。$\n$\n点击 "确定" 移除旧版本，或点击 "取消" 放弃本次安装。'
LangString SYSTEMVERSIONNOTOK ${LANG_SIMPCHINESE} "您的系統不被支持，最低系统要求:Windows 8.1!"
LangString AUTOCHKUPDATE ${LANG_SIMPCHINESE} "自动检查版本更新？"

!insertmacro MUI_LANGUAGE "English"
LangString DISPLAYNAME ${LANG_ENGLISH} "Wubi Damao"
LangString LNKFORMANUAL ${LANG_ENGLISH} "Weasel Manual"
LangString LNKFORSETTING ${LANG_ENGLISH} "Weasel Settings"
LangString LNKFORDICT ${LANG_ENGLISH} "Weasel Dictionary Manager"
LangString LNKFORSYNC ${LANG_ENGLISH} "Weasel Sync User Profile"
LangString LNKFORDEPLOY ${LANG_ENGLISH} "Weasel Deploy"
LangString LNKFORSERVER ${LANG_ENGLISH} "Weasel Server"
LangString LNKFORUSERFOLDER ${LANG_ENGLISH} "Weasel User Folder"
LangString LNKFORAPPFOLDER ${LANG_ENGLISH} "Weasel App Folder"
LangString LNKFORUPDATER ${LANG_ENGLISH} "Weasel Check for Updates"
LangString LNKFORSETUP ${LANG_ENGLISH} "Weasel Installation Preference"
LangString LNKFORUNINSTALL ${LANG_ENGLISH} "Uninstall Weasel"
LangString CONFIRMATION ${LANG_ENGLISH} "Before installation, please uninstall the old version of Weasel.$\n$\nPress 'OK' to remove the old version, or 'Cancel' to abort installation."
LangString SYSTEMVERSIONNOTOK ${LANG_ENGLISH} "Your system not supported, minimium system required: Windows 8.1!"
LangString AUTOCHKUPDATE ${LANG_ENGLISH} "Automatically check for updates?"
LangString LNKFORDICTMGR ${LANG_TRADCHINESE} "【小狼毫】詞庫管理"
LangString LNKFORDICTMGR ${LANG_SIMPCHINESE} "【小狼毫】词库管理"
LangString LNKFORDICTMGR ${LANG_ENGLISH} "Weasel Dictionary Manager"
LangString LNKFORQUERY ${LANG_TRADCHINESE} "【小狼毫】詞典格式轉換"
LangString LNKFORQUERY ${LANG_SIMPCHINESE} "【小狼毫】词典格式转换"
LangString LNKFORQUERY ${LANG_ENGLISH} "Weasel Dictionary Converter"
LangString LNKFORMAKEDICT ${LANG_TRADCHINESE} "【小狼毫】碼表處理"
LangString LNKFORMAKEDICT ${LANG_SIMPCHINESE} "【小狼毫】码表处理"
LangString LNKFORMAKEDICT ${LANG_ENGLISH} "Weasel Make Dict"
LangString LNKFOREXPORT ${LANG_TRADCHINESE} "【小狼毫】詞典導出"
LangString LNKFOREXPORT ${LANG_SIMPCHINESE} "【小狼毫】词典导出"
LangString LNKFOREXPORT ${LANG_ENGLISH} "Weasel Dictionary Export"
; 2026-11-16：四个旧工具合并为一个纯 Rust 程序，开始菜单只留一个入口。
LangString LNKFORDAMAO ${LANG_TRADCHINESE} "五筆98 · 詞典工具"
LangString LNKFORDAMAO ${LANG_SIMPCHINESE} "五笔98 · 词典工具"
LangString LNKFORDAMAO ${LANG_ENGLISH} "Damao Dictionary Tools"
LangString LNKFORSRCUPD ${LANG_TRADCHINESE} "【小狼毫】源碼更新"
LangString LNKFORSRCUPD ${LANG_SIMPCHINESE} "【小狼毫】源码更新"
LangString LNKFORSRCUPD ${LANG_ENGLISH} "Weasel Source Update"

;--------------------------------

; 更新式安装：沿用已装目录，跳过 MUI 目录页（外部输入法 bUpdate 机制的同职责实现）
Function SkipPageInUpdate
  ${If} $UpdateMode == 1
    Abort
  ${EndIf}
FunctionEnd

Function .onInit
  ; 2026-12-07：先静默 WER，再调用旧版卸载/任何子进程。
  !insertmacro SuppressWerUi
  ; if not version >= 8.1, quit and MessageBox(if not silent)
  ${IfNot} ${AtLeastWin8.1}
    IfSilent toquit
    MessageBox MB_OK '$(SYSTEMVERSIONNOTOK)'
toquit:
    !insertmacro RestoreWerUi
    Quit
  ${EndIf}

  ReadRegStr $R0 HKLM "Software\Rime\Weasel" "InstallDir"
  StrCmp $R0 "" 0 skip
  ; The default installation directory
  ; install x64 build for NativeARM64_WINDOWS11 and NativeAMD64_WINDOWS11
  ${If} ${AtLeastWin11} ; Windows 11 and above
    ${If} ${IsNativeARM64}
      StrCpy $INSTDIR "$PROGRAMFILES64\Rime"
    ${ElseIf} ${IsNativeAMD64}
      StrCpy $INSTDIR "$PROGRAMFILES64\Rime"
    ${Else}
      StrCpy $INSTDIR "$PROGRAMFILES\Rime"
    ${Endif}
  ; install x64 build for NativeAMD64_BELLOW_WINDOWS11
  ${Else} ; Windows 10 or bellow
    ${If} ${IsNativeAMD64}
      StrCpy $INSTDIR "$PROGRAMFILES64\Rime"
    ${Else}
      StrCpy $INSTDIR "$PROGRAMFILES\Rime"
    ${Endif}
  ${Endif}
skip:
  ; ---- 2026-11-08: uninstall the previous build FIRST, then install ----
  ; Requirement: a fresh install on another PC must not inherit a stale
  ; rime.dll / build/weasel.yaml / TSF registration from the old version.
  ; SAFETY: the uninstaller removes ONLY $INSTDIR (Program Files), HKLM
  ; registry keys and Start-Menu shortcuts. It never references the user
  ; directory, so user dictionaries / custom phrases / user.yaml survive.
  ; prepack_check.sh b5b asserts this on the Uninstall section.
  ReadRegStr $R1 HKLM "Software\Rime\Weasel" "WeaselRoot"
  StrCmp $R1 "" done
  IfFileExists "$R1\WeaselServer.exe" 0 done
  Exec '"$R1\WeaselServer.exe" /quit'
  nsExec::Exec 'taskkill /F /IM WeaselServer.exe'
  ; ---- 第143次：更新式安装判定（借鉴外部输入法 setup.nsi 的四元组版本比较 + bUpdate）----
  ; 已装实例存在时设 UpdateMode=1：跳过目录页、不做整目录 RMDir /r（避免卸载/重建
  ; 中间态与 _?= 异步删文件竞态，历史两次实测故障）、只更新程序文件，用户数据全保留。
  ; 版本写在 install_stamp.txt 的 version= 行，由本脚本末尾写入；旧包无此行则按
  ; 0.0.0.0 处理（仍走更新式，属保守选择）。
  StrCpy $UpdateMode 0
  StrCpy $InstalledVersion "0.0.0.0"
  IfFileExists "$R1\install_stamp.txt" 0 have_ver
    FileOpen $R2 "$R1\install_stamp.txt" r
  ver_loop:
    FileRead $R2 $R3
    IfErrors ver_done
    StrCpy $R4 $R3 8
    StrCmp $R4 "version=" 0 ver_loop
    StrCpy $InstalledVersion $R3 12 8
    ${StrRep} $R4 "$InstalledVersion" "$\r" ""
    ${StrRep} $InstalledVersion "$R4" "$\n" ""
    Goto ver_done
  ver_done:
    FileClose $R2
  have_ver:
  ; VersionRelation: 0=同版本 / 1=本包更新 / 2=已装版本更新（不做降级清理）
  ${VersionCompare} "${WEASEL_VERSION}.${WEASEL_BUILD}.0.0" "$InstalledVersion" $VersionRelation
  StrCpy $UpdateMode 1
  ; DeployGuard (2026-11-11): NEVER force-kill WeaselDeployer.exe.
  ; Killing a deployer mid-flight skips EndMaintenance() and leaves the
  ; still-running server with m_disabled=true (every keystroke dropped) ->
  ; the classic "installed on a new PC but cannot type" failure.
  ; The server above is stopped first, so a stale deployer has no live
  ; server left to disable; the new DeployGuard RAII guard recovers on its
  ; own (ReleaseMutex -> CloseHandle -> EndMaintenance) on every exit path.
  ; b9al asserts this line never comes back.
  ; Run the PREVIOUS uninstaller silently, in place. `_?=` stops NSIS from
  ; copying itself into $TEMP and from self-deleting; the new installer will
  ; overwrite that stale uninstall.exe with WriteUninstaller below.
  ; /S keeps the chain non-interactive. The old uninstaller calls
  ; WeaselSetup.exe /u to unregister TSF; the install section re-registers
  ; it with WeaselSetup.exe /i (or /s when silent). Reboot is already flagged.
  ; 2026-11-12 定案：**不再调用旧版卸载器**。
  ; 原因：`_?=` 模式下它是异步删文件的，ExecWait 返回后还在删，
  ; 会把新装好的文件连同目录一起删掉（实测两次：装完只剩 uninstall.exe / 目录直接消失）。
  ; 改为自己做等价清理：注销 TSF -> 杀进程 -> 删目录 -> 清注册表项。
  IfFileExists "$R1\WeaselSetup.exe" 0 skip_unreg_old
  nsExec::ExecToLog '"$R1\WeaselSetup.exe" /u'
  Pop $0
skip_unreg_old:
  nsExec::Exec 'taskkill /F /IM WeaselServer.exe'
  ; 第143次（A 路线正式落地，不留保底分支）：安装只有一条路径 —— 更新式安装。
  ; TSF 已注销、进程已杀，程序文件由 Section 覆盖（核心四件走 HardReplace），
  ; 用户词典 / 自定义配置 / ai 模型目录 / 注册表安装路径全部保留。
  ; 旧的「先 RMDir /r 再全新安装」及其判定异常兜底分支已整段删除：
  ; 它正是卸载/重建中间态与 _?= 异步删文件竞态（历史两次实测故障）的来源。
done:
FunctionEnd

; Registry key to check for directory (so if you install again, it will
; overwrite the old one automatically)
InstallDirRegKey HKLM "Software\Rime\Weasel" "InstallDir"

; The stuff to install
Section "Weasel"

  SectionIn RO

  ; 2026-12-07：WER 静默已在 .onInit 最开始完成——旧版 WeaselSetup.exe /u
  ; 在 .onInit 里就会被调用，这里再写一次已经太晚。恢复统一放到回调里。

  ; Write the new installation path into the registry
  ; redirect on 64 bit system
  ; HKLM SOFTWARE\WOW6432Node\Rime\Weasel "InstallDir" "$INSTDIR"
  ; InstallDir 保持"安装根"（$PROGRAMFILES\Rime），MUI 目录页靠它记忆路径；
  ; WeaselRoot 指向真正装文件的版本目录。
  ; 后者原先**根本没写** —— 而 WeaselTSF/LanguageBar.cpp 的 _GetRootDir()
  ; 读的就是它，拿不到就定位不了程序目录，语言栏图标/托盘菜单全失效。
  ; 2026-12-01：显式 64 位视图 —— 之前 SetRegView 状态残留把 WeaselRoot
  ; 写进 WOW6432Node，64 位视图（语言栏/应用和功能读它）仍是旧版本路径。
  SetRegView 64
  WriteRegStr HKLM SOFTWARE\Rime\Weasel "InstallDir" "$INSTDIR"
  WriteRegStr HKLM SOFTWARE\Rime\Weasel "WeaselRoot" "${WEASEL_ROOT}"

  ; Reset INSTDIR for the new version
  StrCpy $INSTDIR "${WEASEL_ROOT}"

  IfFileExists "$INSTDIR\WeaselServer.exe" 0 +2
  Exec '"$INSTDIR\WeaselServer.exe" /quit'

  ; 2026-11-12 新机"装完打不了字"的根治（对象机实测结论）：
  ; 文件哈希一致也照样不出词 —— 卡在"会话 deferred + 语法模型没加载"的僵尸态。
  ; 病因是部署/修复后 WeaselServer 没有干净重启，新 TSF 对着旧进程说话。
  ; 所以：部署前杀掉并**等它真退出**，部署后再杀一次，最后只起一个干净的。
  ; 2026-11-28：改走 KillOwnServer（先对本安装 /quit 精确退出，再按名兜底）。
  !insertmacro KillOwnServer
  Sleep 2500

  ; 把旧件清干净再铺新件。
  ; (1) 自动更新器：删掉可执行与自启项，杜绝它把我们的二进制换回旧版。
  nsExec::Exec 'taskkill /F /IM WeaselUpdate.exe'
  nsExec::Exec 'taskkill /F /IM WeaselUpdate-Cpp.exe'
  nsExec::Exec 'taskkill /F /IM WeaselUpdate-Rust.exe'
  ; 11-11 留下的手工作中间件，若不删会被误认为"当前服务端"（诊断时踩过）
  Delete "$INSTDIR\WeaselServer-Qingjian.exe"
  Delete "$INSTDIR\WeaselUpdate.exe"
  Delete "$INSTDIR\WeaselUpdate-Cpp.exe"
  Delete "$INSTDIR\WeaselUpdate-Rust.exe"
  Delete "$INSTDIR\WeaselSourceUpdate.ps1"
  DeleteRegValue HKCU "Software\Rime\Weasel\Updates" "CheckForUpdates"
  ; fix89（2026-12-28）：旧 C++ 词库/部署程序已全部由 Rust 版替代，但旧安装会残留它们
  ; （用户「程序文件夹里好几个原来的程序无法运行」即这些旧 exe + 指向它们的旧快捷方式）。
  ; 一并删掉，避免安装后仍留着旧 C++ 二进制。
  Delete "$INSTDIR\WeaselDeployer.exe"
  Delete "$INSTDIR\WeaselDictQuery.exe"
  Delete "$INSTDIR\WeaselDictManager.exe"
  Delete "$INSTDIR\WeaselMakeDict.exe"
  Delete "$INSTDIR\WeaselDictExport.exe"
  Delete "$INSTDIR\WeaselDictCli.exe"
  Delete "$INSTDIR\WeaselSetup.exe"

  ; (2) 旧编译缓存：build/ 根目录的**扁平** .schema.yaml 会被当成方案源/陈旧产物，
  ;     新旧引擎对不上时首会话装配失败（表现为会话一直 deferred、server 内存起不来）。
  ;     只删编译产物，不动用户的 *.custom.yaml 与词库源。
  Delete "$APPDATA\Rime\build\*.schema.yaml"
  ; (3) 旧 Lua 脚本：运行时已整体移除，留着只会让方案引用到不存在的 filter。
  RMDir /r "$APPDATA\Rime\lua"
  RMDir /r "$INSTDIR\data\lua"

  SetOverwrite on ; never silently skip a locked rime.dll/weaselx64.dll
  ; Set output path to the installation directory.
  SetOutPath $INSTDIR

  ; QingjianNoUserConfigReset (2026-11-10): the old /RESET renamed the
  ; user weasel.custom.yaml / build/weasel.yaml aside. That silently removed
  ; the sphere/graphite guard and let an inherited glass custom win again.
  ; The switch is intentionally GONE: installation NEVER touches
  ; %APPDATA%\Rime. The clean factory custom is shipped by File /r below.

  IfFileExists $TEMP\weasel-backup\*.* 0 program_files
  CreateDirectory $INSTDIR\data
  CopyFiles $TEMP\weasel-backup\*.* $INSTDIR\data
  RMDir /r $TEMP\weasel-backup
  ; QingjianNoInheritedCustom: an old uninstaller may have
  ; backed up a glass/android weasel.custom.yaml. Remove the
  ; restored copy BEFORE File /r installs the clean factory
  ; template, so sphere/graphite can never be overridden.
  Delete "$INSTDIR\data\weasel.custom.yaml"

program_files:
  File "LICENSE.txt"
  File "README.txt"
  File "7-zip-license.txt"
  File "7z.dll"
  ; 2026-11-28：一键诊断与修复脚本（借鉴 OpenIme 的 repair_ime.bat）
  ; 2026-11-28：候选窗独立渲染进程（WEASEL_CAND_HOST=1 时启用）
  ; 只装 64 位渲染进程（2026-11-28 08:44 用户定案：32 位宿主走进程内渲染）
  ; 2026-11-28 22:02 装机实测修复：candhost64.exe 是**常驻进程**，打字时正被占用，
  ; 原来用普通 File 直接覆盖会弹「无法打开要写入的文件」并中断安装（用户截图实测）。
  ; 改走 HardReplace：写 .new + 重启改名，占用时登记重启替换，绝不中断安装。
  ; candhost64 按需拉起、非开机自启，重启时不会被占用，改名必然成功。
  !insertmacro HardReplace "candhost64.exe"
  File "7z.exe"
  File "rime-install.bat"
  File "rime-install-config.bat"
  File "start_service.bat"
  File "stop_service.bat"
  ; 2026-12-28 fix77：C++ 回退脚本已删除（用户定案「直接全部切换为 Rust，不再保留 C 兜底」）。
  ; 纯 Rust TSF 注册器替代 WeaselSetup.exe，不再需要任何 C++ 注册载体。
  !insertmacro HardReplace "register_rust_tsf.exe"
  ; 2026-11-24：Rust 版 TSF（阶段 A：注册 + 激活 + 按键转发 + 上屏）。
  ; **独立文件名，不替换现有 weaselx64.dll** —— 靠注册表 InprocServer32 指向切换。
  ;
  ; **必须用 HardReplace，不能用普通 File**：这个 DLL 一旦注册过，
  ; 就会被系统加载进每个接受输入的宿主进程（记事本、浏览器…），
  ; 文件被锁，普通 File 直接报「无法打开要写入的文件」并中断安装
  ; （2026-11-24 实测，旧版就是在这里卡住的）。
  ; HardReplace 会走 .new + MoveFileEx，占用时登记重启替换，绝不中断。
  ; 2026-11-17：四文件统一走 HardReplace（写 .new + MoveFileEx 原子替换，
  ; 被占用时登记重启替换，绝不静默跳过）。旧的 Rename+.old+/nonfatal 逻辑
  ; 在 DLL 被占用时什么都不换、连重启都救不回来，是「装完没效果」的根因。
  ; !insertmacro HardReplace "weasel.dll"   ; 同上：32 位 C++ 前端不再随包安装
  ; 2026-11-26：32 位也切 Rust（用户要求「32 位也换了」）。
  ; 独立文件名，不覆盖 C++ 的 weasel.dll，靠 32 位视图的 InprocServer32 切换。
  !insertmacro HardReplace "weasel_rs32.dll"
  ; **32 位 Rust TSF**（2026-11-24 用户要求「32 位也用 Rust」）。
  ; 用独立文件名 `weasel_rs32.dll`，不替换 C++ 的 `weasel.dll` ——
  ; 与 64 位的做法一致：靠注册表 `InprocServer32` 指向切换，原件保留可秒回退。
  ${If} ${RunningX64}
    ; **2026-11-27 14:20：C++ 前端不再随包安装**（用户定案「全流程 Rust」）。
    ; 64 位与 32 位前端都只有 Rust 一份，版本错位问题从根上消失。
    ; 应急回退件放在 `02-免重装部署\cpp-fallback.zip`，需要时解压 + 改注册表。
    ; !insertmacro HardReplace "weaselx64.dll"
    ; **2026-11-27 18:25 回退**：版本化文件名（`weaselx64_rs_<tag>.dll`）已撤销。
    ; 原因：注册表在安装器里有多处写入点，改成带标记的名字后有一处漏改，
    ; 导致注册表指向不存在的文件，输入法整体失效。稳定优先，回到固定文件名。
    ; 升级仍需重启宿主进程（HardReplace 在占用时登记重启替换）。
    ; **2026-12-28 fix77：C++ 注册载体一并移除**（用户定案「直接全部切换为 Rust，
    ; 不再保留 C 兜底」）。注册改由纯 Rust `register_rust_tsf.exe` 完成，
    ; 不再向 System32 复制 C++ DLL，也不再调用 regsvr32 注册 C++ 前端。
    !insertmacro HardReplace "weaselx64_rs.dll"
    ; GPU 渲染器仍走 HardReplace：它由前端在运行时按固定名加载，
    ; 版本化没有意义（后端换名字反而要改代码）。被占用时登记重启替换即可。
    !insertmacro HardReplace "weasel_gpu.dll"
    ; 64 位宿主需要 64 位渲染器（32 位加载会 0x800700C1）
    !insertmacro HardReplace "weasel_gpu64.dll"
  ${EndIf}
  ; fix77：ARM 系 C++ 转发 DLL 也不再随包（纯 Rust 前端）。
  ; 主动清理历史残留的 C++ 前端件（安装目录 + System32）。
  Delete "$INSTDIR\weaselx64.dll"
  Delete "$INSTDIR\weasel.dll"
  Delete "$INSTDIR\weaselx64.dll.new"
  Delete "$INSTDIR\weasel.dll.new"
  Delete "$INSTDIR\revert_to_cpp.bat"
  Delete "$SYSDIR\weaselx64.dll"
  Delete "$SYSDIR\weasel.dll"
  Delete "$SYSDIR\weasel.ime"
  ; 64-bit binaries only (this build ships x64; target is Windows 8.1+ x64)
  ; 2026-11-26：独立加词器（A 方案）—— 自带解码、摘除系统输入法，
  ; 解决"加词窗打不出中文"（本机只有一个输入法，让位后没人接手）。
  File "addword_gui.exe"
  ; 2026-12-24 fix33: MSAA caret helper (on-demand, exits when idle).
  !insertmacro HardReplace "weasel-carethelp.exe"
  ; 2026-12-28 fix86：纯 Rust 部署器（/install /deploy /sync + 设置/词典管理 GUI，全面替代 C++ WeaselDeployer.exe）。
  File "weasel_deploy.exe"
  ; 2026-11-12: 青简渲染已编进主工程（WEASEL_BITMAP_BACKEND + WeaselPanelQingjian），
  ; 不再用旧的 WeaselServer-Qingjian.exe 中间件（它是 11-11 的手工件，会造成五件套混批）。
  !insertmacro HardReplace "WeaselServer.exe"
  ; 888-fix3: Ferrite(MIT) YAML 编辑器最小集成，命令直通车 dcge 用。
  ; 2026-12-22 修复「dcge 双击无法运行」：Ferrite 便携模式检测 exe 旁 portable\ 后
  ; 要写 config.json.tmp / session.lock；Program Files 只读 → os error 5 闪退。
  ; 借鉴官方 MSI 模式：配置放 %APPDATA%\ferrite\（可写），exe 旁不再留 portable\。
  ; 覆盖写优化配置：这是输入法专用编辑器，必须保证 Raw/SimHei/关换行/关 pipeline 生效。
  ; 用户若改过偏好，下次升级会恢复本项目的推荐配置（可接受，避免定位失准）。
  File "dcge.exe"
  RMDir /r "$INSTDIR\portable"
  CreateDirectory "$APPDATA\ferrite"
  SetOutPath "$APPDATA\ferrite"
  SetOverwrite on
  SetOutPath $INSTDIR
  ; 2026-11-16（回退）：恢复四个独立 GUI 程序。
  ; 四合一 CLI 版功能覆盖不足，且右键菜单全部指向同一个 exe，用户明确要求还原。
  ; fix81：Rust 版词库管理（替代 orig\WeaselDictManager.exe）
  File "dict_manager.exe"
  ; fix85：Rust 版词典反查（替代 orig\WeaselDictQuery.exe）
  File "dict_query.exe"
  ; 2026-12-06：词典导入/转化工具，由反查对话框「导入词典」按钮拉起。
  ; 必须和 WeaselDictQuery.exe 同目录（ImportDictionary 先按 exe 同目录找）。
  File "dict_tool.exe"
  ; fix83：Rust 版码表处理 + 合并导出（替代 orig\WeaselMakeDict.exe / orig\WeaselDictExport.exe）
  File "make_dict.exe"
  ; 2026-11-24：覆盖库命令行工具（list / backup / restore / export / import）。
  ; 用 Rust 重写，对应上游 weasel PR #1955 的 /dict 子命令；
  ; 但操作对象是本项目的 candidate_overrides.db，不是 Rime 的 userdb。
  ; 2026-12-28 fix80：统一改名为 dict_cli.exe（weasel_core 产物），不再用 orig 目录副本。
  File "dict_cli.exe"
  ; 旧版四合一残留删掉，避免菜单/快捷方式指向不存在的 damao.exe。
  Delete "$INSTDIR\damao.exe"
  ; 2026-11-12：**不再随包携带自动更新器**。WeaselUpdate/WinSparkle 会去远端
  ; 下载并替换 rime.dll / weaselx64.dll，是"装完变回旧件、五件套混批"的直接来源。
  ; 自定义构建必须永不自更新；升级时还要主动删掉旧版残留（见下面 Delete）。
  ; rime.dll 也走硬替换（同样可能被残留的 WeaselServer/Deployer 占用）。
  !insertmacro HardReplace "rime.dll"
  ; 2026-11-18：Rust 核心（候选覆盖引擎等）。**不列入四文件铁律** ——
  ; 它带 ABI 校验与 C++ 回落（缺了/版本不符就自动走老实现），不会造成
  ; 「装完功能静默失效」。但仍走硬替换，避免被占用的旧 DLL 留着。
  !insertmacro HardReplace "weasel_core.dll"
  ; 上一版把它当"更新器"整个删掉，结果服务端直接起不来

  ; fix77：C++ WeaselSetup.exe 不再随包分发，注册由 register_rust_tsf.exe 完成。
  ; 2026-11-17：四文件哈希快照 + 安装后校验脚本（双击 check_install.bat
  ; 用 certutil 对比，四文件任何一个与快照不一致立刻标红）。
  File "CORE_FILES.md5"
  File "check_install.bat"
  ; 2026-11-17：重启后补完四文件替换（仅当安装时登记失败才会被 RunOnce 调用）。
  File "replace_core.bat"
  ; 运行时预设（default / weasel / key_bindings / symbols / essay.txt /
  ; opencc / lua / fonts / icons / bin …）。
  SetOutPath $INSTDIR\data
  ; QingjianSingleCopy (2026-11-11 用户定案)：方案与词库源**只保留用户目录一份**。
  ; 先清掉旧版遗留在共享目录里的副本，否则 deploy 会继续读到过期词库
  ; （这正是「改了方案文件、部署没反应」那一类问题的根）。
  Delete "$INSTDIR\data\*.schema.yaml"
  Delete "$INSTDIR\data\*.dict.yaml"
  Delete "$INSTDIR\data\easy_en.custom.yaml"
  Delete "$INSTDIR\data\emoji.custom.yaml"
  Delete "$INSTDIR\data\pinyin_simp.custom.yaml"
  Delete "$INSTDIR\data\wb_spelling.custom.yaml"
  Delete "$INSTDIR\data\wubi98_U.custom.yaml"
  Delete "$INSTDIR\data\wubi98_ci.custom.yaml"
  Delete "$INSTDIR\data\wubi98_dz.custom.yaml"
  Delete "$INSTDIR\data\wubi98_zj.custom.yaml"
  Delete "$INSTDIR\data\*.txt"
  Delete "$INSTDIR\data\default.yaml.before-shift-fix.bak"
  Delete "$INSTDIR\data\user.yaml"
  Delete "$INSTDIR\data\installation.yaml"
  File /r "data\*.*"

  ; 2026-11-16：反查库同时放一份到程序目录。
  ; `dict_query.json` 里写的是相对路径 `dicts/...`；WeaselDictQuery 与
  ; WeaselServer 的工作目录都在程序目录，相对路径据此解析。
  ; 2026-12-28 fix91（用户定案）：词典只进安装包这一次，以后覆盖安装不重复带 ——
  ; 用 SetOverwrite off，用户目录已有词典（%APPDATA%\Rime\dicts）就跳过，
  ; 新机才落盘。避免每次升级重写 375MB。
  SetOutPath $INSTDIR\dicts
  SetOutPath $INSTDIR

  ; 方案 + 词库源播进用户目录（唯一副本）。
  ;
  ; 2026-11-18 修正部署策略：原来整包 SetOverwrite off（「用户已有的绝不覆盖」），
  ; 出发点是保护用户自定义，但副作用是**官方方案本体永远不更新** ——
  ; 实测：随包方案里的改进（如反查开前缀补全）装完根本不生效，因为用户目录
  ; 那份 2026-11-17 的旧 schema 一直没被替换。
  ;
  ; 现在拆开处理：
  ;   · schema/  —— 官方方案本体，覆盖前先整体备份成 schema.bak，
  ;                 再按内容差异覆盖（SetOverwrite ifdiff）。
  ;                 用户自定义请写 *.custom.yaml，那类仍然不覆盖。
  ;   · 其余（dict/ 词库源、custom.yaml、用户词库）—— 保持「只补缺不覆盖」。
  CreateDirectory "$APPDATA\Rime"
  SetOutPath "$APPDATA\Rime"

  ${If} ${FileExists} "$APPDATA\Rime\schema\*.*"
    StrCpy $R7 "$APPDATA\Rime\schema.bak"
    nsExec::ExecToLog 'cmd /c if exist "$R7" rd /s /q "$R7"'
    nsExec::ExecToLog 'cmd /c xcopy "$APPDATA\Rime\schema" "$R7" /E /I /Y /Q'
  ${EndIf}

  ; 2026-11-19 修丢层 bug：`File /r "payload\userdir\schema\*.*"` 在
  ; `SetOutPath "$APPDATA\Rime"` 下解出来的是 `$APPDATA\Rime\wubi98_ci\...`
  ; —— **`schema\` 这一层被吃掉了**。后果：官方方案本体永远不更新
  ; （`schema\wubi98_ci\` 里躺着的还是老版本），而新文件被扔到
  ; `$APPDATA\Rime\wubi98_ci\` 这个平行目录里，谁都不读它。
  ; 实测证据：用户装完 6.1 包后，安装目录四个 DLL 哈希已是新的，
  ; 但 `schema\wubi98_ci\wubi98_ci.schema.yaml` 仍是旧的 9053 字节，
  ; 而 `$APPDATA\Rime\wubi98_ci\wubi98_ci.schema.yaml` 是新的 10202 字节。
  ; 修法：先把 SetOutPath 切到 `$APPDATA\Rime\schema`，再解同一个模式，
  ; 这样 `wubi98_ci\` / `luna_pinyin\` / `wb_spelling\` 正好落在 schema 下。
  SetOutPath "$APPDATA\Rime\schema"
  SetOverwrite ifdiff
  File /r "payload\userdir\schema\*.*"

  ; 2026-11-21：dict/ 官方词库源同样要按内容差异覆盖，否则用户环境里那份
  ; 「为未上线的 A1 功能裁剪过」的 easy_en（4.4 万条，输入 d 只出 DA/de/DC）
  ; 永远不会被全量版（48.5 万条）替换——SetOverwrite off 只在用户目录建好时
  ; 补缺，旧文件原样留下。dict/ 下全是官方 *.dict.yaml 词库源，用户词库在
  ; build/userdb/ 不在此列，覆盖安全。备份策略同 schema。
  ${If} ${FileExists} "$APPDATA\Rime\dict\*.*"
    StrCpy $R7 "$APPDATA\Rime\dict.bak"
    nsExec::ExecToLog 'cmd /c if exist "$R7" rd /s /q "$R7"'
    nsExec::ExecToLog 'cmd /c xcopy "$APPDATA\Rime\dict" "$R7" /E /I /Y /Q'
  ${EndIf}
  SetOutPath "$APPDATA\Rime\dict"
  SetOverwrite ifdiff
  File /r "payload\userdir\dict\*.*"

  ; 2026-12-02：字根字体部署到用户目录——代码优先读 %APPDATA%\Rime\fonts\98WB-2.otf，
  ; 新机若只有旧 98WB-1 会加载错字体 → 字根显示异常。这里把打包的字体同步过去。
  SetOutPath "$APPDATA\Rime\fonts"
  SetOverwrite ifdiff
  ; fix93（安装包精简）：98WB-1.otf 与 98WB-2.otf 逐字节相同（md5 均 d9e69ab11b6557fad5b2d03d7ba7750f），
  ; 只装 98WB-2 + 98WB-0；代码里 98WB-1 的候选路径会回落到 98WB-2。
  File "..\src\assets\fonts\98WB-2.otf"
  File "..\src\assets\fonts\98WB-0.otf"

  SetOutPath "$APPDATA\Rime"
  SetOverwrite off
  ; fix93（安装包精简）：原来 File /r "payload\userdir\*.*" 会把 payload\userdir\dicts（375MB 词典库）
  ; 再整份复制到 %APPDATA%\Rime\dicts —— 与 $INSTDIR\dicts 完全重复，新机多占 375MB、安装时间翻倍。
  ; dicts 只保留 $INSTDIR\dicts 一份（上面已装，dict_query 的 resolve_db_path 回落读它）；
  ; schema/dict 前面已分别装好，这里只补 3 个用户配置文件。
  File "payload\userdir\dict_query.json"
  File "payload\userdir\weasel.custom.yaml"
  File "payload\userdir\command_direct.txt"
  SetOverwrite on

  SetOutPath $INSTDIR

  ; 2026-11-16（用户定案）：安装包不再注册字体。
  ; 旧实现把字体 CopyFiles 到 %WINDIR%\Fonts 后广播字体变更消息，
  ; 在部分机器上会卡在字体服务/窗口广播，安装接近死锁。
  ; 现在只把字体放到桌面，由用户右键 →「安装」。
  SetShellVarContext current
  SetOutPath "$DESKTOP"
  SetOverwrite on
  File "字体安装说明.txt"
  SetOutPath $INSTDIR

  ; ============================================================
  ; 888-fix15/16 AI-BUNDLE：AI 补全运行时 + 模型打进包，新机器装完直接用。
  ; 2026-12-19 用户定案：同步出两个版本安装包（含 AI / 不含 AI），
  ; 不含 AI 版用 makensis /DNO_AI 编译，跳过 AI 运行时与模型，
  ; 并清掉旧安装目录里的 ai/ 与 ai_complete.json（避免覆盖安装后残留）。
  ; ============================================================
  !ifdef NO_AI
  DetailPrint "不含 AI 版：跳过本地模型与运行时"
  Delete "$APPDATA\\Rime\\ai_complete.json"
  RMDir /r "$INSTDIR\ai"
  SetOutPath $INSTDIR
  SetOverwrite on
  !else
  !ifdef BUNDLE_MODEL
  DetailPrint "安装 AI 补全本地运行时与模型（约 5.7GB，请稍候）..."
  !else
  DetailPrint "安装 AI 补全本地运行时（模型未更新，沿用已安装的 Qwen3.5-9B 模型）..."
  !endif
  SetOutPath "$INSTDIR\\ai"
  SetOverwrite ifdiff
  ; fix93（安装包精简）：ai/runtime 只打 llama-server 推理链闭包（导入表实测依赖）：
  ; llama-server.exe → llama-server-impl.dll → llama-common/llama/mtmd/ggml/ggml-base/ggml-vulkan/
  ; ggml-cpu-*.dll/libomp.dll。去掉从未被调用的 llama-cli / llama-bench / llama-quantize /
  ; llama-imatrix / llama-perplexity / llama-gguf-split / llama-tts / llama-connect.exe 等 20.4MB 工具。
  File "payload\\ai\\runtime\\llama-server.exe"
  File "payload\\ai\\runtime\\llama-server-impl.dll"
  File "payload\\ai\\runtime\\llama-common.dll"
  File "payload\\ai\\runtime\\llama.dll"
  File "payload\\ai\\runtime\\mtmd.dll"
  File "payload\\ai\\runtime\\ggml.dll"
  File "payload\\ai\\runtime\\ggml-base.dll"
  File "payload\\ai\\runtime\\ggml-vulkan.dll"
  File "payload\\ai\\runtime\\ggml-rpc.dll"
  File "payload\\ai\\runtime\\ggml-cpu-*.dll"
  File "payload\\ai\\runtime\\libomp.dll"
  File "payload\\ai\\runtime\\LICENSE-LLVM-OpenMP"
  !ifdef BUNDLE_MODEL
  File "payload\\ai\\Qwen3.5-9B-Q4_K_M.gguf"
  ; 888-fix16：升级后只保留最新模型，清掉安装目录里旧的 4B
  Delete "$INSTDIR\ai\Qwen3.5-4B-Q4_K_M.gguf"
  !endif
  ; 2026-12-22 防呆：模型查找顺序 = 用户目录（覆盖安装/无 AI 版都删不到）> 安装目录。
  ; 两处都没有时**必须删掉残留 ai_complete.json**，否则服务端读到 enabled=true
  ; 且指向已删模型，反复 spawn 失败→每次请求 3s 超时，表现为「AI 候选突然消失」。
  ; 2026-12-24 fix45：优先找 Qwen4-35B-A3B（UD-IQ4_XS，两分片），找不到再退回 Qwen3.5-9B。
  StrCpy $R6 ""
  StrCpy $R5 "Qwen4-35B-A3B（UD-IQ4_XS）"
  ${If} ${FileExists} "$APPDATA\Rime\ai\Qwen4-35B-A3B-UD-IQ4_XS\Qwen4-35B-A3B-UD-IQ4_XS-00001-of-00002.gguf"
    ${StrRep} $R6 "$APPDATA\Rime\ai" "\" "/"
    StrCpy $R6 "$R6/Qwen4-35B-A3B-UD-IQ4_XS/Qwen4-35B-A3B-UD-IQ4_XS-00001-of-00002.gguf"
  ${ElseIf} ${FileExists} "$INSTDIR\ai\Qwen4-35B-A3B-UD-IQ4_XS\Qwen4-35B-A3B-UD-IQ4_XS-00001-of-00002.gguf"
    ${StrRep} $R6 "$INSTDIR\ai" "\" "/"
    StrCpy $R6 "$R6/Qwen4-35B-A3B-UD-IQ4_XS/Qwen4-35B-A3B-UD-IQ4_XS-00001-of-00002.gguf"
  ${ElseIf} ${FileExists} "$APPDATA\Rime\ai\Qwen3.5-9B-Q4_K_M.gguf"
    StrCpy $R5 "Qwen3.5-9B"
    ${StrRep} $R6 "$APPDATA\Rime\ai" "\" "/"
    StrCpy $R6 "$R6/Qwen3.5-9B-Q4_K_M.gguf"
  ${ElseIf} ${FileExists} "$INSTDIR\ai\Qwen3.5-9B-Q4_K_M.gguf"
    StrCpy $R5 "Qwen3.5-9B"
    ${StrRep} $R6 "$INSTDIR\ai" "\" "/"
    StrCpy $R6 "$R6/Qwen3.5-9B-Q4_K_M.gguf"
  ${EndIf}
  ${If} $R6 != ""
    ; 生成 ai_complete.json：bin 用 $INSTDIR 拼出，model 用实际找到的路径（反斜杠换成 /）
    ${StrRep} $R8 "$INSTDIR" "\" "/"
    CreateDirectory "$APPDATA\\Rime"
    SetOutPath "$APPDATA\\Rime"
    SetOverwrite on
    FileOpen $R9 "$APPDATA\\Rime\\ai_complete.json" w
    FileWrite $R9 "{$\r$\n"
    FileWrite $R9 "  $\"enabled$\": true,$\r$\n"
    FileWrite $R9 "  $\"port$\": 18080,$\r$\n"
    FileWrite $R9 "  $\"bin$\": $\"$R8/ai/llama-server.exe$\",$\r$\n"
    FileWrite $R9 "  $\"model$\": $\"$R6$\",$\r$\n"
    ; fix48 快通道：零延迟本地联想默认开，用户可改 false 关闭。
    FileWrite $R9 "  $\"instant_assoc$\": true,$\r$\n"
    ; fix50：请求最小间隔 3000→600ms，连续打字后的第二次停顿不再被节流吞掉。
    FileWrite $R9 "  $\"min_interval_ms$\": 600$\r$\n"
    FileWrite $R9 "}$\r$\n"
    FileClose $R9
    DetailPrint "AI 补全已启用（本地模型 $R5，回环 127.0.0.1:18080）"
  ${Else}
    Delete "$APPDATA\\Rime\\ai_complete.json"
    DetailPrint "未找到本地 AI 模型（Qwen4-35B-A3B / Qwen3.5-9B），已清除旧启用配置（输入法正常运行）"
  ${EndIf}
  !endif
  SetOutPath $INSTDIR
  SetOverwrite on

  ; test /T flag for zh_TW locale
  StrCpy $R2 "/i"
  ${GetParameters} $R0
  ClearErrors
  ${GetOptions} $R0 "/S" $R1
  IfErrors +2 0
  StrCpy $R2 "/s"
  ${GetOptions} $R0 "/T" $R1
  IfErrors +2 0
  StrCpy $R2 "/t"

  ; fix77：纯 Rust TSF 注册（替代 WeaselSetup.exe / regsvr32 C++ 前端）。
  nsExec::ExecToLog '"$INSTDIR\register_rust_tsf.exe" /s'
  Pop $0

  ; 2026-11-16（用户定案）：64 位系统默认走 64 位 TSF。
  ; WeaselSetup 是 32 位程序，注册后 64 位 CLSID 可能落到 System32\weasel.dll；
  ; 这里显式把 64 位视图的 InprocServer32 指到安装目录的 weaselx64.dll。
  ; 32 位进程仍走 WOW6432Node 的 weasel.dll，不影响老程序。
  ${If} ${RunningX64}
    SetRegView 64
    ; **2026-11-27 14:20 定案：64 位默认前端改为 Rust**。
    ; 旧代码在这里强行指回 C++（weaselx64.dll），与「全流程 Rust」直接冲突 ——
    ; 这是「装完又变回 C++ / 装完打不了字」反复出现的真正来源。
    ; 现在：64 位 → weaselx64_rs.dll，32 位 → weasel_rs32.dll，两个都由 Rust 承担。
    WriteRegStr HKLM "SOFTWARE\Classes\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\InprocServer32" "" "$INSTDIR\weaselx64_rs.dll"
    SetRegView 32
    WriteRegStr HKLM "SOFTWARE\Classes\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\InprocServer32" "" "$INSTDIR\weasel_rs32.dll"
    SetRegView 64
  ${EndIf}

  ; ---- 2026-11-24：清掉早期测试版残留的第二个输入法条目 ----
  ;
  ; 前几轮试过用**独立 CLSID** {7C3D9E5A-...} 注册一个「五笔98（Rust 测试）」，
  ; 结果键盘设置里出现两个条目（用户明确要求「不要注册两个」）。
  ; 现在改成接管模式，这个独立 CLSID 已无用途，安装时顺手删干净。
  ; 只删这一个，现有 {A3F4CDED-...} 不动。
  ${If} ${RunningX64}
    SetRegView 64
    DeleteRegKey HKLM "SOFTWARE\Classes\CLSID\{7C3D9E5A-4B21-4F8C-A6D0-1E2B3C4D5E6F}"
    ; **CTF TIP 也必须删** —— 这才是「语言栏里那个多出来的条目」的真正来源。
    ; 之前只删了 CLSID 和 HKCU 的 TIP，漏了 HKLM 的 TIP，所以一直有两个。
    DeleteRegKey HKLM "SOFTWARE\Microsoft\CTF\TIP\{7C3D9E5A-4B21-4F8C-A6D0-1E2B3C4D5E6F}"
    ; 2026-12-01：原来这里 SetRegView 32 且没恢复，导致后面卸载项/WeaselRoot
    ; 全写进 WOW6432Node，Windows「应用和功能」读 64 位视图仍显示旧版本。
    SetRegView 64
  ${EndIf}
  ; **必须清掉用户级 InprocServer32 覆盖**：COM 解析 HKCU 优先于 HKLM，
  ; 留一条旧值（指向 C++ 或测试用 DLL）会把上面的 HKLM 设置整个顶掉，
  ; 表现为「装完还是旧前端」。2026-11-26 实测踩到。
  DeleteRegValue HKCU "Software\Classes\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\InprocServer32" ""
  ; 32 位视图的用户级覆盖同理（HKCU\Software\Classes\WOW6432Node\...）
  DeleteRegValue HKCU "Software\Classes\WOW6432Node\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\InprocServer32" ""
  DeleteRegKey HKCU "Software\Microsoft\CTF\TIP\{7C3D9E5A-4B21-4F8C-A6D0-1E2B3C4D5E6F}"
  DeleteRegKey HKCU "Software\Classes\CLSID\{7C3D9E5A-4B21-4F8C-A6D0-1E2B3C4D5E6F}"

  ; ---- 2026-11-26：TSF 前端设为 Rust 版（用户定案「rust 已跑通，迁移」）----
  ;
  ; 历史：11-25 因为 Rust 版反复出问题（ctfmon 崩溃 / 上屏丢失 / 修饰键错乱）
  ; 这一段被改成强行写回 C++。11-26 Rust 前端全链路跑通后改回 Rust。
  ;
  ; **这一段必须是安装器里最后写注册表的地方** —— 它会把前面所有设置统一收口。
  ; （11-26 踩过：文件装进去了，但被这段改回 C++，表现为「装了还是旧前端」。）
  ;
  ; HKCU 优先级高于 HKLM，且 WeaselSetup（32 位）会写回 HKCU，
  ; 所以两个视图、两个根键都要显式写，防止被覆盖。
  ; **2026-11-27 06:40 定案：默认注册 Rust 前端（v154）**。
  ; v72 已把按键码转换退回项目自带的 keysym::vk_to_keycode（不再用 ToUnicodeEx
  ; 那套依赖线程键盘状态的实现），E2E 三项（候选窗/加词/写库）全部通过。
  ; C++ 的 weaselx64.dll / weasel.dll 仍随包安装，可随时改注册表切回。
  DeleteRegKey HKCU "Software\Classes\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}"
  DeleteRegKey HKCU "Software\Classes\WOW6432Node\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}"
  ${If} ${RunningX64}
    SetRegView 64
    WriteRegStr HKLM "SOFTWARE\Classes\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\InprocServer32" "" "$INSTDIR\weaselx64_rs.dll"
    WriteRegStr HKLM "SOFTWARE\Classes\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\InprocServer32" "ThreadingModel" "Apartment"
    WriteRegStr HKCU "Software\Classes\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\InprocServer32" "" "$INSTDIR\weaselx64_rs.dll"
    WriteRegStr HKCU "Software\Classes\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\InprocServer32" "ThreadingModel" "Apartment"
    SetRegView 32
    WriteRegStr HKLM "SOFTWARE\Classes\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\InprocServer32" "" "$INSTDIR\weasel_rs32.dll"
    WriteRegStr HKLM "SOFTWARE\Classes\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\InprocServer32" "ThreadingModel" "Apartment"
    WriteRegStr HKCU "Software\Classes\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\InprocServer32" "" "$INSTDIR\weasel_rs32.dll"
    WriteRegStr HKCU "Software\Classes\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\InprocServer32" "ThreadingModel" "Apartment"
    SetRegView 64
    DetailPrint "TSF 已设为 Rust 版（64 位 weaselx64_rs.dll / 32 位 weasel_rs32.dll）"
  ${Else}
    WriteRegStr HKLM "SOFTWARE\Classes\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\InprocServer32" "" "$INSTDIR\weasel_rs32.dll"
    WriteRegStr HKCU "Software\Classes\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\InprocServer32" "" "$INSTDIR\weasel_rs32.dll"
  ${EndIf}

  ; ---- 2026-11-27 18:58：清掉手工补注册留下的重复 profile ----
  ${If} ${RunningX64}
    SetRegView 64
    DeleteRegKey HKLM "SOFTWARE\Microsoft\CTF\TIP\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\LanguageProfile\0x00000804\{9C2F1A44-5B7E-4D31-9A68-3E1B7C0D5A21}"
    ; 2026-11-27 19:22：只保留 WeaselSetup 注册的 {3D02CAB6}（它带正确的分类与快捷键），
    ; 但把显示名改成产品名，避免语言栏出现「小狼毫」。
    WriteRegStr HKLM "SOFTWARE\Microsoft\CTF\TIP\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\LanguageProfile\0x00000804\{3D02CAB6-2B8E-4781-BA20-1C9267529467}" "Description" "五笔98"
    SetRegView 32
    DeleteRegKey HKLM "SOFTWARE\Microsoft\CTF\TIP\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\LanguageProfile\0x00000804\{9C2F1A44-5B7E-4D31-9A68-3E1B7C0D5A21}"
    ; 2026-11-27 19:22：只保留 WeaselSetup 注册的 {3D02CAB6}（它带正确的分类与快捷键），
    ; 但把显示名改成产品名，避免语言栏出现「小狼毫」。
    WriteRegStr HKLM "SOFTWARE\Microsoft\CTF\TIP\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\LanguageProfile\0x00000804\{3D02CAB6-2B8E-4781-BA20-1C9267529467}" "Description" "五笔98"
    SetRegView 64
  ${EndIf}

  ; ---- 2026-11-27 18:30：**兜底注册 TIP 语言配置** ----
  ;
  ; 事故复盘：`WeaselSetup.exe /u`（卸载旧注册）成功、后面的 `/s` 没有真正补回来，
  ; 实测 HKLM\...\CTF\TIP\{CLSID}\LanguageProfile\0x00000804 子树为空、
  ; HKCU\...\CTF\Assemblies\0x00000804 里没有我们的条目 ——
  ; 表现为「输入法从语言列表消失，一个字也打不出来」。
  ;
  ; 所以这里**不依赖 WeaselSetup**，自己把条目写全（固定 Profile GUID，重复安装幂等）。
  ; **2026-11-27 22:30 修：这里原来写的是 {9C2F1A44}，与上面「删掉 {9C2F1A44}、
  ; 只保留 {3D02CAB6}」的清理**互相打架** —— 先删后写，结果语言列表出现两条
  ; 「五笔98」。现统一用 WeaselSetup 注册的 {3D02CAB6}，两处口径一致。
  StrCpy $R5 "{3D02CAB6-2B8E-4781-BA20-1C9267529467}"
  ${If} ${RunningX64}
    SetRegView 64
    WriteRegDWORD HKLM "SOFTWARE\Microsoft\CTF\TIP\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\LanguageProfile\0x00000804\$R5" "Enable" 1
    WriteRegStr HKLM "SOFTWARE\Microsoft\CTF\TIP\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\LanguageProfile\0x00000804\$R5" "Description" "五笔98"
    SetRegView 32
    WriteRegDWORD HKLM "SOFTWARE\Microsoft\CTF\TIP\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\LanguageProfile\0x00000804\$R5" "Enable" 1
    WriteRegStr HKLM "SOFTWARE\Microsoft\CTF\TIP\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\LanguageProfile\0x00000804\$R5" "Description" "五笔98"
    SetRegView 64
    ; 2026-12-06 23:5x 修复：HKCU 的 Enable 必须一起写。
    ; `ITfInputProcessorProfiles::EnableLanguageProfile` 写的是 HKCU；Rust
    ; WeaselSetup 旧版 run_ops「遇错即停」，regsvr32 一步失败就跳过 EnableProfile，
    ; 而卸载旧版 /u 已把 HKCU Enable 清成 0 → 装完输入法从语言列表消失、打不了字。
    ; NSIS 有管理员权限，直接兜底写 1，保证任何情况下语言配置都是启用的。
    WriteRegDWORD HKCU "Software\Microsoft\CTF\TIP\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\LanguageProfile\0x00000804\$R5" "Enable" 1
    WriteRegStr HKCU "Software\Microsoft\CTF\Assemblies\0x00000804\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}" "" "$R5"
    WriteRegStr HKCU "Software\Microsoft\CTF\Assemblies\0x00000804\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}" "Profile" "$R5"
    WriteRegDWORD HKCU "Software\Microsoft\CTF\Assemblies\0x00000804\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}" "KeyboardLayout" 0
    DetailPrint "TIP 语言配置已补写（zh-CN，Profile $R5）"
  ${EndIf}

  ; ---- 2026-11-27 22:32：**最后一道去重**（防止语言列表出现两个「五笔98」）----
  ;
  ; 事故：上面「删 {9C2F1A44}」在 639 行，而 659 行的兜底注册又把 $R5 写成
  ; {9C2F1A44} —— 先删后写，装完依旧两条。现在 $R5 已统一为 {3D02CAB6}，
  ; 这里再兜一次：**不管前面写过什么，最后只保留 WeaselSetup 的 profile**。
  ${If} ${RunningX64}
    SetRegView 64
    DeleteRegKey HKLM "SOFTWARE\Microsoft\CTF\TIP\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\LanguageProfile\0x00000804\{9C2F1A44-5B7E-4D31-9A68-3E1B7C0D5A21}"
    SetRegView 32
    DeleteRegKey HKLM "SOFTWARE\Microsoft\CTF\TIP\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\LanguageProfile\0x00000804\{9C2F1A44-5B7E-4D31-9A68-3E1B7C0D5A21}"
    SetRegView 64
    ReadRegDWORD $R8 HKLM "SOFTWARE\Microsoft\CTF\TIP\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\LanguageProfile\0x00000804\{9C2F1A44-5B7E-4D31-9A68-3E1B7C0D5A21}" "Enable"
    StrCmp $R8 "" +2 0
      DetailPrint "警告：重复 profile 仍存在（Enable=$R8），请手动清理"
  ${EndIf}
  DeleteRegKey HKCU "Software\Microsoft\CTF\TIP\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\LanguageProfile\0x00000804\{9C2F1A44-5B7E-4D31-9A68-3E1B7C0D5A21}"

  ; ---- 2026-11-28 08:10：**AppContainer 读权限**（借鉴 OpenIme1126_win）----
  ;
  ; Win11 的开始菜单搜索框（SearchHost）等进程跑在 AppContainer 里，
  ; 对安装目录**没有读权限时 TSF DLL 会静默加载失败** —— 表现就是
  ; 「某些程序里打不了字，按键全当英文」。给 ALL APPLICATION PACKAGES
  ; （SID S-1-15-2-1）授予目录读+执行权限即可。
  ; ---- 2026-12-09 1.0.0：补 ALL RESTRICTED APPLICATION PACKAGES（S-1-15-2-2）----
  ; 借鉴 OpenIme1209_win/install.ps1：Win11 部分受限 AppContainer 组件用这个 SID，
  ; 缺它时同样会 TSF DLL 静默加载失败。两者都给，等价于 System32 默认 ACL。
  nsExec::ExecToLog '"$SYSDIR\icacls.exe" "$INSTDIR" /grant *S-1-15-2-1:(OI)(CI)(RX) /T /C /Q'
  Pop $R9
  DetailPrint "AppContainer 读权限(ALL APPS): $R9"
  nsExec::ExecToLog '"$SYSDIR\icacls.exe" "$INSTDIR" /grant *S-1-15-2-2:(OI)(CI)(RX) /T /C /Q'
  Pop $R9
  DetailPrint "AppContainer 读权限(RESTRICTED): $R9"

  ; ---- 2026-11-27：安装后自检（防止"注册表指向不存在的文件"这类静默失效）----
  ${If} ${RunningX64}
    SetRegView 64
    ReadRegStr $R6 HKLM "SOFTWARE\Classes\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\InprocServer32" ""
    SetRegView 32
    ReadRegStr $R7 HKLM "SOFTWARE\Classes\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\InprocServer32" ""
    SetRegView 64
    IfFileExists "$R6" +2 0
      MessageBox MB_ICONSTOP "安装自检失败：64 位前端文件不存在。$\r$\n$R6$\r$\n请重装或联系开发者。"
    IfFileExists "$R7" +2 0
      MessageBox MB_ICONSTOP "安装自检失败：32 位前端文件不存在。$\r$\n$R7$\r$\n请重装或联系开发者。"
    DetailPrint "自检: 64 位=$R6（存在）; 32 位=$R7（存在）"
  ${EndIf}

  ; ---- 彻底移除早期「并存测试输入法」的注册（2026-11-24 定案）----
  ;
  ; 早期版本在这里**写回** {7C3D9E5A-...} 的 CLSID + profile，
  ; 导致键盘设置里出现两个「五笔98」—— 用户明确要求只留一个。
  ; 现在改成接管模式（同一个 CLSID {A3F4CDED-...} 换成 Rust DLL），
  ; 所以这段**只清理、不注册**，把独立 CLSID 的所有痕迹删干净。
  ${If} ${RunningX64}
    SetRegView 64
    DeleteRegKey HKLM "SOFTWARE\Classes\CLSID\{7C3D9E5A-4B21-4F8C-A6D0-1E2B3C4D5E6F}"
    DeleteRegKey HKLM "SOFTWARE\Microsoft\CTF\TIP\{7C3D9E5A-4B21-4F8C-A6D0-1E2B3C4D5E6F}"
    ; 2026-12-01：原来这里 SetRegView 32 且没恢复，导致后面卸载项/WeaselRoot
    ; 全写进 WOW6432Node，Windows「应用和功能」读 64 位视图仍显示旧版本。
    SetRegView 64
  ${EndIf}
  DeleteRegKey HKCU "Software\Microsoft\CTF\TIP\{7C3D9E5A-4B21-4F8C-A6D0-1E2B3C4D5E6F}"
  DeleteRegKey HKCU "Software\Classes\CLSID\{7C3D9E5A-4B21-4F8C-A6D0-1E2B3C4D5E6F}"

  ; 不再调用 DLL 自注册：Rust TSF 现在**接管现有 CLSID**，
  ; profile / 语言列表都是 C++ 版早就注册好的，不需要也不允许再注册一份。
  ; Write the uninstall keys for Windows
  ; 2026-12-01：显式 64 位视图（"应用和功能"读这里）。
  SetRegView 64
  WriteRegStr HKLM "${REG_UNINST_KEY}" "DisplayName" "$(DISPLAYNAME)"
  WriteRegStr HKLM "${REG_UNINST_KEY}" "DisplayIcon" '"$INSTDIR\WeaselServer.exe"'
  WriteRegStr HKLM "${REG_UNINST_KEY}" "DisplayVersion" "${WEASEL_VERSION}.${WEASEL_BUILD}"
  WriteRegStr HKLM "${REG_UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKLM "${REG_UNINST_KEY}" "Publisher" "式恕堂"
  WriteRegStr HKLM "${REG_UNINST_KEY}" "URLInfoAbout" "https://rime.im/"
  WriteRegStr HKLM "${REG_UNINST_KEY}" "HelpLink" "https://rime.im/docs/"
  WriteRegDWORD HKLM "${REG_UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKLM "${REG_UNINST_KEY}" "NoRepair" 1
  WriteUninstaller "$INSTDIR\uninstall.exe"

  ; 2026-11-16：注册「右键 .yaml → 五笔98」级联菜单，四个程序各一项。
  ; 写 HKCU\Software\Classes，不需要管理员；卸载时对称移除。
  ; 先清掉旧版本（四合一 damao 或更早的错误链接）再重建，避免菜单里出现死项。
  DeleteRegKey HKCU "Software\Classes\SystemFileAssociations\.yaml\shell\DamaoDict"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.yaml\shell\DamaoDict" "MUIVerb" "五笔98"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.yaml\shell\DamaoDict" "Icon" "$INSTDIR\dict_manager.exe"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.yaml\shell\DamaoDict\ExtendedSubCommandsKey\shell\manager" "MUIVerb" "词库管理"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.yaml\shell\DamaoDict\ExtendedSubCommandsKey\shell\manager\command" "" '"$INSTDIR\dict_manager.exe"'
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.yaml\shell\DamaoDict\ExtendedSubCommandsKey\shell\query" "MUIVerb" "词典反查"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.yaml\shell\DamaoDict\ExtendedSubCommandsKey\shell\query\command" "" '"$INSTDIR\dict_query.exe"'
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.yaml\shell\DamaoDict\ExtendedSubCommandsKey\shell\make" "MUIVerb" "码表处理"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.yaml\shell\DamaoDict\ExtendedSubCommandsKey\shell\make\command" "" '"$INSTDIR\make_dict.exe"'
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.yaml\shell\DamaoDict\ExtendedSubCommandsKey\shell\export" "MUIVerb" "词典导出"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.yaml\shell\DamaoDict\ExtendedSubCommandsKey\shell\export\command" "" '"$INSTDIR\make_dict.exe" "%1"'

  ; run as user...
  ; 2026-11-12：首次部署要编译四套五笔词库，可能 1-3 分钟。
  ; 2026-11-16（第二轮）：全拼反查词库 luna_pinyin（916,166 条）并入安装包，
  ; 首次部署多编一套最大的表，时间往上加 —— 提示改成 2-5 分钟。
  ; 以前没有任何提示，用户以为卡死直接取消 → 部署半途而废 → 装完不能用。
  DetailPrint "接下来会编译词库（首次约 2-5 分钟），请稍候…"
  ; 2026-11-12：部署失败必须可见。旧脚本不看返回码，部署崩了照样"安装成功"，
  ; 用户第一次打字时才暴露（会话 deferred、词库没加载）。
  IfSilent deploy_silently
  ; fix86：纯 Rust weasel_deploy.exe /install（C++ WeaselDeployer 已彻底移除）。
  nsExec::ExecToLog '"$INSTDIR\weasel_deploy.exe" /install'
  Pop $R3
  GoTo deploy_check

  deploy_silently:
  ; fix86：纯 Rust weasel_deploy.exe /deploy（C++ WeaselDeployer 已彻底移除）。
  nsExec::ExecToLog '"$INSTDIR\weasel_deploy.exe" /deploy'
  Pop $R3
  GoTo deploy_check
  deploy_check:
  ${If} $R3 != 0
    ; 重试一次：首次部署可能因旧进程未完全退出而抢锁失败
    Sleep 1500
    nsExec::ExecToLog '"$INSTDIR\weasel_deploy.exe" /deploy'
    Pop $R3
  ${EndIf}
  ; 2026-11-12：判定改成"看产物、不看返回码"。
  ; 实测 WeaselDeployer 即使把 8 个方案全部编译成功，也常返回 1
  ; （start_maintenance 在服务端持有维护锁时会报 false，但编译已经完成）。
  ; 拿返回码报警会造成"部署失败"的假警报，实际打字完全正常。
  ${If} $R3 != 0
    StrCpy $R6 "$APPDATA\Rime\build\wubi98_ci\wubi98_ci.schema.yaml"
    ${IfNot} ${FileExists} "$R6"
      FileOpen $R4 "$INSTDIR\deploy_failed.log" w
      FileWrite $R4 "WeaselDeployer 返回 $R3，且未生成编译产物：$R6$\r$\n"
      FileWrite $R4 "请运行「小狼毫」菜单里的『重新部署』，或手动执行 weasel_deploy.exe /deploy。$\r$\n"
      FileClose $R4
      IfSilent +2 0
      MessageBox MB_ICONEXCLAMATION|MB_OK "初次部署未完成（返回码 $R3，且没有编译产物）。$\r$\n请运行「重新部署」后再试。"
    ${Else}
      FileOpen $R4 "$INSTDIR\install_stamp.txt" a
      FileWrite $R4 "deploy_rc_nonzero_but_output_ok=$R3$\r$\n"
      FileClose $R4
    ${EndIf}
  ${EndIf}
  deploy_done:
  ; 部署完再复位一次：确保内存里跑的是刚部署好的引擎，而不是部署前的残留。
  ; 2026-11-28：同上，走 KillOwnServer 精确优先。
  !insertmacro KillOwnServer
  Sleep 2000

  ; 2026-12-03 兜底：无论走的是「登记重启替换」还是「RunOnce 补完」，
  ; 只要磁盘上还有任一 .new，就登记 RunOnce 让 replace_core.bat 重启后补完；
  ; 单靠 RunOnceNeeded 标志会漏掉 MoveFileEx(i 5) 登记成功但用户没重启、
  ; 或热键 DLL 这类不在旧清单里的文件。清单见下方自检（8 文件）。
  StrCpy $R8 0
  IfFileExists "$INSTDIR\WeaselServer.exe.new" 0 +2
    StrCpy $R8 1
  IfFileExists "$INSTDIR\weaselx64_rs.dll.new" 0 +2
    StrCpy $R8 1
  IfFileExists "$INSTDIR\weasel_rs32.dll.new" 0 +2
    StrCpy $R8 1
  IfFileExists "$INSTDIR\candhost64.exe.new" 0 +2
    StrCpy $R8 1
  IfFileExists "$INSTDIR\weasel-carethelp.exe.new" 0 +2
    StrCpy $R8 1
  IfFileExists "$INSTDIR\weasel_gpu.dll.new" 0 +2
    StrCpy $R8 1
  IfFileExists "$INSTDIR\weasel_gpu64.dll.new" 0 +2
    StrCpy $R8 1
  IfFileExists "$INSTDIR\rime.dll.new" 0 +2
    StrCpy $R8 1
  IfFileExists "$INSTDIR\weasel_core.dll.new" 0 +2
    StrCpy $R8 1
  ${If} $R8 == 1
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\RunOnce" \
                "WeaselCoreReplace" '"$INSTDIR\replace_core.bat"'
  ${EndIf}

  ; don't redirect on 64 bit system for auto run setting
  ${If} ${IsNativeARM64}
    SetRegView 64
  ${ElseIf} ${IsNativeAMD64}
    SetRegView 64
  ${Endif}
  ; Write autorun key
  ; 2026-12-06：显式 /live。Rust 服务端默认已是正式管道，这里再写一次参数
  ; 作为双保险，兼容未来任何回退到旧启动约定的构建。
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Run" "WeaselServer" "$INSTDIR\WeaselServer.exe /live"
  ; Start WeaselServer
  ; 2026-11-12：起服务后留一份安装指纹（时间 + 五件哈希 + 部署返回码），
  ; 下次再出问题可以直接比对该机的实际状态，不用猜。
  FileOpen $R5 "$INSTDIR\install_stamp.txt" w
  FileWrite $R5 "version=${WEASEL_VERSION}.${WEASEL_BUILD}.0.0$\r$\n"
  FileWrite $R5 "version_relation=$VersionRelation$\r$\n"
  FileWrite $R5 "update_mode=$UpdateMode$\r$\n"
  FileWrite $R5 "installed_at=$\r$\n"
  FileWrite $R5 "deploy_rc=$R3$\r$\n"
  FileWrite $R5 "pending_reboot_files=$PendingReboot$\r$\n"
  FileClose $R5
  ; 2026-11-17 四文件自检（用户定案：装完必须检查）。
  ; 有 .new 残留 = 已安排重启替换：不重启就是旧件在跑，功能必然不生效。
  ${If} $RunOnceNeeded == 1
    ; 有文件连「重启时替换」都登记不上（被安全软件/文件系统短暂持有）：
    ; 登记 RunOnce，重启登录后由 replace_core.bat 把残留 .new 覆盖成正式文件。
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\RunOnce" \
                "WeaselCoreReplace" '"$INSTDIR\replace_core.bat"'
    FileOpen $R5 "$INSTDIR\install_stamp.txt" a
    FileWrite $R5 "runonce_replace=1$\r$\n"
    FileClose $R5
    IfSilent +2 0
    MessageBox MB_ICONEXCLAMATION|MB_OK "有 $PendingReboot 个核心文件本次无法直接替换，$\r$\n已安排【重启后自动完成】（无需手动操作）。$\r$\n$\r$\n必须重启电脑后新版才会生效。$\r$\n重启后双击安装目录里的 check_install.bat 可确认四文件是否一致。"
  ${ElseIf} $PendingReboot > 0
    IfSilent +2 0
    MessageBox MB_ICONEXCLAMATION|MB_OK "有 $PendingReboot 个核心文件正被占用，$\r$\n已登记为【重启时替换】。$\r$\n$\r$\n必须重启电脑后新版才会生效！$\r$\n装完后可双击安装目录里的 check_install.bat 验证四文件是否一致。"
  ${Else}
    IfSilent +2 0
    MessageBox MB_ICONINFORMATION|MB_OK "安装完成。四文件已全部替换。$\r$\n如需验证，可双击安装目录里的 check_install.bat。"
  ${EndIf}
  ; 2026-11-12 关键修正：安装器是提权进程，直接 Exec 会让 WeaselServer 也以管理员运行；
  ; 普通权限的应用（记事本/浏览器）连接不到高完整性进程的 IPC，表现为"能切输入法但不出字"。
  ; 改由 explorer.exe 代启，落到桌面用户身份，与开机自启（Run 键）一致。
  Exec '"$WINDIR\explorer.exe" "$INSTDIR\WeaselServer.exe"'

  ; option CheckForUpdates
  ; 2026-11-12 定案：自定义构建**强制关闭**自动更新，不再询问。
  ; 之前默认会问一句"自动检查版本更新？"，用户点"是"就写入 CheckForUpdates=1，
  ; 随后 WeaselUpdate 把 rime.dll / weaselx64.dll 换成远端版本 —— 五件套混批复发。
  WriteRegStr HKCU "Software\Rime\Weasel\Updates" "CheckForUpdates" "0"

  ; ---------------------------------------------------------------------
  ; 2026-11-19：**重启强制替换 · 客观自检**（用户定案：可以重启强制替换）
  ;
  ; 判据很硬，不依赖任何计数器：
  ;   HardReplace 的「立即替换」用 MoveFileEx(REPLACE_EXISTING) 把 .new
  ;   直接改名成正式文件 —— 成功时 .new 就不存在了。只有「登记重启替换」
  ;   和「交给 RunOnce」这两条降级路径才会把 .new 留在磁盘上。
  ;   所以：**存在 .new == 还有文件没换上**。
  ; 此时仅靠 PendingReboot 计数提示，用户点「稍后」很容易忘；这里直接
  ; 问是否立刻重启，把「装完没效果」的概率压到最低。
  ; ---------------------------------------------------------------------
  StrCpy $R8 0
  IfFileExists "$INSTDIR\WeaselServer.exe.new" 0 +2
    StrCpy $R8 1
  IfFileExists "$INSTDIR\weaselx64.dll.new" 0 +2
    StrCpy $R8 1
  IfFileExists "$INSTDIR\weasel.dll.new" 0 +2
    StrCpy $R8 1
  IfFileExists "$INSTDIR\rime.dll.new" 0 +2
    StrCpy $R8 1
  IfFileExists "$INSTDIR\weasel_core.dll.new" 0 +2
    StrCpy $R8 1
  ; 2026-12-03 新电脑热键不立即生效根因：热键逻辑在 TSF COM DLL 里，
  ; 但自检清单漏了这两个 DLL + candhost —— 它们残留 .new 时既不提示重启、
  ; 也不进 RunOnce 补完，于是装完跑的还是旧 DLL（没有以形查音热键）。
  IfFileExists "$INSTDIR\weaselx64_rs.dll.new" 0 +2
    StrCpy $R8 1
  IfFileExists "$INSTDIR\weasel_rs32.dll.new" 0 +2
    StrCpy $R8 1
  IfFileExists "$INSTDIR\candhost64.exe.new" 0 +2
    StrCpy $R8 1
  IfFileExists "$INSTDIR\weasel-carethelp.exe.new" 0 +2
    StrCpy $R8 1
  IfFileExists "$INSTDIR\weasel_gpu.dll.new" 0 +2
    StrCpy $R8 1
  IfFileExists "$INSTDIR\weasel_gpu64.dll.new" 0 +2
    StrCpy $R8 1
  FileOpen $R5 "$INSTDIR\install_stamp.txt" a
  ${If} $R8 == 1
    FileWrite $R5 "stale_new_files=1$\r$\n"
  ${Else}
    FileWrite $R5 "stale_new_files=0$\r$\n"
  ${EndIf}
  FileClose $R5

  ; 第147次（fix57）：stamp 缺 version= 行缺陷的兜底。实测（第143/144/146次）多台
  ; 现网 stamp 出现「version 行缺失、version_relation/update_mode 在」形态，原因未定位
  ; （主写段顺序正确、无二次 FileOpen w 覆盖点）。这里读回 stamp：若无 version= 行则
  ; 无条件补一行，保证后续更新式版本比较（${VersionCompare} 读 version=）有依据。
  ; 已有 version= 行则不重复补（正常安装仍走主写段）。
  StrCpy $R1 0
  IfFileExists "$INSTDIR\install_stamp.txt" 0 have_stamp_read
    FileOpen $R2 "$INSTDIR\install_stamp.txt" r
  stamp_ver_loop:
    FileRead $R2 $R3
    IfErrors stamp_ver_done
    StrCpy $R4 $R3 8
    StrCmp $R4 "version=" 0 stamp_ver_loop
    StrCpy $R1 1
  stamp_ver_done:
    FileClose $R2
  have_stamp_read:
  ${If} $R1 == 0
    FileOpen $R2 "$INSTDIR\install_stamp.txt" a
    FileWrite $R2 "version=${WEASEL_VERSION}.${WEASEL_BUILD}.0.0$\r$\n"
    FileClose $R2
    DetailPrint "install_stamp 补写 version 行"
  ${EndIf}

  ${If} $R8 == 1
    ${IfNot} ${Silent}
      MessageBox MB_YESNO|MB_ICONEXCLAMATION \
        "检测到核心文件尚未替换完成（正被输入法宿主进程占用）。$\r$\n必须重启电脑才能完成替换，否则新版不会生效。$\r$\n$\r$\n现在就重启吗？$\r$\n（选「否」请务必稍后手动重启，否则仍是旧版在跑）" \
        IDYES weasel_reboot_now
      Goto weasel_reboot_skip
      weasel_reboot_now:
        SetRebootFlag true
        Reboot
      weasel_reboot_skip:
    ${EndIf}
  ${EndIf}

  ; 2026-12-03 紧急：安装末尾兜底补 32 位 TSF CLSID 注册。
  ; 前面 665~675 行写过，但 WeaselSetup/卸载流程可能把它删掉 ——
  ; 实测 32 位视图注册项消失 → WPS(32位) 加载异常 DLL → 打字崩溃。
  ; 这里在 Section 最末尾再写一次，确保覆盖前面所有删除。
  ${If} ${RunningX64}
    SetRegView 32
    WriteRegStr HKLM "SOFTWARE\Classes\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\InprocServer32" "" "$INSTDIR\weasel_rs32.dll"
    WriteRegStr HKLM "SOFTWARE\Classes\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\InprocServer32" "ThreadingModel" "Apartment"
    WriteRegStr HKCU "SOFTWARE\Classes\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\InprocServer32" "" "$INSTDIR\weasel_rs32.dll"
    WriteRegStr HKCU "SOFTWARE\Classes\CLSID\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\InprocServer32" "ThreadingModel" "Apartment"
    SetRegView 64
    DetailPrint "32位TSF注册已兜底补写: $INSTDIR\weasel_rs32.dll"
  ${EndIf}

  ; 2026-12-07：WER 设置由 .onInstSuccess / .onInstFailed / .onUserAbort 恢复，
  ; 避免安装中途取消或失败时把 DontShowUI=1 永久留在用户机器上。

  ; Prompt reboot: weaselx64.dll is loaded into running apps; a reboot
  ; (or sign-out) is required for them to pick up the new TSF DLL.
  SetRebootFlag true

SectionEnd

; Optional section (can be disabled by the user)
Section "Start Menu Shortcuts"
  ; fix90（2026-12-28）：设为必装段（RO）。旧版是可选项，用户取消勾选后
  ; 快捷方式保持旧指向（WeaselDeployer/WeaselDictQuery），点开即"无法运行"。
  SectionIn RO
  SetShellVarContext all
  CreateDirectory "$SMPROGRAMS\$(DISPLAYNAME)"
  ; fix89：老安装留下的快捷方式可能仍指向已删除的 C++ exe（WeaselDeployer/WeaselDictQuery）。
  ; 先全部删掉再重建，保证每个条目都指向 Rust 版。
  Delete "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORSETTING).lnk"
  Delete "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORDICT).lnk"
  Delete "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORSYNC).lnk"
  Delete "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORDEPLOY).lnk"
  Delete "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORDICTMGR).lnk"
  Delete "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORQUERY).lnk"
  Delete "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORMAKEDICT).lnk"
  Delete "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFOREXPORT).lnk"
  CreateShortCut "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORMANUAL).lnk" "$INSTDIR\README.txt"
  ; 2026-11-16（回退）：四个独立入口恢复。
  Delete "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORDAMAO).lnk"
  CreateShortCut "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORDICTMGR).lnk" "$INSTDIR\dict_manager.exe"
  CreateShortCut "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORQUERY).lnk" "$INSTDIR\dict_query.exe"
  CreateShortCut "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORMAKEDICT).lnk" "$INSTDIR\make_dict.exe"
  CreateShortCut "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFOREXPORT).lnk" "$INSTDIR\make_dict.exe"
  ; 2026-11-16：删掉指向 WeaselUpdate.exe 的「源码更新」快捷方式。
  ; 该程序自 2026-11-12 定案起**不再随包分发**（会被远端换掉 rime.dll / weaselx64.dll，
  ; 是"装完变回旧件"的直接来源），但快捷方式一直留着 —— 点开就是"找不到文件"。
  CreateShortCut "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORSETTING).lnk" "$INSTDIR\weasel_deploy.exe" "" "$SYSDIR\shell32.dll" 21
  CreateShortCut "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORDICT).lnk" "$INSTDIR\weasel_deploy.exe" "/dict" "$SYSDIR\shell32.dll" 6
  CreateShortCut "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORSYNC).lnk" "$INSTDIR\weasel_deploy.exe" "/sync" "$SYSDIR\shell32.dll" 26
  CreateShortCut "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORDEPLOY).lnk" "$INSTDIR\weasel_deploy.exe" "/deploy" "$SYSDIR\shell32.dll" 144
  CreateShortCut "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORSERVER).lnk" "$INSTDIR\WeaselServer.exe" "" "$INSTDIR\WeaselServer.exe" 0
  CreateShortCut "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORUSERFOLDER).lnk" "$INSTDIR\WeaselServer.exe" "/userdir" "$SYSDIR\shell32.dll" 126
  CreateShortCut "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORAPPFOLDER).lnk" "$INSTDIR\WeaselServer.exe" "/weaseldir" "$SYSDIR\shell32.dll" 19
  CreateShortCut "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORSETUP).lnk" "$INSTDIR\register_rust_tsf.exe" "" "$SYSDIR\shell32.dll" 162
  CreateShortCut "$SMPROGRAMS\$(DISPLAYNAME)\$(LNKFORUNINSTALL).lnk" "$INSTDIR\uninstall.exe" "" "$INSTDIR\uninstall.exe" 0

SectionEnd

;--------------------------------

; Uninstaller

Section "Uninstall"

  ; 2026-12-06：异步 /quit + 按名兜底，旧 Rust 服务端不会把卸载器卡死。
  Exec '"$INSTDIR\WeaselServer.exe" /quit'
  nsExec::Exec 'taskkill /F /IM WeaselServer.exe'

  ; fix77：仅当旧版残留 WeaselSetup.exe 时才调用其反注册；新包不再分发它。
  IfFileExists "$INSTDIR\WeaselSetup.exe" 0 skip_cpp_unreg
  ExecWait '"$INSTDIR\WeaselSetup.exe" /u'
skip_cpp_unreg:
  Delete "$SYSDIR\weaselx64.dll"
  Delete "$SYSDIR\weasel.dll"
  Delete "$SYSDIR\weasel.ime"

  ; 2026-11-24：Rust TSF 反注册。
  ; 先用它自己的 DllUnregisterServer 清 profile，再删 CLSID 键兜底 ——
  ; 只动 {7C3D9E5A-...} 这一个，绝不碰现有的 {A3F4CDED-...}。
  nsExec::Exec '"$SYSDIR\regsvr32.exe" /u /s "$INSTDIR\weaselx64_rs.dll"'
  Pop $R9
  ${If} ${RunningX64}
    SetRegView 64
    DeleteRegKey HKLM "SOFTWARE\Classes\CLSID\{7C3D9E5A-4B21-4F8C-A6D0-1E2B3C4D5E6F}"
    SetRegView 32
  ${EndIf}

  ; 2026-11-16：对称移除右键菜单（HKCU，失败也不能阻断卸载）
  DeleteRegKey HKCU "Software\Classes\SystemFileAssociations\.yaml\shell\DamaoDict"

  ; Remove registry keys
  DeleteRegKey HKLM SOFTWARE\Rime
  DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Weasel"
  ; don't redirect on 64 bit system for auto run setting
  ${If} ${IsNativeARM64}
    SetRegView 64
  ${ElseIf} ${IsNativeAMD64}
    SetRegView 64
  ${Endif}
  DeleteRegValue HKLM "Software\Microsoft\Windows\CurrentVersion\Run" "WeaselServer"

  ; Remove files and uninstaller
  SetOutPath $TEMP
  Delete  "$INSTDIR\data\opencc\*.*"
  Delete  "$INSTDIR\data\*.*"
  Delete  "$INSTDIR\*.*"
  ; 888-fix15：删掉安装时生成的 AI 配置；模型/运行时目录 $INSTDIR\\ai 保留以便复用。
  Delete "$APPDATA\\Rime\\ai_complete.json"
  RMDir /r "$INSTDIR\data\lua"
  RMDir /r "$INSTDIR\data\bin"
  RMDir /r "$INSTDIR\data\fonts"
  RMDir /r "$INSTDIR\data\icons"
  RMDir  "$INSTDIR\data\opencc"
  RMDir  "$INSTDIR\data"
  RMDir  "$INSTDIR"
  SetShellVarContext all
  Delete  "$SMPROGRAMS\$(DISPLAYNAME)\*.*"
  RMDir  "$SMPROGRAMS\$(DISPLAYNAME)"

  ; Prompt reboot
  SetRebootFlag true

SectionEnd

; 2026-12-07：所有退出路径都恢复 WER UI 设置（静默只在安装期间生效）。
Function .onInstSuccess
  !insertmacro RestoreWerUi
FunctionEnd

Function .onInstFailed
  !insertmacro RestoreWerUi
FunctionEnd
