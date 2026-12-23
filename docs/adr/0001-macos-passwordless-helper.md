# 0001：macOS 以 root 小工具與核准清單免密碼切換

- 狀態：提議中（sudoers 規則與其殘餘風險、「安裝時核准官方預設」、「切換前驗證 RustDesk 官方簽章」已於 2026-12-23 由使用者決定；其餘待確認）
- 日期：2026-12-23
- 範圍：只有 macOS，且 RustDesk 已裝成系統服務。目前只有核心（`src-tauri/src/machelper`、`src-tauri/helper`），介面尚未接上，也不會被打包。

## 背景

RustDesk 在 macOS 裝成服務後，生效的設定在 root 擁有的 `RustDesk2.toml`，執行中的服務又把設定放在記憶體，所以切換伺服器需要 root 權限並重新啟動服務。

現有的做法（以管理員權限執行 `rustdesk --option`）在 macOS 不可行：`/Applications` 是 `root:admin 0775`，無法確認要以 root 執行的 RustDesk 沒有被換掉，因此目前 macOS 的服務切換是停用的。

2026-12-23 在實機（macOS 27.3、arm64）確認：把 `com.carriez.RustDesk_server`（`gui/<uid>`）與 `com.carriez.RustDesk_service`（`system`）都 bootout，修改 root 設定檔後再 bootstrap，新值會保留並同步到使用者的設定檔。所以不需要執行 RustDesk 就能切換。

## 考慮過的方案

| 方案 | 不採用的原因 |
|---|---|
| 以 root 執行 `rustdesk --option` | 無法確認執行檔可信（見上） |
| 每次切換都用 `osascript … with administrator privileges` | 每次都要輸入密碼，不符合「從系統匣快速切換」的需求；可作為小工具未安裝時的替代 |
| `SMAppService`／`SMJobBless` 加 XPC 常駐服務 | 需要 Apple Developer 簽章，專案目前沒有；還要多一個常駐的 root 程式 |
| setuid 執行檔 | 呼叫者能控制的環境更多，也沒有 sudo 的紀錄與參數限制 |
| sudoers 直接放行 `launchctl`、`cp` 等指令 | 規則難以限制到只做這件事，等同給予 root |
| **sudoers 放行單一小工具，加上 root 擁有的核准清單** | 採用 |

## 決策

### 組成

| 項目 | 路徑 | 擁有者與權限 |
|---|---|---|
| 小工具 | `/Library/PrivilegedHelperTools/rdswitch-helper` | root:wheel 0755 |
| 核准清單 | `/Library/Application Support/rdswitch/approved.json` | root:wheel 0644 |
| 鎖定檔、備份（最新 20 份） | 同資料夾的 `lock`、`backups/` | 0600、0700 |
| sudoers 規則 | `/etc/sudoers.d/rdswitch` | root:wheel 0440 |

規則只允許一位使用者、不帶任何參數：

```
#<uid> ALL=(root) NOPASSWD: NOSETENV: /Library/PrivilegedHelperTools/rdswitch-helper ""
```

- **不帶參數 = 切換**，stdin 只收一個 ID。**帶參數 = 管理操作**（`install <uid>`、`approve`、`remove`、`uninstall`），規則不涵蓋，一律需要管理員授權。
- **`NOSETENV`**：即使管理員在其他地方放寬了 `setenv`，呼叫者也不能替小工具指定環境變數。
- **ID** 是四個欄位的 SHA-256（含用途標記與各欄位長度）。清單只存內容、不存 ID，由小工具重新計算，因此不會不一致。
- **官方預設**（四個欄位都空白，介面上的 Default）在第一次安裝或清單重設時一併核准，介面必須在安裝畫面說明。升級時清單原封不動，管理員移除過的項目（包括官方預設）不會被加回去。
- 小工具是獨立的執行檔，不連結 Tauri／WebKit，不直接執行 RustDesk，也不寫入使用者可寫的路徑。

### 切換流程

