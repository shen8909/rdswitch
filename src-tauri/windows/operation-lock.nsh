; 安裝與解除安裝期間持有全機的操作鎖（由 hooks.nsh 載入）。
;
; 範本以 Restart Manager 強制關閉所有工作階段的 rdswitch。別人若正在切換，RustDesk 的設定會只改到一半，
; 所以關閉之前要先等到鎖；持有期間仍在執行的 rdswitch 都不能開始新的操作，可以放心關閉。
; 行程結束時作業系統會釋放鎖，安裝程式當掉也不會一直佔住。
;
; 鎖檔的位置、權限與上鎖範圍要和 src/platform.rs 的 open_operation_lock 一致（該處的測試會比對）：
; 權限較寬時本程式會拒絕使用，所有變更設定的操作都會失敗。
; 0.2.0 以前的版本不使用這個鎖，由它升級時仍可能中斷別人的切換。

!define RDSWITCH_LOCK_DIR "$WINDIR\Logs\rdswitch-lock"
!define RDSWITCH_LOCK_NAME "operation.lock"
!define RDSWITCH_LOCK_DIR_SDDL "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"
!define RDSWITCH_LOCK_FILE_SDDL "O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)"
; 每 100 毫秒試一次，約 60 秒後才詢問使用者。切換通常幾秒內完成
!define RDSWITCH_LOCK_TRIES 600

; 持有中的鎖檔 handle；沒有持有時是空字串。
Var RdswitchLock

; 依 SDDL 準備 SECURITY_ATTRIBUTES 放在 $R6，安全性描述元放在 $R7；失敗時 $R6 是 0。
!macro RDSWITCH_SECURITY_ATTRIBUTES SDDL
  StrCpy $R6 0
  StrCpy $R8 "${SDDL}"
  System::Call 'advapi32::ConvertStringSecurityDescriptorToSecurityDescriptorW(w R8, i 1, *p .R7, p 0) i.R8'
  ${If} $R8 <> 0
    System::Call '*(&l4, p R7, i 0) p.R6'
  ${EndIf}
!macroend

!macro RDSWITCH_FREE_SECURITY_ATTRIBUTES
  System::Free $R6
  System::Call 'kernel32::LocalFree(p R7)'
!macroend

; 取得鎖。資料夾與鎖檔不存在時建立，否則別的 rdswitch 可能剛好在這之後建立它並開始切換。
; 開不了鎖檔時照常繼續：本程式在同樣的情況會拒絕操作，不會有切換被中斷；擋下來反而無法以重新安裝修復。
; 一直等不到時由使用者決定；選擇不等時設定錯誤旗標且不持有鎖，由呼叫端中止，此時還沒有任何變更。
!macro RDSWITCH_HOLD_LOCK DIR DIR_SDDL FILE_SDDL
  Push $R5
  Push $R6
  Push $R7
  Push $R8
  Push $R9

  StrCpy $R5 "${DIR}"
  StrCpy $R9 -1
  !insertmacro RDSWITCH_SECURITY_ATTRIBUTES "${DIR_SDDL}"
  ${If} $R6 <> 0
    ; 已存在時會失敗，不影響後面的步驟
    System::Call 'kernel32::CreateDirectoryW(w R5, p R6)'
    !insertmacro RDSWITCH_FREE_SECURITY_ATTRIBUTES
  ${EndIf}
  StrCpy $R5 "$R5\${RDSWITCH_LOCK_NAME}"
  !insertmacro RDSWITCH_SECURITY_ATTRIBUTES "${FILE_SDDL}"
  ${If} $R6 <> 0
    ; GENERIC_READ|GENERIC_WRITE、FILE_SHARE_READ|FILE_SHARE_WRITE、OPEN_ALWAYS、
    ; FILE_ATTRIBUTE_NORMAL|FILE_FLAG_OPEN_REPARSE_POINT，與 winadminfile.rs 相同
    System::Call 'kernel32::CreateFileW(w R5, i 0xC0000000, i 3, p R6, i 4, i 0x00200080, p 0) p.R9'
    !insertmacro RDSWITCH_FREE_SECURITY_ATTRIBUTES
  ${EndIf}

  ${If} $R9 = -1
    DetailPrint "Could not open $R5; continuing without it"
  ${Else}
    StrCpy $R8 0
    ${Do}
      ; 獨占鎖定整個檔案、不等待，與 Rust 的 File::try_lock 互斥
      System::Call 'kernel32::LockFile(p R9, i 0, i 0, i -1, i -1) i.R7'
      ${If} $R7 <> 0
        ${ExitDo}
      ${EndIf}
      ${If} $R8 = 0
        DetailPrint "Waiting for ${PRODUCTNAME} to finish changing the RustDesk settings..."
      ${EndIf}
      IntOp $R8 $R8 + 1
      ${If} $R8 >= ${RDSWITCH_LOCK_TRIES}
        StrCpy $R8 1
        ; 安裝程式介面只有英文；/S 無人值守時不顯示，直接中止
        ${If} ${Cmd} `MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "${PRODUCTNAME} is still changing the RustDesk settings, possibly for another user who is signed in to this computer. Closing it now could leave the settings half changed.$\n$\nChoose Retry to keep waiting, or Cancel to stop without changing anything." /SD IDCANCEL IDCANCEL`
          System::Call 'kernel32::CloseHandle(p R9)'
          StrCpy $R9 ""
          ${ExitDo}
        ${EndIf}
      ${EndIf}
      Sleep 100
    ${Loop}
    StrCpy $RdswitchLock $R9
  ${EndIf}

  ClearErrors
  ${If} $R9 == ""
    SetErrors
  ${EndIf}
  Pop $R9
  Pop $R8
  Pop $R7
  Pop $R6
  Pop $R5
!macroend

; 選擇不等之後，中止時顯示在詳細資料的說明。
!define RDSWITCH_LOCK_REFUSED "Stopped: ${PRODUCTNAME} is still changing the RustDesk settings. Nothing was changed."

; 釋放鎖；沒有持有時不做任何事。以 Abort 中止之前也要釋放：安裝程式的視窗會留著，
; 使用者關掉它之前行程不會結束，所有工作階段都不能切換。
!macro RDSWITCH_RELEASE_LOCK
  ${If} $RdswitchLock != ""
    System::Call 'kernel32::CloseHandle(p $RdswitchLock)'
    StrCpy $RdswitchLock ""
  ${EndIf}
!macroend

; 移除鎖檔與資料夾，要先釋放。別人仍開著時刪不掉，留下空的鎖檔，不影響解除安裝。
!macro RDSWITCH_REMOVE_LOCK
  Delete "${RDSWITCH_LOCK_DIR}\${RDSWITCH_LOCK_NAME}"
  RMDir "${RDSWITCH_LOCK_DIR}"
  ClearErrors
!macroend
