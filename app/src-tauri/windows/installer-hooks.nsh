; Fusabit Disks setup (NSIS, merged into Tauri's installer.nsi).
;
; The reader service "Fusabit Disks Partition Reader" (FusabitDisksReader,
; fusabit-reader.exe in the install folder) tells the app, which runs
; without administrator rights, which file system an unmounted partition
; holds. It only reads (see reader/SECURITY.md). The setup is per machine
; (Program Files, administrator rights once, at install time) so that it
; can register the service. Writes still go only through the helper, with
; UAC at every Apply.
;
; How it is registered (sc.exe, the system's own tool):
;   - LocalSystem: the only built-in account that can open a raw disk
;     (LocalService and NetworkService can't); no password.
;   - sidtype restricted: its token is write-restricted, so even its own
;     code could write only where its service SID or Everyone is granted
;     write; it opens disks for reading only anyway.
;   - privs SeChangeNotifyPrivilege: every other privilege of LocalSystem
;     is removed from its process (no backup/restore, no debug, no
;     impersonation, no driver loading, no ownership).
;   - start auto (at boot), restarted if it fails; interactive users may
;     query and start it (the app starts it on demand if it was stopped),
;     never stop, change or delete it.
;   - Removed by the uninstaller (stopped first).

!define FUSABIT_READER "FusabitDisksReader"
!define FUSABIT_READER_SD "D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;CCLCSWRPLOCRRC;;;IU)(A;;CCLCSWLOCRRC;;;SU)S:(AU;FA;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;WD)"

; Before files are copied: a running reader keeps its .exe open.
!macro NSIS_HOOK_PREINSTALL
  Push $0
  nsExec::ExecToLog '"$SYSDIR\net.exe" stop ${FUSABIT_READER}'
  Pop $0
  Pop $0
!macroend

!macro NSIS_HOOK_POSTINSTALL
  Push $0
  Push $1
  DetailPrint "Registering the Fusabit Disks Partition Reader service"
  ; A service the uninstaller of an older version just deleted can stay
  ; "marked for deletion" (1072) for a moment: try again.
  StrCpy $1 0
  fusabit_reader_create:
  nsExec::ExecToLog '"$SYSDIR\sc.exe" create ${FUSABIT_READER} binPath= "\"$INSTDIR\fusabit-reader.exe\"" type= own start= auto obj= LocalSystem DisplayName= "Fusabit Disks Partition Reader"'
  Pop $0
  ${If} $0 == 1072
  ${AndIf} $1 < 20
    IntOp $1 $1 + 1
    Sleep 500
    Goto fusabit_reader_create
  ${EndIf}
  ; Already there (an update, or a reinstall): the same settings again.
  nsExec::ExecToLog '"$SYSDIR\sc.exe" config ${FUSABIT_READER} binPath= "\"$INSTDIR\fusabit-reader.exe\"" type= own start= auto obj= LocalSystem DisplayName= "Fusabit Disks Partition Reader"'
  Pop $0
  nsExec::ExecToLog '"$SYSDIR\sc.exe" description ${FUSABIT_READER} "Tells Fusabit Disks which file system each partition holds. Reads only the first 4 KB of a partition; never writes."'
  Pop $0
  nsExec::ExecToLog '"$SYSDIR\sc.exe" sidtype ${FUSABIT_READER} restricted'
  Pop $0
  nsExec::ExecToLog '"$SYSDIR\sc.exe" privs ${FUSABIT_READER} SeChangeNotifyPrivilege'
  Pop $0
  nsExec::ExecToLog '"$SYSDIR\sc.exe" sdset ${FUSABIT_READER} ${FUSABIT_READER_SD}'
  Pop $0
  nsExec::ExecToLog '"$SYSDIR\sc.exe" failure ${FUSABIT_READER} reset= 86400 actions= restart/5000/restart/60000//'
  Pop $0
  nsExec::ExecToLog '"$SYSDIR\sc.exe" start ${FUSABIT_READER}'
  Pop $0
  Pop $1
  Pop $0
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  Push $0
  nsExec::ExecToLog '"$SYSDIR\net.exe" stop ${FUSABIT_READER}'
  Pop $0
  ; An update runs the old uninstaller with /UPDATE: the new setup
  ; registers the service again right after, so it is kept.
  ${If} $UpdateMode <> 1
    nsExec::ExecToLog '"$SYSDIR\sc.exe" delete ${FUSABIT_READER}'
    Pop $0
  ${EndIf}
  Pop $0
!macroend
