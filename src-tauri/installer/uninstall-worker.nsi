; EXPERIMENTAL, FAIL-CLOSED SCAFFOLD: not connected to the production installer.
; The generator writes an uninstaller to /OUTPUT=. The uninstaller accepts
; /PARENT=<pid> followed by NSIS's final _?=<registered installation path>.
; These identity checks are only preliminary: the protected staging, durable
; retry record, authenticated handoff and removal protocol do not exist here.
; Consequently this worker NEVER removes files or alters registration.
Unicode true
!include "FileFunc.nsh"
!ifndef WORKER_OUT
!define WORKER_OUT "uninstall-worker-generator.exe"
!endif
OutFile "${WORKER_OUT}"
Name "Arc Power uninstall worker generator"
RequestExecutionLevel user
SilentInstall silent
AutoCloseWindow true

Section
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/OUTPUT=" $1
  IfErrors generator_fail
  StrCmp $1 "" generator_fail
  ClearErrors
  WriteUninstaller "$1"
  IfErrors generator_fail
  SetErrorLevel 0
  Goto generator_done
 generator_fail:
  SetErrorLevel 1
 generator_done:
SectionEnd

Section "Uninstall"
  ; This path comparison does not establish file identity or prove confinement.
  ; It cannot authorize deletion, even when both checks match.
  StrCmp $INSTDIR "" refuse
  StrCpy $0 $INSTDIR 2 1
  StrCmp $0 ':\' 0 refuse
  GetFullPathName $INSTDIR "$INSTDIR"
  ClearErrors
  ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Arc Power" "InstallLocation"
  IfErrors refuse
  StrCmp $0 "" refuse
  GetFullPathName $0 "$0"
  StrCmp $0 $INSTDIR 0 refuse
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/PARENT=" $1
  IfErrors refuse
  StrCmp $1 "" refuse
  StrLen $2 $1
  IntCmp $2 9 0 0 refuse
  StrCpy $3 0
 pid_loop:
  StrCpy $4 $1 1 $3
  StrCmp $4 "" pid_done
  StrCmp $4 "0" pid_next
  StrCmp $4 "1" pid_next
  StrCmp $4 "2" pid_next
  StrCmp $4 "3" pid_next
  StrCmp $4 "4" pid_next
  StrCmp $4 "5" pid_next
  StrCmp $4 "6" pid_next
  StrCmp $4 "7" pid_next
  StrCmp $4 "8" pid_next
  StrCmp $4 "9" pid_next refuse
 pid_next:
  IntOp $3 $3 + 1
  Goto pid_loop
 pid_done:
  IntCmp $1 0 refuse
  ; PROCESS_QUERY_LIMITED_INFORMATION: querying a PID is only preliminary.
  ; A future protocol must bind a verified inherited handle to the real parent.
  System::Call 'kernel32::OpenProcess(i 0x1000, i 0, i r1) p .r2'
  StrCmp $2 0 refuse
  StrCpy $5 ${NSIS_MAX_STRLEN}
  System::Call 'kernel32::QueryFullProcessImageNameW(p r2, i 0, w .r4, *i r5) i .r3'
  System::Call 'kernel32::CloseHandle(p r2)'
  StrCmp $3 0 refuse
  GetFullPathName $4 "$4"
  StrCpy $5 "$INSTDIR\Arc Power.exe"
  GetFullPathName $5 "$5"
  StrCmp $4 $5 0 refuse
  ; Intentionally no success path: matching strings are not trusted identity.
 refuse:
  SetErrorLevel 1
  MessageBox MB_OK|MB_ICONSTOP "Automatic removal is unavailable: the protected recovery worker is not ready. This attempt removed nothing and did not change uninstall registration. Previous attempts may have changed files. Contact Arc Power support."
SectionEnd
