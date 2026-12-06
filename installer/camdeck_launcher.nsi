; CamDeck Portable Native GUI Launcher Stub (NSIS 3 Unicode)
; Zero console window, embeds assets/app.ico, checks full extraction before launching pythonw.exe.

Unicode true

!ifndef APP_VERSION
  !define APP_VERSION "0.4.3"
!endif
!ifndef TARGET_ARCH
  !define TARGET_ARCH "x64"
!endif
!ifndef ICON_PATH
  !define ICON_PATH "../assets/app.ico"
!endif
!ifndef OUTPUT_EXE
  !define OUTPUT_EXE "../build/CamDeck.exe"
!endif

Name "CamDeck"
OutFile "${OUTPUT_EXE}"
Icon "${ICON_PATH}"
RequestExecutionLevel user
SilentInstall silent
AutoCloseWindow true
CRCCheck off

VIProductVersion "${APP_VERSION}.0"
VIAddVersionKey "ProductName" "CamDeck"
VIAddVersionKey "FileDescription" "CamDeck 监控台启动器 (${TARGET_ARCH})"
VIAddVersionKey "FileVersion" "${APP_VERSION}"
VIAddVersionKey "ProductVersion" "${APP_VERSION}"
VIAddVersionKey "CompanyName" "CamDeck"
VIAddVersionKey "LegalCopyright" "CamDeck Contributors (MIT)"

Section ""
  IfFileExists "$EXEDIR\runtime\python\pythonw.exe" check_app
    MessageBox MB_OK|MB_ICONSTOP "找不到内置运行环境（runtime\python\pythonw.exe）。$\r$\n$\r$\n请先将整个压缩包完整解压到普通文件夹中，再双击运行 CamDeck.exe。"
    Abort

  check_app:
  IfFileExists "$EXEDIR\desktop_app.py" do_launch
    MessageBox MB_OK|MB_ICONSTOP "找不到主程序文件（desktop_app.py）。$\r$\n$\r$\n请确认压缩包已完整解压，不要单独移动 CamDeck.exe。"
    Abort

  do_launch:
  SetOutPath "$EXEDIR"
  Exec '"$EXEDIR\runtime\python\pythonw.exe" "$EXEDIR\desktop_app.py"'
SectionEnd
