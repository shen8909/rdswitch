# macOS 伺服器切換服務：實機測試步驟

自動化測試以模擬的服務執行，沒有碰過真正的 `launchctl`、sudo、授權視窗與 RustDesk。以下項目要在實體 Mac 上做；沒做的記為「未驗證」，不可視為通過。設計見 [ADR 0001](adr/0001-macos-passwordless-helper.md)，括號內的「ADR 第 n 項」對應該文件最後的確認清單。

**開始之前：**

- **請坐在 Mac 前面操作。** 測試會停止並重新啟動 RustDesk，透過 RustDesk 遠端操作會中斷，而且可能連不回來。
- 需要管理員帳號，以及官方版的 RustDesk，並已在 RustDesk 安裝系統服務。
- 過程中需要重新開機一次。
- 從頭到尾使用同一個終端機視窗。重新開機或關閉視窗後，請重新執行第 0 節的「設定變數」。
- 任何一步與預期不符，先照第 9 節還原，再把結果記下來。

## 0. 準備與備份

設定變數：

```sh
mkdir -p ~/rdswitch-test && cd ~/rdswitch-test
HELPER=/Library/PrivilegedHelperTools/rdswitch-helper
DATA="/Library/Application Support/rdswitch"
ROOT_CONFIG=/private/var/root/Library/Preferences/com.carriez.RustDesk/RustDesk2.toml
USER_CONFIG=~/Library/Preferences/com.carriez.RustDesk/RustDesk2.toml
SERVICE=system/com.carriez.RustDesk_service
AGENT=gui/$(id -u)/com.carriez.RustDesk_server
status() { for j in $SERVICE $AGENT; do sudo launchctl print $j >/dev/null 2>&1 && echo "$j 已載入" || echo "$j 沒有載入"; done; }
servers() { echo "root："; sudo grep -E "custom-rendezvous-server|relay-server|api-server" "$ROOT_CONFIG"; echo "使用者："; grep -E "custom-rendezvous-server|relay-server|api-server" "$USER_CONFIG"; }
restored() { sudo cmp ~/rdswitch-test/root-RustDesk2.toml "$ROOT_CONFIG" && cmp ~/rdswitch-test/user-RustDesk2.toml "$USER_CONFIG"; }
```

備份原本的設定。**只在第一次測試、還沒切換過之前做一次**；已經有備份時，下面的指令不會覆蓋它（備份含公鑰，第 9 節會刪除）：

```sh
if [ -e ~/rdswitch-test/root-RustDesk2.toml ] || [ -e ~/rdswitch-test/user-RustDesk2.toml ]; then
  echo "停止：備份已存在，沒有覆蓋"
elif sudo cp -p "$ROOT_CONFIG" ~/rdswitch-test/root-RustDesk2.toml && cp -p "$USER_CONFIG" ~/rdswitch-test/user-RustDesk2.toml && restored; then
  echo "備份完成"
else
  echo "停止：備份失敗"
fi
```

預期：「備份完成」。其他結果都不要往下做：

- 「備份已存在」：上一次的測試沒有還原。現在的設定可能是測試用的伺服器，備份才是原本的。先做第 9 節，備份刪除之後再從頭開始。
- 「備份失敗」：只有還沒做過第 3 節以後的任何步驟時，才可以刪除 `~/rdswitch-test` 內的兩個 `.toml` 再試一次。

記錄原本的狀態：

```sh
sw_vers; uname -m; status; servers
```

預期：兩個工作都「已載入」。若不是，先在 RustDesk 修好服務再開始。

## 1. 安裝前的檢查

1. 資料夾只有 root 能更改（ADR 第 2 項）：

   ```sh
   for p in / /Library /Library/PrivilegedHelperTools "/Library/Application Support" /private /private/etc \
     /private/etc/sudoers.d /private/var /private/var/root /private/var/root/Library \
     /private/var/root/Library/Preferences /private/var/root/Library/Preferences/com.carriez.RustDesk; do sudo ls -lde "$p"; done
   sudo grep -n includedir /etc/sudoers
   ```

   預期：每一行的擁有者都是 `root`，權限的第 6 與第 9 個字元都不是 `w`。`/Library/PrivilegedHelperTools` 不存在也可以，安裝時會建立。最後一行有 `/private/etc/sudoers.d` 或 `/etc/sudoers.d`。

