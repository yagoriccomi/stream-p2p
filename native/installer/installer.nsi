; Slice 9: per-user pt-BR installer for the native app (no admin, no UAC), like the Tauri one.
; Build: native\installer\build.ps1. Silent: setup.exe /S [/SERVER=http://host:3000]
Unicode true
; Same manifest and version block as the Tauri template: without them Defender's ML flags
; uninstall.exe as Trojan:Win32/Bearfoos.A!ml and quarantines it with the uninstall key.
ManifestDPIAware true
ManifestDPIAwareness PerMonitorV2
!include "MUI2.nsh"
!include "LogicLib.nsh"
; The Tauri hooks, unchanged: /SERVER= into server.txt and the streamp2p:// link under HKCU.
!include "..\..\app\src-tauri\hooks.nsh"

!ifndef VERSION
  !error "pass /DVERSION=x.y.z (build.ps1 reads it from Cargo.toml)"
!endif
!define NAME "Stream P2P Nativo"
!define UNINST "Software\Microsoft\Windows\CurrentVersion\Uninstall\app.streamp2p.native"

Name "${NAME}"
OutFile "..\target\release\stream-p2p-native_${VERSION}_x64-setup.exe"
; ponytail: own folder next to the Tauri app's "Stream P2P" until slice 12 replaces it.
InstallDir "$LOCALAPPDATA\${NAME}"
RequestExecutionLevel user
SetCompressor /SOLID lzma

!define MUI_ICON "..\assets\icon.ico"
!define MUI_UNICON "..\assets\icon.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\stream-p2p.exe"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "PortugueseBR"
VIProductVersion "${VERSION}.0"
VIAddVersionKey /LANG=${LANG_PORTUGUESEBR} "ProductName" "${NAME}"
VIAddVersionKey /LANG=${LANG_PORTUGUESEBR} "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=${LANG_PORTUGUESEBR} "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=${LANG_PORTUGUESEBR} "CompanyName" "Stream P2P"
VIAddVersionKey /LANG=${LANG_PORTUGUESEBR} "FileDescription" "Transmissão de tela P2P entre amigos"
VIAddVersionKey /LANG=${LANG_PORTUGUESEBR} "LegalCopyright" "Stream P2P"

; An open copy (or the one that launched this update on quit) must let go of the exe first.
!macro CLOSE_APP
  ${If} ${FileExists} "$INSTDIR\stream-p2p.exe"
    nsExec::Exec '"$INSTDIR\stream-p2p.exe" --quit'
    Pop $0
    Sleep 1500
  ${EndIf}
!macroend

Section
  !insertmacro CLOSE_APP
  SetOutPath "$INSTDIR"
  File "/oname=stream-p2p.exe" "..\target\release\native.exe"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateDirectory "$SMPROGRAMS\${NAME}"
  CreateShortcut "$SMPROGRAMS\${NAME}\${NAME}.lnk" "$INSTDIR\stream-p2p.exe"
  WriteRegStr HKCU "${UNINST}" "DisplayName" "${NAME}"
  WriteRegStr HKCU "${UNINST}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST}" "Publisher" "Stream P2P"
  WriteRegStr HKCU "${UNINST}" "DisplayIcon" "$INSTDIR\stream-p2p.exe,0"
  WriteRegStr HKCU "${UNINST}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINST}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINST}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST}" "NoRepair" 1
  !insertmacro NSIS_HOOK_POSTINSTALL
SectionEnd

Section "Uninstall"
  !insertmacro CLOSE_APP
  Delete "$INSTDIR\stream-p2p.exe"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  RMDir /r "$SMPROGRAMS\${NAME}"
  DeleteRegKey HKCU "${UNINST}"
  !insertmacro NSIS_HOOK_POSTUNINSTALL
SectionEnd
