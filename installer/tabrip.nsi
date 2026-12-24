; Makes tabrip-setup.exe. It installs for one user, so Windows does not ask for administrator rights.
; makensis -DEXE=path\to\tabrip.exe -DVERSION=0.4.1 -DOUT=tabrip-setup.exe installer/tabrip.nsi
Unicode true
!include "MUI2.nsh"
Name "tabrip"
OutFile "${OUT}"
RequestExecutionLevel user
InstallDir "$LOCALAPPDATA\Programs\tabrip"
SetCompressor /SOLID lzma
!define UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\tabrip"
!define MUI_ICON "..\ui\app.ico"
!define MUI_UNICON "..\ui\app.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\tabrip.exe"
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "tabrip"
VIAddVersionKey "FileDescription" "tabrip setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" ""

Section
  SetOutPath "$INSTDIR"
  File "/oname=tabrip.exe" "${EXE}"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortcut "$SMPROGRAMS\tabrip.lnk" "$INSTDIR\tabrip.exe"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayName" "tabrip"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayIcon" "$INSTDIR\tabrip.exe"
  WriteRegStr HKCU "${UNINSTALL}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKCU "${UNINSTALL}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL}" "NoRepair" 1
SectionEnd

; The settings and the downloads of the user stay.
Section "Uninstall"
  Delete "$INSTDIR\tabrip.exe"
  Delete "$INSTDIR\tabrip.old"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\tabrip.lnk"
  RMDir /r "$LOCALAPPDATA\tabrip\tools"
  RMDir "$LOCALAPPDATA\tabrip"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "tabrip"
  DeleteRegKey HKCU "${UNINSTALL}"
SectionEnd
