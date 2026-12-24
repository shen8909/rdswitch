# 發版前實機驗證清單

自動化測試不涵蓋真實的 RustDesk、安裝與重新啟動，以下項目要在實機上做。沒做的項目請記為「未驗證」，不可視為通過。

依序做完「必做」才可發佈正式版；「選做」需要虛擬機或特定硬體，做得到就做，沒做的在發版紀錄列為「未驗證」。

## 準備

- 五個檔案的版本號已更新，`node scripts/check-version.mjs` 通過。
- 建立兩個測試用 profile，例如：
  - A：ID 伺服器 `192.0.2.10`、中繼 `192.0.2.11`、API `https://example.com`、公鑰填測試用字串（不可用 `-` 開頭）。
  - B：ID 伺服器 `192.0.2.20`，其餘欄位不同。
- `192.0.2.x` 是文件用位址，狀態圓點顯示紅色屬正常；要驗證綠色請改用自己的測試伺服器。
- 先記下測試機 RustDesk 原本的伺服器設定，測完改回。
- 日誌位置：Windows `C:\Windows\Logs\rdswitch`；macOS／Linux 為資料資料夾下的 `logs/`，以 root 執行時見 README。

## 必做

### 1. 建立預發行版

預發行版的建立與發佈照 README 的「預發行版與實機更新測試」。三個平台的作業依序執行，最後的「檢查 latest.json 與簽章」作業會確認版本、所有平台與網址，並以程式內嵌的公鑰驗證每個更新檔的簽章。整個流程通過才可以發佈草稿；這個檢查失敗時，刪除草稿後重新執行全部作業（只重跑 macOS 會留下舊的簽章）。

### 2. 由 0.2.0 升級（舊流程）

1. 照 README 用 `v0.2.0` 打包指向 `v0.3.0-rc.1` 清單的舊版並安裝。
2. 啟動後等橫幅出現，按「立即更新」。

預期：橫幅顯示 `0.3.0-rc.1`；程式更新後重新啟動，版本號正確，profile 與設定仍在。此路徑由舊版啟動安裝程式，**不會**用到受保護資料夾與 TEMP 掛鉤。

### 3. 由新版更新（受保護資料夾與 TEMP 掛鉤）

1. 在目前要發版的原始碼上，另存一份放在專案之外的設定檔，內容同 README 的 `rds-test-endpoint.json`，再加上較低的版本號 `"version": "0.2.9"`。
2. 執行 `npx tauri build --bundles nsis --config <該設定檔>`，安裝產出的安裝檔。
3. 另開 PowerShell 觀察：`while ($true) { Get-ChildItem -Recurse "$env:ProgramFiles\rdswitch-update" -ErrorAction SilentlyContinue | Select-Object FullName; Start-Sleep -Milliseconds 200 }`
4. 啟動程式，按「立即更新」。

預期：