2. 沒有載入的工作，結束碼是 113（ADR 第 3 項）：

   ```sh
   launchctl print gui/$(id -u)/com.example.none >/dev/null 2>&1; echo $?
   ```

3. 官方簽章檢查的結果與時間（ADR 第 7 項）。只修改測試資料夾裡的副本，不可更動 `/Applications` 的 RustDesk：

   ```sh
   CHECK='=identifier "com.carriez.rustdesk" and anchor apple generic and certificate leaf[subject.OU] = "HZF9JMC8YN"'
   time codesign --verify --deep --strict -R "$CHECK" /Applications/RustDesk.app; echo "結束碼 $?"
   mkdir ~/rdswitch-test/copy && cp -RH /Applications/RustDesk.app ~/rdswitch-test/copy/RustDesk.app && printf x >> ~/rdswitch-test/copy/RustDesk.app/Contents/MacOS/service
   codesign --verify --deep --strict -R "$CHECK" ~/rdswitch-test/copy/RustDesk.app; echo "結束碼 $?"
   rm -rf ~/rdswitch-test/copy
   ```

   預期：第一次結束碼 0，並記下時間（上限是 60 秒）；改過的副本結束碼不是 0。

## 2. 建置與啟動

在要測試的原始碼資料夾執行（需要 Xcode Command Line Tools、Node 18 以上與 rustup；環境需求見 README 的「建置」）：

```sh
rustup install && npm ci
npm run tauri build -- --bundles app -- --locked
open src-tauri/target/release/bundle/macos
```

1. 檢查小工具有一起打包：

   ```sh
   src-tauri/target/release/bundle/macos/rdswitch.app/Contents/MacOS/rdswitch-helper < /dev/null
   ```

   預期：印出一行 JSON，含 `"code":"not_root"`。

2. 把 `rdswitch.app` 拖進「應用程式」。這台 Mac 曾經安裝過這個服務的話，先照第 9 節第 1 步解除安裝並結束程式。接著移走設定檔，模擬第一次開啟。它只存語言與這個服務的選擇，不必放回去；沒有設定檔時會顯示錯誤，可以略過：

   ```sh
   mv -n ~/Library/Application\ Support/rdswitch/settings.json ~/rdswitch-test/settings.json
   ```

3. 從 Finder 啟動（不要從終端機啟動）。預期：自動顯示「伺服器切換服務」的安裝畫面，「安裝內容與風險」已展開；清單中只有 Default 已勾選且不能取消；沒有出現授權視窗。
4. 按「稍後」。預期：畫面關閉，主視窗上方有「要先安裝並開啟伺服器切換服務」的說明與「設定…」按鈕，`ls "$HELPER"` 找不到檔案。
5. 結束程式（系統匣選單的「結束」）再啟動一次。預期：不再自動顯示安裝畫面，主視窗上方的說明仍在。
6. 建立兩個測試用 profile：A 的 ID 伺服器填 `192.0.2.10`、中繼填 `192.0.2.11`；B 的 ID 伺服器填 `192.0.2.20`。這些是文件用位址，狀態顯示離線是正常的。

   預期：按 A 的「切換」會顯示原因，不要求密碼，`servers` 的結果不變。

## 3. 安裝

