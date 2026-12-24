; 解除安裝時移除 WebView2 留下的資料夾（由 hooks.nsh 載入）。
;
; - Program Files 的 rdswitch-webview-data 一定移除：裡面沒有使用者的設定，不必詢問。
; - 使用者自己的 dev.rdswitch.app 只在勾選「刪除應用程式資料」時移除。
;
; 不可使用 RMDir /r：它會進入 junction，刪除連結指向的內容。這些資料夾可能由一般權限的行程更改，
; 等於讓它以系統管理員權限刪除任何檔案。改由已安裝的 rdswitch.exe 移除，它只移除連結本身
; （見 src/platform/winuninstall.rs）。
; 範本對 dev.rdswitch.app 也使用 RMDir /r，所以把勾選的狀態清為 0，讓範本略過整段，
; 其中的登錄在這裡以相同的方式清除（scripts/check-nsis.mjs 會檢查範本的內容沒有改變）。
;
; 解除安裝程式的 _?= 參數可以把 $INSTDIR 指到任何資料夾，所以只在它與安裝時寫入 HKLM 的位置相同時才執行，
; 否則會以系統管理員權限執行別處的同名程式。

; 移除的結果，"0" 代表完成。
Var RdswitchDataResult

; 要在本程式結束之後、執行檔被刪除之前。移除不了也不影響解除安裝，不退回 RMDir /r。
!macro RDSWITCH_REMOVE_DATA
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
  StrCpy $RdswitchDataResult "not started"
  ${If} $R8 == $INSTDIR
    ClearErrors
    ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --remove-data $R9' $R8
    ${IfNot} ${Errors}
      StrCpy $RdswitchDataResult $R8
    ${EndIf}
  ${EndIf}
  ${If} $RdswitchDataResult != "0"
    DetailPrint "Could not remove all data (exit code: $RdswitchDataResult)"
  ${EndIf}
  ClearErrors
  Pop $R9
  Pop $R8
!macroend

; 沒有移除完時告訴使用者。訊息會停留，要在釋放操作鎖之後才顯示。
!macro RDSWITCH_REPORT_DATA
  ${If} $RdswitchDataResult != "0"
  ${AndIf} $PassiveMode <> 1
    ; 解除安裝程式介面只有英文；/S 無人值守時不顯示
    MessageBox MB_OK|MB_ICONEXCLAMATION "${PRODUCTNAME} was uninstalled, but some of its data could not be removed (exit code: $RdswitchDataResult).$\n$\nYou can delete what is left yourself:$\n$PROGRAMFILES64\rdswitch-webview-data$\n%LOCALAPPDATA%\${BUNDLEID} (if you chose to delete the application data)" /SD IDOK
  ${EndIf}
!macroend
