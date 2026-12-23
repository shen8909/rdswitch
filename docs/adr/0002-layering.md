# ADR 0002：分層重構

- 狀態：已採納（尚未實作；功能 PR 全數合併後才開工）
- 日期：2026-12-23

## 背景

依目前 `main` 核對，程式已有 `gate`、`switch`（`OptionStore`）、`atomicfile`、`backup`、`validate` 等獨立模組，但以下幾處仍混雜多種職責：

| 檔案 | 現況 |
| --- | --- |
| `src-tauri/src/lib.rs`（約 850 行） | 11 個命令、系統匣選單與事件處理、檢視模型（`State`、`ProfileView`、`ServiceWarning`、`current_label`）、用例流程（切換、自動啟動、結束）與啟動組裝 |
| `src-tauri/src/profiles.rs`（約 1050 行） | `Profile` 模型與驗證、`profiles.json`／`favorites.json` 存取、套用設定（CLI 與檔案兩條路徑、備份、GUI 重啟） |
| `src-tauri/src/platform.rs`（約 2300 行） | 路徑、帳號與語系、提權判斷、GUI 行程停止與啟動、RustDesk 執行檔信任與 `--option`、開機排程、安裝更新；部分實作已在 `platform/` 子模組 |
| `src/app.js`（約 550 行） | `invoke`／`listen` 呼叫、狀態與衍生資料、DOM 渲染與事件處理 |

後果是業務流程直接依賴檔案系統與作業系統函式，切換流程（`profiles::apply`）無法以假物件完整測試，也不符合專案要求的 SOLID 與 MVC/MVVM 分層。

## 決策

分層重構，**先搬移、後抽介面**，**每批一個 PR**，依序合併。搬移批次只移動程式與調整 `use`、可見性，不改邏輯。

### 不可改變

- 命令名稱與參數：`get_state`、`save_profile`、`delete_profile`、`use_profile`、`set_favorite`、`check_servers`、`set_language`、`check_update`、`install_update`、`parse_text`、`set_autostart`。
- 事件名稱與 payload：`toast`、`changed`、`update-available`、`update-progress`、`update-installing`。
- `State` 與 `ProfileView`（`profile` 為 flatten）的 JSON 欄位。
- 使用者看到的錯誤訊息（含翻譯鍵與參數）。
- 稽核 `action`／`target`：`profile.switch`、`profile.create`、`profile.update`（改名為 `舊 -> 新`）、`profile.delete`、`profile.favorite`、`profile.unfavorite`、`profile.rollback`、`settings.language`、`autostart.set`（含 `other_exe` 的兩種 target）、`update.install`、`backup.prune`；`Started` 紀錄與 correlation ID 的沿用方式也不變。
- 操作鎖（`OPERATIONS`）的範圍：哪些動作在鎖內、鎖內包含哪些步驟（例如系統匣切換自動啟動時，查詢與設定在同一個鎖內）、安裝更新的 `finish`、結束時的 `close`／`close_within` 與等待時間。
- 命令的 `async` 標記：`#[tauri::command(async)]`、`async fn` 與同步命令（`use_profile`、`parse_text`）各自維持原樣。
- `RustdeskExe` 在整個查詢或切換流程中**全程持有**：Windows 上它鎖住整條路徑，提早釋放會產生 TOCTOU。
- 前端維持傳統 `<script>`，不引入 ES module、打包工具或框架。
- 翻譯鍵一律以 `t("字面值")` 呼叫（`scripts/check-i18n.mjs` 靠字面值比對）；既有的 `code.*` 動態鍵為唯一例外。

### 目標結構

```
src-tauri/src/
  lib.rs              啟動組裝（plugin、setup、invoke_handler）
  commands.rs         Tauri 命令：接收、驗證、呼叫用例、回傳（Controller）
  tray.rs             系統匣選單、事件與 refresh
  views.rs            State、ProfileView、ServiceWarning、current_label（View）
  usecases.rs         切換、自動啟動、結束等流程
  profiles/{model,repo,apply}.rs
  platform.rs         保留其餘項目並 re-export
  platform/{paths,gui,rustdesk,schtask}.rs
src/
  i18n.js、api.js、viewmodel.js、app.js
```

