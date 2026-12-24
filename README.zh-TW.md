# rdswitch

[English](README.md) · [繁體中文](README.zh-TW.md)

系統匣常駐的 [RustDesk](https://rustdesk.com) 伺服器切換工具：一鍵切換 ID／中繼／API 伺服器與公鑰。使用 [Tauri 2](https://tauri.app)（Rust 核心 + 作業系統內建 WebView），目標平台為 Windows、macOS、Linux。

> **非官方專案。** 本專案與 RustDesk 無任何隸屬、背書或贊助關係。
> 狀態：目前只在 Windows 驗證過，詳見[已知限制](#已知限制)。

## 下載

到 [Releases](https://github.com/shen8909/rdswitch/releases/latest) 頁面下載最新版，依系統選擇檔案：

| 系統 | 檔案 | 備註 |
|---|---|---|
| Windows | `rdswitch_<版本>_x64-setup.exe` | 安裝到 `Program Files`，所有使用者共用（安裝時需要系統管理員權限）。未做程式碼簽署，SmartScreen 會出現警告。 |
| macOS | `rdswitch_<版本>_universal.dmg` | Intel 與 Apple 晶片通用。未經公證，Gatekeeper 會出現警告。只在一台 Apple 晶片的 Mac 測試過部分功能，見[已知限制](#已知限制)。 |
| Linux | `.deb`（Debian/Ubuntu）、`.rpm`（Fedora/RHEL）、`.AppImage`（其他） | 尚未在實體機器上測試。 |

`.sig` 檔是應用程式內更新使用的簽章，不需要下載。

## 功能

- **一鍵切換**：從系統匣選單或主視窗切換。每個 profile 包含 ID 伺服器、中繼伺服器、API 伺服器與公鑰；欄位留空代表「RustDesk 預設」。
- **Default**：內建且唯讀，代表 RustDesk 官方預設。
- **我的最愛**：加上星號的 profile 會排在清單最前面，並直接列在系統匣選單的第一層（其餘收進子選單）。
- **伺服器狀態**：每一列顯示 ID 伺服器是否連得上（21116 埠的 TCP **與** UDP）與延遲，滑鼠停留可看詳細數據。
- **貼上自動填入**：在新增／編輯對話框貼上 RustDesk 設定字串、JSON，或「ID 伺服器: … / Key: …」文字，欄位會自動填好。
- **多國語言**：English、繁體中文、简体中文、日本語；預設跟隨系統語言，可在設定中更改。新增語言只需在兩邊各補一份字典（見[架構](#架構)）。
- **響應式版面**，亮色／暗色主題跟隨系統。
- **開機自動啟動**（選用）。
- **macOS 伺服器切換服務**（選用）：RustDesk 安裝為系統服務時使用，見[下方說明](#macos-伺服器切換服務)。
- **應用程式內更新**（選用，見[更新](#更新)）。

系統匣選單（右鍵開選單；左鍵開主視窗）：

```
  目前：公司                              ← 灰色、不可點
────────────────────────
✓ 公司                                    ← 我的最愛直接列出（✓ = 使用中）
  家裡
  其他 ▸                                  ← 其餘收進子選單；沒有最愛時全部直接列出
────────────────────────
  開啟主視窗
✓ 開機自動啟動
────────────────────────
  結束
```

## 切換如何生效

RustDesk 若已安裝為**系統服務**，執行中的服務行程把設定放在記憶體，所以**只改設定檔不會生效**。因此本程式這樣做：

| RustDesk 安裝型態 | 做法 | 需要權限 |
|---|---|---|
| 已安裝為系統服務 | 以 `rustdesk --option <key> <value>` 通知執行中的服務，並讀回驗證 | 系統管理員／root。Windows：以管理員身分啟動本程式。Linux：切換時跳出系統密碼視窗（`pkexec`），每次切換只問一次。**macOS：作法不同**，見 [macOS 伺服器切換服務](#macos-伺服器切換服務) |
| 免安裝／無服務 | 關閉 GUI → 備份 → 原子寫入 `RustDesk2.toml` → 重啟 GUI | 一般使用者 |

RustDesk 安裝為系統服務時，服務必須**正在執行**才能切換。服務停止時 `rustdesk --option` 不會失敗，而是寫進執行者自己的設定，再從同一處讀回相同的值，看起來成功，服務卻沒有收到。因此本程式會先確認服務的狀態，沒有執行或無法確認時拒絕切換，不做任何變更，主視窗的目前伺服器會顯示「無法得知」。請啟動服務後再試一次（Windows：「服務」中的 RustDesk Service；Linux：`sudo systemctl start rustdesk`）。Linux 在輸入密碼之後，每次寫入前還會再確認一次。

macOS 上本程式完全不以管理員權限執行 RustDesk：`/Applications` 是 `root:admin 0775`，無法確認 RustDesk 沒有被一般使用者替換。RustDesk 安裝為系統服務時，切換需要下一節的小工具；不想安裝的話，請改用未安裝系統服務的 RustDesk，或直接在 RustDesk 的設定中修改伺服器。

Windows 版本帶有 `requireAdministrator` manifest，啟動時會跳 UAC。同樣的原因，「開機自動啟動」使用最高權限的排程工作（一般的 `Run` 登錄項目無法在登入時啟動需提升權限的程式）。

Windows 上以系統管理員權限執行已安裝為服務的 RustDesk 之前，本程式會檢查執行檔、它會從自己的資料夾載入的檔案（所有 DLL 與 `data` 底下的全部內容），以及每一層上層資料夾的擁有者與權限。只要非系統管理員可以更改或替換其中任何一個，或無法確認，就會拒絕切換，並在畫面與日誌說明是哪個位置、什麼原因。路徑上的資料夾連結要符合下一段的條件才接受。安裝在哪個磁碟都可以，重點是權限：一般安裝在 `Program Files` 會通過；直接在資料磁碟上建立的資料夾，通常預設讓所有使用者都能修改，因此不會通過。

Windows 上每次啟動時，本程式也會以相同的規則檢查**自己的安裝位置**（執行檔、同一資料夾的 DLL 與每一層上層資料夾）。非系統管理員可以更改其中任何一個，或無法確認時，本程式會說明原因、寫入日誌並結束，因為其他程式可以藉由替換檔案取得系統管理員權限。預設的 `Program Files` 會通過；只有在安裝時自訂到其他位置才可能受影響，而更新會沿用自訂的位置。遇到時請重新執行安裝程式，把資料夾改成 `C:\Program Files\rdswitch`（安裝程式會先帶出原本的位置），再刪除原本位置的 `rdswitch.exe` 與 `uninstall.exe`；profile 與設定會保留。如果電腦上的 `Program Files` 本身是連結（例如被移到其他磁碟），只要連結本身、實際位置與兩者的每一層上層資料夾都只有系統管理員能更改，就可以啟動、切換裝在那裡的 RustDesk，以及在程式內更新；連結通往網路位置，或其他使用者可以更改連結時，仍會拒絕。自己在磁碟根目錄用 `mklink /J` 建立的 junction，通常會繼承讓所有使用者都能更改它的權限，請先在系統管理員的命令提示字元收緊連結本身：`icacls "C:\Program Files" /inheritance:r /grant:r *S-1-5-32-544:F *S-1-5-18:F *S-1-5-32-545:RX /L`（少了 `/L` 會改到連結指向的資料夾）。收緊後請重新開機：收緊之前就開啟連結的程式，在關閉之前仍保有原本的權限。本程式因為連結而拒絕啟動時，請改裝到畫面上顯示的實際位置；兩者是同一個資料夾，不要刪除裡面的檔案。如果只是檔案正由其他程式（例如防毒軟體）使用，本程式會重試約 1.5 秒，仍無法檢查才結束，稍後再啟動即可，不需要重新安裝。這個檢查有一個限制：Windows 在程式開始執行之前就會先載入一部分 DLL，已經被放在安裝資料夾的惡意 DLL 可能更早執行，這個檢查擋不住。

Windows 上本程式使用 Microsoft Edge WebView2 顯示畫面，而它也會以系統管理員權限執行，因此只接受**安裝給所有使用者（全機版）、150 版以上**的 WebView2，並以相同的規則檢查它的檔案；`WEBVIEW2_*` 環境變數一律忽略。只安裝給個別使用者的版本可以由其他程式更改，較舊的版本會採用其他程式可以更改的設定。不符合時，本程式會說明原因、寫入日誌並結束。Windows 11 與大多數 Windows 10 已內建全機版並自動更新，不需要處理。電腦沒有全機版，或全機版低於 150 版時，本程式的安裝檔與程式內更新會一併安裝或更新它（需要網路連線），做不到就中止，不沿用個人版，已安裝的本程式維持原狀。需要自行安裝或更新時，請下載[微軟的 WebView2 安裝程式](https://developer.microsoft.com/microsoft-edge/webview2/consumer/)，按右鍵選「以系統管理員身分執行」。Windows 7、8.1、Server 2012 與 2012 R2 的 WebView2 停在 109 版，無法使用。

WebView2 自己的資料（快取等）放在 `C:\Program Files\rdswitch-webview-data`，每個帳號一個子資料夾，只有系統管理員能存取，因為瀏覽器會讀取其中的內容。無法建立，或其他使用者可以更改時，本程式會說明原因並結束。裡面沒有 profile 與設定，可以在本程式關閉時刪除，下次啟動會重新建立；解除安裝時會移除。以檔案總管開啟它並按「繼續」，可能會永久加入你自己的權限，讓本程式之後拒絕啟動，這時刪除整個資料夾即可。0.2.0 與更早版本使用的 `%LOCALAPPDATA%\dev.rdswitch.app` 不再使用，可以自行刪除，或在解除安裝時勾選刪除應用程式資料（以你的一般權限刪除；停用 UAC 時無法這樣做，會保留並說明）。這個選項不會刪除 profile 與設定。

Windows 上切換免安裝／無服務的 RustDesk 時，本程式會以**桌面使用者的一般權限**重新開啟 RustDesk，不會讓它繼承管理員權限。無法降低權限時（例如檔案總管沒有執行），本程式會顯示錯誤，不會改以管理員身分啟動，請自行開啟 RustDesk。唯一的例外是整個桌面本來就沒有一般權限可用的電腦（停用了 UAC，或以內建的 Administrator 帳號登入）：RustDesk 會以管理員權限重新開啟，與你自己點兩下開啟時相同。

這個排程會在每次登入時以最高權限執行本程式，因此只有當本程式安裝在 `Program Files`（一般使用者無法替換執行檔）時才會建立。Windows 安裝檔在 0.1.3 之後的版本改為安裝到 `Program Files`（perMachine）。**若你安裝的是 0.1.3 或更早的版本**（每位使用者各自安裝在 `%LOCALAPPDATA%`），在那個位置會被拒絕開啟「開機自動啟動」：請先解除安裝舊版，再安裝新版；`%APPDATA%\rdswitch` 內的 profile 與設定會保留。舊版留下的排程仍指向舊位置，因此新版會顯示「開機自動啟動」未啟用，並在主視窗顯示警告與移除按鈕；重新開啟也會覆蓋舊的排程。排程在使用電池時也會啟動，且沒有執行時間上限；0.2.0 或更早版本建立的排程會在拔掉電源時或執行 72 小時後結束程式，請將此選項關閉再開啟一次以更新。解除安裝時會一併移除執行本程式的排程（程式內更新時保留）。

如果你以某個帳號登入 Windows，卻在 UAC 輸入**另一個系統管理員的帳號**，本程式會以那個管理員的身分執行，改到的會是他的 RustDesk 設定與開機排程，不是你的。因此本程式會比對兩個帳號（以 SID），不同時，或以提升的權限執行但查不到登入的帳號時，會在主視窗說明原因，並停用會改到別的帳號的功能：

- 免安裝／無服務的 RustDesk：拒絕切換，不做任何變更。請直接在 RustDesk 的設定中修改伺服器，或將 RustDesk 安裝為系統服務。
- RustDesk 已安裝為系統服務：照常切換，因為這些設定屬於整台電腦，不屬於某個帳號。
- 「開機自動啟動」無法開啟；已經存在的排程仍可移除。

本程式的 profile 與設定是每個帳號各自一份，因此這時看到的是那個管理員的。

開啟 Windows 11 的[系統管理員保護](https://learn.microsoft.com/zh-tw/windows/security/application-security/application-control/administrator-protection/)（Administrator protection，預設關閉）時，即使在提示中同意的是你自己，也會受到相同的限制：Windows 會改用另一個由系統管理、設定檔分開的帳號執行提升權限的程式。在這種電腦上，請將 RustDesk 安裝為系統服務再用本程式切換。

切換的設定：`custom-rendezvous-server`、`relay-server`、`api-server`、`key`。每次變更前都會把原本的設定備份到本程式的資料夾。

每次呼叫 RustDesk 最多等 15 秒。RustDesk 沒有回應時，本程式會結束那次呼叫、還原成原本的設定，並顯示原因。Linux 的系統密碼視窗若 5 分鐘沒有回應，也會取消切換。

切換進行中按「結束」或安裝更新時，本程式會先等切換完成。切換失敗時不會結束，讓你看得到錯誤。更新的安裝步驟交給系統的安裝程式，途中不會強制中止，以免留下只裝了一半的程式；安裝中按「結束」，最多等 7 分鐘就會結束，安裝會自行做完。Linux 更新時的系統密碼視窗若 5 分鐘沒有回應，會取消更新。

## 伺服器狀態

對每個 profile 的 ID 伺服器，程式會並行做兩項檢查：

- **TCP**：連線到 21116 埠（預設）並量測時間。
- **UDP**：UDP 沒有連線概念，所以改為送出一個最小的 RustDesk 協定請求（`RegisterPeer`，使用用完即丟的假 ID `rdswitch-probe`）並驗證回應。伺服器會回 `RegisterPeerResponse`，且不會儲存這個假 ID。封包格式依循 RustDesk 公開的 `rendezvous.proto`，並已用真實的 `hbbs` 伺服器驗證；本專案不包含任何 RustDesk 原始碼。

標籤只顯示一個延遲（TCP 連線時間）；圓點顏色綜合兩項結果：綠＝兩者都通、黃＝只有 TCP 通、紅＝TCP 不通。滑鼠停留可看兩項的詳細數據。檢查時機：新增 profile、視窗取得焦點、視窗可見時每 30 秒、以及按重新整理鈕。Default 沒有固定位址，不檢查。

只檢查 ID 伺服器；中繼（21117）、NAT 測試（21115）與 API 埠都沒有檢查。

## 更新

程式可以檢查是否有新版本並直接就地安裝，不需要自己到 GitHub 下載安裝檔。

- 啟動後幾秒、之後每 6 小時，程式會向發佈來源查詢是否有較新的版本。有的話，視窗上方會出現橫幅，顯示新版本與更新內容。**沒有你的點選就不會安裝任何東西**：選「立即更新」（下載、驗證簽章、安裝，然後程式重新啟動），或選「稍後」（收起橫幅，下次啟動才會再提醒）。
- 每個更新都有簽章。程式只會安裝簽章與內嵌公鑰相符的更新；簽章不正確的更新會被拒絕。發佈清單本身（`latest.json`）*沒有*簽章，所以程式也要求簽章裡帶有「簽章時的版本號」（`requireSignedVersion`），並在它與清單宣告的版本不一致時拒絕更新。這能擋下偽造的清單把「很高的版本號」配上「舊版、真的有簽章但已過時」的安裝檔。
- 在 Windows，通過驗證的安裝檔會放在只有系統管理員可寫入的 `C:\Program Files\rdswitch-update`（`Program Files` 是連結時為實際位置），並從那裡啟動。安裝程式自己的暫存檔也放在其中的 `temp` 子資料夾，不使用你的 `%TEMP%`；重新啟動程式之前，安裝掛鉤（`src-tauri/windows/hooks.nsh`）會把 `TEMP`、`TMP` 還原為原值。無法準備好受保護的資料夾時會中止更新並顯示錯誤。程式下次啟動後幾秒會移除這個資料夾。
- 在 Linux，以 `.deb`／`.rpm` 安裝的版本會跳出 `pkexec` 密碼視窗要求授權。root 會先把套件複製到只有 root 可寫入的資料夾，確認 SHA-256 與通過簽章驗證的內容相符，才執行 `dpkg`／`rpm`。已安裝的版本相同或較新時不會安裝。沒有 `pkexec` 時，程式會請你自行下載套件。AppImage 不需要授權即可替換。
- 在 macOS，你的帳號有權限時會直接替換 App；否則會跳出密碼視窗要求管理員授權，由 root 以同樣方式核對下載的壓縮檔、自己解壓並安裝。以這種方式安裝的 App 屬於 `root:wheel`，所以之後每次更新都會再要求管理員授權，管理員帳號也一樣。兩種方式都會先比對版本，已安裝的相同、較新或讀不出版本時不會替換。
- **從 0.2.0 或更早的版本更新**：更新是由已安裝的版本執行的，所以這一次仍會使用舊的、較不安全的步驟。如果你用的是 `.deb`／`.rpm`，或在 macOS 使用非管理員帳號，請不要按「立即更新」，改從 [Releases](https://github.com/shen8909/rdswitch/releases/latest) 下載新版並手動安裝。
- 檢查更新只會透過 HTTPS 連到設定的發佈來源（GitHub Releases），沒有任何遙測。
- 只有在 `plugins.updater.pubkey` 與 `plugins.updater.endpoints` 都設定好時，更新功能才會運作；本儲存庫兩者都已設定，所以官方版本會檢查更新。如果缺任何一項（例如 fork 後還沒設定自己的金鑰），更新功能會維持關閉，設定中會顯示「尚未設定更新來源」。見[發佈與啟用更新](#發佈與啟用更新)。

## 隱私

- 沒有遙測、分析或帳號。
- Profile（含公鑰）以純文字存放在程式的資料夾（macOS／Linux 的檔案權限為 `0600`），不會離開你的電腦。
- 本程式唯一的網路流量：對*你設定的伺服器*做 TCP／UDP 狀態檢查，以及——若已設定更新——向發佈來源檢查與下載更新。Windows 上若需要安裝或更新 WebView2，安裝程式另外會連到微軟。

## macOS 伺服器切換服務

只用於 macOS，而且 RustDesk 安裝為系統服務時才需要。安裝之後，切換到你核准過的伺服器時不再詢問密碼。設計與取捨見 [ADR 0001](docs/adr/0001-macos-passwordless-helper.md)。

第一次開啟程式時，如果需要這個服務，會自動顯示一次安裝畫面。可以按「稍後」略過，之後在主畫面上方的說明或「設定 → 伺服器切換服務」都能安裝。沒有按下安裝並輸入管理員密碼之前，不會變更系統。

**安裝時會做的事**（輸入一次管理員密碼）：

- 把一個小工具放到 `/Library/PrivilegedHelperTools/rdswitch-helper`。它以 root 執行，修改 RustDesk 服務的設定並重新啟動服務，本身不會執行 RustDesk。
- 加入 sudo 規則 `/etc/sudoers.d/rdswitch`（`NOPASSWD`），只給你的帳號、只限這個小工具，而且只限不帶參數的呼叫（也就是切換）。安裝、核准與解除安裝一律需要管理員授權。
- 建立核准清單 `/Library/Application Support/rdswitch/approved.json`，包含 RustDesk 官方預設（Default）與你勾選的伺服器。這台 Mac 的所有使用者都能讀取這個檔案，內容有伺服器位址與公鑰。改過內容的 profile 要重新核准，畫面會列出全部欄位並標示與已核准的不同之處。不是你自己改的，請不要核准。

**仍然存在的風險：**

- 用你的帳號執行的任何程式，都可以不經詢問就在核准的伺服器之間切換，並反覆重新啟動 RustDesk 服務。
- 停止服務之前，小工具會確認 `/Applications/RustDesk.app` 是 RustDesk 官方簽署的，自行編譯或客製的版本會被拒絕。檢查之後到重新啟動之間仍有數秒空檔，這時若有程式換掉 RustDesk，會以 root 執行。
- 本程式沒有 Apple 簽章，macOS 無法確認它是不是原本的版本。如果惡意程式在你安裝之前，已經換掉本程式或它附帶的小工具，安裝時無法察覺，**你輸入管理員密碼之後，惡意程式就會取得 root**。之後更新、解除安裝與變更核准清單時輸入密碼也一樣。請只使用自己從發佈頁下載或自行建置的版本；懷疑電腦已經中毒時，不要安裝。
- 只支援一個使用者帳號。由另一個帳號安裝會改給那個帳號使用，並重設核准清單。

切換後服務如果沒能重新啟動，訊息會說明如何手動載入，重新開機也可以。服務原本就停著時，本程式不會自行啟動它。

**解除安裝：**刪除本程式**之前**，先在同一個畫面按「解除安裝」；直接刪除 App 不會移除小工具與規則。如果 App 已經刪除，請在「終端機」手動移除，先刪規則：

```
sudo rm /etc/sudoers.d/rdswitch
sudo rm /Library/PrivilegedHelperTools/rdswitch-helper
sudo rm -r "/Library/Application Support/rdswitch"
```

由畫面解除安裝時，會保留小工具自己的紀錄（`/Library/Application Support/rdswitch/logs`），避免解除安裝成為清除紀錄的方法；上面最後一行會把它一併刪除。

## 資料位置

| 作業系統 | 資料夾 |
|---|---|
| Windows | `%APPDATA%\rdswitch` |
| macOS | `~/Library/Application Support/rdswitch` |
| Linux | `~/.config/rdswitch` |

檔案：`profiles.json`、`favorites.json`、`settings.json`（語言、是否使用伺服器切換服務、是否顯示過它的安裝畫面）、`backups/`。

### 日誌

| 執行情況 | 日誌資料夾 |
|---|---|
| Windows | `C:\Windows\Logs\rdswitch`（一般使用者只能讀取） |
| macOS／Linux | 資料資料夾下的 `logs/` |
| 以 root 執行 | `/Library/Logs/rdswitch`（macOS）、`/var/log/rdswitch`（Linux） |
| macOS 小工具 | `/Library/Application Support/rdswitch/logs`（只有 root 能讀取） |

`app_*.log` 是應用程式與錯誤日誌，`audit_*.log` 是操作紀錄（切換、Profile 增刪改、我的最愛、語言、開機自動啟動、更新、macOS 小工具的安裝／核准／解除安裝，以及切換失敗後的還原與舊備份的清理）。格式為 JSON Lines、時間為 UTC；會記 Profile 名稱，操作紀錄另記執行本程式的作業系統帳號（`account`：Windows 為 `DOMAIN\user`，其他為 uid），Windows 上再加上登入工作階段的帳號（`session_account`）；不記伺服器欄位值或金鑰。Windows 上這台電腦的所有使用者都能讀取。

多人同時登入同一台 Windows 電腦時，各自的 rdswitch 寫入同一組日誌，下面的容量上限是所有人合計。日誌資料夾裡的 `*.lock` 用來協調寫入，只有系統管理員能開啟。除了我的最愛與語言，變更設定的操作也是全機一次進行一個：等 15 秒後另一個 rdswitch 仍在變更設定，就顯示原因並拒絕，不做任何變更。Linux 上需要輸入系統密碼的切換也一樣。這個鎖放在只有系統管理員能開啟的地方：Windows 為 `C:\Windows\Logs\rdswitch-lock`；Linux 為 root 的家目錄，其他使用者能讀取它時改用 `/run/rdswitch.lock`。Windows 的安裝、更新與解除安裝也使用這個鎖：先等進行中的變更做完，才關閉各個工作階段的 rdswitch；約 60 秒仍等不到就詢問要繼續等待或取消，無人值守（`/S`）時直接中止（0.2.0 以前的版本不使用這個鎖，不受保護）。在 Windows 解除安裝會移除這個鎖的資料夾，日誌則保留。

每天以及超過 10 MB 時輪替，舊檔以 gzip 壓縮；應用程式日誌保留 30 天（上限 200 MB），操作紀錄保留 180 天（上限 300 MB）。要調整就在日誌資料夾放 `logging.json`（重新啟動生效），超出允許範圍的值會被拉回範圍內；檔案讀不到或格式錯誤時，操作紀錄的保留天數與總量暫用上限，不會提早刪除：

```json
{ "level": "INFO", "max_file_mb": 10, "compress": true,
  "app_retention_days": 30, "app_total_mb": 200,
  "audit_retention_days": 180, "audit_total_mb": 300 }
```

## 建置

需求：Node 18+、[rustup](https://rustup.rs)（精確的 Rust 版本與 `rustfmt`、`clippy` 都鎖定在 `rust-toolchain.toml`，用 `rustup install` 即可安裝），以及你的作業系統所需的 [Tauri 前置套件](https://tauri.app/start/prerequisites/)（Linux：`libwebkit2gtk-4.1-dev libayatana-appindicator3-dev`）。

```
npm install
npm run tauri dev                 # 開發（Windows 需在系統管理員終端機）
cargo test --locked --manifest-path src-tauri/Cargo.toml
node scripts/check-i18n.mjs      # 前端翻譯字典的一致性
node scripts/check-version.mjs   # 五個檔案的版本號必須一致
npm run tauri build               # 產生安裝檔：nsis、dmg、deb/rpm/AppImage
```

Windows 的 release 版會拒絕從一般使用者可寫入的資料夾執行，包含 `src-tauri\target\release`；要試用 release 版請安裝到 `Program Files`。debug 版（`npm run tauri dev`、`cargo run`）不做這個檢查。

一般的 `cargo test` 不會碰真實的 RustDesk。下面的端到端驗證**會暫時改動真實的 RustDesk 設定**，且需要系統管理員／root：

```
RDS_E2E_PROFILE=<已存在的 profile 名稱> cargo test --manifest-path src-tauri/Cargo.toml --lib -- --ignored --nocapture --test-threads=1
```

> **如果你要自行散佈編譯的版本**，請把本機路徑改寫掉，以免它們被內嵌進執行檔（會出現在錯誤訊息中）：
> `RUSTFLAGS="--remap-path-prefix=$PWD=/build --remap-path-prefix=$HOME/.cargo=/cargo --remap-path-prefix=$HOME/.rustup=/rustup"`。
> 發佈用的工作流程已經這樣做。

## 發佈與啟用更新

推送 `v*` tag 時，`.github/workflows/release.yml` 會為三個平台編譯安裝檔。要啟用應用程式內更新，維護者需要：

1. 產生簽章金鑰組（只做一次），要放在**專案資料夾之外**，並在一般終端機執行（它會要你設定密碼）：`npx tauri signer generate -w ~/.tauri/rdswitch.key`。**絕對不要提交私鑰**（`*.key` 已加入 `.gitignore` 當作保險）。私鑰遺失後，既有的安裝就無法再更新。
2. 把**公鑰**（`rdswitch.key.pub`）填入 `src-tauri/tauri.conf.json` → `plugins.updater.pubkey`。本儲存庫已經填入官方發佈金鑰的公鑰；fork 的人必須用自己的。
3. `plugins.updater.endpoints` 已經指向 `https://github.com/shen8909/rdswitch/releases/latest/download/latest.json`。如果你 fork 這個專案，請改成你自己的儲存庫。
4. 在儲存庫新增 secrets：`TAURI_SIGNING_PRIVATE_KEY`（金鑰內容），若有設定密碼則加上 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`。
5. 五個檔案的版本號都要更新（`package.json`、`package-lock.json`、`src-tauri/Cargo.toml`、`src-tauri/Cargo.lock`、`src-tauri/tauri.conf.json`；用 `node scripts/check-version.mjs` 確認），推送 `v*` tag，並**發佈**工作流程建立的草稿 release。用戶端只看得到已發佈、非草稿、非預先發行的 release。

正式宣布前，請照下面的方式用預發行版完整測試一次。（下面的自動化測試涵蓋簽章檢查，**不包含**真實的發佈來源，以及安裝與重新啟動這一步。）

**預發行版與實機更新測試（Windows）。** `v0.3.0-rc.1` 這類預發行版，五個檔案的版本號也要改成 `0.3.0-rc.1`，與標籤完全相同；否則打包出的程式會自稱 `0.3.0`，之後收不到正式版 `0.3.0`。標籤含 `-` 時，工作流程會標示為預發行。已安裝的使用者不會看到它（`releases/latest` 會略過預發行版），所以測試更新時，要自己打包一個指向預發行版更新清單的「舊版」：

1. 推送標籤，等工作流程完成，再把草稿**以預發行版發佈**（草稿的檔案無法匿名下載）：`gh release edit v0.3.0-rc.1 --draft=false --prerelease --latest=false`。
2. 在另一個資料夾取出目前的正式版：`git worktree add ../rdswitch-old v0.2.0`。
3. 在專案之外存成 `../rds-test-endpoint.json`：
   ```json
   { "plugins": { "updater": { "endpoints": ["https://github.com/shen8909/rdswitch/releases/download/v0.3.0-rc.1/latest.json"] } } }
   ```
4. 在 `../rdswitch-old` 執行 `npm ci --ignore-scripts`，再執行 `npx tauri build --bundles nsis --config ../rds-test-endpoint.json`。不需要簽章私鑰：打包結果沿用官方公鑰，也不產生更新用檔案。
5. 執行 `src-tauri/target/release/bundle/nsis/` 裡的安裝檔（會覆蓋已安裝的 rdswitch；profile 會保留）。啟動幾秒後，橫幅應顯示 `0.3.0-rc.1`。按「立即更新」，確認程式重新啟動、版本號已更新、profile 仍在。
6. 更新後的預發行版會改回使用正式的更新清單，正式版 `0.3.0` 發佈後會自動收到。測完用 `git worktree remove ../rdswitch-old` 移除測試資料夾。

Linux 與 macOS 的步驟見 [docs/release-checklist.md](docs/release-checklist.md) 第 16、17 節。

**簽章測試。** `src-tauri/tests/updater_e2e.rs` 會讓真正的更新外掛對著本機的假發佈來源運作，全程不安裝任何東西。它檢查：真實的更新能下載並逐位元組驗證通過；檔案被竄改、金鑰不符、假造較高的版本號都會被拒絕；以及 `requireSignedVersion` 防的是什麼。一般的 `cargo test`（含 CI）就會用記憶體中臨時產生的金鑰執行。要改用真實簽章過的安裝檔，請一起設定下列三個環境變數：

```
npx tauri signer generate --ci -w /tmp/test.key            # 一次性的測試金鑰，不是你的發佈金鑰
npx tauri signer generate --ci -w /tmp/other.key           # 另一組不相干的金鑰
# 用測試金鑰打包出簽章過的安裝檔（TAURI_SIGNING_PRIVATE_KEY=<金鑰內容>，加上
# --config src-tauri/tauri.release.conf.json，以及把 plugins.updater.pubkey 設為 /tmp/test.key.pub 的設定）
RDS_UPDATER_TEST_EXE=<簽章過的 *-setup.exe 路徑> \
RDS_UPDATER_TEST_PUB=/tmp/test.key.pub \
RDS_UPDATER_TEST_OTHER_PUB=/tmp/other.key.pub \
cargo test --manifest-path src-tauri/Cargo.toml --test updater_e2e -- --nocapture
```

## 架構

```
src/                  前端（純 HTML/CSS/JS，無打包器）：頂部工具列 + 狀態列 + 清單
  i18n.js             前端字典（介面文字）
  passwordless-vm.js  macOS 伺服器切換服務的 ViewModel（狀態與動作）
  passwordless.js     macOS 伺服器切換服務的對話框（渲染與事件）
src-tauri/src/
  platform.rs         平台適配層：路徑、權限、RustDesk 路徑與服務偵測、--option、
  platform/           開機啟動、系統語言、檔案信任檢查與更新安裝（各作業系統的實作）
  switch.rs           切換一組選項：記下原值、寫入、讀回驗證、失敗還原
  elevate.rs          Linux 提權指令的組裝與結果解析
  trust.rs            要交給 root 執行的程式是否可信
  account.rs          登入帳號與執行帳號不同時要停用的功能
  autostart.rs        Windows 開機排程的安全檢查
  gate.rs             變更設定的操作一次只進行一個
  updater.rs          應用程式內更新（紀錄在 updater/）
  logging.rs          應用程式日誌與操作紀錄（實作在 logging/）
  backup.rs           RustDesk 設定備份與清理
  atomicfile.rs       原子寫入
  validate.rs         欄位格式驗證
  cache.rs            短時間內共用查詢結果
  tomledit.rs         只改 RustDesk2.toml 的 [options]，其餘內容原樣保留
  parse.rs            「貼上設定文字」的解析（設定字串 / JSON / 標籤文字）
  probe.rs            伺服器狀態：TCP 連線 + UDP 協定探測（名稱解析有逾時保護）
  profiles.rs         profile 與最愛：儲存、Default 保護、套用
  i18n.rs             後端字典（系統匣選單、錯誤訊息）
  settings.rs         使用者設定（語言、伺服器切換服務）
  passwordless/       macOS 伺服器切換服務：安裝、核准與呼叫小工具
  machelper/          macOS root 小工具的核心（也編譯進小工具本身）
  lib.rs              系統匣選單、Tauri 命令、單一執行個體、關閉視窗縮到系統匣
src-tauri/helper/                  macOS root 小工具的進入點（只有 macOS 會打包）
src-tauri/windows-admin.manifest   Windows 以系統管理員執行
```

新增語言：在 `i18n.rs` 的 `Lang`／`ALL`／`TABLE`、`src/i18n.js` 的 `LANGS`／`DICT`，以及語言選單各補一項。兩份字典都有一致性檢查（每個語言都要有每個鍵，且變數一致）。

## 與 RustDesk 的關係

- 這是獨立、非官方的工具。「RustDesk」是他人擁有的專案與產品名稱；本專案沒有使用 RustDesk 的標誌或美術素材，名稱刻意取為 `rdswitch` 而不是以 RustDesk 命名，「RustDesk」只用來說明這個工具搭配的對象。我找不到 RustDesk 公開的商標使用規定，但「沒有規定」不等於「允許」；如果不確定，請詢問 RustDesk 團隊。
- RustDesk 用戶端以 AGPL-3.0 授權釋出。本專案不包含它的任何原始碼；只是修改 RustDesk 的設定、呼叫它的命令列（`rustdesk --option`），並對你設定的伺服器送出一個很小的封包。這不是法律意見。
- RustDesk 以服務執行時，`rustdesk --option <key> <value>` 是讓切換生效的關鍵，但官方公開的用戶端設定文件只描述了 `rustdesk --config <字串>`，我找不到 `--option` 的文件。它在目前測試過的版本可以運作，但不是有文件保證的介面，之後可能改變。

## 已知限制

- 除了下一項提到的部分，目前只在 Windows 驗證過。macOS／Linux 的設定路徑、`--option`、服務偵測，以及關閉與啟動 RustDesk 的方式都沒在實機測過；已安裝服務時切換需要 root；Linux 會在切換當下以 `pkexec` 跳出系統密碼視窗要求授權。這條路徑已實作，指令組裝有單元測試（含注入攻擊的案例），但密碼視窗本身尚未在實體 Linux 上試過。
- [macOS 伺服器切換服務](#macos-伺服器切換服務)在一台 Apple silicon Mac（macOS 27.3）確認過可以安裝與切換。第一次開啟時自動顯示的安裝畫面、切換失敗後的還原與解除安裝，還沒有在實體 Mac 試過，只有自動化測試（以模擬的服務執行）；重新開機後與多人同時登入時的行為、Intel Mac 也還沒有確認。實機步驟見 [docs/macos-helper-test.md](docs/macos-helper-test.md)。
- macOS 更新時要求管理員授權的步驟尚未在實體 Mac 試過；其中由 root 執行的腳本有自動化測試（以一般權限執行）。
- 「UAC 輸入另一個管理員帳號」的檢查以模擬的帳號做自動化測試，尚未以兩個真實帳號試過。Windows「系統管理員保護」的影響是依 Microsoft 文件判斷，也還沒有實際試過。
- 安裝檔沒有程式碼簽章（Windows Authenticode／macOS 公證），作業系統會顯示安全警告。
- RustDesk 以服務執行時，每次切換都需要系統管理員權限（Windows 為啟動時的 UAC，Linux 為每次切換的密碼視窗）；只有 macOS 有獨立的特權小工具。
- UDP、中繼與 API 的連線檢查只做了一部分，見[伺服器狀態](#伺服器狀態)。

## 授權

[MIT](LICENSE) © 2026 SHEN。第三方相依套件（Tauri 等）各自保有自己的授權；散佈執行檔時請附上它們的授權聲明（例如用 `cargo about` 產生）。
