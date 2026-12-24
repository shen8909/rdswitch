; 解除安裝時移除 WebView2 留下的資料夾（由 hooks.nsh 載入）。
;
; - Program Files 的 rdswitch-webview-data 一定移除：裡面沒有使用者的設定，不必詢問。
; - 使用者自己的 dev.rdswitch.app 只在勾選「刪除應用程式資料」時移除。
;
; 不可使用 RMDir /r：它會進入 junction，刪除連結指向的內容。這些資料夾可能由一般權限的行程更改，
; 等於讓它以系統管理員權限刪除任何檔案。改由已安裝的 rdswitch.exe 移除：不進入連結，
; 而且使用者自己的資料夾以桌面使用者的一般權限移除，取不到該權限時不移除
; （見 src/platform/winuninstall.rs）。
; 範本對 dev.rdswitch.app 也使用 RMDir /r，所以把勾選的狀態清為 0，讓範本略過整段，
; 其中的登錄在這裡以相同的方式清除（scripts/check-nsis.mjs 會檢查範本的內容沒有改變）。
;
; 解除安裝程式的 _?= 參數可以把 $INSTDIR 指到任何資料夾，所以只在它與安裝時寫入 HKLM 的位置相同時才執行，
; 否則會以系統管理員權限執行別處的同名程式。

; 移除的結果，"0" 代表完成。
Var RdswitchDataResult
; 勾選了「刪除應用程式資料」時是 1。
Var RdswitchAppData

; 要在本程式結束之後、執行檔被刪除之前。移除不了也不影響解除安裝，不退回 RMDir /r。
; 登錄留到 RDSWITCH_REMOVE_REGISTRY 才清除：之後仍可能中止，先清除會讓下一次解除安裝認不出安裝位置而略過資料。
!macro RDSWITCH_REMOVE_DATA
  Push $R8
  Push $R9
  StrCpy $RdswitchAppData 0
  StrCpy $R9 ""
  ${If} $DeleteAppDataCheckboxState = 1
    StrCpy $DeleteAppDataCheckboxState 0
    StrCpy $RdswitchAppData 1
    StrCpy $R9 "--app-data"
  ${EndIf}
  StrCpy $RdswitchDataResult "not started"
  ReadRegStr $R8 HKLM "${MANUPRODUCTKEY}" ""
  ${If} $R8 == $INSTDIR
    ; 使用者可以讓開啟他的檔案一直等待，所以超過時間就結束它；正常時最多重試約 15 秒
    nsExec::Exec /TIMEOUT=60000 '"$INSTDIR\${MAINBINARYNAME}.exe" --remove-data $R9'
    Pop $RdswitchDataResult
  ${EndIf}
  ${If} $RdswitchDataResult != "0"
    DetailPrint "Could not remove all data (exit code: $RdswitchDataResult)"
  ${EndIf}
  ClearErrors
  Pop $R9
  Pop $R8
!macroend

; 勾選「刪除應用程式資料」時清除的登錄。要在檔案都已移除、不會再中止之後，而且還持有操作鎖：
; 釋放之後可能有另一個安裝程式寫入新的安裝位置。
!macro RDSWITCH_REMOVE_REGISTRY
  ${If} $RdswitchAppData = 1
    DeleteRegKey SHCTX "${MANUPRODUCTKEY}"
    DeleteRegKey /ifempty SHCTX "${MANUKEY}"
    DeleteRegValue HKCU "${MANUPRODUCTKEY}" "Installer Language"
    DeleteRegKey /ifempty HKCU "${MANUPRODUCTKEY}"
    DeleteRegKey /ifempty HKCU "${MANUKEY}"
  ${EndIf}
!macroend

; 沒有移除完時告訴使用者。訊息會停留，要在釋放操作鎖之後才顯示。
!macro RDSWITCH_REPORT_DATA
  ${If} $RdswitchDataResult != "0"
  ${AndIf} $PassiveMode <> 1
    ; 解除安裝程式介面只有英文；/S 無人值守時不顯示
    MessageBox MB_OK|MB_ICONEXCLAMATION "${PRODUCTNAME} was uninstalled, but some of its data could not be removed (exit code: $RdswitchDataResult).$\n$\nYou can delete what is left yourself:$\n$PROGRAMFILES64\rdswitch-webview-data$\n$\nIf you chose to delete the application data, also:$\n%APPDATA%\${BUNDLEID}$\n%LOCALAPPDATA%\${BUNDLEID}" /SD IDOK
  ${EndIf}
!macroend
