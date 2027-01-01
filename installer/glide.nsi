; Glide by Yune installer (per-user, no administrator rights needed).
; Build: makensis -DVERSION=0.1.0 installer/glide.nsi  (expects dist/x64/glide.exe and dist/x86/glide.exe)
Unicode true
SetCompressor /SOLID lzma
!include "MUI2.nsh"
!include "x64.nsh"
!ifndef VERSION
  !define VERSION "0.1.0"
!endif
Name "Glide by Yune"
OutFile "..\dist\GlideSetup-${VERSION}.exe"
InstallDir "$LOCALAPPDATA\Programs\Glide"
RequestExecutionLevel user
BrandingText "Eris Labs"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "Glide by Yune"
VIAddVersionKey "CompanyName" "Eris Labs"
VIAddVersionKey "FileDescription" "Glide by Yune installer"
VIAddVersionKey "FileVersion" "${VERSION}"
!define MUI_ICON "glide.ico"
!define MUI_UNICON "glide.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\glide.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Start Glide"
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Section "Glide (required)" SecMain
  SectionIn RO
  SetOutPath "$INSTDIR"
  ; Stop a running copy so the file can be replaced.
  nsExec::Exec 'taskkill /IM glide.exe /F'
  ${If} ${RunningX64}
    File "/oname=glide.exe" "..\dist\x64\glide.exe"
  ${Else}
    File "/oname=glide.exe" "..\dist\x86\glide.exe"
  ${EndIf}
  File "..\README.md"
  File "..\LICENSE"
  File "..\NOTICE"
  File "..\THIRD-PARTY-NOTICES.txt"
  File "..\LICENSE-FONTS.txt"
  File "..\LICENSE-SPEECH.txt"
  SetOutPath "$INSTDIR\speech"
  File "..\dist\speech\speech-en.tzf"
  File "..\dist\speech\silero_vad.onnx"
  SetOutPath "$INSTDIR"
  Delete "$INSTDIR\LICENSE-MODELS.txt" ; from 0.6.0
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateDirectory "$SMPROGRAMS\Glide by Yune"
  CreateShortcut "$SMPROGRAMS\Glide by Yune\Glide.lnk" "$INSTDIR\glide.exe"
  CreateShortcut "$SMPROGRAMS\Glide by Yune\Uninstall Glide.lnk" "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\GlideByYune" "DisplayName" "Glide by Yune"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\GlideByYune" "Publisher" "Eris Labs"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\GlideByYune" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\GlideByYune" "DisplayIcon" "$INSTDIR\glide.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\GlideByYune" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\GlideByYune" "NoModify" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\GlideByYune" "NoRepair" 1
SectionEnd

Section "Start Glide when I sign in" SecStartup
  CreateShortcut "$SMSTARTUP\Glide.lnk" "$INSTDIR\glide.exe"
SectionEnd

Section "Desktop shortcut" SecDesktop
  CreateShortcut "$DESKTOP\Glide.lnk" "$INSTDIR\glide.exe"
SectionEnd

Section "Uninstall"
  nsExec::Exec 'taskkill /IM glide.exe /F'
  Delete "$INSTDIR\glide.exe"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\NOTICE"
  Delete "$INSTDIR\THIRD-PARTY-NOTICES.txt"
  Delete "$INSTDIR\LICENSE-FONTS.txt"
  Delete "$INSTDIR\LICENSE-SPEECH.txt"
  Delete "$INSTDIR\speech\speech-en.tzf"
  Delete "$INSTDIR\speech\silero_vad.onnx"
  RMDir "$INSTDIR\speech"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\Glide by Yune\Glide.lnk"
  Delete "$SMPROGRAMS\Glide by Yune\Uninstall Glide.lnk"
  RMDir "$SMPROGRAMS\Glide by Yune"
  Delete "$SMSTARTUP\Glide.lnk"
  Delete "$DESKTOP\Glide.lnk"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\GlideByYune"
  ; Settings in %APPDATA%\Glide and keys in Credential Manager are kept on purpose.
SectionEnd
