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
;   範本在 Section Uninstall 的開頭插入 NSIS_HOOK_PREUNINSTALL，接著結束本程式、刪除執行檔，
;   最後插入 NSIS_HOOK_POSTUNINSTALL；由更新觸發的解除安裝 $UpdateMode 是 1
;   安裝時把安裝位置寫入 HKLM 的 ${MANUPRODUCTKEY}
;   勾選「刪除應用程式資料」時 $DeleteAppDataCheckboxState 是 1；範本只在這時使用 RMDir /r
;   範本以 MUI_PAGE_FINISH 建立完成頁，勾選「執行」時呼叫 MUI_FINISHPAGE_RUN_FUNCTION
;   範本的第一個區段是 Section WebView2，且在完成頁之後；其他地方不使用 $TEMP
;   範本載入 WordFunc.nsh（VersionCompare）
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

; 接受的 WebView2 最低主要版本，與 src/platform/winwebview.rs 的 MIN_MAJOR 相同（該處的測試會比對），
; 選擇這個版本的依據也寫在那裡。
!define RDSWITCH_MIN_WEBVIEW2 150

; 讀取全機版 WebView2 的版本到 $R9，位置與範本的 Section WebView2 相同；沒有安裝時是空字串。
; 可以使用時 $R8 是 1，沒有安裝或版本太舊時是 0。
; 依微軟文件，值不存在、是空字串或 0.0.0.0 都代表沒有安裝（範本只判斷空字串）。
; 不讀取個人版（HKCU）：本程式拒絕使用它（見 src/platform/winwebview.rs），裝了也無法啟動。
!macro RDSWITCH_READ_WEBVIEW2
  ${If} ${RunningX64}
    ReadRegStr $R9 HKLM "SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\${WEBVIEW2APPGUID}" "pv"
  ${Else}
    ReadRegStr $R9 HKLM "SOFTWARE\Microsoft\EdgeUpdate\Clients\${WEBVIEW2APPGUID}" "pv"
  ${EndIf}
  ${If} $R9 == "0.0.0.0"
    StrCpy $R9 ""
  ${EndIf}
  ${If} $R9 == ""
    StrCpy $R8 0
  ${Else}
    ; 2 代表第二個版本較新
    ${VersionCompare} "$R9" "${RDSWITCH_MIN_WEBVIEW2}.0.0.0" $R8
    ${If} $R8 = 2
      StrCpy $R8 0
    ${Else}
      StrCpy $R8 1
    ${EndIf}
  ${EndIf}
!macroend

; 結束碼放在 $1：範本的 webview2InstallError 訊息會顯示它。
!macro RDSWITCH_RUN_WEBVIEW2 COMMAND
  ClearErrors
  ExecWait '${COMMAND}' $1
  ${If} ${Errors}
    StrCpy $1 "unknown (not started)"
  ${EndIf}
!macroend

; 執行內嵌的微軟安裝程式，為所有使用者安裝 WebView2。
!macro RDSWITCH_INSTALL_WEBVIEW2
  CreateDirectory "$PROGRAMFILES64\rdswitch-webview2"
  File "/oname=$PROGRAMFILES64\rdswitch-webview2\MicrosoftEdgeWebview2Setup.exe" "${WEBVIEW2BOOTSTRAPPERPATH}"
  !insertmacro RDSWITCH_RUN_WEBVIEW2 '"$PROGRAMFILES64\rdswitch-webview2\MicrosoftEdgeWebview2Setup.exe" ${WEBVIEW2INSTALLERARGS} /install'
  Delete "$PROGRAMFILES64\rdswitch-webview2\MicrosoftEdgeWebview2Setup.exe"
  RMDir "$PROGRAMFILES64\rdswitch-webview2"
!macroend

; 以 $R7（微軟的更新程式）更新已安裝的全機版 WebView2。
; 參數與範本更新 WebView2 時相同，另外加上安裝時使用的參數（不顯示視窗，也才會等到更新結束）。
!macro RDSWITCH_UPDATE_WEBVIEW2
  !insertmacro RDSWITCH_RUN_WEBVIEW2 '"$R7" /install appguid=${WEBVIEW2APPGUID}&needsadmin=true ${WEBVIEW2INSTALLERARGS}'
!macroend

