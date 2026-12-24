; Makes tabrip-setup.exe. It installs for one user, so Windows does not ask for administrator rights.
; makensis -DEXE=path\to\tabrip.exe -DVERSION=0.5.0 -DOUT=tabrip-setup.exe installer/tabrip.nsi
Unicode true
!include "MUI2.nsh"
!include "LogicLib.nsh"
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

; Windows cannot replace or delete tabrip.exe while it runs. The event names are the same as in src/desktop.rs.
!macro CLOSE_APP un
Function ${un}IsOpen
  System::Call 'kernel32::OpenEventW(i 0x100000, i 0, w "Local\tabrip-show") p .r0'
  ${If} $0 P<> 0
    System::Call 'kernel32::CloseHandle(p r0)'
    StrCpy $0 1
  ${EndIf}
FunctionEnd

Function ${un}CloseApp
  Call ${un}IsOpen
  ${If} $0 = 1
    MessageBox MB_OKCANCEL|MB_ICONINFORMATION "tabrip is open. Setup will close it now.$\r$\n$\r$\nDownloads in progress will pause. You can resume them in the queue." /SD IDOK IDOK +2
    Abort
    ; A version before 0.4.3 does not have this event, and the user must close it.
    System::Call 'kernel32::OpenEventW(i 0x2, i 0, w "Local\tabrip-quit") p .r1'
    ${If} $1 P<> 0
      System::Call 'kernel32::SetEvent(p r1)'
      System::Call 'kernel32::CloseHandle(p r1)'
      ${For} $2 1 40
        Sleep 250
        Call ${un}IsOpen
        ${If} $0 = 0
          ${Break}
        ${EndIf}
      ${Next}
    ${EndIf}
  ${EndIf}
  ${Do}
    Call ${un}IsOpen
    ${If} $0 = 0
      ${IfNot} ${FileExists} "$INSTDIR\tabrip.exe"
        ${Break}
      ${EndIf}
      ; The process or an antivirus scan can hold the file for some seconds.
      ${For} $2 1 40
        ClearErrors
        FileOpen $1 "$INSTDIR\tabrip.exe" a
        ${IfNot} ${Errors}
          FileClose $1
          Return
        ${EndIf}
        Sleep 250
      ${Next}
      MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Another program uses or blocks this file:$\r$\n$INSTDIR\tabrip.exe$\r$\n$\r$\nClose tabrip if it is open. If it is not open, look for a message from your antivirus. Then click Retry." /SD IDCANCEL IDRETRY +2
      Abort
    ${Else}
      MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "tabrip is still open, and this version cannot be closed by Setup.$\r$\n$\r$\nRight-click the tabrip icon next to the clock and choose Quit. If there is no icon, close the tabrip window. Then click Retry." /SD IDCANCEL IDRETRY +2
      Abort
    ${EndIf}
  ${Loop}
FunctionEnd
!macroend
!insertmacro CLOSE_APP ""
!insertmacro CLOSE_APP "un."

Section
  Call CloseApp
  SetOutPath "$INSTDIR"
  File "/oname=tabrip.exe" "${EXE}"
  File "..\licenses.txt"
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
  Call un.CloseApp
  Delete "$INSTDIR\tabrip.exe"
  Delete "$INSTDIR\tabrip.old"
  Delete "$INSTDIR\licenses.txt"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\tabrip.lnk"
  RMDir /r "$LOCALAPPDATA\tabrip\tools"
  RMDir "$LOCALAPPDATA\tabrip"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "tabrip"
  DeleteRegKey HKCU "${UNINSTALL}"
SectionEnd