## 分批

| 批次 | 內容 | 重點 |
| --- | --- | --- |
| 0 護欄 | 新增 `State` JSON 欄位測試；前端測試改依 `index.html` 的 `<script>` 清單依序載入 | `check-i18n.mjs` 掃描的檔案與 CI 的 `node --check` 目前寫死 `app.js`，一併改為依同一清單，否則批次 5 會漏查 |
| 1 拆 `lib.rs` | `commands`／`tray`／`views`／`usecases` | 既有測試跟著被測程式搬移。`generate_handler!` 改引用 `commands::*`。自動啟動在非 Windows 依賴 `AppHandle`（autostart plugin），本批照搬，不為此先抽介面 |
| 2 拆 `profiles` | `model`／`repo`／`apply`，加 `ProfileRepository` | 先搬移，再抽介面（同一 PR 內分開 commit）。介面涵蓋 profiles 與最愛的讀寫，檔案實作注入資料夾路徑。保留舊格式相容、「先讀最愛再寫入」的順序、`AtomicWriter` 寫入與原有錯誤訊息 |
| 3 拆 `platform` | `paths`／`gui`／`rustdesk`／`schtask`，以 `pub use` re-export | 呼叫端維持 `platform::…` 不變。`RustdeskExe` 的欄位仍為私有，只能由 `rustdesk_exe()` 取得。`cfg` 條件與 `securefs` 的可見性不變 |
| 4 切換流程介面 | 加 `RustdeskHost` trait，`apply` 依賴介面 | 涵蓋服務偵測、提權判斷、取得執行檔、讀寫選項、提權批次設定、停止與啟動 GUI。取得執行檔回傳由呼叫端持有的值（內含 `RustdeskExe`），讀寫選項以借用傳入，型別上保證全程持有。沿用 `OptionStore`，不重做 |
| 5 前端 | `api.js`／`viewmodel.js`／`app.js` | `api` 只包 `invoke`／`listen`；`viewmodel` 持有狀態、衍生資料與動作，不碰 DOM；`app` 只渲染與綁定事件。`index.html` 依相依順序列出 script |

## 後果

- 好處：各層職責單一；切換流程與儲存層可用假物件測試；之後新增平台支援（例如 macOS 切換）改動範圍較小。
- 代價：六個批次的 diff 較大，期間其他分支容易衝突，因此需等功能 PR 全數合併後才開工，且批次之間不並行。
- 代價：`git blame` 會被搬移打斷（可用 `git log --follow`、`git blame -C`）。
- 風險：只在單一平台編譯的 `cfg` 區塊，搬移後可能漏掉 `use`；以三平台 CI 把關。
- 本次不處理：`platform.rs` 剩餘項目（帳號、語系、提權、安裝信任、安裝更新）的再拆分。

## 驗證

每個批次的 PR 都要通過：

1. `cargo fmt --check`、`cargo clippy --locked --all-targets -- -D warnings`、`cargo test --locked`（CI 的 Windows、Linux、macOS）。
2. `node --test scripts/*.test.mjs`、`node --test scripts/test-favorites-banner.mjs`、`node scripts/check-i18n.mjs`。
3. 測試數量不得減少；搬移批次不修改既有測試的斷言。
4. 檢查不可改變清單：命令與事件名稱、翻譯鍵、稽核字串在 diff 前後一致。

另需實機驗證（未做的項目要在 PR 中註明）：

- 批次 1：系統匣選單各項、主視窗新增／編輯／刪除／最愛／切換、結束程式時等待進行中的操作。
- 批次 2–4：Windows 的已安裝服務與免安裝兩種型態各切換一次；Linux 的提權切換（`pkexec`）；確認稽核日誌內容與重構前相同。
- 批次 5：實際畫面走過全部操作與鍵盤焦點行為。
