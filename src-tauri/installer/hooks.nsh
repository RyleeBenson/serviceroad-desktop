; The app was called "Service Road" up to 0.1.12. The installer finds an earlier
; copy by product name, so without this an update would put OSMOSIS beside the
; old app and leave both. Instead it installs over the old copy: same folder,
; same program file, so taskbar pins keep working, then the shortcuts and the
; entry in Settings > Apps take the new name. Only the 0.1.x setup.exe writes
; the Uninstall key named here; the MSI is matched by its upgrade code.

!include LogicLib.nsh

!define SR_OLDNAME "Service Road"
!define SR_OLDUNINST "Software\Microsoft\Windows\CurrentVersion\Uninstall\Service Road"
!define SR_OLDPRODUCT "Software\Service Road\Service Road"
!define SR_NEWDIR "$LOCALAPPDATA\OSMOSIS"

; Uses the old folder unless one was chosen (/D= or an earlier OSMOSIS install).
!macro SrUseOldFolder
  Push $0
  Push $1
  ReadRegStr $0 HKCU "${SR_OLDUNINST}" "MainBinaryName"
  ReadRegStr $1 HKCU "${SR_OLDPRODUCT}" ""
  ${If} $0 != ""
  ${AndIf} $1 != ""
  ${AndIf} $INSTDIR == "${SR_NEWDIR}"
  ${AndIf} ${FileExists} "$1\$0"
    StrCpy $INSTDIR $1
  ${EndIf}
  Pop $1
  Pop $0
!macroend

; With a window (normal and /P updates): before the pages, so the folder page
; shows where it will really go.
!define MUI_CUSTOMFUNCTION_GUIINIT SrGuiInit
Function SrGuiInit
  !insertmacro SrUseOldFolder
FunctionEnd

; Without a window (/S) there is no GUI init.
!macro NSIS_HOOK_PREINSTALL
  ${If} ${Silent}
    !insertmacro SrUseOldFolder
    SetOutPath $INSTDIR
    ${If} $INSTDIR != "${SR_NEWDIR}"
      RMDir "${SR_NEWDIR}"
    ${EndIf}
  ${EndIf}
!macroend

; An old shortcut to this app takes the new name, or goes if there is one already.
!macro SrMoveShortcut old new program
  ${If} ${FileExists} "${old}"
    !insertmacro IsShortcutTarget "${old}" "${program}"
    Pop $0
    ${If} $0 = 1
      ${If} ${FileExists} "${new}"
        Delete "${old}"
      ${Else}
        Rename "${old}" "${new}"
        !insertmacro SetShortcutTarget "${new}" "$INSTDIR\${MAINBINARYNAME}.exe"
        !insertmacro SetLnkAppUserModelId "${new}"
      ${EndIf}
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ReadRegStr $R8 HKCU "${SR_OLDUNINST}" "MainBinaryName"
  ReadRegStr $R9 HKCU "${SR_OLDPRODUCT}" ""
  ${If} $R8 != ""
  ${AndIf} $R9 != ""
    !insertmacro SrMoveShortcut "$SMPROGRAMS\${SR_OLDNAME}\${SR_OLDNAME}.lnk" "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$R9\$R8"
    !insertmacro SrMoveShortcut "$SMPROGRAMS\${SR_OLDNAME}.lnk" "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$R9\$R8"
    !insertmacro SrMoveShortcut "$DESKTOP\${SR_OLDNAME}.lnk" "$DESKTOP\${PRODUCTNAME}.lnk" "$R9\$R8"
    RMDir "$SMPROGRAMS\${SR_OLDNAME}"
    ; Installed somewhere else on purpose: the old copy goes. Settings and
    ; sign-in are in the app data folder and stay.
    ${If} $R9 != $INSTDIR
      Delete "$R9\$R8"
      Delete "$R9\uninstall.exe"
      RMDir "$R9"
    ${EndIf}
    DeleteRegKey HKCU "${SR_OLDUNINST}"
    DeleteRegKey HKCU "${SR_OLDPRODUCT}"
    ; Windows goes on drawing the old shortcut and the old icon until it is told: this one is gone (SHCNE_DELETE), this
    ; one changed (SHCNE_UPDATEITEM), and icons changed (SHCNE_ASSOCCHANGED). 0x1005 is a path, and wait until it is done.
    System::Call 'shell32::SHChangeNotify(i 0x4, i 0x1005, w "$DESKTOP\${SR_OLDNAME}.lnk", p 0)'
    System::Call 'shell32::SHChangeNotify(i 0x2000, i 0x1005, w "$DESKTOP\${PRODUCTNAME}.lnk", p 0)'
    System::Call 'shell32::SHChangeNotify(i 0x4, i 0x1005, w "$SMPROGRAMS\${SR_OLDNAME}.lnk", p 0)'
    System::Call 'shell32::SHChangeNotify(i 0x2000, i 0x1005, w "$SMPROGRAMS\${PRODUCTNAME}.lnk", p 0)'
    System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0x1000, p 0, p 0)'
  ${EndIf}
!macroend
