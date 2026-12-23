; Windows installer for TerminalRooster (NSIS 3).
;
; Build it with `cargo xtask package windows`, which compiles the release binary
; and the helpers for other computers, and passes the defines below. To run
; makensis by hand after `cargo build --release` and `cargo xtask remote`:
;
;   makensis /DVERSION=0.1.0 packaging\windows\terminalrooster.nsi
;
; Installs for the current user only (no administrator rights needed), into
; %LOCALAPPDATA%\Programs\TerminalRooster. The app's data in
; %APPDATA%\TerminalRooster is never touched, so uninstalling keeps projects
; and settings. On its first start the app moves TermRoost's data from
; %APPDATA%\termroost there.

Unicode true
SetCompressor /SOLID lzma
ManifestDPIAware true

!ifndef VERSION
  !error "pass the app version, e.g. /DVERSION=0.1.0"
!endif
; VIProductVersion needs four numeric parts.
!ifndef VERSION_QUAD
  !define VERSION_QUAD "${VERSION}.0"
!endif
; Paths are relative to this script (makensis runs in its folder).
!ifndef ROOT
  !define ROOT "..\.."
!endif
!ifndef EXE
  !define EXE "${ROOT}\target\release\terminalrooster.exe"
!endif
; The helper the app copies to other Windows computers (projects on them).
!ifndef REMOTE_EXE
  !define REMOTE_EXE "${ROOT}\target\release\terminalrooster-remote.exe"
!endif
; Those it copies to Linux computers and Macs, one for each processor.
!ifndef REMOTE_LINUX_x86_64
  !define REMOTE_LINUX_x86_64 "${ROOT}\target\x86_64-unknown-linux-musl\release\terminalrooster-remote"
!endif
!ifndef REMOTE_LINUX_aarch64
  !define REMOTE_LINUX_aarch64 "${ROOT}\target\aarch64-unknown-linux-musl\release\terminalrooster-remote"
!endif
!ifndef REMOTE_MACOS_x86_64
  !define REMOTE_MACOS_x86_64 "${ROOT}\target\x86_64-apple-darwin\release\terminalrooster-remote"
!endif
!ifndef REMOTE_MACOS_aarch64
  !define REMOTE_MACOS_aarch64 "${ROOT}\target\aarch64-apple-darwin\release\terminalrooster-remote"
!endif
!ifndef OUTFILE
  !define OUTFILE "${ROOT}\dist\TerminalRooster-${VERSION}-x64-setup.exe"
!endif

!define APP_NAME "TerminalRooster"
; The name people read. APP_NAME stays the folder and registry key name, so
; earlier installs are still found and updated in place.
!define DISPLAY_NAME "Terminal Rooster"
!define EXE_NAME "terminalrooster.exe"
; Next to the app, where it looks for them.
!define REMOTE_EXE_NAME "terminalrooster-remote.exe"
!define REMOTE_LINUX_NAME "terminalrooster-remote-linux"
!define REMOTE_MACOS_NAME "terminalrooster-remote-macos"
!define PUBLISHER "Emma Davenport"
!define HOMEPAGE "https://github.com/Davenport-Physics/TermRoost"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_NAME}"
!define SETTINGS_KEY "Software\${APP_NAME}"

!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "x64.nsh"

Name "${DISPLAY_NAME}"
Caption "${DISPLAY_NAME} ${VERSION} Setup"
OutFile "${OUTFILE}"
RequestExecutionLevel user
InstallDir "$LOCALAPPDATA\Programs\${APP_NAME}"
InstallDirRegKey HKCU "${SETTINGS_KEY}" "InstallDir"
BrandingText "${DISPLAY_NAME} ${VERSION}"

VIProductVersion "${VERSION_QUAD}"
VIAddVersionKey "ProductName" "${DISPLAY_NAME}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "FileDescription" "${DISPLAY_NAME} Setup"
VIAddVersionKey "CompanyName" "${PUBLISHER}"
VIAddVersionKey "LegalCopyright" "Copyright (c) 2026 ${PUBLISHER}"

!define MUI_ICON "${ROOT}\packaging\icons\terminalrooster.ico"
!define MUI_UNICON "${ROOT}\packaging\icons\terminalrooster.ico"
!define MUI_ABORTWARNING

