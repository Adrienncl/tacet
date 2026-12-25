; Tauri NSIS installer hooks for Tacet.
;
; Stop the bundled local daemon before replacing files: a running
; tacet-daemon.exe locks the executable and NSIS would otherwise keep the old
; sidecar while updating only the desktop UI.

!macro NSIS_HOOK_PREINSTALL
  nsExec::ExecToLog '"$SYSDIR\taskkill.exe" /F /IM tacet-daemon.exe /T'
  Pop $0
  Sleep 500
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  nsExec::ExecToLog '"$SYSDIR\taskkill.exe" /F /IM tacet-daemon.exe /T'
  Pop $0
  Sleep 500
!macroend
