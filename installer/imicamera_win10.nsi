; ImiCamera Viewer 64-bit Native Desktop Client Setup Script (NSIS 3 Unicode)
; Bundles Qt6 (PySide6) + libmpv-2.dll (FFmpeg + D3D11 H.265/4K GPU Decode) + go2rtc x64 + Python 3.12 x64
; Zero browser required, zero external runtime dependencies!

Unicode true

!include "MUI2.nsh"
!include "x64.nsh"
!include "FileFunc.nsh"

!ifndef APP_VERSION
  !define APP_VERSION "0.1.0"
!endif
!ifndef STAGE_DIR
  !define STAGE_DIR "../build/stage_win64"
!endif
!ifndef OUTPUT_EXE
  !define OUTPUT_EXE "../dist/CamDeck-0.1.0-Win10-x64-Setup.exe"
!endif

!define APP_NAME "CamDeck 监控台"
!define APP_EN_NAME "CamDeck 64-bit (Native Qt6 + libmpv)"
!define APP_PUBLISHER "CamDeck"
!define APP_REG_KEY "Software\CamDeck"
!define UNINSTALL_REG_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\CamDeck"
!define SM_FOLDER "CamDeck"

Name "${APP_NAME} ${APP_VERSION}"
OutFile "${OUTPUT_EXE}"
InstallDir "$LOCALAPPDATA\CamDeck"
InstallDirRegKey HKCU "${APP_REG_KEY}" "InstallDir"

; Per-user install: no UAC admin prompt required on Windows 10, install dir is writable
RequestExecutionLevel user
SetCompressor /SOLID lzma
ShowInstDetails show
ShowUninstDetails show

VIProductVersion "${APP_VERSION}.0"
VIAddVersionKey "ProductName" "${APP_EN_NAME}"
VIAddVersionKey "FileDescription" "CamDeck Native 64-bit Desktop Monitor for Xiaomi/Imilab Cameras (Qt6 + libmpv H.265/4K)"
VIAddVersionKey "FileVersion" "${APP_VERSION}"
VIAddVersionKey "ProductVersion" "${APP_VERSION}"
VIAddVersionKey "CompanyName" "${APP_PUBLISHER}"
VIAddVersionKey "LegalCopyright" "CamDeck Contributors (MIT)"

!define MUI_ABORTWARNING
!define MUI_ICON "${STAGE_DIR}/assets/app.ico"
!define MUI_UNICON "${STAGE_DIR}/assets/app.ico"

!define MUI_WELCOMEPAGE_TITLE "欢迎安装 ${APP_NAME} v${APP_VERSION}"
!define MUI_WELCOMEPAGE_TEXT "CamDeck 是纯原生 64 位 Windows 10 / 11 多路监控工作站：$\r$\n$\r$\n• 原生 Qt6 界面 + 64 位 libmpv (D3D11 GPU 硬件解码)$\r$\n• 静音状态自动跳过音频解码 (aid=no)，多路同屏 CPU / 内存占用极低$\r$\n• 升级内置 go2rtc v1.10.0（修复小米 CS2 110 秒缓冲溢出断联）$\r$\n• 零外部依赖、免管理员权限，自动继承旧版 ImiCamera 账号与配置$\r$\n$\r$\n点击「下一步」继续。"

!define MUI_FINISHPAGE_TITLE "安装完成"
!define MUI_FINISHPAGE_TEXT "${APP_NAME} 已成功安装到您的电脑。$\r$\n$\r$\n如之前已登录小米账号，启动后将自动加载您的摄像机列表。"
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION "LaunchApp"
!define MUI_FINISHPAGE_RUN_TEXT "立即启动 CamDeck"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "SimpChinese"

