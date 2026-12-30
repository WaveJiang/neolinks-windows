Unicode true
RequestExecutionLevel user
SetCompressor /SOLID zlib
!include "MUI2.nsh"
!include "x64.nsh"

!define APP "NeoLinks"
!define HOME "$LOCALAPPDATA\Programs\NeoLinks Windows"
!define REGKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\NeoLinksWindows"
!define SITE "https://wavejiang.github.io/neolinks-windows/"
!define PAYLOAD "..\target\installer"
!ifdef SIGN_CERT
  !uninstfinalize '"${SIGN_PWSH}" -NoProfile -NonInteractive -File "${SIGN_SCRIPT}" -SignTool "${SIGN_TOOL}" -CertificateThumbprint ${SIGN_CERT} -Path "%1"' = 0
!endif
Name "${APP}"
OutFile "${PAYLOAD}\NeoLinks-Windows-Setup-x64-${VERSION}.exe"
InstallDir "${HOME}"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${APP}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileVersion" "${VERSION}.0"
VIAddVersionKey "FileDescription" "NeoLinks Setup"
VIAddVersionKey "LegalCopyright" "Copyright (c) 2026 WaveJiang"

!define MUI_ICON "..\target\installer\viewer.ico"
!define MUI_UNICON "..\target\installer\viewer.ico"
!define MUI_WELCOMEPAGE_TEXT "$(Welcome)"
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\NeoLinks.exe"
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_UNPAGE_FINISH
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "SimpChinese"

LangString Welcome ${LANG_ENGLISH} "Install NeoLinks for the current user and add a Start menu shortcut.$\r$\n$\r$\nYour default photo app and saved preferences will stay the same.$\r$\n$\r$\nClose NeoLinks before continuing.$\r$\n$\r$\n$INSTDIR"
LangString Welcome ${LANG_SIMPCHINESE} "将为当前用户安装 NeoLinks，并在开始菜单添加快捷方式。$\r$\n$\r$\n安装不会更改默认看图应用，也不会重置已保存的偏好。$\r$\n$\r$\n请先关闭正在运行的 NeoLinks，再继续安装。$\r$\n$\r$\n$INSTDIR"
LangString WrongArch ${LANG_ENGLISH} "This build requires 64-bit Windows."
LangString WrongArch ${LANG_SIMPCHINESE} "此版本需要 64 位 Windows。"
LangString CloseApp ${LANG_ENGLISH} "Close NeoLinks and try again."
LangString CloseApp ${LANG_SIMPCHINESE} "请先关闭 NeoLinks，然后重试。"
LangString InUse ${LANG_ENGLISH} "The installation folder already contains files from another installation. Check the folder before continuing."
LangString InUse ${LANG_SIMPCHINESE} "安装目录已有其他文件，请先检查该目录。"

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_OK|MB_ICONSTOP "$(WrongArch)" /SD IDOK
    Abort
  ${EndIf}
  SetRegView 64
  SetShellVarContext current
  StrCpy $INSTDIR "${HOME}"
  ReadRegStr $0 HKCU "${REGKEY}" "InstallLocation"
  StrCmp $0 "$INSTDIR" ready
  IfFileExists "$INSTDIR\NeoLinks.exe" occupied
  IfFileExists "$INSTDIR\Uninstall-NeoLinks.exe" occupied
  IfFileExists "$INSTDIR\LICENSE" occupied
  IfFileExists "$INSTDIR\BRAND.md" occupied
  IfFileExists "$INSTDIR\THIRD_PARTY_NOTICES.txt" occupied
  IfFileExists "$INSTDIR\INSTALLER_NOTICES.txt" occupied
  IfFileExists "$SMPROGRAMS\${APP}.lnk" occupied ready
  occupied:
  MessageBox MB_OK|MB_ICONSTOP "$(InUse)$\r$\n$INSTDIR" /SD IDOK
  Abort
  ready:
FunctionEnd

Function un.onInit
  SetRegView 64
  SetShellVarContext current
  StrCmp $INSTDIR "${HOME}" +2
  Abort
FunctionEnd

Section "NeoLinks"
  SetOutPath "$INSTDIR"
  SetOverwrite on
  File "${PAYLOAD}\NeoLinks.exe"
  File "${PAYLOAD}\LICENSE"
  File "${PAYLOAD}\BRAND.md"
  File "${PAYLOAD}\THIRD_PARTY_NOTICES.txt"
  File /oname=INSTALLER_NOTICES.txt "THIRD_PARTY_NOTICES.txt"
  WriteUninstaller "$INSTDIR\Uninstall-NeoLinks.exe"
  ReadRegStr $0 HKCU "${REGKEY}" "InstallLocation"
  StrCmp $0 "$INSTDIR" 0 +2
  Delete "$SMPROGRAMS\NeoLinks Windows.lnk"
  CreateShortcut "$SMPROGRAMS\${APP}.lnk" "$INSTDIR\NeoLinks.exe"
  WriteRegStr HKCU "${REGKEY}" "DisplayName" "${APP}"
  WriteRegStr HKCU "${REGKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${REGKEY}" "Publisher" "WaveJiang"
  WriteRegStr HKCU "${REGKEY}" "URLInfoAbout" "${SITE}"
  WriteRegStr HKCU "${REGKEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${REGKEY}" "DisplayIcon" "$INSTDIR\NeoLinks.exe"
  WriteRegStr HKCU "${REGKEY}" "UninstallString" '"$INSTDIR\Uninstall-NeoLinks.exe"'
  WriteRegStr HKCU "${REGKEY}" "QuietUninstallString" '"$INSTDIR\Uninstall-NeoLinks.exe" /S'
  WriteRegDWORD HKCU "${REGKEY}" "NoModify" 1
  WriteRegDWORD HKCU "${REGKEY}" "NoRepair" 1
SectionEnd

Section "Uninstall"
  SetOutPath "$TEMP"
  ClearErrors
  Delete "$INSTDIR\NeoLinks.exe"
  IfErrors 0 +3
  MessageBox MB_OK|MB_ICONSTOP "$(CloseApp)" /SD IDOK
  Abort
  Delete "$SMPROGRAMS\${APP}.lnk"
  Delete "$SMPROGRAMS\NeoLinks Windows.lnk"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\BRAND.md"
  Delete "$INSTDIR\THIRD_PARTY_NOTICES.txt"
  Delete "$INSTDIR\INSTALLER_NOTICES.txt"
  Delete "$INSTDIR\Uninstall-NeoLinks.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "${REGKEY}"
SectionEnd
