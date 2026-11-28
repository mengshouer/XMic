Unicode true
ManifestDPIAware true
RequestExecutionLevel user
SetCompressor /SOLID lzma
!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "x64.nsh"
!ifndef VERSION
!error "VERSION is required"
!endif
!ifndef APP_EXE
!error "APP_EXE is required"
!endif
!define PRODUCT "XMic"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\XMic"
Name "XMic"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\XMic"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "XMic"
VIAddVersionKey "FileDescription" "XMic installer"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "XMic contributors"
!define MUI_ICON "..\apps\xmic\assets\icon.ico"
!define MUI_UNICON "..\apps\xmic\assets\icon.ico"
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "..\LICENSE"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\XMic.exe"
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"
Function .onInit
  SetShellVarContext current
  SetRegView 64
  ReadRegStr $0 HKCU "${UNINSTALL_KEY}" "InstallLocation"
  ${If} $0 != ""
    StrCpy $1 $0 1
    ${If} $1 == '$\"'
      StrCpy $0 $0 -1 1
    ${EndIf}
    StrCpy $INSTDIR $0
  ${EndIf}
FunctionEnd
Section "Install"
  SetOutPath "$INSTDIR"
  ClearErrors
  File /oname=XMic.exe "${APP_EXE}"
  ${If} ${Errors}
    SetErrorLevel 1
    Abort
  ${EndIf}
  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "XMic"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" '$\"$INSTDIR\XMic.exe$\"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "MainBinaryName" "XMic.exe"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '$\"$INSTDIR\uninstall.exe$\"'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
  CreateShortcut "$SMPROGRAMS\XMic.lnk" "$INSTDIR\XMic.exe"
  CreateShortcut "$SMPROGRAMS\XMic Uninstall.lnk" "$INSTDIR\uninstall.exe"
  CreateShortcut "$DESKTOP\XMic.lnk" "$INSTDIR\XMic.exe"
SectionEnd
Section "Uninstall"
  SetShellVarContext current
  SetRegView 64
  ${If} ${FileExists} "$INSTDIR\XMic.exe"
    ClearErrors
    Delete "$INSTDIR\XMic.exe"
    ${If} ${Errors}
      ${IfNot} ${Silent}
        MessageBox MB_ICONSTOP|MB_OK "Please fully exit XMic from its tray before uninstalling."
      ${EndIf}
      SetErrorLevel 1
      Abort
    ${EndIf}
  ${EndIf}
  Delete "$INSTDIR\licenses\XMIC_LICENSE.txt"
  RMDir "$INSTDIR\licenses"
  Delete "$INSTDIR\uninstall.exe"
  Delete "$SMPROGRAMS\XMic.lnk"
  Delete "$SMPROGRAMS\XMic Uninstall.lnk"
  Delete "$DESKTOP\XMic.lnk"
  ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "XMic"
  ${If} $0 == '$\"$INSTDIR\XMic.exe$\" --autostart'
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "XMic"
  ${EndIf}
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  RMDir "$INSTDIR"
SectionEnd
