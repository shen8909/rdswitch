; 覆寫範本的 CheckIfAppIsRunning（由 hooks.nsh 載入，排在範本的 utils.nsh 之後）。
;
; 內容與 @tauri-apps/cli 2.12.6 的範本相同，只在每個 Abort 之前加上 RDSWITCH_RELEASE_LOCK：
; 使用者不同意關閉程式，或關不掉時，安裝程式的視窗會留在中止的畫面，鎖要在這之前釋放。
; Abort 之後沒有掛鉤可用，只能覆寫。範本改變時 CI 的 scripts/check-nsis.mjs 會失敗，要同步更新。

!macroundef CheckIfAppIsRunning
!macro CheckIfAppIsRunning executablePath productName
  !define UniqueID ${__LINE__}

  ; Replace {{product_name}} placeholder in the messages with the passed product name
  nsis_tauri_utils::StrReplace "$(appRunning)" "{{product_name}}" "${productName}"
  Pop $R1
  nsis_tauri_utils::StrReplace "$(appRunningOkKill)" "{{product_name}}" "${productName}"
  Pop $R2
  nsis_tauri_utils::StrReplace "$(failedToKillApp)" "{{product_name}}" "${productName}"
  Pop $R3

  !insertmacro RestartManager_StartSession $R0
  ${If} $R0 != ""
    !insertmacro RestartManager_RegisterFile $R0 "${executablePath}"
    ${If} $0 = 0
      System::Call 'RSTRTMGR::RmGetList(p R0, *i .r1, *i .r2, p 0, *i .r3) i .r0'
      ; ERROR_SUCCESS means no running processes, ERROR_MORE_DATA means there're some
      ${If} $0 = ${ERROR_MORE_DATA}
        ; The installer doesn't have permission to shut down the app (for example when the app runs elevated),
        ; so RmShutdown would fail with ERROR_FAIL_SHUTDOWN. Ask the user to close it instead of offering to kill it
        IntOp $0 $3 & ${RmRebootReasonPermissionDenied}
        ${If} $0 <> 0
          nsis_tauri_utils::StrReplace "$(noPermissionToCloseApp)" "{{product_name}}" "${productName}"
          Pop $R1
          StrCpy $R3 $R1
          Goto kill_failed_${UniqueID}
        ${EndIf}
        IfSilent kill_${UniqueID} 0
        ${IfThen} $PassiveMode != 1 ${|} MessageBox MB_OKCANCEL $R2 IDOK kill_${UniqueID} IDCANCEL cancel_${UniqueID} ${|}
        kill_${UniqueID}:
          ; Call manually here to get the result
          ; !insertmacro RestartManager_Shutdown $R0
          System::Call 'RSTRTMGR::RmShutdown(p R0, i ${RmForceShutdown}, p 0) i .r0'
          ${If} $0 = 0
            Goto app_check_done_${UniqueID}
          ${EndIf}
        kill_failed_${UniqueID}:
          IfSilent silent_${UniqueID} ui_${UniqueID}
          silent_${UniqueID}:
            System::Call 'kernel32::AttachConsole(i -1)i.r0'
            ${If} $0 != 0
              System::Call 'kernel32::GetStdHandle(i -11)i.r0'
              System::call 'kernel32::SetConsoleTextAttribute(i r0, i 0x0004)' ; set red color
              FileWrite $0 "$R1$\n"
            ${EndIf}
            !insertmacro RestartManager_EndSession $R0
            !insertmacro RDSWITCH_RELEASE_LOCK
            Abort
          ui_${UniqueID}:
            !insertmacro RestartManager_EndSession $R0
            !insertmacro RDSWITCH_RELEASE_LOCK
            Abort $R3
        cancel_${UniqueID}:
          !insertmacro RestartManager_EndSession $R0
          !insertmacro RDSWITCH_RELEASE_LOCK
          Abort $R1
        app_check_done_${UniqueID}:
      ${EndIf}
    ${EndIf}
    !insertmacro RestartManager_EndSession $R0
  ${EndIf}

  !undef UniqueID
!macroend