; 取代範本的 Section WebView2，由這裡安裝 WebView2。
; 範本把微軟的安裝程式放在 %TEMP% 再以系統管理員權限執行，一般權限的行程可以在執行前替換它，
; 或先在旁邊放好 DLL。這裡改放在 Program Files 之下，只有系統管理員可以寫入。
; 不用 $PLUGINSDIR：它本身雖有權限保護，上層的 %TEMP% 仍允許使用者把整個資料夾改名換掉。
; 安裝程式要用內嵌的（tauri.conf.json 的 webviewInstallMode 為 embedBootstrapper）：
; 預設的 downloadBootstrapper 用 NSISdl 下載，它不支援 TLS，https:// 的網址也以明文 HTTP 連線，
; 而且不驗證下載的檔案。
;
; 範本的區段一律停用，不能靠「已安裝就會略過」：個人版的登錄（HKCU）由使用者控制，
; 可以在兩次讀取之間改掉，讓這裡略過、範本卻執行 %TEMP% 的檔案。
;
; 已有全機版但版本太舊時，由微軟的更新程式更新；它的位置只讀 HKLM（範本找不到時會改讀使用者可改寫的
; HKCU，並以系統管理員權限執行）。找不到更新程式，或更新之後版本仍不足時，再試內嵌的安裝程式，
; 它會一併安裝更新程式。
;
; 最後仍沒有可用的全機版時中止安裝，否則裝好的程式會拒絕啟動。更新時也一樣（範本在更新時不安裝
; WebView2）：只有個人版或舊版 WebView2 的電腦仍可使用舊版程式，換成新版反而無法啟動。
; 這個區段在複製檔案之前，中止時舊版維持原狀。
!macro RDSWITCH_SECTION_WEBVIEW2
  Section "-RdswitchWebView2" RdswitchSectionWebView2
    Push $1
    Push $R7
    Push $R8
    Push $R9

    ; 範本的區段緊接在這個區段之後。名稱不符代表範本已改變，不可以繼續
    IntOp $R8 ${RdswitchSectionWebView2} + 1
    SectionGetText $R8 $R9
    ${If} $R9 != "WebView2"
      Abort "Unexpected installer layout"
    ${EndIf}
    SectionSetFlags $R8 0

    !insertmacro RDSWITCH_READ_WEBVIEW2
    ${If} $R8 = 0
      DetailPrint "$(installingWebview2)"
      ; 以登錄的結果為準：裝好了但結束碼不是 0（例如需要重新開機）時不中止，結束碼是 0 但版本仍不足則繼續處理
      ${If} $R9 != ""
        ${If} ${RunningX64}
          ReadRegStr $R7 HKLM "SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate" "path"
        ${Else}
          ReadRegStr $R7 HKLM "SOFTWARE\Microsoft\EdgeUpdate" "path"
        ${EndIf}
        ${If} ${FileExists} "$R7"
          !insertmacro RDSWITCH_UPDATE_WEBVIEW2
          !insertmacro RDSWITCH_READ_WEBVIEW2
        ${EndIf}
      ${EndIf}
      ${If} $R8 = 0
        !insertmacro RDSWITCH_INSTALL_WEBVIEW2
        !insertmacro RDSWITCH_READ_WEBVIEW2
      ${EndIf}

      ${If} $R8 = 1
        DetailPrint "$(webview2InstallSuccess)"
      ${Else}
        DetailPrint "$(webview2InstallError)"
        ${If} $R9 == ""
          StrCpy $R9 "none"
        ${EndIf}
        ; 安裝程式介面只有英文；/S 無人值守時不顯示。網址與 winwebview.rs 相同
        MessageBox MB_OK|MB_ICONSTOP "${PRODUCTNAME} was not installed. It needs Microsoft Edge WebView2 ${RDSWITCH_MIN_WEBVIEW2} or later installed for all users, which could not be installed or updated (installed version: $R9, exit code: $1). A copy installed only for your account cannot be used. If ${PRODUCTNAME} is already on this computer, it was left as it is.$\n$\nCheck the internet connection and run this installer again. If it still fails, download WebView2 from the address below, right-click the file and choose $\"Run as administrator$\", then run this installer again. If your company or school manages updates, contact your administrator.$\n$\nhttps://developer.microsoft.com/microsoft-edge/webview2/consumer/" /SD IDOK
        Abort "$(webview2AbortError)"
      ${EndIf}
    ${EndIf}

    Pop $R9
    Pop $R8
    Pop $R7
    Pop $1
  SectionEnd