1. 按「設定…」，閱讀畫面的說明。預期：展開「安裝內容與風險」，清單中的 Default 已勾選且不能取消，A、B 沒有勾選。
2. 勾選 A，按「安裝並開啟…」，在系統的授權視窗按「取消」。預期：顯示已取消授權，狀態仍是尚未安裝，`ls "$HELPER"` 找不到檔案。
3. 再按一次「安裝並開啟…」並輸入密碼。預期：**只問一次密碼**，之後顯示已安裝並開啟；Default 與 A 已勾選。
4. 檢查安裝的內容：

   ```sh
   ls -le "$HELPER" "$DATA/approved.json"; sudo ls -l /etc/sudoers.d/rdswitch; sudo cat /etc/sudoers.d/rdswitch
   ls /Library/PrivilegedHelperTools/rdswitch-helper.new
   sudo visudo -c
   ```

   預期：小工具 `-rwxr-xr-x root wheel`、清單 `-rw-r--r-- root wheel`、規則 `-r--r----- root wheel`。規則只有一條，開頭是 `#` 加上你的 uid（`id -u`），結尾是 `rdswitch-helper ""`。`.new` 不存在，`visudo` 沒有錯誤。

## 4. 切換

1. 切換到 A。預期：不要求密碼，數秒到十幾秒後顯示成功，A 變成「使用中」。執行 `servers`，root 與使用者的設定都是 A 的位址；執行 `status`，兩個工作都已載入。（ADR 第 1、4 項。這次由 App 啟動，可以確認不會被隱私權保護擋下。）
2. 打開 RustDesk 主視窗，讓它保持開著，切換到 Default。預期：成功，`servers` 沒有 A 的位址。記下 RustDesk 視窗是否自行更新，以及 rdswitch 多久後才顯示 Default 為「使用中」。
3. 從系統匣選單切換到 A。預期：成功，不要求密碼。
4. 切換到 B（還沒有核准）。預期：沒有切換，直接開啟伺服器切換服務的畫面，標示 B 那一列並說明還沒核准；B 沒有勾選，四個欄位都列出來。勾選 B、按「套用變更…」並輸入密碼，再切換一次 B，預期成功。
5. 編輯 A，把中繼改成 `192.0.2.12`，再切換到 A。預期：要求重新核准，A 那一列標示「與已核准的不同」，中繼的欄位同時列出 `192.0.2.12` 與已核准的 `192.0.2.11`；清單另外有一列「沒有對應的已儲存伺服器」，那是舊的 A。勾選新的 A、取消舊的那一列後套用，預期只問一次密碼。
6. 在伺服器切換服務的畫面關閉開關。預期：主視窗再次出現說明，切換 A 會被拒絕。重新打開開關，不需要密碼。

取得目前伺服器的 ID，後面會用到：

```sh
sudo sh -c "cat '$DATA/logs/'audit_*.log" | grep '"action":"switch"' | tail -1 | sed -E 's/.*"target":"([0-9a-f]{64})".*/\1/' > id.txt
wc -c id.txt
```

預期：65（64 個字元加換行）。

## 5. 權限邊界與拒絕

1. 規則只允許不帶參數的呼叫：

   ```sh
   sudo -k
   sudo -n "$HELPER" install $(id -u); sudo -n "$HELPER" uninstall; sudo -n /bin/ls
   echo not-an-id | sudo -n "$HELPER"
   printf '%064d' 0 | sudo -n "$HELPER"
   ```

   預期：前三個都是 `sudo: a password is required`。第四個的代碼是 `bad_request`，第五個是 `not_approved`，兩者的 `services` 都是 `untouched`。

2. RustDesk 被修改過時拒絕（在 App 內多放一個檔案，讓簽章檢查失敗；RustDesk 本身不受影響）：

   ```sh
   sudo touch /Applications/RustDesk.app/Contents/Resources/rdswitch-test
   ```

   如果系統不允許終端機修改 App，請到「系統設定 → 隱私權與安全性 → App 管理」暫時允許「終端機」。接著切換一次。預期：顯示 RustDesk 沒有簽章或被修改過，並說明沒有變更任何設定；切換前後 `sudo launchctl print $SERVICE | grep pid` 的數字相同（服務沒有被停止）。

   **測完立刻還原**，並確認又能切換：

   ```sh
   sudo rm /Applications/RustDesk.app/Contents/Resources/rdswitch-test
   ```

