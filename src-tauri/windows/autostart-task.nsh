; 解除安裝時移除「開機自動啟動」的排程工作（由 hooks.nsh 載入）。
;
; 只移除執行本程式的那一個：同名的工作可能是舊版留下、指向別處的，或由使用者自己建立。
; 判斷方式與 src/autostart.rs 的 task_status 相同：直接讀工作排程器儲存的定義（UTF-16LE），
; 剛好有一個 <Command>，內容就是本程式的實際路徑。無法判斷時保留。

; 工作定義檔的大小上限（位元組），與 src/platform.rs 的 MAX_TASK_BYTES 相同。本程式的只有數 KB。
!define RDSWITCH_MAX_TASK_BYTES 1048576

; 與 src/platform.rs 的 TASK_NAME 相同（該處的測試會比對）。
!define RDSWITCH_TASK_NAME "rdswitch"

; 本程式執行檔的實際路徑；取不到時是空字串。
Var RdswitchExePath

; 把 $R9 裡的 FROM 換成 TO。
!macro RDSWITCH_REPLACE_IN_R9 FROM TO
  nsis_tauri_utils::StrReplace "$R9" "${FROM}" "${TO}"
  Pop $R9
!macroend

; 記下 EXE 的實際路徑（經過連結或短檔名時與 $INSTDIR 的寫法不同，排程裡存的是實際路徑）。
; 要在刪除執行檔之前呼叫。
!macro RDSWITCH_RESOLVE_EXE EXE
  Push $R7
  Push $R8
  Push $R9
  StrCpy $RdswitchExePath ""
  StrCpy $R9 "${EXE}"
  ; 只查詢屬性；FILE_SHARE_READ|WRITE|DELETE、OPEN_EXISTING
  System::Call 'kernel32::CreateFileW(w R9, i 0, i 7, p 0, i 3, i 0, p 0) p.R8'
  ${If} $R8 <> -1
    System::Call 'kernel32::GetFinalPathNameByHandleW(p R8, w .R9, i ${NSIS_MAX_STRLEN}, i 0) i.R7'
    System::Call 'kernel32::CloseHandle(p R8)'
    ; 回傳長度；緩衝區不夠時是需要的大小
    ${If} $R7 > 4
    ${AndIf} $R7 < ${NSIS_MAX_STRLEN}
      StrCpy $R8 $R9 4
      ${If} $R8 == "\\?\"
        StrCpy $RdswitchExePath $R9 "" 4
      ${EndIf}
    ${EndIf}
  ${EndIf}
  Pop $R9
  Pop $R8
  Pop $R7
!macroend

; 讀取工作定義檔 FILE 要執行的程式，放在 $R9；不是剛好一個、格式不符，或檔案太大時是空字串。
!macro RDSWITCH_READ_TASK_COMMAND FILE
  Push $R5
  Push $R6
  Push $R7
  Push $R8
  StrCpy $R9 ""
  StrCpy $R8 0
  ClearErrors
  FileOpen $R7 "${FILE}" r
  ${IfNot} ${Errors}
    ; 太大或取不到大小（負數）時跳到結尾，之後讀不到任何內容
    FileSeek $R7 0 END $R6
    ${If} $R6 >= 0
    ${AndIf} $R6 <= ${RDSWITCH_MAX_TASK_BYTES}
      FileSeek $R7 0 SET
    ${EndIf}
    ${Do}
      FileReadUTF16LE $R7 $R6
      ${If} ${Errors}
        ${ExitDo}
      ${EndIf}
      nsis_tauri_utils::StrReplace "$R6" "<Command>" ""
      Pop $R5
      ${If} $R5 != $R6
        IntOp $R8 $R8 + 1
        nsis_tauri_utils::StrReplace "$R5" "</Command>" ""
        Pop $R9
        ${If} $R9 == $R5
          ; 沒有在同一行結束，不是工作排程器的寫法
          IntOp $R8 $R8 + 1
        ${EndIf}
      ${EndIf}
    ${Loop}
    FileClose $R7
  ${EndIf}
  ClearErrors

  ${If} $R8 <> 1
    StrCpy $R9 ""
  ${EndIf}
  !insertmacro RDSWITCH_REPLACE_IN_R9 "$\r" ""
  !insertmacro RDSWITCH_REPLACE_IN_R9 "$\n" ""
  !insertmacro RDSWITCH_REPLACE_IN_R9 "$\t" ""
  !insertmacro RDSWITCH_REPLACE_IN_R9 "$\"" ""
  ; 路徑中可能出現的 XML 實體；&amp; 必須最後處理，否則會重複還原
  !insertmacro RDSWITCH_REPLACE_IN_R9 "&quot;" ""
  !insertmacro RDSWITCH_REPLACE_IN_R9 "&apos;" "'"
  !insertmacro RDSWITCH_REPLACE_IN_R9 "&amp;" "&"
  ${Do}
    StrCpy $R8 $R9 1
    ${If} $R8 != " "
      ${ExitDo}
    ${EndIf}
    StrCpy $R9 $R9 "" 1
  ${Loop}
  ${Do}
    StrCpy $R8 $R9 "" -1
    ${If} $R8 != " "
      ${ExitDo}
    ${EndIf}
    StrCpy $R9 $R9 -1
  ${Loop}
  Pop $R8
  Pop $R7
  Pop $R6
  Pop $R5
!macroend

; 移除執行本程式的排程工作；失敗時只顯示在詳細資料，不影響解除安裝。
!macro RDSWITCH_REMOVE_OWN_TASK
  ${If} $RdswitchExePath != ""
    Push $R8
    Push $R9
    ; 安裝程式是 32 位元，在 64 位元系統要經由 Sysnative 才看得到真正的 System32
    ${If} ${RunningX64}
      StrCpy $R8 "$WINDIR\Sysnative"
    ${Else}
      StrCpy $R8 "$SYSDIR"
    ${EndIf}
    !insertmacro RDSWITCH_READ_TASK_COMMAND "$R8\Tasks\${RDSWITCH_TASK_NAME}"
    ; 不分大小寫
    ${If} $R9 == $RdswitchExePath
      nsExec::Exec /TIMEOUT=10000 '"$R8\schtasks.exe" /Delete /TN "${RDSWITCH_TASK_NAME}" /F'
      Pop $R9
      ${If} $R9 == "0"
        DetailPrint "Removed the scheduled task that starts ${PRODUCTNAME} at login"
      ${Else}
        DetailPrint "Could not remove the scheduled task ${RDSWITCH_TASK_NAME} (exit code: $R9)"
      ${EndIf}
    ${EndIf}
    Pop $R9
    Pop $R8
  ${EndIf}
!macroend
