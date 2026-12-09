; 星图 StarChart · NSIS 安装包脚本（备用打包路径）
;
; 说明：
;   Tauri 官方 `pnpm tauri build` 的 NSIS 打包需要从 GitHub 下载 tauri 定制版 NSIS 与
;   nsis_tauri_utils 插件。在本机受限网络（GitHub 不可达）下，用本脚本 + 上游 NSIS 3.13
;   生成等价安装包：同样安装到 LOCALAPPDATA、创建快捷方式、写卸载项、支持 /S 静默安装。
;
; 构建方式见 scripts/build-installer.ps1。

Unicode true
SetCompressor /SOLID lzma
RequestExecutionLevel user

!include "MUI2.nsh"
!include "FileFunc.nsh"

!define PRODUCT_NAME "星图 StarChart"
!define PRODUCT_VERSION "0.2.0"
!define PRODUCT_PUBLISHER "StarChart"
!define PRODUCT_EXE "starchart.exe"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\StarChart"
!define APP_DIR "$LOCALAPPDATA\StarChart"

Name "${PRODUCT_NAME}"
BrandingText "${PRODUCT_NAME} ${PRODUCT_VERSION}"

Icon "..\..\src-tauri\icons\icon.ico"
UninstallIcon "..\..\src-tauri\icons\icon.ico"
!define MUI_ICON "..\..\src-tauri\icons\icon.ico"
!define MUI_UNICON "..\..\src-tauri\icons\icon.ico"
!define MUI_ABORTWARNING

InstallDir "${APP_DIR}"
OutFile "..\..\src-tauri\target\release\bundle\nsis\StarChart_${PRODUCT_VERSION}_x64-setup.exe"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"

Section "主程序" SEC_MAIN
  SetOutPath "$INSTDIR"
  File "..\..\src-tauri\target\release\${PRODUCT_EXE}"

  WriteUninstaller "$INSTDIR\uninstall.exe"

  CreateShortcut "$SMPROGRAMS\${PRODUCT_NAME}.lnk" "$INSTDIR\${PRODUCT_EXE}"
  CreateShortcut "$DESKTOP\${PRODUCT_NAME}.lnk" "$INSTDIR\${PRODUCT_EXE}"

  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${PRODUCT_NAME}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${PRODUCT_VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "${PRODUCT_PUBLISHER}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\${PRODUCT_EXE}"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "${UNINST_KEY}" "EstimatedSize" "$0"

  ; WebView2 运行时检查（Win11 自带；缺失时提示，不阻断安装）
  IfFileExists "$PROGRAMFILES64\Microsoft\EdgeWebView\Application\*" webview_ok
  IfFileExists "$PROGRAMFILES\Microsoft\EdgeWebView\Application\*" webview_ok
  IfFileExists "$LOCALAPPDATA\Microsoft\EdgeWebView\Application\*" webview_ok
  IfSilent webview_skip
  MessageBox MB_ICONEXCLAMATION|MB_OK "未检测到 Microsoft Edge WebView2 运行时。星图依赖它显示界面，请从微软官网安装 WebView2 Runtime 后再启动。"
webview_skip:
webview_ok:
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\${PRODUCT_EXE}"
  Delete "$INSTDIR\uninstall.exe"
  Delete "$DESKTOP\${PRODUCT_NAME}.lnk"
  Delete "$SMPROGRAMS\${PRODUCT_NAME}.lnk"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "${UNINST_KEY}"
SectionEnd
