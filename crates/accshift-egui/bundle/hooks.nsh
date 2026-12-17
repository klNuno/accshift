; NSIS installer hooks (tauri.conf.json).
;
; accshift-gui.exe is the whole app. An install over v1.0.x removes the DLL
; the Tauri versions left beside the exe; path.nsh adds the CLI to the user
; PATH. A silent install over a running Accshift (winget upgrade) starts it
; again in the tray.

!include "${__FILEDIR__}\path.nsh"
!include "FileFunc.nsh"

; 1 when this install closed a running Accshift that nothing else restarts.
Var AccshiftRelaunch

!macro NSIS_HOOK_PREINSTALL
  ; Runs before the installer closes a running Accshift. The app's own
  ; updates pass /UPDATE and restart by themselves (/R) or not at all (on
  ; quit); a silent install without it comes from a package manager, which
  ; would leave the user without the app they had running.
  StrCpy $AccshiftRelaunch 0
  ${If} ${Silent}
    ClearErrors
    ${GetOptions} $CMDLINE "/UPDATE" $R0
    ${If} ${Errors}
      ClearErrors
      ${GetOptions} $CMDLINE "/R" $R0
      ${If} ${Errors}
        nsis_tauri_utils::FindProcessCurrentUser "accshift-gui.exe"
        Pop $R0
        ${If} $R0 = 0
          StrCpy $AccshiftRelaunch 1
        ${EndIf}
      ${EndIf}
    ${EndIf}
    ClearErrors
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; Runs once the installer has closed any running Accshift, so the old DLL
  ; is not locked.
  Delete "$INSTDIR\accshift_gui_lib.dll"

  !insertmacro ACCSHIFT_PATH_ADD

  ; Back in the tray: nobody asked for a window.
  ${If} $AccshiftRelaunch = 1
    nsis_tauri_utils::RunAsUser "$INSTDIR\accshift-gui.exe" "--tray"
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; An install the post-install step could not clean.
  Delete "$INSTDIR\accshift_gui_lib.dll"
  RMDir "$INSTDIR"

  !insertmacro ACCSHIFT_PATH_REMOVE
!macroend