- 更新期間出現 `rdswitch-update\rdswitch-setup.exe` 與 `rdswitch-update\temp\`。
- 以 `icacls "C:\Program Files\rdswitch-update"` 查看，一般使用者沒有寫入權限。
- 程式自動重新啟動；用 Process Explorer 等工具查看新行程的環境變數，`TEMP`、`TMP` 與更新前相同（不是 `rdswitch-update\temp`），且沒有 `RDSWITCH_RESTORE_TEMP`、`RDSWITCH_RESTORE_TMP`。
- 只重新啟動一次（只有一個 `rdswitch.exe` 是由安裝程式建立的）。另外手動執行一次安裝檔，在完成頁勾選「執行」，程式也能啟動。
- 下次啟動後幾秒，`rdswitch-update` 資料夾消失。若安裝程式當時還在執行，會留到再下一次啟動。

### 4. RustDesk 關閉與重啟（Windows，免安裝／無服務）

1. 未安裝 RustDesk 服務，啟動 RustDesk。
2. 在 rdswitch 切換到 profile A。
3. 在工作管理員「詳細資料」開啟「已提升權限」欄位，查看新的 `rustdesk.exe`。
4. 以系統匣方式啟動的 RustDesk（`--tray`）再切換一次。
5. 把 RustDesk 放在含中文的資料夾，重做步驟 1 至 3。

預期：

- RustDesk 關閉後自動重新開啟，四個欄位是 profile 的值。
- 「已提升權限」為「否」（停用 UAC 或內建 Administrator 的電腦為「是」）。
- 原本帶 `--tray` 的，重開後仍帶 `--tray`。
- 中文路徑一樣能重新開啟。
- `%APPDATA%\rdswitch\backups` 新增備份，總數不超過 20。
- 操作紀錄有 `profile.switch`。

另測：結束 `explorer.exe` 後切換。預期顯示「找不到 Windows 桌面」之類的訊息，RustDesk 不會以管理員身分啟動。

### 5. 管理員切換（Windows，已安裝服務）

1. 安裝 RustDesk 服務。
2. 啟動 rdswitch（應跳出 UAC），切換到 profile A，再切到 B，最後切到 Default。
3. 用 `rustdesk --option custom-rendezvous-server` 等指令（系統管理員終端機）核對四個欄位。

預期：

- 不需重開 RustDesk 就生效，四個欄位與 profile 一致；Default 清空四個欄位。
- 清單與系統匣只有一個 profile 標示「使用中」。
- 操作紀錄有 `profile.switch` 的開始與結果，不含伺服器欄位值或金鑰。

另測：停止 RustDesk 服務（`sc stop RustDesk`）後切換。預期目前的伺服器顯示「無法得知」，切換時說明服務沒有執行、如何啟動並拒絕，沒有新增備份，`%APPDATA%\RustDesk\config\RustDesk2.toml` 與服務的設定都沒有變更；重新啟動服務後可以切換。

失敗還原（寫入中途失敗、設定被停用）由單元測試涵蓋；若手邊有停用設定的客製版 RustDesk，切換時預期顯示「設定已被停用」且不變更任何值。

### 6. 開機排程（Windows）

1. 安裝在 `Program Files` 的版本，在設定開啟「開機自動啟動」。
2. 執行 `schtasks /Query /TN rdswitch /V /FO LIST`。
3. 登出再登入。
4. 關閉「開機自動啟動」，再查詢一次。

預期：

- 排程以目前帳號、最高權限、登入時執行，命令為 `Program Files` 內的執行檔加 `--minimized`。
- 登入後程式在系統匣啟動、不開視窗。
- 關閉後查不到排程。

另測指向其他執行檔的排程：

1. 在工作排程器把 `rdswitch` 的動作改成別的程式，重新啟動 rdswitch。
2. 停用該工作，重新啟動 rdswitch。
3. 重新啟用該工作，按主視窗的「移除排程」。

預期：步驟 1 主視窗顯示警告與那個程式的路徑，「開機自動啟動」為未啟用；步驟 2 沒有警告；步驟 3 排程消失，警告消失。

### 7. WebView2 與使用者資料夾（Windows）

CI 以系統管理員權限驗證 WebView2 的位置、使用者資料夾的權限與畫面能載入；完整的程式由使用者登入的桌面啟動要在這裡做。

1. 在一般的電腦（已有全機版 WebView2）啟動程式。
2. 結束程式，執行 `setx WEBVIEW2_BROWSER_EXECUTABLE_FOLDER C:\none` 與 `setx WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS --remote-debugging-port=9222`，登出再登入後啟動程式。測完以 `reg delete HKCU\Environment /v <名稱>` 刪除這兩個變數。
3. 結束程式，在系統管理員的命令提示字元執行 `reg add HKCU\Software\Policies\Microsoft\Edge\WebView2\BrowserExecutableFolder /v * /d C:\none` 後啟動程式。測完刪除這個機碼。

預期：

- 步驟 1 至 3：畫面正常。`app_*.log` 有「使用 WebView2」、`Program Files (x86)` 下的位置，與 `rdswitch-webview-data` 下以帳號 SID 命名的資料夾；該資料夾有 `EBWebView`，`%LOCALAPPDATA%\dev.rdswitch.app` 沒有新增或變更的檔案。步驟 2 另有兩筆忽略環境變數的警告，而且 9222 埠沒有開啟（`netstat -ano | findstr 9222`）。

## 選做

### 8. 解除安裝（Windows）

在虛擬機做，每次都重新安裝並在設定開啟「開機自動啟動」。

- 以安裝檔更新到同一版或新版時選擇不解除安裝，以及程式內更新：排程仍在。
- 解除安裝：排程消失。
- 在工作排程器把 `rdswitch` 的動作改成別的程式後解除安裝：排程仍在。

移除應用程式資料：

1. 重新安裝新版（不更新）並啟動一次。以一般權限的命令提示字元準備連結，再於程式執行中解除安裝，勾選刪除應用程式資料：

   ```bat
   mkdir C:\Users\Public\rdswitch-keep "%LOCALAPPDATA%\dev.rdswitch.app"
   echo keep> C:\Users\Public\rdswitch-keep\keep.txt
   mklink /J "%LOCALAPPDATA%\dev.rdswitch.app\link" C:\Users\Public\rdswitch-keep
   ```

2. 只在可還原的虛擬機做。重新安裝新版，在系統管理員的命令提示字元建立一般權限不能更改的資料夾，再以一般權限的命令提示字元把 `%LOCALAPPDATA%` 指向它，然後解除安裝並勾選刪除應用程式資料：

   ```bat
   rem 系統管理員
   mkdir "C:\Program Files\rdswitch-keep\dev.rdswitch.app"
   echo keep> "C:\Program Files\rdswitch-keep\dev.rdswitch.app\keep.txt"
   rem 一般權限
   reg add "HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders" /v "Local AppData" /t REG_EXPAND_SZ /d "C:\Program Files\rdswitch-keep" /f
   ```

   測完還原虛擬機。停用 UAC 並重新開機後，不更改登錄再做一次。

預期：

- 步驟 1：重新安裝後正常啟動；解除安裝時詢問是否結束程式，之後沒有錯誤訊息；`rdswitch-webview-data` 與 `%LOCALAPPDATA%\dev.rdswitch.app` 消失，`C:\Users\Public\rdswitch-keep\keep.txt` 還在（測完刪除），`%APPDATA%\rdswitch` 的 profile 也還在。
- 步驟 2：解除安裝完成，並說明有些資料無法移除；`keep.txt` 還在，日誌有 `uninstall` 錯誤。停用 UAC 時同樣有說明，`%LOCALAPPDATA%\dev.rdswitch.app` 保留。

### 9. 受保護資料夾無法使用時中止

1. 以系統管理員建立 `C:\Program Files\rdswitch-update\x.txt`。
2. 用第 3 節的舊版按「立即更新」。
3. 測完刪除該資料夾。

預期：顯示「無法把安裝檔放到只有系統管理員可寫入的位置」，安裝程式沒有啟動，版本不變，`x.txt` 沒有被刪除。

### 10. 安裝位置的檢查（Windows）

1. 手動執行安裝檔，把資料夾改成 `C:\rdswitch-test`（磁碟根目錄下新建的資料夾，預設所有使用者都能修改），啟動程式。
2. 依畫面說明重新執行安裝檔，改成 `C:\Program Files\rdswitch`，從開始功能表啟動。
3. 測完刪除 `C:\rdswitch-test`。

預期：

- 步驟 1：顯示程式與有問題的位置、原因、改裝方法與下載網址，語言與設定相同；按確定後程式結束，主視窗與系統匣圖示都沒有出現。`C:\Windows\Logs\rdswitch` 的 `app_*.log` 有一筆 `startup` 錯誤。
- 步驟 2：安裝程式先帶出 `C:\rdswitch-test`；改裝後正常啟動，profile 與設定仍在，開始功能表的捷徑指向新位置。

另測檔案使用中：裝在 `C:\Program Files\rdswitch`，在系統管理員的 PowerShell 執行 `$f = [IO.File]::Open("$env:ProgramFiles\rdswitch\x.dll", 'Create', 'Write', 'ReadWrite')` 後啟動程式。預期約 1.5 秒後說明 `x.dll` 正由其他程式使用，不提重新安裝。執行 `$f.Close()` 後可以正常啟動；測完刪除 `x.dll`。

另測 Program Files 是連結（只在可還原的虛擬機做，以 junction 指向另一個磁碟上權限相同的資料夾）。手動建立的 junction 會繼承磁碟根目錄的權限，通常所有使用者都能更改它，要先在系統管理員的命令提示字元收緊連結本身：`icacls "C:\Program Files" /inheritance:r /grant:r *S-1-5-32-544:F *S-1-5-18:F *S-1-5-32-545:RX /L`。收緊後須重新開機，因為收緊之前就開啟連結的程式，在關閉之前仍保有原本的權限。

- 收緊之前啟動程式：預期說明路徑經過連結、請改裝到實際位置，且不要刪除檔案。
- 收緊並重新開機之後：從原本的位置正常啟動；切換已安裝為服務、位於該連結下的 RustDesk 會成功；重做第 3 節，`rdswitch-update` 出現在實際位置，更新後正常重新啟動。
- 執行 `icacls "C:\Program Files" /grant *S-1-5-32-545:M /L`，讓一般使用者又可以更改連結本身，並讓程式保持執行（在執行這個指令之前啟動）：切換與更新都被拒絕，並指出 `C:\Program Files`。重新啟動程式則和收緊之前相同；改裝到實際位置後正常啟動。
- 重新收緊連結並重新開機，改為讓一般使用者可以更改實際位置的 `rdswitch` 資料夾：預期說明那個資料夾有問題，請系統管理員修正，不提重新安裝與下載網址。

另測：把執行檔放在只有系統管理員能更改、但不在 `Program Files` 的資料夾，啟動並開啟「開機自動啟動」。預期拒絕建立並說明原因。請在沒有既有排程的狀態下測。資料夾可在系統管理員的命令提示字元（cmd）建立：`mkdir C:\rdswitch-admin`，再執行 `icacls C:\rdswitch-admin /inheritance:r /grant *S-1-5-32-544:(OI)(CI)F *S-1-5-32-545:(OI)(CI)RX`。

### 11. 可被一般使用者更改的 RustDesk（Windows）

只在虛擬機做。安裝 RustDesk 服務後，以系統管理員讓一般使用者可以修改其安裝資料夾（`icacls "C:\Program Files\RustDesk" /grant *S-1-5-32-545:M`），再切換。測完以 `icacls "C:\Program Files\RustDesk" /remove:g *S-1-5-32-545` 移除，再以 `icacls` 確認一般使用者仍可讀取與執行。

預期：拒絕切換，畫面與日誌指出位置與原因，四個欄位沒有變更。

### 12. 沒有 WebView2 或版本太舊的電腦（安裝程式）

只在可還原、能連上網路且沒有 WebView2 的虛擬機做（例如舊版 Windows 10）。掛鉤的判斷已用模擬的登錄測試；微軟的安裝程式與更新程式的實際行為只能在這裡確認。

1. 手動執行安裝檔，安裝期間觀察 `C:\Program Files\rdswitch-webview2` 與 `%TEMP%`。
2. 還原虛擬機，中斷網路後再執行一次安裝檔。
3. 還原虛擬機，以一般權限執行微軟的 WebView2 安裝程式裝好個人版，中斷網路後再執行安裝檔；接上網路再執行一次。
4. 還原虛擬機，安裝 0.2.0 並裝好個人版 WebView2（移除全機版），中斷網路後以 `rdswitch_<版本>_x64-setup.exe /P /UPDATE /R` 模擬程式內更新；接上網路再執行一次。
5. 還原虛擬機，停用 WebView2 的自動更新並安裝 150 以前的全機版，安裝 0.2.0。以步驟 4 的指令執行，先中斷網路，再接上網路。

預期：

- 步驟 1：`MicrosoftEdgeWebview2Setup.exe` 只出現在 `rdswitch-webview2`，不在 `%TEMP%`；安裝後該資料夾消失，程式正常啟動。
- 步驟 2：訊息框說明需要的 WebView2 版本、目前的版本（none）、結束碼、處理方式與網址；按確定後安裝中止，沒有安裝 rdswitch，也沒有留下 `rdswitch-webview2`。
- 步驟 3：中斷網路時與步驟 2 相同，不沿用個人版；接上網路後裝好全機版，程式正常啟動。
- 步驟 4：中斷網路時同樣說明並中止，0.2.0 仍可啟動；接上網路後裝好全機版，更新完成並重新啟動。
- 步驟 5：中斷網路時訊息框列出目前的舊版本，按確定後中止，0.2.0 仍可啟動；接上網路後微軟的更新程式更新 WebView2（仍然不足時再執行內嵌的安裝程式），等它結束才繼續，更新完成並重新啟動。若 WebView2 稍後才更新完成，安裝卻先中止，代表微軟的程式沒有等待，掛鉤要改成等候登錄的版本改變。

### 13. WebView2 不符合要求時啟動，及使用者資料夾權限

只在可還原的虛擬機做步驟 1、2。

1. 移除全機版 WebView2，以一般權限執行微軟的安裝程式裝好個人版，啟動程式；再依畫面說明以系統管理員身分執行安裝程式，重新啟動程式。
2. 停用 WebView2 的自動更新並安裝 150 以前的全機版，啟動程式；再依畫面說明更新，重新啟動程式。
3. 程式執行中，以一般權限的檔案總管開啟 `C:\Program Files\rdswitch-webview-data`；再啟動一次程式。
4. 結束程式，在系統管理員的命令提示字元執行 `icacls "C:\Program Files\rdswitch-webview-data" /grant *S-1-5-32-545:M` 後啟動程式；再刪除整個資料夾，重新啟動程式。

預期：

- 步驟 1、2：先說明原因、處理方式與下載網址，語言與設定相同，按確定後程式結束，日誌有一筆 `startup` 錯誤；照說明處理後正常啟動。若微軟的安裝程式無法更新既有的舊版，要改寫畫面與 README 的說明。
- 步驟 3：檔案總管沒有權限開啟（不要按「繼續」，否則會加入自己的權限）；再次啟動時叫出既有的視窗，沒有錯誤訊息。
- 步驟 4：先說明 `rdswitch-webview-data` 可以由非系統管理員更改並結束；刪除後正常啟動，profile 與設定都還在。

### 14. 兩個工作階段同時使用

需要兩個系統管理員帳號 A、B，以「切換使用者」同時登入，兩邊都啟動 rdswitch。建議在虛擬機測試。安裝程式與本程式共用操作鎖已用獨立的測試程式驗證，完整的安裝、更新與關閉另一個工作階段只能實機確認。

以下「占住鎖」是指在系統管理員的 PowerShell 執行 `$f = [IO.File]::Open("$env:windir\Logs\rdswitch-lock\operation.lock", 'Open', 'ReadWrite', 'ReadWrite'); $f.Lock(0, 1)`，模擬切換一直沒做完（要先切換過一次，才有這個檔案）；放開是 `$f.Close()`。

1. A 切換的同時，B 手動執行安裝檔並同意關閉程式。重複數次。
2. A 占住鎖，B 按「立即更新」（舊版照第 3 節準備），下載完成 20 秒後放開；再做一次，改為 5 秒後放開。
3. A 占住鎖，B 手動執行安裝檔，等到訊息出現後先按「重試」，再按「取消」。
4. A 占住鎖，B 解除安裝，在訊息出現時按「取消」；放開後再解除安裝一次。
5. A 占住鎖，B 切換 profile。
6. 在 B 的安裝程式停在完成頁時，A 重新啟動程式並切換。
7. A 的程式執行中，B 手動執行安裝檔，在詢問是否關閉程式時按「取消」，讓中止的安裝視窗留著，A 切換 profile。解除安裝也做一次。
8. A 在 B 的更新下載完成、B 的程式結束後立刻占住鎖（可先執行一個每 50 毫秒重試上述指令的迴圈），等 B 的安裝程式出現訊息後按「取消」。

預期：

- 步驟 1：A 的切換要嘛完整完成，要嘛完全沒有開始，四個欄位不會新舊混合；RustDesk 有重新開啟。
- 步驟 2：第一次 B 顯示其他 rdswitch 正在變更設定，沒有更新；第二次在放開後完成更新。兩邊的程式都沒有在占住期間被關閉。更新完成後 A 的程式已被關閉，重新啟動後是新版，操作紀錄的更新結果只有一筆且正確。
- 步驟 3：約 60 秒後出現訊息，按「重試」會再等約 60 秒；按「取消」後兩邊的程式都還在執行，檔案沒有變更。
- 步驟 4：取消後程式與排程都沒有變更；放開後解除安裝完成，`C:\Windows\Logs\rdswitch-lock` 消失。
- 步驟 5：約 15 秒後顯示其他 rdswitch 正在變更設定，操作紀錄有一筆 B 的 `profile.switch` 失敗。
- 步驟 6：可以切換，不會被停在完成頁的安裝程式擋住。
- 步驟 7：中止的視窗還開著時，A 就可以切換，不會顯示其他 rdswitch 正在變更設定。
- 步驟 8：安裝程式關閉，B 原本的版本自動重新啟動，版本沒有變；A 放開後，下次啟動時操作紀錄有一筆更新失敗。

另測：刪除 `C:\Windows\Logs\rdswitch-lock` 後執行安裝檔，再切換一次。預期由安裝程式建立的資料夾可以正常使用。

### 15. UAC 輸入另一個管理員帳號

需要一個標準使用者 A 與一個系統管理員 B，建議在虛擬機測試。

1. 以 A 登入，啟動 rdswitch，在 UAC 輸入 B 的帳號密碼。
2. 未安裝 RustDesk 服務時，從主視窗與系統匣切換，並嘗試開啟「開機自動啟動」。
3. 安裝 RustDesk 服務後再切換一次。
4. 以 B 登入並啟動 rdswitch（同一個帳號），重做步驟 2。

預期：

- 步驟 2：主視窗顯示帳號不同的說明，目前的伺服器顯示「無法得知」；切換按鈕、系統匣的 profile 與「開機自動啟動」都停用。A 與 B 的 `RustDesk2.toml` 都沒有變更，也沒有建立排程。
- 步驟 3：可以切換且生效；「開機自動啟動」仍停用。
- 步驟 4：沒有警告，功能都正常。
- 操作紀錄的 `account` 是 B；`session_account` 在步驟 1 至 3 是 A，在步驟 4 是 B。

### 16. Linux

README 註明尚未在實體機器上測試。

1. 分別安裝 `.deb`、`.rpm`、`.AppImage` 並啟動，確認系統匣與主視窗。
2. 無服務的 RustDesk：啟動 RustDesk 後切換。預期 RustDesk 被結束後重新開啟，設定已更新，原本帶 `--tray` 的仍帶 `--tray`。
3. 已安裝服務：以一般使用者切換。預期只跳出一次系統密碼視窗，四個欄位生效。
4. 重做步驟 3，在密碼視窗按取消。預期顯示「已取消授權，未做任何變更」。
5. `systemctl stop rustdesk` 後切換。預期說明服務沒有執行並拒絕，不跳出密碼視窗。再啟動服務後切換，密碼視窗出現時停止服務，再輸入密碼：預期同樣拒絕，設定沒有變更。
6. 開啟「開機自動啟動」後登出再登入。預期程式自動啟動。
7. 驗證「立即更新」。舊版**不可**用 `v0.2.0` 打包：更新由已安裝的舊版執行，那樣測到的是舊流程。`.deb` 與 `.rpm` 各做一次：
   1. 在 Linux 上取出預發行版原始碼：`git clone --branch v0.3.0-rc.1 https://github.com/shen8909/rdswitch.git rdswitch-old`。
   2. 照第 3 節步驟 1 建立設定檔（含 `"version": "0.2.9"`），放在該資料夾之外。
   3. 在 `rdswitch-old` 執行 `npm ci --ignore-scripts`，再執行 `npx tauri build --bundles deb --config <該設定檔>`（rpm 改為 `--bundles rpm`）。
   4. 安裝 `src-tauri/target/release/bundle/` 裡的套件並啟動，按「立即更新」。

   預期：跳出系統密碼視窗；授權後版本變為 `0.3.0-rc.1`（`dpkg -s rdswitch`；`rpm -q rdswitch` 會顯示成 `0.3.0~rc.1`）、程式重新啟動、profile 仍在。在密碼視窗按取消時，版本不變。

   `.AppImage` 用 `--bundles appimage` 再做一次，預期不跳出密碼視窗。

   裝了預發行版 `.deb` 的電腦，之後手動改裝正式版時，`apt` 會當成降版（Debian 把 `0.3.0-rc.1` 排在 `0.3.0` 之後），要用 `sudo apt install --allow-downgrades ./<檔名>.deb`。程式內更新使用 `dpkg -i`，只會有警告；`.rpm` 沒有這個問題。