1. 檢查：以 root 執行、`SUDO_UID` 是一般使用者且等於清單內的 uid、ID 在清單內、欄位重新驗證、服務正在執行、要重新啟動的工作定義存在且安全、設定檔可以安全改寫，最後驗證 RustDesk 的官方簽章。任何一項不符就結束，什麼都還沒停。
2. 停止代理程式與服務，確認工作已從 launchd 消失。
3. 重新讀取設定（RustDesk 結束時可能回寫）、備份、原子寫入、讀回。
4. 重新啟動由小工具停止的工作，連續三次確認都已載入。**不論前面成敗都會執行。**
5. 連續三次讀回設定，確認沒有被舊值覆寫；不符就再停一次、還原、啟動。

等待與確認約需 5 秒（以假的 `launchctl` 量測），實機還要加上 RustDesk 結束的時間。結果是單行 JSON，只有穩定的代碼與「設定是否已還原、服務是否在執行」；技術細節只進系統日誌。

服務原本就沒有在執行時拒絕切換（`service_stopped`），不替管理員啟動；代理程式沒有在執行時照常切換，但不啟動它。代價是：如果前一次切換沒能把服務啟動起來（`start_failed`），要先重新開機或手動載入服務才能再切換，介面必須說明。

### 解除安裝

1. 不等鎖，先刪除 sudoers 規則。否則呼叫者只要不斷切換，就能一直佔住鎖而無法解除安裝。**刪不掉就立即結束，什麼都不動**：規則還在時，它指向的路徑不可空出來。
2. 刪除核准清單，讓已經通過 sudo 的行程無法再開始切換；接著等進行中的切換結束，最多一分鐘。逾時回報忙碌，這時免密碼權限已經收回，重新執行即可完成。
3. 再刪一次規則（等待期間可能有另一個安裝寫入），然後刪除小工具、備份與其餘檔案。

### 驗證 RustDesk 的簽章

RustDesk 的服務以 root 執行 `/Applications/RustDesk.app` 內的程式，而 admin 群組可以替換這個 App。這個弱點原本就存在（下次開機或服務重啟時生效），但免密碼切換會讓惡意程式不必等待就能觸發重啟。所以停止服務之前先執行：

```
/usr/bin/codesign --verify --deep --strict -R '=identifier "com.carriez.rustdesk" and anchor apple generic and certificate leaf[subject.OU] = "HZF9JMC8YN"' /Applications/RustDesk.app
```

不通過就拒絕切換，執行中的服務維持原狀。介面依代碼說明原因：

| 代碼 | 意思 |
|---|---|
| `app_signature_invalid` | 沒有簽章、簽署後被改過，或 App 不存在 |
| `app_not_official` | 簽章有效，但不是官方 RustDesk 簽署的（例如自行編譯或客製版） |
| `app_check_failed` | 無法執行 `codesign`、逾時或結果無法判斷 |

### 威脅與對策

| 威脅 | 對策 |
|---|---|
| stdin | 最多 65 位元組，只接受 64 個小寫十六進位字元；管理操作無法由 stdin 觸發 |
| 清單被竄改 | 每次重新驗證全部欄位，一筆不合格就整份拒絕；非 root 擁有或他人可寫就拒絕 |
| 設定檔的內容 | 逐行改寫（`tomledit`）前後都以完整的 TOML 解析器比對，只有四個選項改變才接受；錯誤訊息不含檔案內容 |
| 冒用其他使用者 | `SUDO_UID` 由 sudo 覆寫，再與清單內的 uid 比對 |
| 環境變數 | 規則加上 `NOSETENV`；小工具只讀 `SUDO_UID`；外部程式用絕對路徑並清空環境 |
| symlink、TOCTOU | 從 `/` 逐層 `openat(O_NOFOLLOW)`，在已開啟的 fd 上檢查擁有者與權限，寫入也相對於該 fd |
| 在 RustDesk 停止時中斷小工具 | 忽略可攔截的訊號與計時器、重設資源限制、執行期間不輸出；重新開機時 launchd 會自動載入兩個工作（bootout 不會持久停用） |
| RustDesk 被換成惡意程式後觸發重啟 | 停止服務之前驗證官方簽章，見上一節與下方的剩餘空窗 |
| 同時執行 | root 才能開啟的鎖定檔，第二個立即回報忙碌 |
| 損毀的 sudoers 檔 | 暫存檔通過 `visudo -cf` 才取代；安裝時規則最後寫入，解除安裝時最先刪除，刪不掉就停止 |

