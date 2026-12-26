@echo off
setlocal enabledelayedexpansion
chcp 936 >nul 2>&1
title 五文件一致性校验 - 安装后检查

rem 2026-11-21 修复：自动定位安装目录。以前脚本只校验自身所在目录，
rem 用户在桌面「01-安装包」目录双击时那里没有五个核心文件，误报 5 个 FAIL。
rem 现在优先从注册表读真实安装目录，找不到再用脚本所在目录。
set "TARGET="
for /f "tokens=2,*" %%A in ('reg query "HKLM\SOFTWARE\WOW6432Node\Rime\Weasel" /v WeaselRoot 2^>nul') do set "TARGET=%%B"
if not defined TARGET (
  for /f "tokens=2,*" %%A in ('reg query "HKLM\SOFTWARE\Rime\Weasel" /v WeaselRoot 2^>nul') do set "TARGET=%%B"
)
if not defined TARGET set "TARGET=%~dp0"
if "%TARGET:~-1%"=="\" set "TARGET=%TARGET:~0,-1%"

echo ============================================
echo   五文件一致性校验（安装后检查）
echo ============================================
echo   校验目录: %TARGET%
echo.
if not exist "%TARGET%\CORE_FILES.md5" (
  echo [FAIL] %TARGET% 下找不到 CORE_FILES.md5 快照文件
  echo        说明安装未完成，请用管理员身份重新运行安装包。
  goto end
)
set /a FAILCNT=0
set /a OKCNT=0
for /f "usebackq eol=# tokens=1,*" %%A in ("%TARGET%\CORE_FILES.md5") do (
  set WANT=%%A
  set NAME=%%B
  set NAME=!NAME: =!
  rem 2026-12-09 fix: CORE_FILES.md5 uses GNU md5sum binary format
  rem (hash SPACE-star file). The star marks binary mode, not part of
  rem the filename; certutil rejects wildcards, so strip it first.
  if "!NAME:~0,1!"=="*" set NAME=!NAME:~1!
  if not exist "%TARGET%\!NAME!" (
    echo [FAIL] !NAME! 在安装目录里不存在
    set /a FAILCNT+=1
  ) else (
    set GOT=
    for /f "delims=" %%H in ('certutil -hashfile "%TARGET%\!NAME!" MD5 2^>nul ^| findstr /r /c:"^[0-9a-fA-F][0-9a-fA-F]*$"') do set GOT=%%H
    set GOT=!GOT: =!
    if /i "!GOT!"=="!WANT!" (
      echo [ OK ] !NAME!  一致 ^(!GOT!^)
      set /a OKCNT+=1
    ) else (
      echo [FAIL] !NAME!  哈希与快照不一致
      echo        实际 = !GOT!
      echo        应为 = !WANT!
      set /a FAILCNT+=1
    )
  )
)
echo --------------------------------------------
if %FAILCNT% == 0 (
  echo   全部 %OKCNT% 个核心文件一致，输入法可以正常使用。
  echo   若刚装完，记得重启一次让 DLL 重新加载。
) else (
  echo   共 %FAILCNT% 个核心文件未替换成功，功能可能静默失效。
  echo   请右键安装包用管理员身份重装，装完重启再校验。
)
echo --------------------------------------------
:end
pause
