; LittleLaw 3.0.0 Windows 安装器(NSIS + MUI2)。
;
; 输入:cmake --install 产出的 staging 目录(布局与 CI qt-windows 一致):
;   <STAGING_DIR>\littlelaw-qt.exe   主程序
;   <STAGING_DIR>\llcore.dll         Rust 内核
;   <STAGING_DIR>\Qt6*.dll           windeployqt 部署的 Qt 运行时
;   <STAGING_DIR>\platforms\*.dll    Qt 平台插件(qwindows 等)
; 即 CI 的 staging/littlelaw-qt-windows-x64/bin。
;
; 编译(在仓库根或任意目录,路径用绝对/相对均可):
;   makensis /DSTAGING_DIR=staging\littlelaw-qt-windows-x64\bin ^
;            /DOUTFILE=LittleLaw-3.0.0-windows-x64-setup.exe ^
;            native\qt\packaging\littlelaw.nsi
; 不传参时的默认值见下方 !ifndef(相对本脚本位置推导)。
; 图标取 native/qt/resources/app_icon.ico(生成物,cmake 配置时由
; decode_icons.sh 解码;干净 checkout 上先跑一次 cmake 配置或
; bash native/qt/decode_icons.sh,否则 makensis 报图标缺失)。
;
; 安装行为:
;   - 引导式安装(欢迎/选目录/进度/完成页可立即启动),装到
;     %ProgramFiles%\LittleLaw,需管理员权限(RequestExecutionLevel admin)。
;   - 开始菜单「LittleLaw」文件夹(主程序 + 卸载),桌面快捷方式。
;   - 控制面板「应用」注册卸载项(HKLM ...\Uninstall\LittleLaw),
;     含版本/发布者/预估大小;卸载删程序文件、快捷方式与注册项,
;     不删用户数据(%AppData% 下的身份/消息库,重装可延续)。
;   - 支持静默:/S(默认目录)与 /S /D=C:\path(指定目录,须放最后)。
;   - 升级:直接覆盖安装;安装前若旧版正在运行会提示先关闭
;     (FindWindow 检测,静默模式下跳过提示、文件占用会使复制失败)。
;
; 签名边界(如实):本安装器未做 Authenticode 代码签名,Windows
; SmartScreen 首次运行可能拦截,需选「更多信息 -> 仍要运行」。
; 正式分发前应以代码签名证书对 setup.exe 与 littlelaw-qt.exe 签名。
;
; 未验证:编写环境无 makensis,本脚本未真编译。首次在 Windows/CI
; 上编译时按报错修正(重点:STAGING_DIR 路径、图标、MUI 语言文件)。

Unicode True

!define APP_NAME        "LittleLaw"
; 版本可由 makensis /DAPP_VERSION=x.y.z /DAPP_VERSION_4=x.y.z.0
; 传入(CMake install 阶段按 project VERSION 传);默认值与
; native/qt/CMakeLists.txt 的 project VERSION 同步维护。
!ifndef APP_VERSION
  !define APP_VERSION   "3.1.6"
!endif
!ifndef APP_VERSION_4
  !define APP_VERSION_4 "3.1.6.0"
!endif
!define APP_PUBLISHER   "LittleLaw"
!define APP_EXE         "littlelaw-qt.exe"
!define APP_REG_KEY     "Software\Microsoft\Windows\CurrentVersion\Uninstall\LittleLaw"
!define APP_DIR_NAME    "LittleLaw"

; staging 默认:仓库根 staging/littlelaw-qt-windows-x64/bin
; (本脚本在 native/qt/packaging,向上三级到仓库根)。
!ifndef STAGING_DIR
  !define STAGING_DIR "..\..\..\staging\littlelaw-qt-windows-x64\bin"
!endif
!ifndef OUTFILE
  !define OUTFILE "LittleLaw-${APP_VERSION}-windows-x64-setup.exe"
