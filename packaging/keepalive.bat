@echo off
rem 五笔98 · 服务端保活检查（由计划任务「五笔98-服务保活」每 2 分钟调用）
rem 只做一件事：WeaselServer 不在就把它拉起来。
rem 为什么要它：服务端被 TSF 判定不可用时会退出，下一次按键才冷启动拉起，
rem 那一下要重读词库/建会话，就是「前几个字特别慢」的来源。
setlocal
tasklist /FI "IMAGENAME eq WeaselServer.exe" 2>nul | find /i "WeaselServer.exe" >nul
if not errorlevel 1 exit /b 0
cd /d "C:/Program Files/Rime/weasel-1.0.0"
start "" WeaselServer.exe
exit /b 0