!macro StopRunningApp TARGET_DIR
  DetailPrint "正在检查并停止运行中的 CamDeck 进程..."
  nsExec::ExecToLog `powershell.exe -NoProfile -NonInteractive -WindowStyle Hidden -Command "try { Invoke-RestMethod -Method Post -Uri http://127.0.0.1:8787/api/shutdown -TimeoutSec 1 | Out-Null; Start-Sleep -Milliseconds 300 } catch {}; $$dir = ('${TARGET_DIR}').TrimEnd('\') + '\'; if ($$dir.Length -gt 1) { for ($$i=0; $$i -lt 5; $$i++) { $$procs = @(Get-CimInstance Win32_Process | Where-Object { $$_.ExecutablePath -and $$_.ExecutablePath.StartsWith($$dir, [System.StringComparison]::OrdinalIgnoreCase) }); if ($$procs.Count -eq 0) { break }; $$procs | ForEach-Object { Stop-Process -Id $$_.ProcessId -Force -ErrorAction SilentlyContinue }; Start-Sleep -Milliseconds 250 } }"`
  Sleep 400
!macroend

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_OK|MB_ICONSTOP "本安装包仅支持 64 位 Windows 10 / 11 系统。检测到当前系统为 32 位，安装将退出。"
    Abort
  ${EndIf}
FunctionEnd

Function LaunchApp
  SetOutPath "$INSTDIR"
  Exec '"$INSTDIR\runtime\python\pythonw.exe" "$INSTDIR\desktop_app.py"'
FunctionEnd

Section "核心原生程序与 4K H.265 解码引擎 (必选)" SecCore
  SectionIn RO

  !insertmacro StopRunningApp "$INSTDIR"

  ; Clean old runtime and bin before installing new version so no stale DLLs remain
  RMDir /r "$INSTDIR\runtime"
  RMDir /r "$INSTDIR\bin"

  SetOutPath "$INSTDIR"
  File "${STAGE_DIR}/desktop_app.py"
  File "${STAGE_DIR}/mpv_player.py"
  File "${STAGE_DIR}/server.py"
  File "${STAGE_DIR}/micloud.py"
  File "${STAGE_DIR}/stop_service.py"
  File "${STAGE_DIR}/device_profiles.json"
  File "${STAGE_DIR}/start_win.bat"
  File "${STAGE_DIR}/README.md"
  File "${STAGE_DIR}/LICENSE"
  File "${STAGE_DIR}/THIRD_PARTY_NOTICES.txt"

  SetOutPath "$INSTDIR\static"
  File /r "${STAGE_DIR}/static/*"

  SetOutPath "$INSTDIR\bin"
  File /r "${STAGE_DIR}/bin/*"

  SetOutPath "$INSTDIR\assets"
  File /r "${STAGE_DIR}/assets/*"

  SetOutPath "$INSTDIR\camdeck_ui"
  File /nonfatal /r "${STAGE_DIR}/camdeck_ui/*"

  SetOutPath "$INSTDIR\runtime"
  File /r "${STAGE_DIR}/runtime/*"

  ; Seamlessly migrate legacy ImiCameraViewer credentials if present and CamDeck has no config yet
  IfFileExists "$INSTDIR\config.json" skip_migrate
    IfFileExists "$LOCALAPPDATA\ImiCameraViewer\config.json" 0 skip_migrate
      DetailPrint "正在从旧版 ImiCameraViewer 迁移小米账号配置..."
      CopyFiles /SILENT "$LOCALAPPDATA\ImiCameraViewer\config.json" "$INSTDIR\config.json"
      CopyFiles /SILENT "$LOCALAPPDATA\ImiCameraViewer\go2rtc.yaml" "$INSTDIR\go2rtc.yaml"
  skip_migrate:

  ; Start Menu shortcuts
  CreateDirectory "$SMPROGRAMS\${SM_FOLDER}"
  SetOutPath "$INSTDIR"
  CreateShortcut "$SMPROGRAMS\${SM_FOLDER}\CamDeck.lnk" \
    "$INSTDIR\runtime\python\pythonw.exe" \
    '"$INSTDIR\desktop_app.py"' \
    "$INSTDIR\assets\app.ico" 0
  CreateShortcut "$SMPROGRAMS\${SM_FOLDER}\CamDeck（调试终端）.lnk" \
    "$INSTDIR\start_win.bat" \
    "" \
    "$INSTDIR\assets\app.ico" 0
  CreateShortcut "$SMPROGRAMS\${SM_FOLDER}\卸载 CamDeck.lnk" \
    "$INSTDIR\Uninstall.exe" \
    "" \
    "$INSTDIR\Uninstall.exe" 0

  WriteUninstaller "$INSTDIR\Uninstall.exe"

  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0

  WriteRegStr HKCU "${APP_REG_KEY}" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${APP_REG_KEY}" "Version" "${APP_VERSION}"

  WriteRegStr HKCU "${UNINSTALL_REG_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${UNINSTALL_REG_KEY}" "DisplayVersion" "${APP_VERSION}"
  WriteRegStr HKCU "${UNINSTALL_REG_KEY}" "Publisher" "${APP_PUBLISHER}"
  WriteRegStr HKCU "${UNINSTALL_REG_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_REG_KEY}" "DisplayIcon" "$INSTDIR\assets\app.ico"
  WriteRegStr HKCU "${UNINSTALL_REG_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL_REG_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINSTALL_REG_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_REG_KEY}" "NoRepair" 1
  WriteRegDWORD HKCU "${UNINSTALL_REG_KEY}" "EstimatedSize" "$0"