### 17. macOS

README 註明：除了伺服器切換服務的安裝與切換，尚未在實體 Mac 上測試。

1. 由 `.dmg` 安裝並啟動。預期出現 Gatekeeper 警告（未公證），允許後可開啟。
2. 無服務的 RustDesk：啟動 RustDesk 後切換。預期第一次出現 Apple 事件的授權視窗（含用途說明），同意後 RustDesk 結束並重新開啟，設定已更新。
3. 重設授權（`tccutil reset AppleEvents dev.rdswitch.app`）後再切換並拒絕授權。預期顯示錯誤，設定檔沒有被改寫。
4. 已安裝服務的 RustDesk：照 [macos-helper-test.md](macos-helper-test.md) 測試伺服器切換服務。第一次開啟時預期自動顯示一次安裝畫面；按「稍後」之後切換，預期顯示要先安裝伺服器切換服務，不要求管理員密碼。
5. 開啟「開機自動啟動」後登出再登入。預期程式自動啟動。
6. 照第 16 節步驟 7 驗證「立即更新」，打包目標改為 `--bundles app`，安裝方式改為把產出的 `rdswitch.app` 放進「應用程式」。

## 收尾

- 移除測試資料夾、測試用排程與 `C:\Program Files\rdswitch-update`，RustDesk 設定改回原值。
- 檢查日誌：沒有金鑰、密碼或伺服器欄位值。
- `CHANGELOG.md` 與實際合併內容一致，發版時把「未發布」改為日期。