3. 服務停著時不自行啟動：

   ```sh
   sudo launchctl bootout $SERVICE; status
   ```

   切換一次。預期：說明服務沒有在執行，並附上兩行 `launchctl bootstrap` 指令；`status` 仍顯示服務沒有載入。照訊息在終端機執行那兩行，已經載入的那一行會顯示錯誤，可以略過。預期之後兩個工作都已載入，也能再次切換。

## 6. 啟動失敗與還原（ADR 第 5 項）

停用服務後，切換會停止它而無法再啟動，用來測試還原與恢復的說明：

```sh
servers > before.txt
sudo launchctl disable $SERVICE
```

切換到另一個已核准的伺服器。這次需要較久（可能超過一分鐘）。預期：顯示服務沒能重新啟動、設定與切換之前相同、無法確認服務是否在執行，以及恢復的步驟。

**先解除停用**，再照訊息恢復。沒有做這一步的話，那兩行指令與重新開機都無法啟動服務；中途放棄這一節時也一定要做：

```sh
sudo launchctl enable $SERVICE
servers | diff before.txt - && echo 設定相同
```

照訊息執行那兩行指令。預期：`status` 顯示兩個工作都已載入，之後可以正常切換。若使用者的設定檔沒有回到舊值，請記下來。

## 7. 中斷與資源限制（ADR 第 9、10 項）

1. 切換途中殺掉 sudo，工作仍要做完：

   ```sh
   perl -e 'alarm 1; exec @ARGV' sudo -n "$HELPER" < id.txt
   sleep 60; status
   sudo sh -c "cat '$DATA/logs/'audit_*.log" | tail -1
   ```

   預期：指令約 1 秒後中斷；60 秒後兩個工作都已載入，最後一筆紀錄是 `"phase":"finish"`、`"result":"success"`。

2. 很小的堆疊上限：

   ```sh
   (ulimit -s 64; sudo -n "$HELPER" < id.txt); status
   ```

   預期：正常切換，或在停止服務之前就失敗；兩個工作都已載入。

3. 若有第二個使用者帳號：以快速使用者切換讓兩個人同時登入，再切換一次。記下另一個帳號的 RustDesk 是否把舊設定寫回（ADR 第 6 項）。並在那個帳號開啟 rdswitch 的伺服器切換服務畫面，預期說明是替另一個帳號安裝的，清單不顯示原本核准的項目。

## 8. 重新開機與紀錄（ADR 第 8 項）

1. 切換到 A 後重新開機，登入後重新設定第 0 節的變數。預期：`servers` 仍是 A，`status` 兩個工作都已載入。
2. 檢查紀錄：

   ```sh
   sudo sh -c "cat '$DATA/logs/'audit_*.log" | tail -4
   log show --last 1d --predicate 'process == "rdswitch-helper"' | tail -5
   grep passwordless ~/Library/Application\ Support/rdswitch/logs/audit_*.log | tail -5
   sudo sh -c "cat '$DATA/logs/'*.log" | grep -c 192.0.2
   ```

   預期：三處都有紀錄，最後一個數字是 0（紀錄不含伺服器位址）。

## 9. 解除安裝與還原

1. 在伺服器切換服務的畫面按「解除安裝…」並輸入密碼。預期：顯示已移除，主視窗再次出現說明；結束程式再啟動，不會自動顯示安裝畫面。

   ```sh
   ls "$HELPER" "$DATA/approved.json"; sudo ls /etc/sudoers.d/rdswitch; ls -a "$DATA"
   echo x | sudo -n "$HELPER"
   ```

   預期：前三個檔案都不存在，`$DATA` 只剩 `logs`，最後一行失敗。