!define MUI_FINISHPAGE_RUN "$INSTDIR\${EXE_NAME}"
!define MUI_FINISHPAGE_RUN_TEXT "Start ${DISPLAY_NAME}"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "${ROOT}\LICENSE"
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "${DISPLAY_NAME} needs 64-bit Windows 10 (1809) or newer."
    Abort
  ${EndIf}
FunctionEnd

Section "${DISPLAY_NAME}" SecApp
  SectionIn RO
  SetOutPath "$INSTDIR"
  ; Overwriting a running exe fails; NSIS then offers Retry once the app is closed.
  File "/oname=${EXE_NAME}" "${EXE}"
  File "/oname=${REMOTE_EXE_NAME}" "${REMOTE_EXE}"
  File "/oname=${REMOTE_LINUX_NAME}-x86_64" "${REMOTE_LINUX_x86_64}"
  File "/oname=${REMOTE_LINUX_NAME}-aarch64" "${REMOTE_LINUX_aarch64}"
  File "/oname=${REMOTE_MACOS_NAME}-x86_64" "${REMOTE_MACOS_x86_64}"
  File "/oname=${REMOTE_MACOS_NAME}-aarch64" "${REMOTE_MACOS_aarch64}"
  File "/oname=LICENSE.txt" "${ROOT}\LICENSE"
  SetOutPath "$INSTDIR\licenses"
  File "${ROOT}\crates\termroost-iced\fonts\OFL-JetBrainsMono.txt"
  File "${ROOT}\crates\termroost-iced\fonts\OFL-NotoSansSymbols2.txt"
  SetOutPath "$INSTDIR"

  WriteUninstaller "$INSTDIR\uninstall.exe"
  ; Shortcuts carry the display name; drop the one an earlier version named APP_NAME.
  Delete "$SMPROGRAMS\${APP_NAME}.lnk"
  CreateShortCut "$SMPROGRAMS\${DISPLAY_NAME}.lnk" "$INSTDIR\${EXE_NAME}" "" "$INSTDIR\${EXE_NAME}" 0

  WriteRegStr HKCU "${SETTINGS_KEY}" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${DISPLAY_NAME}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "${PUBLISHER}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "URLInfoAbout" "${HOMEPAGE}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\${EXE_NAME},0"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "EstimatedSize" "$0"
SectionEnd

Section "Desktop shortcut" SecDesktop
  Delete "$DESKTOP\${APP_NAME}.lnk"
  CreateShortCut "$DESKTOP\${DISPLAY_NAME}.lnk" "$INSTDIR\${EXE_NAME}" "" "$INSTDIR\${EXE_NAME}" 0
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecApp} "The ${DISPLAY_NAME} app and a Start menu shortcut."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} "A shortcut on the desktop."
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Section "Uninstall"
  Delete "$INSTDIR\${EXE_NAME}"
  Delete "$INSTDIR\${REMOTE_EXE_NAME}"
  Delete "$INSTDIR\${REMOTE_LINUX_NAME}-x86_64"
  Delete "$INSTDIR\${REMOTE_LINUX_NAME}-aarch64"
  Delete "$INSTDIR\${REMOTE_MACOS_NAME}-x86_64"
  Delete "$INSTDIR\${REMOTE_MACOS_NAME}-aarch64"
  Delete "$INSTDIR\LICENSE.txt"
  Delete "$INSTDIR\licenses\OFL-JetBrainsMono.txt"
  Delete "$INSTDIR\licenses\OFL-NotoSansSymbols2.txt"
  RMDir "$INSTDIR\licenses"
  Delete "$INSTDIR\uninstall.exe"
  ; Only removed when empty, so nothing the user put there is lost.
  RMDir "$INSTDIR"

  Delete "$SMPROGRAMS\${DISPLAY_NAME}.lnk"
  Delete "$DESKTOP\${DISPLAY_NAME}.lnk"
  ; Shortcuts from versions before the name had a space.
  Delete "$SMPROGRAMS\${APP_NAME}.lnk"
  Delete "$DESKTOP\${APP_NAME}.lnk"

  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  DeleteRegKey HKCU "${SETTINGS_KEY}"
  ; Written by the app so its desktop notifications show its name and icon.
  DeleteRegKey HKCU "Software\Classes\AppUserModelId\io.github.Davenport_Physics.TerminalRooster"
SectionEnd
