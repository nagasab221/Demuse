; The installer for Windows: for this user only, so it needs no administrator.
; Called by scripts/windows.sh with VERSION, FROM (what to install) and OUT.
Unicode true
SetCompressor /SOLID lzma
SetCompressorDictSize 128
!include MUI2.nsh
!include FileFunc.nsh
!include LogicLib.nsh
!include x64.nsh
!include WinVer.nsh

Name "Demuse"
OutFile "${OUT}"
RequestExecutionLevel user
InstallDir "$LOCALAPPDATA\Programs\Demuse"
InstallDirRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Demuse" "InstallLocation"
BrandingText " "
ManifestDPIAware true
ShowInstDetails nevershow
ShowUninstDetails nevershow
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "Demuse"
VIAddVersionKey "FileDescription" "Demuse Setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" ""

!define ENTRY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Demuse"
!define MUI_ICON "${FROM}\demuse.ico"
!define MUI_UNICON "${FROM}\demuse.ico"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\demuse.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Open Demuse"
!define MUI_FINISHPAGE_SHOWREADME ""
!define MUI_FINISHPAGE_SHOWREADME_TEXT "Put an icon on the desktop"
!define MUI_FINISHPAGE_SHOWREADME_NOTCHECKED
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION OnDesktop
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Function .onInit
  ${IfNot} ${RunningX64}
  ${OrIfNot} ${AtLeastWin10}
    MessageBox MB_ICONSTOP "Demuse needs Windows 10 or 11, 64-bit." /SD IDOK
    Abort
  ${EndIf}
FunctionEnd

Function OnDesktop
  CreateShortcut "$DESKTOP\Demuse.lnk" "$INSTDIR\demuse.exe"
FunctionEnd

; Asks a running Demuse to quit, and waits until its file can be replaced.
!macro Quit un
Function ${un}Quit
  IfFileExists "$INSTDIR\demuse.exe" 0 gone
  ExecWait '"$INSTDIR\demuse.exe" --quit'
  again:
  StrCpy $0 0
  loop:
    ClearErrors
    FileOpen $1 "$INSTDIR\demuse.exe" a
    IfErrors 0 free
    Sleep 250
    IntOp $0 $0 + 1
    IntCmp $0 80 0 loop
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Demuse is still running. Please quit it from its icon next to the clock, then try again." /SD IDCANCEL IDRETRY again
  Abort
  free:
  FileClose $1
  gone:
FunctionEnd
!macroend
!insertmacro Quit ""
!insertmacro Quit "un."

Section
  SetShellVarContext current
  Call Quit
  SetOutPath "$INSTDIR"
  SetOverwrite on
  File "${FROM}\demuse.exe"
  SetOutPath "$INSTDIR\tools"
  File "${FROM}\tools\*.*"
  SetOutPath "$INSTDIR\licenses"
  File "${FROM}\licenses\*.*"
  SetOutPath "$INSTDIR"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortcut "$SMPROGRAMS\Demuse.lnk" "$INSTDIR\demuse.exe"
  ; So that it can be picked for torrents.
  ExecWait '"$INSTDIR\demuse.exe" install'
  WriteRegStr HKCU "${ENTRY}" "DisplayName" "Demuse"
  WriteRegStr HKCU "${ENTRY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${ENTRY}" "DisplayIcon" "$INSTDIR\demuse.exe"
  WriteRegStr HKCU "${ENTRY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${ENTRY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${ENTRY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${ENTRY}" "NoModify" 1
  WriteRegDWORD HKCU "${ENTRY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "${ENTRY}" "EstimatedSize" "$0"
  ; Demuse updates itself with this, and then wants to be back.
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/UPDATE" $1
  ${IfNot} ${Errors}
    Exec '"$INSTDIR\demuse.exe"'
  ${EndIf}
SectionEnd

Section "Uninstall"
  SetShellVarContext current
  Call un.Quit
  ExecWait '"$INSTDIR\demuse.exe" uninstall'
  ; Only what was installed: the folder may be somebody else's too.
  Delete "$INSTDIR\demuse.exe"
  !include "${FROM}\remove.nsh"
  Delete "$INSTDIR\demuse-new.exe"
  Delete "$INSTDIR\demuse-old-*.exe"
  Delete "$INSTDIR\tools\yt-dlp.exe.old"
  Delete "$INSTDIR\tools\yt-dlp.exe.new"
  RMDir "$INSTDIR\tools"
  RMDir "$INSTDIR\licenses"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\Demuse.lnk"
  Delete "$DESKTOP\Demuse.lnk"
  DeleteRegKey HKCU "${ENTRY}"
  MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 "Delete your download list and settings as well? Files that you have downloaded stay either way." /SD IDNO IDNO keep
  RMDir /r "$LOCALAPPDATA\demuse"
  keep:
SectionEnd