2. 還原 RustDesk 的設定。先停止服務再放回備份，否則 RustDesk 結束時會把目前的設定寫回：

   ```sh
   sudo launchctl bootout $AGENT; sudo launchctl bootout $SERVICE; sleep 5
   sudo cp -p ~/rdswitch-test/root-RustDesk2.toml "$ROOT_CONFIG"; cp -p ~/rdswitch-test/user-RustDesk2.toml "$USER_CONFIG"
   restored && echo "設定與備份相同" || echo "停止：還沒有還原"
   sudo launchctl enable $SERVICE
   sudo launchctl bootstrap system /Library/LaunchDaemons/com.carriez.RustDesk_service.plist
   launchctl bootstrap gui/$(id -u) /Library/LaunchAgents/com.carriez.RustDesk_server.plist
   sleep 5; status; servers
   ```

   預期：「設定與備份相同」，兩個工作都已載入，`servers` 與第 0 節相同。出現「還沒有還原」時保留備份，再做一次這一步。若服務仍無法載入，重新開機；還是不行時，在 RustDesk 重新安裝服務。

3. 匯出小工具的紀錄。第 10 節會用到，而下一步會刪除原本的紀錄：

   ```sh
   [ -e ~/rdswitch-test-logs ] && echo "停止：~/rdswitch-test-logs 已存在，請先移走" || { sudo cp -Rp "/Library/Application Support/rdswitch/logs" ~/rdswitch-test-logs && sudo chown -R $(id -u) ~/rdswitch-test-logs; }
   ls -l ~/rdswitch-test-logs
   ```

   預期：列出 `audit_rCURRENT.log` 等檔案。從來沒有安裝過小工具時沒有紀錄，這一步與下一步的紀錄部分會顯示錯誤，可以略過。

4. 清除測試留下的東西。紀錄已完整匯出、設定確定已還原，才會刪除：

   ```sh
   sudo rm -f /Applications/RustDesk.app/Contents/Resources/rdswitch-test
   sudo diff -r "/Library/Application Support/rdswitch/logs" ~/rdswitch-test-logs && sudo rm -rf "/Library/Application Support/rdswitch" || echo "停止：紀錄還沒有完整匯出，沒有刪除"
   cd ~; restored && sudo rm -rf ~/rdswitch-test || echo "停止：設定與備份不同，備份沒有刪除"
   ```

   預期：沒有出現「停止」。設定與備份不同時，先看差在哪裡（內容含公鑰，不要貼到回報裡）：

   ```sh
   sudo diff ~/rdswitch-test/root-RustDesk2.toml "$ROOT_CONFIG"; diff ~/rdswitch-test/user-RustDesk2.toml "$USER_CONFIG"
   ```

   `custom-rendezvous-server`、`relay-server`、`api-server`、`key` 有任何一項不同，就回到第 2 步再還原一次。這四項都相同，只有 RustDesk 重新啟動後自己更新的其他項目不同時，才手動刪除備份：`sudo rm -rf ~/rdswitch-test`。

   再刪除測試用的 profile；不再使用 rdswitch 的話，把 App 移到垃圾桶。若曾允許「終端機」管理 App，請改回原本的設定。

**畫面無法使用時**，在終端機手動移除，先刪規則：

```sh
sudo rm -f /etc/sudoers.d/rdswitch
sudo rm -f /Library/PrivilegedHelperTools/rdswitch-helper /Library/PrivilegedHelperTools/rdswitch-helper.new
sudo launchctl enable system/com.carriez.RustDesk_service
```

最後一行解除第 6 節的停用；沒有停用過也可以執行。接著重新執行第 0 節的「設定變數」，從本節第 2 步繼續：還原設定、匯出紀錄，再刪除小工具的資料夾。

## 10. 結果

請回報 macOS 與 RustDesk 的版本、Mac 的晶片，以及每一節的結果（通過、不符、未驗證）。不符的項目附上畫面訊息，以及第 9 節匯出的紀錄中對應的幾行：

```sh
tail -n 20 ~/rdswitch-test-logs/audit_rCURRENT.log
```

紀錄不含伺服器位址與公鑰，`uid` 是這台 Mac 的帳號編號。回報之後就可以刪除 `~/rdswitch-test-logs`。
