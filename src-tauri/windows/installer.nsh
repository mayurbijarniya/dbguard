; The installer closes DBGuard itself, but not the small program that agents keep
; running. Windows does not replace a program that runs, so the old one would
; stay. It holds nothing, and an agent starts the new one by itself.

!macro CloseAgentProgram
  nsExec::Exec '"$SYSDIR\taskkill.exe" /F /IM dbguard-mcp.exe'
  Pop $0
  ; 0 means that one was closed. Its file is free a moment later.
  ${If} $0 == 0
    Sleep 1000
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro CloseAgentProgram
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro CloseAgentProgram
!macroend