`/etc` 與 `/var` 在 macOS 是 symlink，檔案層不跟隨 symlink，所以程式內使用 `/private/etc` 與 `/private/var`。

### 安裝（接上介面時實作）

介面以管理員授權執行一段固定的腳本：把 App 內的小工具複製成 `/Library/PrivilegedHelperTools/rdswitch-helper.new`（root 擁有），核對 SHA-256，再執行它的 `install <uid>`。小工具從這個 root 擁有的位置安裝自己，不讀取 App 內的檔案。

### 相依套件

`sha2` 與 `toml` 都已在相依樹中（MIT／Apache-2.0），由 `Cargo.lock` 鎖定，沒有新的來源。

## 後果

正面：

- 日常切換不需要密碼；root 不執行任何使用者可替換的程式碼（下述 RustDesk 本身除外）。
- 流程只依賴抽象介面，拒絕與還原的路徑在三個平台都能測試。

負面與殘餘風險：

- **已接受**：同一帳號的惡意程式可以在核准清單內切換，並反覆重新啟動 RustDesk 服務。
- **簽章檢查的剩餘空窗**：檢查與 launchd 實際啟動 App 是兩個步驟，中間要等 RustDesk 結束（通常數秒，沒有回應時更久）。能寫入 `/Applications` 的程式若在這段時間內換掉 App，仍會以 root 執行。檢查放在停止服務的前一步，只能縮短、不能消除。失敗後還原時的重新啟動不再檢查，因為此時優先恢復遠端連線。要完全消除，需要 RustDesk 的服務程式放在只有 root 能改的位置，不在本專案的控制範圍。
- 簽章檢查只管由小工具觸發的重啟；開機與服務當掉後的自動重啟仍由 launchd 直接執行，風險與沒有小工具時相同。
- 自行編譯、客製或改用其他 Team ID 簽署的 RustDesk 無法使用免密碼切換。官方若更換 Team ID，要更新小工具。
- 沒有 Apple 簽章，安裝當下無法防止已入侵同一帳號的程式事先換掉 App 內的小工具；管理員輸入密碼等於信任當時的 App。
- 只支援一位使用者；換另一位使用者安裝會重設清單。
- 解除安裝會一併刪除設定檔備份。
- 直接刪除 App 不會移除小工具與規則，介面與 README 必須提供解除安裝的方法。

## 接上介面前必須在實機確認

1. 由 App（不是終端機）啟動時，root 小工具能否讀寫 `/private/var/root/Library/Preferences`，會不會被 TCC 擋下。
2. 路徑上每一層都是 root 擁有且群組不可寫，包括 `/private/etc/sudoers.d`、`/private/var/root/Library/Preferences/com.carriez.RustDesk`，以及 `/etc/sudoers` 有載入 `sudoers.d`。
3. `launchctl print` 對未載入的工作回傳 113；代理程式的 label 是 `com.carriez.RustDesk_server`；root 可以對 `gui/<uid>` 執行 bootout／bootstrap。
4. RustDesk 主視窗開著時切換的結果，以及新值同步到使用者設定所需的時間（目前啟動後約觀察 5 秒）。
5. 還原之後，使用者的設定檔是否也回到舊值。
6. 多位使用者同時登入時，其他人的 `--server` 會不會把舊設定寫回。
7. 由小工具以 root、清空環境變數執行 `codesign` 時，官方 App 會通過（結束碼 0），以及需要多久（逾時設為 60 秒）；修改 `Contents/MacOS/service` 的副本會被拒絕。
8. 重新開機後設定仍保留；稽核紀錄能以 `log show --predicate 'process == "rdswitch-helper"'` 查到。