!macroend

; 取代 MUI2 的同名巨集，內容相同，只換掉完成頁「執行」的函式，並加入 WebView2 的區段。
; 函式與區段放在巨集裡，因為範本在載入這個檔案之後才定義 MAINBINARYNAME 等名稱；
; 完成頁又在範本的所有區段之前，所以這個區段最先執行。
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

  !insertmacro RDSWITCH_SECTION_WEBVIEW2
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

; 解除安裝時移除 WebView2 留下的資料夾（src/platform/winuninstall.rs）。更新時不移除：
; 其他使用者的 rdswitch 可能還在執行。profile、設定、日誌與操作紀錄保留。
; - Program Files 的 rdswitch-webview-data 一定移除：裡面沒有使用者的設定，不必詢問。
; - 使用者自己的 dev.rdswitch.app 只在勾選「刪除應用程式資料」時移除。
;
; 這個檔案不可使用 RMDir /r：它會進入 junction，刪除連結指向的內容。這些資料夾可能由一般權限的行程更改，
; 等於讓它以系統管理員權限刪除任何檔案。改由已安裝的 rdswitch.exe 移除，它只移除連結本身。
; 範本對 dev.rdswitch.app 也使用 RMDir /r，所以把勾選的狀態清為 0，讓範本略過整段，
; 其中的登錄在這裡以相同的方式清除（scripts/check-nsis.mjs 會檢查範本的內容沒有改變）。
;
; 解除安裝程式的 _?= 參數可以把 $INSTDIR 指到任何資料夾，所以只在它與安裝時寫入 HKLM 的位置相同時才執行，
; 否則會以系統管理員權限執行別處的同名程式。
;
; 要在執行檔被刪除之前做，所以先以範本的方式結束本程式；使用者取消時就在這裡中止，還沒有移除任何東西。
; 最後移除不了也不影響解除安裝，不退回 RMDir /r。
!macro NSIS_HOOK_PREUNINSTALL
  ${If} $UpdateMode <> 1
    !insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"
    Push $R8
    Push $R9
    ReadRegStr $R8 HKLM "${MANUPRODUCTKEY}" "" ; 下面可能會刪除它
    StrCpy $R9 ""
    ${If} $DeleteAppDataCheckboxState = 1
      StrCpy $DeleteAppDataCheckboxState 0
      DeleteRegKey SHCTX "${MANUPRODUCTKEY}"
      DeleteRegKey /ifempty SHCTX "${MANUKEY}"
      DeleteRegValue HKCU "${MANUPRODUCTKEY}" "Installer Language"
      DeleteRegKey /ifempty HKCU "${MANUPRODUCTKEY}"
      DeleteRegKey /ifempty HKCU "${MANUKEY}"
      StrCpy $R9 "--app-data"
    ${EndIf}
    ${If} $R8 == $INSTDIR
      ClearErrors
      ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --remove-data $R9' $R9
      ${If} ${Errors}
        StrCpy $R9 "not started"
      ${EndIf}
    ${Else}
      StrCpy $R9 "not started"
    ${EndIf}
    ${If} $R9 != "0"
      DetailPrint "Could not remove all data (exit code: $R9)"
      ; 解除安裝程式介面只有英文；/S 無人值守時不顯示
      ${If} $PassiveMode <> 1
        MessageBox MB_OK|MB_ICONEXCLAMATION "Some data of ${PRODUCTNAME} could not be removed (exit code: $R9). ${PRODUCTNAME} itself will still be uninstalled.$\n$\nYou can delete what is left yourself:$\n$PROGRAMFILES64\rdswitch-webview-data$\n%LOCALAPPDATA%\${BUNDLEID} (if you chose to delete the application data)" /SD IDOK
      ${EndIf}
    ${EndIf}
    ClearErrors
    Pop $R9
    Pop $R8
  ${EndIf}
!macroend

; 移除協調多個使用者的操作鎖（src/platform.rs 的 open_operation_lock）；資料夾只有系統管理員能存取。
; 更新時不移除：其他使用者的 rdswitch 可能還在執行。
; 其他使用者正持有鎖時檔案刪不掉，留下空的鎖檔，不影響解除安裝。
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    Delete "$WINDIR\Logs\rdswitch-lock\operation.lock"
    RMDir "$WINDIR\Logs\rdswitch-lock"
    ClearErrors
  ${EndIf}
!macroend