!endif
!ifndef ICON_FILE
  !define ICON_FILE "..\resources\app_icon.ico"
!endif

; 编译期硬校验:staging 不完整就直接失败,不产出装了跑不起来的包。
!if /FileExists "${STAGING_DIR}\${APP_EXE}"
!else
  !error "staging 缺 ${APP_EXE}:${STAGING_DIR}(先 cmake --install 组装 staging,再传 /DSTAGING_DIR=...)"
!endif
!if /FileExists "${STAGING_DIR}\llcore.dll"
!else
  !error "staging 缺 llcore.dll:${STAGING_DIR}(cmake install 规则应随包复制内核库)"
!endif
!if /FileExists "${STAGING_DIR}\platforms\qwindows.dll"
!else
  !error "staging 缺 platforms\qwindows.dll:${STAGING_DIR}(windeployqt 未部署 Qt 平台插件)"
!endif
!if /FileExists "${ICON_FILE}"
!else
  !error "缺安装器图标 ${ICON_FILE}(先跑 bash native/qt/decode_icons.sh 解码生成)"
!endif

Name "${APP_NAME} ${APP_VERSION}"
OutFile "${OUTFILE}"
InstallDir "$PROGRAMFILES64\${APP_DIR_NAME}"
InstallDirRegKey HKLM "Software\${APP_NAME}" "InstallDir"
RequestExecutionLevel admin
SetCompressor /SOLID lzma
BrandingText "${APP_NAME} ${APP_VERSION}"

; exe 版本资源(资源管理器属性页 / SmartScreen 展示)。
VIProductVersion "${APP_VERSION_4}"
VIAddVersionKey "ProductName"     "${APP_NAME}"
VIAddVersionKey "ProductVersion"  "${APP_VERSION}"
VIAddVersionKey "FileVersion"     "${APP_VERSION_4}"
VIAddVersionKey "FileDescription" "${APP_NAME} 安装程序"
VIAddVersionKey "CompanyName"     "${APP_PUBLISHER}"
VIAddVersionKey "LegalCopyright"  "${APP_PUBLISHER}"

!include "MUI2.nsh"
!include "FileFunc.nsh"  ; ${GetSize} 算 EstimatedSize

!define MUI_ICON   "${ICON_FILE}"
!define MUI_UNICON "${ICON_FILE}"
!define MUI_ABORTWARNING
; 完成页勾选「运行 LittleLaw」。
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP_EXE}"
!define MUI_FINISHPAGE_RUN_TEXT "运行 ${APP_NAME}"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_UNPAGE_FINISH

!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"

; 安装前检测旧版运行中:窗口标题含 LittleLaw 的顶层窗口。
; 找不到确切类名(Qt 窗口类随版本变),只按标题粗检,提示用户手动关;
; 检不到也不阻断,文件被占用时 NSIS 复制会报错并可重试。
Function .onInit
  SetShellVarContext all
  FindWindow $0 "" "LittleLaw"
  StrCmp $0 0 done
  IfSilent done
  MessageBox MB_OKCANCEL|MB_ICONEXCLAMATION \
    "检测到 ${APP_NAME} 可能正在运行。继续安装前请先关闭它,否则文件会被占用。$\n$\n点「确定」继续(已关闭),点「取消」退出安装。" \
    IDOK done
  Abort
  done:
FunctionEnd


