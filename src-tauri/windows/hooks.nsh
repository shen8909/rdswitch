; Tauri NSIS 範本的安裝掛鉤（tauri.conf.json 的 bundle.windows.nsis.installerHooks）。
;
; 應用程式內更新啟動安裝程式時，會把 TEMP、TMP 指向只有系統管理員可寫入的資料夾
; （見 src/platform/winupdate.rs）。範本最後重新啟動的程式會繼承安裝程式的環境，
; 所以要先還原，否則它會繼續使用那個稍後就被清除的資料夾。
;
; 執行時機：範本在 Section Install 的結尾插入 NSIS_HOOK_POSTINSTALL，之後才在 .onInstSuccess
; 重新啟動程式（已核對 @tauri-apps/cli 2.12.6 的範本，升級時要再確認）。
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

!macro NSIS_HOOK_POSTINSTALL
  Push $R8
  Push $R9
  !insertmacro RDSWITCH_RESTORE_ENV TEMP
  !insertmacro RDSWITCH_RESTORE_ENV TMP
  Pop $R9
  Pop $R8
!macroend
