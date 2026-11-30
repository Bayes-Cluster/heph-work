; Tauri NSIS installer hooks.
;
; heph-work-mcp.exe is the MCP stdio companion spawned by each agent CLI
; (claude / codex / opencode / ...), which is itself a grandchild of
; heph-work.exe. Windows does not propagate parent death to descendants the
; way Unix does, so stale heph-work-mcp.exe processes from a previous session
; can keep the binary file locked. The installer then fails to overwrite
; it with:
;
;     Error opening file for writing: ...\heph-work\heph-work-mcp.exe
;
; heph-work-computer-helper.exe, the computer-use helper, is heph-work's own child
; and exits when heph-work does — but not necessarily before the updater starts
; writing, and a running one holds its file just the same. The cua-driver it
; runs goes with it (the driver lives in the user's cache, not here, but is
; the helper's child and has no business outliving it).
;
; Stop the companion and helper processes running from $INSTDIR before the
; installer writes new binaries (or removes the existing ones on uninstall)
; — only those: a heph-work-server installed in a folder of its own runs copies
; under the same names, and they are not this installer's to stop.
; The installer finds them itself, through the Windows API: it lists the
; processes, asks each one of those names which file it runs (the answer
; does not depend on this installer's bitness), and ends those running from
; $INSTDIR, then the processes each of them started. Nothing in it waits
; without a limit: at most five seconds for each process it ends. This used
; to be PowerShell's job, through WMI, and the installer waited for
; PowerShell without a time limit: on some machines the WMI query never
; returned, and the install stood still at this step for good.
;
; In an update, the heph-work that started this installer is still on its way
; out: Tauri's updater starts the installer first and exits after. Right
; after this hook, Tauri's own check asks Restart Manager, once, which
; processes use heph-work.exe, has it close all of them, and stops the update
; with "Failed to kill heph-work" if any cannot be closed (tauri-apps/tauri#16277).
; A heph-work in the middle of exiting can be one. So can a process that only has
; the file open at that moment, which Restart Manager counts as using it just
; the same: Windows verifying the file's signature, or an antivirus scanning
; it, runs in another session with rights this installer does not have.
; So an update deals with heph-work.exe first. It waits for each heph-work running
; from $INSTDIR in this session to end, 15 seconds at most in all, and ends
; the ones still running then. A heph-work in another user's session is not this
; installer's to end. Then it waits, 10 seconds at most, until Restart
; Manager finds nothing using heph-work.exe, and moves heph-work.exe aside like a
; sidecar below, whether something still uses it or not: a process can open
; the file again between the last look and the check, and a check that finds
; no heph-work.exe finds nothing to close. Whatever holds the old file keeps it,
; and the install writes heph-work.exe anew. If it does not — the write fails and
; is skipped, or the install stops first — the old one is put back: when the
; install carries on to its end, or when a stopped one is closed.
;
; Stopping them is not always enough: whatever starts a companion — an agent,
; or a heph-work still running — can start one again before the installer
; reaches the file, and a process this installer is not allowed to stop holds
; the file all the same. But Windows lets the file of a running executable be
; renamed.
; So a sidecar whose file is still in use once the processes were stopped is
; moved aside, to its own name plus `.<n>.old` in the same folder: whatever
; runs it carries on, and the installer writes the new binary under the old
; name. The aside files are deleted after the install, or by the next install
; or uninstall, once nothing runs them any more.
;
; Not, though, when an interactive install is about to ask whether to close a
; running heph-work: on a no it stops there, and that heph-work would be left without
; its companion. Silent and passive installs, the updater's included, close it
; without asking. An install stopped later on, at some other file, leaves a
; moved file where it is; the next install deletes it and writes the new one.

!define HEPH_WORK_TH32CS_SNAPPROCESS 0x2
; PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE
!define HEPH_WORK_PROCESS_STOP_ACCESS 0x101001
; PROCESSENTRY32W as this 32-bit installer lays it out: dwSize, cntUsage,
; th32ProcessID, th32DefaultHeapID, th32ModuleID, cntThreads,
; th32ParentProcessID, pcPriClassBase, dwFlags, szExeFile.
!define HEPH_WORK_PROCESSENTRY32W "&l4, i, i, p, i, i, i, i, i, &w260"
; PROCESS_BASIC_INFORMATION, likewise: ExitStatus, PebBaseAddress,
; AffinityMask, BasePriority, UniqueProcessId, InheritedFromUniqueProcessId.
!define HEPH_WORK_PROCESS_BASIC_INFORMATION "i, p, p, i, p, p"
!define HEPH_WORK_PROCESS_BASIC_INFORMATION_SIZE 24

; Ends the processes that process $3 started, $4 (this installer) aside.
; The snapshot is a moment old, and the id it gives may belong to another
; process by the time it is opened, so the process opened is asked who
; started it. $3 is still held open, so no other process can have its id
; yet; but one older than $8, when $3 started, was started by an earlier
; process under the same id, and is left alone.
!macro HEPH_WORK_STOP_CHILDREN
  System::Call 'kernel32::CreateToolhelp32Snapshot(i ${HEPH_WORK_TH32CS_SNAPPROCESS}, i 0) p .R0'
  ${If} $R0 P<> -1
    System::Call '*(${HEPH_WORK_PROCESSENTRY32W}) p .R1'
    System::Call '*(${HEPH_WORK_PROCESS_BASIC_INFORMATION}) p .R8'
    ${If} $R1 P<> 0
    ${AndIf} $R8 P<> 0
      System::Call 'kernel32::Process32FirstW(p R0, p R1) i .R2'
      ${DoWhile} $R2 <> 0
        System::Call '*$R1(i, i, i .R3, p, i, i, i .R4)'
        ${If} $R4 = $3
        ${AndIf} $R3 <> $4
          System::Call 'kernel32::OpenProcess(i ${HEPH_WORK_PROCESS_STOP_ACCESS}, i 0, i R3) p .R5'
          ${If} $R5 P<> 0
            System::Call 'ntdll::NtQueryInformationProcess(p R5, i 0, p R8, i ${HEPH_WORK_PROCESS_BASIC_INFORMATION_SIZE}, p 0) i .R7'
            ${If} $R7 = 0
              System::Call '*$R8(i, p, p, i, p, p .R4)'
              System::Call 'kernel32::GetProcessTimes(p R5, *l .R6, *l, *l, *l) i .R7'
              ${If} $R4 = $3
              ${AndIf} $R7 <> 0
              ${AndIf} $R6 L>= $8
                System::Call 'kernel32::TerminateProcess(p R5, i 1)'
                System::Call 'kernel32::WaitForSingleObject(p R5, i 5000)'
              ${EndIf}
            ${EndIf}
            System::Call 'kernel32::CloseHandle(p R5)'
          ${EndIf}
        ${EndIf}
        System::Call 'kernel32::Process32NextW(p R0, p R1) i .R2'
      ${Loop}
    ${EndIf}
    ${IfThen} $R1 P<> 0 ${|} System::Free $R1 ${|}
    ${IfThen} $R8 P<> 0 ${|} System::Free $R8 ${|}
    System::Call 'kernel32::CloseHandle(p R0)'
  ${EndIf}
!macroend

; Ends the heph-work-mcp and heph-work-computer-helper processes running from
; $INSTDIR, and the processes they started.
!macro HEPH_WORK_STOP_SIDECARS
  DetailPrint "Stopping heph-work-mcp and heph-work-computer-helper processes running from $INSTDIR..."
  System::Call 'kernel32::GetCurrentProcessId() i .r4'
  System::Call 'kernel32::CreateToolhelp32Snapshot(i ${HEPH_WORK_TH32CS_SNAPPROCESS}, i 0) p .r0'
  ${If} $0 P<> -1
    System::Call '*(${HEPH_WORK_PROCESSENTRY32W}) p .r1'
    ${If} $1 P<> 0
      System::Call 'kernel32::Process32FirstW(p r0, p r1) i .r2'
      ${DoWhile} $2 <> 0
        System::Call '*$1(i, i, i .r3, p, i, i, i, i, i, &w260 .r5)'
        ${If} $5 == "heph-work-mcp.exe"
        ${OrIf} $5 == "heph-work-computer-helper.exe"
          System::Call 'kernel32::OpenProcess(i ${HEPH_WORK_PROCESS_STOP_ACCESS}, i 0, i r3) p .r6'
          ${If} $6 P<> 0
            System::Call 'kernel32::QueryFullProcessImageNameW(p r6, i 0, w .r7, *i ${NSIS_MAX_STRLEN}) i .r9'
            ${If} $9 <> 0
            ${AndIf} $7 == "$INSTDIR\$5"
              DetailPrint "Stopping $7 (process $3)"
              System::Call 'kernel32::GetProcessTimes(p r6, *l .r8, *l, *l, *l) i .r9'
              System::Call 'kernel32::TerminateProcess(p r6, i 1)'
              System::Call 'kernel32::WaitForSingleObject(p r6, i 5000)'
              ${If} $9 <> 0
                !insertmacro HEPH_WORK_STOP_CHILDREN
              ${EndIf}
            ${EndIf}
            System::Call 'kernel32::CloseHandle(p r6)'
          ${EndIf}
        ${EndIf}
        System::Call 'kernel32::Process32NextW(p r0, p r1) i .r2'
      ${Loop}
      System::Free $1
    ${EndIf}
    System::Call 'kernel32::CloseHandle(p r0)'
  ${EndIf}
!macroend

; $R9 = 1 when `path` can be opened for writing, as `File` will have to open
; it, else 0. A running executable's file cannot be; a missing one counts as
; writable.
!macro HEPH_WORK_CAN_WRITE path
  StrCpy $R9 1
  ${If} ${FileExists} "${path}"
    ClearErrors
    FileOpen $R8 "${path}" a
    ${If} ${Errors}
      StrCpy $R9 0
    ${Else}
      FileClose $R8
    ${EndIf}
  ${EndIf}
!macroend

!macro HEPH_WORK_MOVE_ASIDE_IF_IN_USE name
  !insertmacro HEPH_WORK_CAN_WRITE "$INSTDIR\${name}"
  ${If} $R9 = 0
    System::Call 'kernel32::GetTickCount() i .R8'
    DetailPrint "$INSTDIR\${name} is still in use, moving it aside..."
    Rename "$INSTDIR\${name}" "$INSTDIR\${name}.$R8.old"
  ${EndIf}
!macroend

!macro HEPH_WORK_DELETE_ASIDE
  ; Not while heph-work.exe is missing: then the one moved aside can be the only
  ; copy left (see HEPH_WORK_RESTORE_APP).
  ${If} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
    Delete "$INSTDIR\${MAINBINARYNAME}.exe.*.old"
  ${EndIf}
  Delete "$INSTDIR\heph-work-mcp.exe.*.old"
  Delete "$INSTDIR\heph-work-computer-helper.exe.*.old"
!macroend

; In an update: waits for each process running $INSTDIR\heph-work.exe in this
; installer's session to end, 15 seconds at most in all, and ends the ones
; still running then. The heph-work that started this installer is usually gone
; within a second.
!macro HEPH_WORK_STOP_UPDATED_APP
  System::Call 'kernel32::GetCurrentProcessId() i .r4'
  System::Call 'kernel32::ProcessIdToSessionId(i r4, *i .r5)'
  System::Call 'kernel32::GetTickCount() i .r9'
  System::Call 'kernel32::CreateToolhelp32Snapshot(i ${HEPH_WORK_TH32CS_SNAPPROCESS}, i 0) p .r0'
  ${If} $0 P<> -1
    System::Call '*(${HEPH_WORK_PROCESSENTRY32W}) p .r1'
    ${If} $1 P<> 0
      System::Call 'kernel32::Process32FirstW(p r0, p r1) i .r2'
      ${DoWhile} $2 <> 0
        System::Call '*$1(i, i, i .r3, p, i, i, i, i, i, &w260 .r6)'
        ${If} $6 == "${MAINBINARYNAME}.exe"
          System::Call 'kernel32::ProcessIdToSessionId(i r3, *i .r7) i .r8'
          ${If} $8 <> 0
          ${AndIf} $7 = $5
            System::Call 'kernel32::OpenProcess(i ${HEPH_WORK_PROCESS_STOP_ACCESS}, i 0, i r3) p .r6'
            ${If} $6 P<> 0
              System::Call 'kernel32::QueryFullProcessImageNameW(p r6, i 0, w .r7, *i ${NSIS_MAX_STRLEN}) i .r8'
              ${If} $8 <> 0
              ${AndIf} $7 == "$INSTDIR\${MAINBINARYNAME}.exe"
                ; What is left of the 15 seconds.
                System::Call 'kernel32::GetTickCount() i .r8'
                IntOp $8 $8 - $9
                IntOp $8 15000 - $8
                ${IfThen} $8 < 0 ${|} StrCpy $8 0 ${|}
                DetailPrint "Waiting for $7 (process $3) to exit..."
                System::Call 'kernel32::WaitForSingleObject(p r6, i r8) i .r8'
                ${If} $8 <> 0
                  DetailPrint "Stopping $7 (process $3)"
                  System::Call 'kernel32::TerminateProcess(p r6, i 1)'
                  System::Call 'kernel32::WaitForSingleObject(p r6, i 5000)'
                ${EndIf}
              ${EndIf}
              System::Call 'kernel32::CloseHandle(p r6)'
            ${EndIf}
          ${EndIf}
        ${EndIf}
        System::Call 'kernel32::Process32NextW(p r0, p r1) i .r2'
      ${Loop}
      System::Free $1
    ${EndIf}
    System::Call 'kernel32::CloseHandle(p r0)'
  ${EndIf}
!macroend

; $R9 = 1 when Restart Manager finds a process using `path`, as Tauri's check
; will ask it, else 0 — also when it cannot tell, which that check passes too.
!macro HEPH_WORK_RM_FINDS_USE path
  StrCpy $R9 0
  System::Call 'rstrtmgr::RmStartSession(*i .R0, i 0, w) i .R2'
  ${If} $R2 = 0
    System::Call 'rstrtmgr::RmRegisterResources(i R0, i 1, *ws, i 0, p 0, i 0, p 0) i .R2' "${path}"
    ${If} $R2 = 0
      System::Call 'rstrtmgr::RmGetList(i R0, *i .R3, *i .R4, p 0, *i .R5) i .R2'
      ; ERROR_MORE_DATA: there are processes to list.
      ${IfThen} $R2 = 234 ${|} StrCpy $R9 1 ${|}
    ${EndIf}
    System::Call 'rstrtmgr::RmEndSession(i R0)'
  ${EndIf}
!macroend

; heph-work.exe, and where HEPH_WORK_CLEAR_APP_FOR_CHECK moved it, if it did.
Var HephWorkApp
Var HephWorkAppAside

; In an update, right before Tauri's check: until Restart Manager finds
; nothing using heph-work.exe, 100 retries, 100 ms apart. Then heph-work.exe is
; moved aside, retried the same way while that fails: a process can hold the
; file without letting it be renamed, for a while.
!macro HEPH_WORK_CLEAR_APP_FOR_CHECK
  !insertmacro HEPH_WORK_RM_FINDS_USE "$INSTDIR\${MAINBINARYNAME}.exe"
  ${If} $R9 = 1
    DetailPrint "Waiting for $INSTDIR\${MAINBINARYNAME}.exe to be released..."
    ${For} $R7 1 100
      Sleep 100
      !insertmacro HEPH_WORK_RM_FINDS_USE "$INSTDIR\${MAINBINARYNAME}.exe"
      ${IfThen} $R9 = 0 ${|} ${ExitFor} ${|}
    ${Next}
  ${EndIf}
  StrCpy $HephWorkApp "$INSTDIR\${MAINBINARYNAME}.exe"
  ${If} ${FileExists} "$HephWorkApp"
    System::Call 'kernel32::GetTickCount() i .R8'
    DetailPrint "Moving $HephWorkApp aside..."
    ${For} $R7 1 100
      ClearErrors
      Rename "$HephWorkApp" "$HephWorkApp.$R8.old"
      ${IfNot} ${Errors}
        StrCpy $HephWorkAppAside "$HephWorkApp.$R8.old"
        ${ExitFor}
      ${EndIf}
      Sleep 100
    ${Next}
    ${IfThen} $HephWorkAppAside == "" ${|} DetailPrint "Could not move $HephWorkApp aside" ${|}
  ${EndIf}
!macroend

; Puts heph-work.exe back if HEPH_WORK_CLEAR_APP_FOR_CHECK moved it and the install
; wrote no new one: an older heph-work beats none. Retried like the move, for the
; same reason; one that still fails leaves the moved file to the user, which
; HEPH_WORK_DELETE_ASIDE keeps while heph-work.exe is missing.
!macro HEPH_WORK_RESTORE_APP
  ${If} $HephWorkAppAside != ""
  ${AndIfNot} ${FileExists} "$HephWorkApp"
  ${AndIf} ${FileExists} "$HephWorkAppAside"
    ${For} $R7 1 100
      ClearErrors
      Rename "$HephWorkAppAside" "$HephWorkApp"
      ${IfNot} ${Errors}
        ${ExitFor}
      ${EndIf}
      Sleep 100
    ${Next}
  ${EndIf}
!macroend

; An install stopped after heph-work.exe was moved aside, before it was written
; anew. NSIS calls this as the stopped install is closed (a silent one, at
; once). Tauri's template has none of its own, and includes this file before
; it defines MAINBINARYNAME or $UpdateMode: a function here, unlike the macros,
; can use neither, hence $HephWorkApp.
Function .onInstFailed
  !insertmacro HEPH_WORK_RESTORE_APP
FunctionEnd

!macro NSIS_HOOK_PREINSTALL
  ${If} $UpdateMode = 1
    !insertmacro HEPH_WORK_STOP_UPDATED_APP
  ${EndIf}
  !insertmacro HEPH_WORK_STOP_SIDECARS
  !insertmacro HEPH_WORK_DELETE_ASIDE
  ; Silent and passive installs close a running heph-work without asking. An
  ; interactive one asks only if heph-work runs, and heph-work.exe's file is in use
  ; while it does.
  ${If} ${Silent}
  ${OrIf} $PassiveMode = 1
    StrCpy $R9 1
  ${Else}
    !insertmacro HEPH_WORK_CAN_WRITE "$INSTDIR\${MAINBINARYNAME}.exe"
  ${EndIf}
  ${If} $R9 = 1
    !insertmacro HEPH_WORK_MOVE_ASIDE_IF_IN_USE "heph-work-mcp.exe"
    !insertmacro HEPH_WORK_MOVE_ASIDE_IF_IN_USE "heph-work-computer-helper.exe"
  ${EndIf}
  ${If} $UpdateMode = 1
    !insertmacro HEPH_WORK_CLEAR_APP_FOR_CHECK
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; heph-work.exe's own write can fail and be skipped.
  !insertmacro HEPH_WORK_RESTORE_APP
  !insertmacro HEPH_WORK_DELETE_ASIDE
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro HEPH_WORK_STOP_SIDECARS
  !insertmacro HEPH_WORK_DELETE_ASIDE
!macroend

; Deliberately NOT cleaning up the "launch at login" HKCU Run values here.
; Tauri's installer template inserts NSIS_HOOK_PREUNINSTALL unconditionally at
; the top of `Section Uninstall`, and an upgrading install runs the *previous*
; version's uninstaller (`ExecWait` in the `reinst_uninstall` branch) — so a
; DeleteRegValue in this hook would silently turn launch-at-login off on every
; update, not just on a real uninstall. `$UpdateMode` only distinguishes the two
; when the in-app updater drove it; a manually re-run installer looks like a
; plain uninstall. Leaving a stale Run value behind after an uninstall is
; cosmetic (Windows ignores an entry whose target is gone), so it wins over
; losing the user's setting on upgrade.