; 清除旧 Flutter 版(2.6.x,Inno per-user 装在
; %LOCALAPPDATA%\Programs\LittleLaw,exe 名 littlelaw.exe,与新版
; 同名同图标快捷方式并存会让人打开旧版)。数据目录不动。
Function RemoveLegacyFlutter
  IfFileExists "$LOCALAPPDATA\Programs\LittleLaw\flutter_windows.dll" 0 legacy_done
  DetailPrint "检测到旧版 LittleLaw(Flutter),正在移除..."
  nsExec::ExecToLog 'taskkill /IM littlelaw.exe /F'
  Sleep 500
  IfFileExists "$LOCALAPPDATA\Programs\LittleLaw\unins000.exe" 0 +2
    ExecWait '"$LOCALAPPDATA\Programs\LittleLaw\unins000.exe" /SILENT /SUPPRESSMSGBOXES /NORESTART'
  IfFileExists "$LOCALAPPDATA\Programs\LittleLaw\LittleLaw.Uninstall.exe" 0 +2
    ExecWait '"$LOCALAPPDATA\Programs\LittleLaw\LittleLaw.Uninstall.exe" /S'
  RMDir /r "$LOCALAPPDATA\Programs\LittleLaw"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\{B3E0A62C-61C5-4E6A-9A2F-7D9E44D8C101}_is1"
  SetShellVarContext current
  Delete "$DESKTOP\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
  RMDir "$SMPROGRAMS\${APP_NAME}"
  SetShellVarContext all
  legacy_done:
  Delete "$INSTDIR\flutter_windows.dll"
  Delete "$INSTDIR\littlelaw.exe"
  RMDir /r "$INSTDIR\data"
FunctionEnd

Section "安装 ${APP_NAME}" SecMain
  SectionIn RO
  SetShellVarContext all
  Call RemoveLegacyFlutter
  SetOutPath "$INSTDIR"

  ; staging 全部内容平铺进安装目录(exe/dll/platforms 子目录)。
  File /r "${STAGING_DIR}\*.*"

  ; 卸载器 + 注册表(控制面板卸载项)。
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr HKLM "Software\${APP_NAME}" "InstallDir" "$INSTDIR"
  WriteRegStr HKLM "${APP_REG_KEY}" "DisplayName"     "${APP_NAME}"
  WriteRegStr HKLM "${APP_REG_KEY}" "DisplayVersion"  "${APP_VERSION}"
  WriteRegStr HKLM "${APP_REG_KEY}" "Publisher"       "${APP_PUBLISHER}"
  WriteRegStr HKLM "${APP_REG_KEY}" "DisplayIcon"     "$INSTDIR\${APP_EXE},0"
  WriteRegStr HKLM "${APP_REG_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "${APP_REG_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKLM "${APP_REG_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKLM "${APP_REG_KEY}" "NoModify" 1
  WriteRegDWORD HKLM "${APP_REG_KEY}" "NoRepair" 1
  ; 预估大小(KB):staging 实际大小编译期未知,运行时算安装目录。
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKLM "${APP_REG_KEY}" "EstimatedSize" "$0"

  ; 开始菜单 + 桌面快捷方式(全用户)。
  CreateDirectory "$SMPROGRAMS\${APP_NAME}"
  CreateShortCut "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk" \
    "$INSTDIR\${APP_EXE}" "" "$INSTDIR\${APP_EXE}" 0
  CreateShortCut "$SMPROGRAMS\${APP_NAME}\卸载 ${APP_NAME}.lnk" \
    "$INSTDIR\Uninstall.exe" "" "$INSTDIR\Uninstall.exe" 0
  CreateShortCut "$DESKTOP\${APP_NAME}.lnk" \
    "$INSTDIR\${APP_EXE}" "" "$INSTDIR\${APP_EXE}" 0
SectionEnd

Section "Uninstall"
  SetShellVarContext all

  ; 先删快捷方式与注册项,再删程序文件。
  Delete "$DESKTOP\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\卸载 ${APP_NAME}.lnk"
  RMDir "$SMPROGRAMS\${APP_NAME}"

  DeleteRegKey HKLM "${APP_REG_KEY}"
  DeleteRegKey HKLM "Software\${APP_NAME}"

  ; 程序目录整体删除(含 platforms 子目录与卸载器自身);
  ; 用户数据在 %AppData%\LittleLaw,不在此目录,不删。
  RMDir /r "$INSTDIR"
SectionEnd
