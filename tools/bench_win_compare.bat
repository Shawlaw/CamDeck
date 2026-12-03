@echo off
chcp 65001 >nul
echo 正在启动 CamDeck vs 原版创米 Windows 性能实测对比工具...
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0bench_win_compare.ps1"
echo.
pause