SectionEnd

Section "创建桌面快捷方式" SecDesktop
  SetOutPath "$INSTDIR"
  CreateShortcut "$DESKTOP\CamDeck.lnk" \
    "$INSTDIR\runtime\python\pythonw.exe" \
    '"$INSTDIR\desktop_app.py"' \
    "$INSTDIR\assets\app.ico" 0
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecCore} "安装原生 64 位 CamDeck 监控台、libmpv (4K H.265 GPU 硬解)、go2rtc v1.10.0 流引擎与内置 Python 运行时。"
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} "在 Windows 桌面创建「CamDeck」图标，双击直接打开原生桌面窗口。"
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Section "Uninstall"
  !insertmacro StopRunningApp "$INSTDIR"

  Delete "$DESKTOP\CamDeck.lnk"
  RMDir /r "$SMPROGRAMS\${SM_FOLDER}"

  Delete "$INSTDIR\desktop_app.py"
  Delete "$INSTDIR\mpv_player.py"
  Delete "$INSTDIR\server.py"
  Delete "$INSTDIR\micloud.py"
  Delete "$INSTDIR\stop_service.py"
  Delete "$INSTDIR\device_profiles.json"
  Delete "$INSTDIR\start_win.bat"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\THIRD_PARTY_NOTICES.txt"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir /r "$INSTDIR\static"
  RMDir /r "$INSTDIR\bin"
  RMDir /r "$INSTDIR\assets"
  RMDir /r "$INSTDIR\camdeck_ui"
  RMDir /r "$INSTDIR\runtime"
  RMDir /r "$INSTDIR\__pycache__"

  IfSilent keep_data
  MessageBox MB_YESNO|MB_ICONQUESTION "是否同时删除本地账号配置、已保存的截图和录像文件？$\r$\n$\r$\n点击「否」将保留 snapshots / recordings 文件夹。" IDNO keep_data
    Delete "$INSTDIR\config.json"
    Delete "$INSTDIR\go2rtc.yaml"
    RMDir /r "$INSTDIR\snapshots"
    RMDir /r "$INSTDIR\recordings"
    RMDir /r "$INSTDIR\app_profile"
    RMDir /r "$INSTDIR\logs"
    RMDir "$INSTDIR"
    Goto done_data

  keep_data:
    RMDir "$INSTDIR"

  done_data:
  DeleteRegKey HKCU "${UNINSTALL_REG_KEY}"
  DeleteRegKey HKCU "${APP_REG_KEY}"
SectionEnd
