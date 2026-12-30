Unicode true
RequestExecutionLevel user
SetCompressor /SOLID zlib
!include "MUI2.nsh"
!include "x64.nsh"
!include "LogicLib.nsh"
!include "WinMessages.nsh"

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

; Ask any running viewer window to close and give it a moment to exit cleanly.
; Never force-kill user processes. Used by both setup and uninstaller.
!macro CLOSE_RUNNING_APP FUNC_NAME
Function ${FUNC_NAME}
  StrCpy $1 0
  loop:
  FindWindow $0 "NeoLinks.Viewer"
  StrCmp $0 "" done
  ${If} $1 < 6
    System::Call 'user32::PostMessageW(p r0, i ${WM_CLOSE}, p 0, p 0)i.r2'
    Sleep 500
    IntOp $1 $1 + 1
    Goto loop
  ${EndIf}
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$(CloseApp)" /SD IDCANCEL IDRETRY retry IDCANCEL abort
  retry:
  StrCpy $1 0
  Goto loop
  abort:
  Abort
  done:
FunctionEnd
!macroend
!insertmacro CLOSE_RUNNING_APP CloseRunningApp
!insertmacro CLOSE_RUNNING_APP un.CloseRunningApp

!macro REGISTER_EXTENSION EXT
  WriteRegStr HKCU "Software\Classes\Applications\NeoLinks.exe\SupportedTypes" "${EXT}" ""
  WriteRegStr HKCU "Software\Classes\Applications\NeoLinks.exe\Capabilities\FileAssociations" "${EXT}" "NeoLinks.Image"
!macroend

; Matches shell_integration.rs (HKCU only; never touches UserChoice or FileExts).
!macro NOTIFY_ASSOC_CHANGED
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
!macroend

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_OK|MB_ICONSTOP "$(WrongArch)" /SD IDOK
    Abort
  ${EndIf}
  Call CloseRunningApp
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
  Call un.CloseRunningApp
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
  ; Per-user Open with / RegisteredApplications entries (same as in-app switch).
  WriteRegStr HKCU "Software\Classes\Applications\NeoLinks.exe" "FriendlyAppName" "NeoLinks"
  WriteRegStr HKCU "Software\Classes\Applications\NeoLinks.exe\shell\open" "FriendlyAppName" "NeoLinks"
  WriteRegStr HKCU "Software\Classes\Applications\NeoLinks.exe\shell\open\command" "" '"$INSTDIR\NeoLinks.exe" "%1"'
  WriteRegStr HKCU "Software\Classes\Applications\NeoLinks.exe\DefaultIcon" "" "$INSTDIR\NeoLinks.exe,0"
  WriteRegStr HKCU "Software\Classes\Applications\NeoLinks.exe\Capabilities" "ApplicationName" "NeoLinks"
  WriteRegStr HKCU "Software\Classes\Applications\NeoLinks.exe\Capabilities" "ApplicationDescription" "NeoLinks Windows photo viewer"
  WriteRegStr HKCU "Software\Classes\Applications\NeoLinks.exe\Capabilities" "ApplicationIcon" "$INSTDIR\NeoLinks.exe,0"
  WriteRegStr HKCU "Software\Classes\NeoLinks.Image" "" "NeoLinks image"
  WriteRegStr HKCU "Software\Classes\NeoLinks.Image" "FriendlyTypeName" "NeoLinks image"
  WriteRegStr HKCU "Software\Classes\NeoLinks.Image\DefaultIcon" "" "$INSTDIR\NeoLinks.exe,0"
  WriteRegStr HKCU "Software\Classes\NeoLinks.Image\shell\open\command" "" '"$INSTDIR\NeoLinks.exe" "%1"'
  WriteRegStr HKCU "Software\RegisteredApplications" "NeoLinks" "Software\Classes\Applications\NeoLinks.exe\Capabilities"
  !insertmacro REGISTER_EXTENSION .jpg
  !insertmacro REGISTER_EXTENSION .jpeg
  !insertmacro REGISTER_EXTENSION .jfif
  !insertmacro REGISTER_EXTENSION .png
  !insertmacro REGISTER_EXTENSION .bmp
  !insertmacro REGISTER_EXTENSION .gif
  !insertmacro REGISTER_EXTENSION .tiff
  !insertmacro REGISTER_EXTENSION .tif
  !insertmacro REGISTER_EXTENSION .ico
  !insertmacro REGISTER_EXTENSION .webp
  !insertmacro REGISTER_EXTENSION .heic
  !insertmacro REGISTER_EXTENSION .heif
  !insertmacro REGISTER_EXTENSION .avif
  !insertmacro REGISTER_EXTENSION .dng
  !insertmacro REGISTER_EXTENSION .cr2
  !insertmacro REGISTER_EXTENSION .cr3
  !insertmacro REGISTER_EXTENSION .nef
  !insertmacro REGISTER_EXTENSION .nrw
  !insertmacro REGISTER_EXTENSION .arw
  !insertmacro REGISTER_EXTENSION .orf
  !insertmacro REGISTER_EXTENSION .rw2
  !insertmacro REGISTER_EXTENSION .pef
  !insertmacro REGISTER_EXTENSION .raf
  !insertmacro REGISTER_EXTENSION .srw
  !insertmacro REGISTER_EXTENSION .erf
  !insertmacro REGISTER_EXTENSION .jxl
  !insertmacro NOTIFY_ASSOC_CHANGED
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
  ; Remove only our own Open With keys; default UserChoice is left untouched.
  DeleteRegKey HKCU "Software\Classes\Applications\NeoLinks.exe"
  DeleteRegKey HKCU "Software\Classes\NeoLinks.Image"
  DeleteRegValue HKCU "Software\RegisteredApplications" "NeoLinks"
  !insertmacro NOTIFY_ASSOC_CHANGED
SectionEnd
