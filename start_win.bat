@echo off
setlocal enabledelayedexpansion
chcp 65001 >nul
cd /d "%~dp0"
if exist "%~dp0runtime\python\python.exe" (
    "%~dp0runtime\python\python.exe" "%~dp0desktop_app.py" %*
    exit /b !errorlevel!
)
where python >nul 2>nul
if !errorlevel! neq 0 (
    echo [错误] 未检测到内置或系统 Python 3，请运行 Windows 安装包。
    pause
    exit /b 1
)
python "%~dp0desktop_app.py" %*
set "APP_RC=!errorlevel!"
if !APP_RC! neq 0 pause
exit /b !APP_RC!
