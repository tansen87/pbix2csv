; pbix2csv 安装包.
;
; 按当前用户装, 不要 UAC —— 应用内的"下载并安装"才能直接把这个安装器拉起来,
; 静默(`/S`)时也没有提权弹窗. 目录写进 HKCU, 升级时 `InstallDirRegKey` 会指回原处,
; 所以覆盖安装就是原地升级.
Unicode true
!include "MUI2.nsh"

!ifndef VERSION
  !define VERSION "0.0.0"
!endif

Name "pbix2csv"
OutFile "pbix2csv_${VERSION}_x64-setup.exe"
InstallDir "$LOCALAPPDATA\Programs\pbix2csv"
InstallDirRegKey HKCU "Software\pbix2csv" "InstallDir"
RequestExecutionLevel user
SetCompressor /SOLID lzma

!define MUI_ABORTWARNING
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; 静默安装是应用内更新调起来的, 那时旧进程可能还占着 exe.
; 先让它退场再覆盖, 否则 File 会失败留下一个半装状态.
Function .onInit
  IfSilent kill_old
  Goto done

  kill_old:
    nsExec::Exec 'taskkill /IM pbix2csv-gui.exe /F'
    Pop $0
    Sleep 800

  done:
FunctionEnd

Section "Install"
  SetShellVarContext current
  SetOutPath "$INSTDIR"
  File "..\target\release\pbix2csv-gui.exe"

  WriteUninstaller "$INSTDIR\uninstall.exe"

  CreateDirectory "$SMPROGRAMS\pbix2csv"
  CreateShortcut "$SMPROGRAMS\pbix2csv\pbix2csv.lnk" "$INSTDIR\pbix2csv-gui.exe"

  WriteRegStr HKCU "Software\pbix2csv" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\pbix2csv" "DisplayName" "pbix2csv"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\pbix2csv" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\pbix2csv" "Publisher" "tansen87"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\pbix2csv" "DisplayIcon" "$INSTDIR\pbix2csv-gui.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\pbix2csv" "UninstallString" "$INSTDIR\uninstall.exe"

  ; 静默安装是应用内更新发起的, 装完直接把新版本拉起来, 用户不用再去开始菜单找
  IfSilent relaunch
  Goto installed

  relaunch:
    Exec '"$INSTDIR\pbix2csv-gui.exe"'

  installed:
SectionEnd

Section "Uninstall"
  SetShellVarContext current
  Delete "$SMPROGRAMS\pbix2csv\pbix2csv.lnk"
  RMDir "$SMPROGRAMS\pbix2csv"
  ; 下载下来的安装包只是缓存; %APPDATA%\pbix2csv\settings.json 是用户设置, 留着
  RMDir /r "$LOCALAPPDATA\pbix2csv\updates"
  Delete "$INSTDIR\pbix2csv-gui.exe"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\pbix2csv"
  DeleteRegKey HKCU "Software\pbix2csv"
SectionEnd