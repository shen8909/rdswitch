; Tauri NSIS 範本的安裝掛鉤（tauri.conf.json 的 bundle.windows.nsis.installerHooks）。
;
; 應用程式內更新啟動安裝程式時，會把 TEMP、TMP 指向只有系統管理員可寫入的資料夾
; （見 src/platform/winupdate.rs）。安裝後重新啟動的程式會繼承安裝程式的環境，
; 所以要先還原，否則它會繼續使用那個稍後就被清除的資料夾。
;
; 安裝後的啟動也由這裡處理，不使用範本的 nsis_tauri_utils::RunAsUser：它先以一般權限建立行程，
; 本程式要求系統管理員權限（requireAdministrator）所以必定失敗，接著改用 ShellExecuteW。
; 安裝程式已提升權限，而 ShellExecuteW 會查詢使用者可改寫的 HKCU 檔案關聯（exefile），
; 一般權限的行程可藉此讓自己的程式以系統管理員身分執行。Exec 以絕對路徑直接建立行程，不經過 shell。
; 啟動失敗時不退回範本的做法，顯示訊息請使用者自行開啟（被動更新時看不到 DetailPrint 的內容）。
;
; 依賴範本與 MUI2 的這些行為（已核對 @tauri-apps/cli 2.12.6、nsis_tauri_utils 0.5.3、NSIS 3.13，
; 升級時要再確認；CI 以 scripts/check-nsis.mjs 檢查產生的安裝腳本）：
;   範本在 Section Install 的結尾插入 NSIS_HOOK_POSTINSTALL，之後才在 .onInstSuccess
;   依 $CMDLINE 的 /R 重新啟動程式
;   範本在 Section Uninstall 插入 NSIS_HOOK_POSTUNINSTALL；由更新觸發的解除安裝 $UpdateMode 是 1
;   範本以 MUI_PAGE_FINISH 建立完成頁，勾選「執行」時呼叫 MUI_FINISHPAGE_RUN_FUNCTION
;
; 與啟動端的約定，變數名稱不可更改（舊版程式會用同樣的名稱啟動新版安裝程式）：
;   RDSWITCH_RESTORE_<名稱> 不存在：不是由應用程式內更新啟動，不做任何事
;   RDSWITCH_RESTORE_<名稱> 是空字串：原本沒有設定這個變數，移除它
;
; 原值來自使用者的環境，只能當成資料：以暫存器（R9）交給 System 外掛，
; 不可寫成 $R9 展開到呼叫字串裡，否則內容會被當成呼叫語法解析。
; 還原的結果與使用者自己啟動程式時的環境相同，不會多給任何權限。

!macro RDSWITCH_RESTORE_ENV NAME
  ClearErrors
  ReadEnvStr $R9 "RDSWITCH_RESTORE_${NAME}"
  ${IfNot} ${Errors}
    ${If} $R9 == ""
      System::Call 'kernel32::SetEnvironmentVariable(t "${NAME}", p 0)i.R8'
    ${Else}
      System::Call 'kernel32::SetEnvironmentVariable(t "${NAME}", t R9)i.R8'
    ${EndIf}
    ${If} $R8 = 0
      DetailPrint "Could not restore the ${NAME} environment variable"
    ${EndIf}
    System::Call 'kernel32::SetEnvironmentVariable(t "RDSWITCH_RESTORE_${NAME}", p 0)'
  ${EndIf}
!macroend

; ARGS 會展開成命令列的一部分，只能傳入安裝程式自己的命令列參數或空字串。
!macro RDSWITCH_RUN_APP ARGS
  ClearErrors
  Exec '"$INSTDIR\${MAINBINARYNAME}.exe" ${ARGS}'
  ${If} ${Errors}
    DetailPrint "Could not start ${MAINBINARYNAME}.exe"
    ; 安裝程式介面只有英文；/S 無人值守時不顯示
    MessageBox MB_OK|MB_ICONEXCLAMATION "${MAINBINARYNAME} is installed but could not be started. Please start it manually." /SD IDOK
  ${EndIf}
!macroend

; 取代 MUI2 的同名巨集，內容相同，只換掉完成頁「執行」的函式。
; 函式放在巨集裡，因為範本在載入這個檔案之後才定義 MAINBINARYNAME。
!macroundef MUI_PAGE_FINISH
!macro MUI_PAGE_FINISH
  !verbose push
  !verbose ${MUI_VERBOSE}
  !define /redef MUI_FINISHPAGE_RUN_FUNCTION RdswitchRunFromFinishPage
  !insertmacro MUI_PAGE_INIT
  !insertmacro MUI_PAGEDECLARATION_FINISH
  !verbose pop

  Function RdswitchRunFromFinishPage
    !insertmacro RDSWITCH_RUN_APP ""
  FunctionEnd
!macroend

!macro NSIS_HOOK_POSTINSTALL
  Push $R8
  Push $R9
  !insertmacro RDSWITCH_RESTORE_ENV TEMP
  !insertmacro RDSWITCH_RESTORE_ENV TMP
  ; 條件與範本的 .onInstSuccess 相同；一般模式由完成頁決定要不要啟動
  ${If} $PassiveMode = 1
  ${OrIf} ${Silent}
    ${GetOptions} $CMDLINE "/R" $R9
    ${IfNot} ${Errors}
      ${GetOptions} $CMDLINE "/ARGS" $R9
      ; 清空後 .onInstSuccess 找不到 /R，不會再以 RunAsUser 啟動一次
      StrCpy $CMDLINE ""
      !insertmacro RDSWITCH_RUN_APP "$R9"
    ${EndIf}
  ${EndIf}
  Pop $R9
  Pop $R8
!macroend

; 移除協調多個使用者的操作鎖（src/platform.rs 的 open_operation_lock）；資料夾只有系統管理員能存取。
; 更新時不移除：其他使用者的 rdswitch 可能還在執行。日誌與操作紀錄保留。
; 其他使用者正持有鎖時檔案刪不掉，留下空的鎖檔，不影響解除安裝。
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    Delete "$WINDIR\Logs\rdswitch-lock\operation.lock"
    RMDir "$WINDIR\Logs\rdswitch-lock"
    ClearErrors
  ${EndIf}
!macroend
