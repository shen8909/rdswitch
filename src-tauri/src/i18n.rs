//! 後端（系統匣選單、錯誤訊息）的多國語言。前端另有自己的字典（src/i18n.js）。
//!
//! 語言設定以後端為準：存在 settings.json，前端透過 get_state 取得有效語言。
//! 新增語言：在 `Lang`、`ALL`、`code`、`from_locale` 與 `TABLE` 每個項目補一欄。

use crate::platform;
use std::path::Path;
use std::sync::RwLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    ZhTw,
    En,
    ZhCn,
    Ja,
}

pub const ALL: [Lang; 4] = [Lang::ZhTw, Lang::En, Lang::ZhCn, Lang::Ja];

impl Lang {
    pub fn code(self) -> &'static str {
        match self {
            Lang::ZhTw => "zh-TW",
            Lang::En => "en",
            Lang::ZhCn => "zh-CN",
            Lang::Ja => "ja",
        }
    }

    pub fn from_code(code: &str) -> Option<Lang> {
        ALL.into_iter()
            .find(|l| l.code().eq_ignore_ascii_case(code))
    }

    /// 由系統語系字串（如 `zh-TW`、`zh_CN.UTF-8`、`ja-JP`、`en_US`）對應到支援的語言；不支援的一律用英文。
    pub fn from_locale(locale: &str) -> Lang {
        let l = locale.to_ascii_lowercase().replace('_', "-");
        if l.starts_with("zh") {
            // 繁體：台灣、香港、澳門，或明確標示 Hant
            if ["tw", "hk", "mo", "hant"]
                .iter()
                .any(|t| l.split(['-', '.']).any(|p| p == *t))
            {
                Lang::ZhTw
            } else {
                Lang::ZhCn
            }
        } else if l.starts_with("ja") {
            Lang::Ja
        } else {
            Lang::En
        }
    }

    fn idx(self) -> usize {
        ALL.iter().position(|l| *l == self).unwrap()
    }
}

static CURRENT: RwLock<Lang> = RwLock::new(Lang::ZhTw);

pub fn set(lang: Lang) {
    *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = lang;
}

pub fn get() -> Lang {
    *CURRENT.read().unwrap_or_else(|e| e.into_inner())
}

/// 由設定值（"auto" 或語言代碼）解析出有效語言。
pub fn resolve(setting: &str) -> Lang {
    Lang::from_code(setting).unwrap_or_else(|| Lang::from_locale(&platform::system_locale()))
}

/// 查表；找不到鍵時回傳鍵本身，讓缺漏在畫面上一眼就看得出來。
pub fn tr(key: &str) -> String {
    tr_in(get(), key)
}

fn tr_in(lang: Lang, key: &str) -> String {
    TABLE
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v[lang.idx()].to_string())
        .unwrap_or_else(|| key.to_string())
}

/// 查表並代入 `{名稱}` 變數。
pub fn trf(key: &str, vars: &[(&str, &str)]) -> String {
    fill(tr(key), vars)
}

fn fill(mut s: String, vars: &[(&str, &str)]) -> String {
    for (k, v) in vars {
        s = s.replace(&format!("{{{k}}}"), v);
    }
    s
}

/// 與檔案有關的錯誤訊息（`{path}` 與 `{err}`）。
pub fn path_error(key: &str, path: &Path, e: impl ToString) -> String {
    trf(
        key,
        &[
            ("path", &path.display().to_string()),
            ("err", &e.to_string()),
        ],
    )
}

/// 欄位順序必須與 `ALL` 相同：[zh-TW, en, zh-CN, ja]
/// 這是對照表，每個鍵的四種語言要上下對齊才容易檢查，所以不交給 rustfmt 重排。
#[rustfmt::skip]
const TABLE: &[(&str, [&str; 4])] = &[
    ("tray.current", ["目前：{name}", "Current: {name}", "当前：{name}", "現在：{name}"]),
    ("tray.default_item", ["{name}（官方預設）", "{name} (RustDesk default)", "{name}（官方默认）", "{name}（公式デフォルト）"]),
    ("tray.official", ["官方預設", "RustDesk default", "官方默认", "公式デフォルト"]),
    ("tray.custom", ["自訂設定", "Custom settings", "自定义设置", "カスタム設定"]),
    ("tray.unknown", ["無法得知", "Unknown", "无法得知", "不明"]),
    ("tray.switch_blocked", ["切換已停用，原因請見主視窗", "Switching is turned off (see the main window)", "切换已停用，原因请见主窗口", "切り替えは無効です（理由はウィンドウに表示）"]),
    ("tray.more", ["其他", "More", "其他", "その他"]),
    ("tray.autostart", ["開機自動啟動", "Start at login", "开机自动启动", "ログイン時に起動"]),
    ("autostart.unknown_command", ["（無法讀取排程的內容）", "(the task could not be read)", "（无法读取计划任务的内容）", "（タスクの内容を読み取れません）"]),
    ("tray.open", ["開啟主視窗", "Open window", "打开主窗口", "ウィンドウを開く"]),
    ("tray.quit", ["結束", "Quit", "退出", "終了"]),
    ("tray.update", ["有新版本 {version}（點此開啟）", "Update available: {version} (click to open)", "有新版本 {version}（点此打开）", "新しいバージョン {version} があります（クリックで開く）"]),
    ("tray.tooltip", ["RustDesk：{name}", "RustDesk: {name}", "RustDesk：{name}", "RustDesk：{name}"]),
    ("toast.switched", ["已切換到「{name}」", "Switched to “{name}”", "已切换到“{name}”", "「{name}」に切り替えました"]),
    ("toast.quit_waiting", ["正在等進行中的操作完成，之後會自動結束", "Waiting for the current operation to finish; the app will then quit", "正在等待进行中的操作完成，之后会自动退出", "実行中の処理が終わるのを待っています。完了後に自動的に終了します"]),
    ("err.closing", ["程式正在結束，沒有執行這個操作", "The app is closing, so this was not done", "程序正在退出，未执行此操作", "アプリを終了しているため、この操作は行われませんでした"]),
    ("err.previous_failed", ["前一個操作失敗，因此沒有繼續。請先確認錯誤，再試一次", "The previous operation failed, so this was not done. Check that error first, then try again.", "前一个操作失败，因此没有继续。请先确认错误，再试一次", "前の処理が失敗したため、続行しませんでした。先にエラーを確認してから、もう一度お試しください"]),
    ("err.operation_busy", ["這台電腦上的另一個 rdswitch（可能是其他登入中的使用者）正在變更設定，因此沒有執行這個操作。請稍後再試", "Another rdswitch on this computer, possibly run by another signed-in user, is changing settings, so this was not done. Please try again shortly.", "这台电脑上的另一个 rdswitch（可能是其他已登录的用户）正在更改设置，因此未执行此操作。请稍后再试", "このコンピューター上の別の rdswitch（サインイン中の他のユーザーの可能性があります）が設定を変更しているため、この操作は行われませんでした。しばらくしてからもう一度お試しください"]),
    (
        "err.operation_lock",
        [
            "無法確認這台電腦上是否有其他 rdswitch 正在變更設定，因此沒有執行這個操作：{err}。請以系統管理員刪除「{path}」後再試一次，程式會自動重建它",
            "Could not check whether another rdswitch on this computer is changing settings, so this was not done: {err}. Delete “{path}” as an administrator and try again; the app will recreate it.",
            "无法确认这台电脑上是否有其他 rdswitch 正在更改设置，因此未执行此操作：{err}。请以系统管理员身份删除“{path}”后再试一次，程序会自动重新创建它",
            "このコンピューター上の別の rdswitch が設定を変更しているか確認できないため、この操作は行われませんでした：{err}。管理者として「{path}」を削除してから、もう一度お試しください。アプリが自動的に作り直します",
        ],
    ),
    ("err.name_required", ["請輸入名稱", "Please enter a name", "请输入名称", "名前を入力してください"]),
    (
        "err.default_reserved",
        [
            "「{name}」是內建的預設 profile，名稱保留，請換一個名稱",
            "“{name}” is the built-in default profile and its name is reserved. Please choose another name.",
            "“{name}”是内置的默认配置，名称为保留名称，请换一个名称",
            "「{name}」は組み込みのデフォルトプロファイルで、この名前は予約されています。別の名前を指定してください",
        ],
    ),
    (
        "err.default_no_edit",
        [
            "「{name}」是內建的預設 profile，不能修改",
            "“{name}” is the built-in default profile and cannot be modified",
            "“{name}”是内置的默认配置，不能修改",
            "「{name}」は組み込みのデフォルトプロファイルのため変更できません",
        ],
    ),
    (
        "err.default_no_delete",
        [
            "「{name}」是內建的預設 profile，不能刪除",
            "“{name}” is the built-in default profile and cannot be deleted",
            "“{name}”是内置的默认配置，不能删除",
            "「{name}」は組み込みのデフォルトプロファイルのため削除できません",
        ],
    ),
    (
        "err.empty_config",
        [
            "至少要填寫一個欄位（全部留空就是「{name}」）",
            "Fill in at least one field (leaving everything empty is the same as “{name}”)",
            "至少要填写一个字段（全部留空就是“{name}”）",
            "少なくとも1つの項目を入力してください（すべて空欄は「{name}」と同じです）",
        ],
    ),
    (
        "err.name_exists",
        [
            "已有名為「{name}」的 profile，請換一個名稱",
            "A profile named “{name}” already exists. Please choose another name.",
            "已有名为“{name}”的配置，请换一个名称",
            "「{name}」というプロファイルは既にあります。別の名前を指定してください",
        ],
    ),
    ("err.not_found", ["找不到 profile：{name}", "Profile not found: {name}", "找不到配置：{name}", "プロファイルが見つかりません：{name}"]),
    ("err.write_failed", ["寫入 {path} 失敗：{err}", "Failed to write {path}: {err}", "写入 {path} 失败：{err}", "{path} への書き込みに失敗しました：{err}"]),
    ("err.read_failed", ["讀取 {path} 失敗：{err}", "Failed to read {path}: {err}", "读取 {path} 失败：{err}", "{path} の読み込みに失敗しました：{err}"]),
    ("err.backup_failed", ["備份 {path} 失敗：{err}", "Failed to back up {path}: {err}", "备份 {path} 失败：{err}", "{path} のバックアップに失敗しました：{err}"]),
    (
        "err.backup_write_failed",
        [
            "無法安全地寫入備份 {path}，已取消切換：{err}",
            "Could not safely write the backup {path}; switch cancelled: {err}",
            "无法安全地写入备份 {path}，已取消切换：{err}",
            "バックアップ {path} を安全に書き込めなかったため、切り替えを中止しました：{err}",
        ],
    ),
    (
        "err.backup_after_apply",
        [
            "設定已套用，但服務設定的備份失敗：{err}",
            "Settings were applied, but backing up the service configuration failed: {err}",
            "设置已应用，但服务配置的备份失败：{err}",
            "設定は適用されましたが、サービス設定のバックアップに失敗しました：{err}",
        ],
    ),
    ("err.replace_failed", ["取代 {path} 失敗：{err}", "Failed to replace {path}: {err}", "替换 {path} 失败：{err}", "{path} の置き換えに失敗しました：{err}"]),
    (
        "err.profiles_format",
        ["profiles.json 格式錯誤：{err}", "profiles.json is malformed: {err}", "profiles.json 格式错误：{err}", "profiles.json の形式が正しくありません：{err}"],
    ),
    (
        "err.invalid_name",
        ["名稱不可為空，長度上限 64 字元，且不可含換行或控制字元", "The name must not be empty, at most 64 characters, and must not contain line breaks or control characters", "名称不可为空，长度上限 64 字符，且不可含换行或控制字符", "名前は空にできず、64 文字以内で、改行や制御文字を含めることはできません"],
    ),
    (
        "err.invalid_hostport",
        ["「{field}」格式不正確：請填 主機名稱 或 IP，可加 :埠號（1–65535），長度上限 256 字元", "“{field}” is invalid: use a host name or IP, optionally with :port (1–65535), at most 256 characters", "“{field}”格式不正确：请填写 主机名 或 IP，可加 :端口（1–65535），长度上限 256 字符", "「{field}」の形式が正しくありません：ホスト名または IP（任意で :ポート 1–65535）、256 文字以内で指定してください"],
    ),
    (
        "err.invalid_url",
        ["「{field}」格式不正確：請填 http:// 或 https:// 開頭的網址，不可含空白或特殊字元，長度上限 256 字元", "“{field}” is invalid: use an http:// or https:// URL without spaces or special characters, at most 256 characters", "“{field}”格式不正确：请填写以 http:// 或 https:// 开头的网址，不可含空白或特殊字符，长度上限 256 字符", "「{field}」の形式が正しくありません：空白や特殊文字を含まない http:// または https:// の URL を 256 文字以内で指定してください"],
    ),
    (
        "err.invalid_key",
        ["「{field}」格式不正確：公鑰只能包含英數字與 + / = - _，不可以 - 開頭，長度上限 256 字元", "“{field}” is invalid: a public key may only contain letters, digits and + / = - _, must not start with -, at most 256 characters", "“{field}”格式不正确：公钥只能包含字母、数字与 + / = - _，不能以 - 开头，长度上限 256 字符", "「{field}」の形式が正しくありません：公開鍵には英数字と + / = - _ のみ使用でき、先頭に - は使えません。256 文字以内で指定してください"],
    ),
    (
        "err.too_many_servers",
        ["一次最多檢查 {max} 個伺服器", "At most {max} servers can be checked at once", "一次最多检查 {max} 个服务器", "一度に確認できるサーバーは {max} 台までです"],
    ),
    (
        "err.stop_gui_failed",
        ["無法關閉 RustDesk 視窗，已取消切換：{err}", "Could not close the RustDesk window; switch cancelled: {err}", "无法关闭 RustDesk 窗口，已取消切换：{err}", "RustDesk ウィンドウを閉じられなかったため、切り替えを中止しました：{err}"],
    ),
    (
        "err.stop_gui_timeout",
        ["RustDesk 視窗在時限內沒有結束，已取消切換", "The RustDesk window did not exit in time; switch cancelled", "RustDesk 窗口未在限定时间内退出，已取消切换", "RustDesk ウィンドウが時間内に終了しなかったため、切り替えを中止しました"],
    ),
    (
        "err.start_gui_failed",
        ["設定已套用，但無法重新啟動 RustDesk：{err}", "Settings applied, but RustDesk could not be restarted: {err}", "设置已应用，但无法重新启动 RustDesk：{err}", "設定は適用されましたが、RustDesk を再起動できませんでした：{err}"],
    ),
    (
        "err.failed_and_not_restarted",
        ["{err}；另外，RustDesk 視窗已關閉且無法重新啟動：{restart_err}", "{err}; in addition, the RustDesk window was closed and could not be restarted: {restart_err}", "{err}；另外，RustDesk 窗口已关闭且无法重新启动：{restart_err}", "{err}。また、RustDesk ウィンドウは閉じられましたが、再起動できませんでした：{restart_err}"],
    ),
    (
        "err.unelevated_no_desktop",
        [
            "找不到 Windows 桌面（檔案總管），無法以一般權限啟動。為了安全，不會改以系統管理員身分啟動，請自行開啟 RustDesk",
            "The Windows desktop (Explorer) was not found, so RustDesk could not be started with normal privileges. For safety it was not started as administrator; please open RustDesk yourself.",
            "找不到 Windows 桌面（资源管理器），无法以普通权限启动。为了安全，不会改以管理员身份启动，请自行打开 RustDesk",
            "Windows デスクトップ（エクスプローラー）が見つからないため、通常の権限で起動できませんでした。安全のため、管理者としては起動していません。RustDesk を手動で開いてください",
        ],
    ),
    (
        "err.unelevated_desktop_is_admin",
        [
            "Windows 桌面（檔案總管）目前以系統管理員權限執行，無法以一般權限啟動。為了安全，不會改以系統管理員身分啟動，請登出並重新登入 Windows，再開啟 RustDesk",
            "The Windows desktop (Explorer) is currently running with administrator privileges, so RustDesk could not be started with normal privileges. For safety it was not started as administrator; please sign out of Windows, sign in again, and then open RustDesk.",
            "Windows 桌面（资源管理器）目前以管理员权限运行，无法以普通权限启动。为了安全，不会改以管理员身份启动，请注销并重新登录 Windows，再打开 RustDesk",
            "Windows デスクトップ（エクスプローラー）が現在、管理者権限で動作しているため、通常の権限で起動できませんでした。安全のため、管理者としては起動していません。Windows からサインアウトして再度サインインし、RustDesk を開いてください",
        ],
    ),
    (
        "err.unelevated_failed",
        [
            "無法以一般權限啟動（{err}）。為了安全，不會改以系統管理員身分啟動，請自行開啟 RustDesk",
            "RustDesk could not be started with normal privileges ({err}). For safety it was not started as administrator; please open RustDesk yourself.",
            "无法以普通权限启动（{err}）。为了安全，不会改以管理员身份启动，请自行打开 RustDesk",
            "通常の権限で起動できませんでした（{err}）。安全のため、管理者としては起動していません。RustDesk を手動で開いてください",
        ],
    ),
    (
        "err.favorites_format",
        ["favorites.json 格式錯誤：{err}", "favorites.json is malformed: {err}", "favorites.json 格式错误：{err}", "favorites.json の形式が正しくありません：{err}"],
    ),
    (
        "err.settings_format",
        [
            "{path} 格式錯誤，為避免遺失資料不會覆寫它，請修正或刪除該檔案：{err}",
            "{path} is malformed and will not be overwritten to avoid losing data. Fix or delete the file: {err}",
            "{path} 格式错误，为避免丢失数据不会覆盖它，请修正或删除该文件：{err}",
            "{path} の形式が正しくありません。データの損失を防ぐため上書きしません。ファイルを修正または削除してください：{err}",
        ],
    ),
    (
        "tray.load_error",
        ["⚠ 設定檔讀取失敗：{err}", "⚠ Failed to load settings: {err}", "⚠ 配置文件读取失败：{err}", "⚠ 設定ファイルの読み込みに失敗：{err}"],
    ),
    (
        "err.need_admin",
        [
            "RustDesk 已安裝為系統服務，切換伺服器需要系統管理員/root 權限，請以提升權限重新啟動本程式",
            "RustDesk is installed as a system service. Switching servers requires administrator/root privileges; please restart this app elevated.",
            "RustDesk 已安装为系统服务，切换服务器需要管理员/root 权限，请以提升权限重新启动本程序",
            "RustDesk はシステムサービスとしてインストールされています。サーバーの切り替えには管理者/root 権限が必要です。権限を昇格してこのアプリを再起動してください",
        ],
    ),
    (
        "err.service_stopped",
        [
            "RustDesk 已安裝為系統服務，但服務目前沒有執行，這時切換不會生效。請先啟動 RustDesk 服務再試一次（Windows：在「服務」中啟動 RustDesk Service；Linux：執行 sudo systemctl start rustdesk）",
            "RustDesk is installed as a system service, but the service is not running, so switching would have no effect. Start the RustDesk service and try again (Windows: start “RustDesk Service” in the Services app; Linux: run sudo systemctl start rustdesk).",
            "RustDesk 已安装为系统服务，但服务当前没有运行，此时切换不会生效。请先启动 RustDesk 服务再试一次（Windows：在“服务”中启动 RustDesk Service；Linux：运行 sudo systemctl start rustdesk）",
            "RustDesk はシステムサービスとしてインストールされていますが、サービスが実行されていないため、切り替えても反映されません。RustDesk サービスを開始してから再度お試しください（Windows：「サービス」で RustDesk Service を開始、Linux：sudo systemctl start rustdesk を実行）",
        ],
    ),
    (
        "err.service_unknown",
        [
            "無法確認 RustDesk 的系統服務是否正在執行，因此無法切換：{err}。請確認 RustDesk 服務已啟動再試一次（Windows：「服務」中的 RustDesk Service；Linux：systemctl status rustdesk）",
            "Could not confirm that the RustDesk system service is running, so the server cannot be switched: {err}. Make sure the RustDesk service is started and try again (Windows: “RustDesk Service” in the Services app; Linux: systemctl status rustdesk).",
            "无法确认 RustDesk 的系统服务是否正在运行，因此无法切换：{err}。请确认 RustDesk 服务已启动再试一次（Windows：“服务”中的 RustDesk Service；Linux：systemctl status rustdesk）",
            "RustDesk のシステムサービスが実行中かどうかを確認できないため、切り替えできません：{err}。RustDesk サービスが開始されていることを確認してから再度お試しください（Windows：「サービス」の RustDesk Service、Linux：systemctl status rustdesk）",
        ],
    ),
    (
        "err.service_unsupported_macos",
        [
            "RustDesk 在 macOS 上以系統服務型態安裝時，要先到「設定 → 伺服器切換服務」安裝才能切換伺服器。也可以改用沒有安裝系統服務的 RustDesk，或直接在 RustDesk 的設定中修改伺服器",
            "RustDesk is installed as a system service on this Mac, so switching servers needs the server switching service: install it in “Settings → Server switching service”. You can also use RustDesk without the system service, or change the server in RustDesk's own settings.",
            "RustDesk 在 macOS 上以系统服务形式安装时，要先到“设置 → 服务器切换服务”安装才能切换服务器。也可以改用没有安装系统服务的 RustDesk，或直接在 RustDesk 的设置中修改服务器",
            "macOS で RustDesk がシステムサービスとしてインストールされている場合、サーバーを切り替えるには「設定 → サーバー切り替えサービス」でインストールする必要があります。システムサービスなしの RustDesk を使うか、RustDesk 自体の設定でサーバーを変更することもできます",
        ],
    ),
    // ---- macOS 伺服器切換服務（passwordless）：root 小工具的結果 ----
    ("helper.unsupported", ["伺服器切換服務只支援 macOS", "The server switching service is only available on macOS", "服务器切换服务只支持 macOS", "サーバー切り替えサービスは macOS でのみ利用できます"]),
    ("helper.user", ["伺服器切換服務只能由一般使用者帳號使用", "The server switching service can only be used from a regular user account", "服务器切换服务只能由普通用户账号使用", "サーバー切り替えサービスは、通常のユーザーアカウントでのみ利用できます"]),
    (
        "helper.no_service",
        [
            "RustDesk 沒有安裝成系統服務，不需要小工具就能切換",
            "RustDesk is not installed as a system service, so switching works without the helper",
            "RustDesk 没有安装成系统服务，不需要小工具就能切换",
            "RustDesk はシステムサービスとしてインストールされていないため、補助ツールなしで切り替えできます",
        ],
    ),
    (
        "helper.no_package",
        [
            "這份 rdswitch 沒有附帶小工具（例如開發版），無法安裝或解除安裝",
            "This copy of rdswitch does not include the helper (for example a development build), so it cannot install or uninstall it",
            "这份 rdswitch 没有附带小工具（例如开发版），无法安装或卸载",
            "この rdswitch には補助ツールが含まれていないため（開発版など）、インストールもアンインストールもできません",
        ],
    ),
    (
        "helper.stale_list",
        [
            "伺服器清單已經改變，沒有做任何變更。請重新確認勾選的項目再試一次",
            "The server list has changed, so nothing was done. Review the selected servers and try again.",
            "服务器列表已经改变，没有做任何更改。请重新确认勾选的项目再试一次",
            "サーバーの一覧が変わったため、何も変更していません。選択した項目を確認してから再度お試しください",
        ],
    ),
    ("helper.prompt_install", ["rdswitch 要安裝伺服器切換服務。之後切換到核准的伺服器時不再詢問密碼。", "rdswitch wants to install the server switching service. Switching to approved servers will no longer ask for a password.", "rdswitch 要安装服务器切换服务。之后切换到批准的服务器时不再询问密码。", "rdswitch がサーバー切り替えサービスをインストールしようとしています。以後、承認したサーバーへの切り替えではパスワードを求めません。"]),
    ("helper.prompt_uninstall", ["rdswitch 要移除伺服器切換服務。", "rdswitch wants to remove the server switching service.", "rdswitch 要移除服务器切换服务。", "rdswitch がサーバー切り替えサービスを削除しようとしています。"]),
    ("helper.prompt_change", ["rdswitch 要變更核准切換的伺服器。", "rdswitch wants to change which servers are approved for switching.", "rdswitch 要更改批准切换的服务器。", "rdswitch が切り替えを承認するサーバーを変更しようとしています。"]),
    ("helper.start", ["無法啟動系統的授權程式：{err}", "Could not start the system authorization program: {err}", "无法启动系统的授权程序：{err}", "システムの認証プログラムを起動できませんでした：{err}"]),
    (
        "helper.not_allowed",
        [
            "系統沒有允許執行小工具，可能是 sudo 規則被移除了。沒有變更任何設定。請到「設定 → 伺服器切換服務」重新安裝",
            "The system did not allow the helper to run; the sudo rule may have been removed. No settings were changed. Reinstall it in “Settings → Server switching service”.",
            "系统没有允许运行小工具，可能是 sudo 规则被移除了。没有更改任何设置。请到“设置 → 服务器切换服务”重新安装",
            "補助ツールの実行がシステムに許可されませんでした。sudo のルールが削除された可能性があります。設定は変更していません。「設定 → サーバー切り替えサービス」で再インストールしてください",
        ],
    ),
    (
        "helper.no_reply",
        [
            "小工具沒有回報結果，或版本不符，因此無法確認是否完成。請查看目前的伺服器；仍有問題時請到「設定 → 伺服器切換服務」更新小工具",
            "The helper did not report a result, or its version does not match, so the outcome is unknown. Check the current server; if the problem persists, update the helper in “Settings → Server switching service”.",
            "小工具没有报告结果，或版本不符，因此无法确认是否完成。请查看当前的服务器；仍有问题时请到“设置 → 服务器切换服务”更新小工具",
            "補助ツールから結果が返らなかったか、バージョンが一致しないため、完了したか確認できません。現在のサーバーを確認し、問題が続く場合は「設定 → サーバー切り替えサービス」で補助ツールを更新してください",
        ],
    ),
    (
        "helper.timeout",
        [
            "小工具沒有在時限內完成，可能仍在執行，無法確認結果。請稍後查看目前的伺服器",
            "The helper did not finish in time and may still be running, so the outcome is unknown. Check the current server in a moment.",
            "小工具没有在时限内完成，可能仍在运行，无法确认结果。请稍后查看当前的服务器",
            "補助ツールが時間内に完了しませんでした。まだ実行中の可能性があり、結果を確認できません。しばらくしてから現在のサーバーを確認してください",
        ],
    ),
    (
        "helper.tampered",
        [
            "授權期間，要安裝的小工具內容被改變了，因此拒絕安裝。請確認這台電腦沒有惡意程式後再試一次",
            "The helper was modified while waiting for authorization, so it was not installed. Make sure this computer is free of malware and try again.",
            "授权期间，要安装的小工具内容被改变了，因此拒绝安装。请确认这台电脑没有恶意程序后再试一次",
            "認証を待つ間に補助ツールの内容が変更されたため、インストールを中止しました。このコンピューターにマルウェアがないことを確認してから再度お試しください",
        ],
    ),
    (
        "helper.unsafe_folder",
        [
            "系統資料夾或已安裝的小工具可以被一般使用者更改，因此沒有執行：{err}",
            "A system folder or the installed helper can be modified by regular users, so nothing was run: {err}",
            "系统文件夹或已安装的小工具可以被普通用户更改，因此没有运行：{err}",
            "システムフォルダーまたはインストール済みの補助ツールを一般ユーザーが変更できるため、実行しませんでした：{err}",
        ],
    ),
    (
        "helper.uninstall_busy",
        [
            "執行小工具的權限已經收回，但還有一個切換正在進行，其餘檔案尚未清除。請稍後再解除安裝一次",
            "The permission to run the helper has been revoked, but a switch is still running and the remaining files were not removed. Uninstall again in a moment.",
            "运行小工具的权限已经收回，但还有一个切换正在进行，其余文件尚未清除。请稍后再卸载一次",
            "補助ツールを実行する権限は取り消しましたが、切り替えが進行中のため残りのファイルは削除されていません。しばらくしてからもう一度アンインストールしてください",
        ],
    ),
    (
        "helper.rejected",
        [
            "小工具拒絕了這個要求（{code}）。請到「設定 → 伺服器切換服務」更新小工具後再試一次",
            "The helper rejected the request ({code}). Update it in “Settings → Server switching service” and try again.",
            "小工具拒绝了这个请求（{code}）。请到“设置 → 服务器切换服务”更新小工具后再试一次",
            "補助ツールが要求を拒否しました（{code}）。「設定 → サーバー切り替えサービス」で補助ツールを更新してから再度お試しください",
        ],
    ),
    ("helper.busy", ["另一個切換或安裝正在進行，請稍候再試一次", "Another switch or installation is in progress. Try again in a moment.", "另一个切换或安装正在进行，请稍候再试一次", "別の切り替えまたはインストールが進行中です。しばらくしてから再度お試しください"]),
    (
        "helper.not_installed",
        [
            "伺服器切換服務沒有安裝或不完整。請到「設定 → 伺服器切換服務」安裝",
            "The server switching service is not installed or is incomplete. Install it in “Settings → Server switching service”.",
            "服务器切换服务没有安装或不完整。请到“设置 → 服务器切换服务”安装",
            "サーバー切り替えサービスがインストールされていないか、不完全です。「設定 → サーバー切り替えサービス」でインストールしてください",
        ],
    ),
    (
        "helper.list_invalid",
        [
            "核准清單損毀或權限不安全，因此拒絕切換。請到「設定 → 伺服器切換服務」重新安裝，再重新核准伺服器",
            "The approved list is damaged or its permissions are unsafe, so the helper refused to switch. Reinstall it in “Settings → Server switching service”, then approve your servers again.",
            "批准列表损坏或权限不安全，因此拒绝切换。请到“设置 → 服务器切换服务”重新安装，再重新批准服务器",
            "承認リストが壊れているか、権限が安全でないため、切り替えを拒否しました。「設定 → サーバー切り替えサービス」で再インストールし、サーバーを承認し直してください",
        ],
    ),
    (
        "helper.other_user",
        [
            "這台 Mac 的伺服器切換服務是替另一個使用者帳號安裝的。要改由目前的帳號使用，請到「設定 → 伺服器切換服務」重新安裝（會重設核准清單）",
            "The server switching service on this Mac was installed for another user account. To use it from this account, reinstall it in “Settings → Server switching service” (this resets the approved list).",
            "这台 Mac 的服务器切换服务是为另一个用户账号安装的。要改由当前的账号使用，请到“设置 → 服务器切换服务”重新安装（会重置批准列表）",
            "この Mac のサーバー切り替えサービスは、別のユーザーアカウント用にインストールされています。現在のアカウントで使うには「設定 → サーバー切り替えサービス」で再インストールしてください（承認リストはリセットされます）",
        ],
    ),
    (
        "helper.not_approved",
        [
            "這個伺服器還沒有核准，或核准之後又改過內容。請到「設定 → 伺服器切換服務」勾選後套用",
            "This server has not been approved for switching, or it was edited after approval. Select it in “Settings → Server switching service” and apply.",
            "这个服务器还没有批准，或批准之后又改过内容。请到“设置 → 服务器切换服务”勾选后应用",
            "このサーバーは切り替えが承認されていないか、承認後に内容が変更されています。「設定 → サーバー切り替えサービス」で選択して適用してください",
        ],
    ),
    ("helper.list_full", ["核准清單已滿（最多 {max} 個），請先取消不需要的伺服器", "The approved list is full (at most {max}). Remove servers you no longer need first.", "批准列表已满（最多 {max} 个），请先取消不需要的服务器", "承認リストがいっぱいです（最大 {max} 件）。不要なサーバーを先に解除してください"]),
    ("helper.service_missing", ["找不到 RustDesk 的系統服務定義，或它的權限不安全。請在 RustDesk 重新安裝服務", "The RustDesk system service definition is missing or its permissions are unsafe. Reinstall the service from RustDesk.", "找不到 RustDesk 的系统服务定义，或它的权限不安全。请在 RustDesk 重新安装服务", "RustDesk のシステムサービスの定義が見つからないか、権限が安全ではありません。RustDesk からサービスを再インストールしてください"]),
    (
        "helper.service_stopped",
        [
            "RustDesk 服務沒有在執行，因此無法切換。可能是管理員刻意停止的，或先前沒能重新啟動，本程式不會自行啟動它",
            "The RustDesk service is not running, so the server cannot be switched. An administrator may have stopped it on purpose, or it failed to restart earlier; this app does not start it on its own.",
            "RustDesk 服务没有在运行，因此无法切换。可能是管理员刻意停止的，或先前没能重新启动，本程序不会自行启动它",
            "RustDesk サービスが実行されていないため、切り替えできません。管理者が意図的に停止したか、以前に再起動できなかった可能性があります。このアプリが自動で起動することはありません",
        ],
    ),
    (
        "helper.app_signature_invalid",
        [
            "「應用程式」資料夾裡的 RustDesk 沒有簽章、被修改過，或不存在。重新啟動服務等於以 root 執行它，因此拒絕。請從 RustDesk 官方網站重新安裝",
            "The RustDesk in the Applications folder is unsigned, has been modified, or is missing. Restarting the service would run it as root, so this was refused. Reinstall RustDesk from its official website.",
            "“应用程序”文件夹里的 RustDesk 没有签名、被修改过，或不存在。重新启动服务等于以 root 运行它，因此拒绝。请从 RustDesk 官方网站重新安装",
            "「アプリケーション」フォルダーの RustDesk に署名がないか、改変されているか、存在しません。サービスの再起動は root での実行を意味するため、拒否しました。RustDesk の公式サイトから再インストールしてください",
        ],
    ),
    (
        "helper.app_not_official",
        [
            "這個 RustDesk 不是官方簽署的版本（例如自行編譯或客製版）。重新啟動服務等於以 root 執行它，因此伺服器切換服務只支援官方版本。請直接在 RustDesk 的設定中修改伺服器",
            "This RustDesk is not signed by the official team (for example a self-built or custom build). Restarting the service would run it as root, so the server switching service only supports the official version. Change the server in RustDesk's own settings.",
            "这个 RustDesk 不是官方签署的版本（例如自行编译或定制版）。重新启动服务等于以 root 运行它，因此服务器切换服务只支持官方版本。请直接在 RustDesk 的设置中修改服务器",
            "この RustDesk は公式に署名されたものではありません（自分でビルドしたものやカスタム版など）。サービスの再起動は root での実行を意味するため、サーバー切り替えサービスは公式版のみに対応しています。RustDesk 自体の設定でサーバーを変更してください",
        ],
    ),
    ("helper.app_check_failed", ["無法檢查 RustDesk 的簽章，不能確認它是不是官方版本，因此拒絕。請稍後再試一次", "The signature of RustDesk could not be checked, so it is not known whether it is the official version. The request was refused; try again later.", "无法检查 RustDesk 的签名，不能确认它是不是官方版本，因此拒绝。请稍后再试一次", "RustDesk の署名を確認できず、公式版か判断できないため拒否しました。しばらくしてから再度お試しください"]),
    ("helper.launchd_query", ["無法查詢 RustDesk 服務的狀態。請確認已登入這台 Mac 的桌面，再試一次", "The state of the RustDesk service could not be queried. Make sure you are logged in to the desktop of this Mac and try again.", "无法查询 RustDesk 服务的状态。请确认已登录这台 Mac 的桌面，再试一次", "RustDesk サービスの状態を確認できませんでした。この Mac のデスクトップにログインしていることを確認してから再度お試しください"]),
    ("helper.config", ["RustDesk 服務的設定檔無法讀取，或內容不是可以安全修改的格式", "The configuration file of the RustDesk service cannot be read, or its contents cannot be edited safely", "RustDesk 服务的配置文件无法读取，或内容不是可以安全修改的格式", "RustDesk サービスの設定ファイルを読み取れないか、安全に編集できない形式です"]),
    ("helper.stop_failed", ["RustDesk 沒有在時限內停止，已取消切換", "RustDesk did not stop in time, so the switch was cancelled", "RustDesk 没有在时限内停止，已取消切换", "RustDesk が時間内に停止しなかったため、切り替えを中止しました"]),
    ("helper.backup_failed", ["無法備份 RustDesk 服務的設定檔，已取消切換", "The configuration of the RustDesk service could not be backed up, so the switch was cancelled", "无法备份 RustDesk 服务的配置文件，已取消切换", "RustDesk サービスの設定ファイルをバックアップできないため、切り替えを中止しました"]),
    ("helper.write_failed", ["無法寫入檔案，變更沒有完成", "A file could not be written, so the change was not completed", "无法写入文件，更改没有完成", "ファイルに書き込めなかったため、変更は完了していません"]),
    ("helper.start_failed", ["RustDesk 服務沒能重新啟動", "The RustDesk service could not be restarted", "RustDesk 服务没能重新启动", "RustDesk サービスを再起動できませんでした"]),
    ("helper.verify_failed", ["重新啟動之後，RustDesk 服務的設定不是要切換的伺服器，因此視為失敗", "After the restart, the RustDesk service did not have the requested server, so the switch was treated as failed", "重新启动之后，RustDesk 服务的设置不是要切换的服务器，因此视为失败", "再起動後の RustDesk サービスの設定が指定したサーバーと異なるため、失敗として扱いました"]),
    ("helper.staged_invalid", ["這份 App 附帶的小工具無法使用，請重新安裝 rdswitch", "The helper included in this app cannot be used. Reinstall rdswitch.", "这份 App 附带的小工具无法使用，请重新安装 rdswitch", "このアプリに含まれる補助ツールを使用できません。rdswitch を再インストールしてください"]),
    ("helper.sudoers_rejected", ["系統不接受這條 sudo 規則，因此沒有加入。這台電腦原本的 sudo 設定沒有改變", "The system rejected the sudo rule, so it was not added. The existing sudo settings were not changed.", "系统不接受这条 sudo 规则，因此没有加入。这台电脑原本的 sudo 设置没有改变", "システムが sudo のルールを受け付けなかったため、追加していません。既存の sudo の設定は変更されていません"]),
    ("helper.install_failed", ["安裝沒有完成。請再試一次；仍失敗時按「解除安裝」清除", "The installation was not completed. Try again; if it still fails, use “Uninstall” to clean up.", "安装没有完成。请再试一次；仍失败时按“卸载”清除", "インストールが完了しませんでした。もう一度お試しください。それでも失敗する場合は「アンインストール」で削除してください"]),
    ("helper.uninstall_failed", ["解除安裝沒有全部完成，請再執行一次。仍失敗時請依 README 的步驟手動移除", "The helper was not fully uninstalled. Try again; if it still fails, follow the manual steps in the README.", "卸载没有全部完成，请再运行一次。仍失败时请按 README 的步骤手动移除", "アンインストールが完了しませんでした。もう一度お試しください。それでも失敗する場合は README の手順に従って手動で削除してください"]),
    ("helper.isolate_failed", ["小工具無法開始執行", "The helper could not start its work", "小工具无法开始运行", "補助ツールが処理を開始できませんでした"]),
    ("helper.interrupted", ["小工具執行途中意外中斷，無法確認結果", "The helper stopped unexpectedly, so the outcome is unknown", "小工具运行途中意外中断，无法确认结果", "補助ツールが途中で予期せず終了したため、結果を確認できません"]),
    ("helper.state_untouched", ["沒有變更任何設定，RustDesk 服務維持原狀。", "No settings were changed and the RustDesk service was left as it was.", "没有更改任何设置，RustDesk 服务维持原状。", "設定は変更されておらず、RustDesk サービスは元の状態のままです。"]),
    ("helper.state_restored", ["設定與切換之前相同。", "The settings are the same as before the switch.", "设置与切换之前相同。", "設定は切り替え前と同じです。"]),
    ("helper.state_unknown", ["無法確認設定是否已還原，請查看目前的伺服器，必要時再切換一次。", "It could not be confirmed that the settings were restored. Check the current server and switch again if needed.", "无法确认设置是否已还原，请查看当前的服务器，必要时再切换一次。", "設定が元に戻ったか確認できませんでした。現在のサーバーを確認し、必要であればもう一度切り替えてください。"]),
    ("helper.services_running", ["RustDesk 服務正在執行。", "The RustDesk service is running.", "RustDesk 服务正在运行。", "RustDesk サービスは実行中です。"]),
    ("helper.services_unconfirmed", ["無法確認 RustDesk 服務是否在執行，遠端連線可能中斷。", "It could not be confirmed that the RustDesk service is running, so remote access may be down.", "无法确认 RustDesk 服务是否在运行，远程连接可能中断。", "RustDesk サービスが実行中か確認できません。リモート接続ができない可能性があります。"]),
    (
        "helper.reload",
        [
            "請重新開機；或在「終端機」依序執行以下兩行，手動載入服務（已經載入的那一行會顯示錯誤，可以略過）：\nsudo launchctl bootstrap system {service}\nlaunchctl bootstrap gui/{uid} {agent}",
            "Restart the Mac, or load the service by running these two lines in Terminal (a line whose service is already loaded shows an error you can ignore):\nsudo launchctl bootstrap system {service}\nlaunchctl bootstrap gui/{uid} {agent}",
            "请重新启动电脑；或在“终端”依次运行以下两行，手动加载服务（已经加载的那一行会显示错误，可以忽略）：\nsudo launchctl bootstrap system {service}\nlaunchctl bootstrap gui/{uid} {agent}",
            "Mac を再起動するか、「ターミナル」で次の 2 行を順に実行してサービスを読み込んでください（読み込み済みの行はエラーになりますが、無視してかまいません）：\nsudo launchctl bootstrap system {service}\nlaunchctl bootstrap gui/{uid} {agent}",
        ],
    ),
    (
        "err.elevate_cancelled",
        ["已取消授權，未做任何變更", "Authorization was cancelled; nothing was changed", "已取消授权，未做任何更改", "認証がキャンセルされました。変更は行われていません"],
    ),
    (
        "err.elevate_timeout",
        ["等待授權逾時，已取消切換，未做任何變更", "Timed out waiting for authorization; the switch was cancelled and nothing was changed", "等待授权超时，已取消切换，未做任何更改", "認証の待機がタイムアウトしたため、切り替えを中止しました。変更は行われていません"],
    ),
    (
        "err.update_auth_timeout",
        ["等待授權逾時，已取消更新，未做任何變更", "Timed out waiting for authorization; the update was cancelled and nothing was changed", "等待授权超时，已取消更新，未做任何更改", "認証の待機がタイムアウトしたため、更新を中止しました。変更は行われていません"],
    ),
    (
        "err.elevate_unknown",
        ["切換失敗，而且無法確認設定是否已還原，請查看目前使用的伺服器，必要時再切換一次", "The switch failed, and it could not be confirmed whether the settings were restored. Check the current server and switch again if needed.", "切换失败，而且无法确认设置是否已还原，请查看当前使用的服务器，必要时再切换一次", "切り替えに失敗し、設定が元に戻ったか確認できませんでした。現在のサーバーを確認し、必要であればもう一度切り替えてください"],
    ),
    (
        "err.elevate_failed",
        [
            "提升權限執行失敗（{status}）：{err}",
            "Running with elevated privileges failed ({status}): {err}",
            "提升权限运行失败（{status}）：{err}",
            "権限を昇格した実行に失敗しました（{status}）：{err}",
        ],
    ),
    (
        "err.elevate_bad_input",
        ["設定值含有不允許的字元，已拒絕執行", "The settings contain characters that are not allowed; refusing to run", "设置值含有不允许的字符，已拒绝执行", "設定値に使用できない文字が含まれているため、実行を拒否しました"],
    ),
    ("err.no_exe", ["找不到 RustDesk 執行檔", "RustDesk executable not found", "找不到 RustDesk 可执行文件", "RustDesk の実行ファイルが見つかりません"]),
    (
        "err.untrusted_exe",
        [
            "RustDesk 執行檔的位置不安全（可能被一般使用者替換），拒絕以系統管理員權限執行：{path}（{reason}）",
            "The RustDesk executable is in an unsafe location (it could be replaced by a regular user); refusing to run it with administrator privileges: {path} ({reason})",
            "RustDesk 可执行文件的位置不安全（可能被普通用户替换），拒绝以管理员权限运行：{path}（{reason}）",
            "RustDesk の実行ファイルの場所が安全ではありません（一般ユーザーが置き換えられる可能性があります）。管理者権限での実行を拒否しました：{path}（{reason}）",
        ],
    ),
    (
        "err.unprotected_exe",
        [
            "無法確認 RustDesk 只有系統管理員能更改，因此拒絕以系統管理員權限執行：{path}（{reason}）。請將 RustDesk 重新安裝到 Program Files，或修正這個位置的權限後再試",
            "Could not confirm that only administrators can change RustDesk, so it was not run with administrator privileges: {path} ({reason}). Reinstall RustDesk under Program Files, or correct the permissions of this location, and try again.",
            "无法确认 RustDesk 只有系统管理员能更改，因此拒绝以管理员权限运行：{path}（{reason}）。请将 RustDesk 重新安装到 Program Files，或修正这个位置的权限后再试",
            "RustDesk を変更できるのが管理者だけであることを確認できないため、管理者権限での実行を拒否しました：{path}（{reason}）。RustDesk を Program Files に再インストールするか、この場所のアクセス許可を修正してから再度お試しください",
        ],
    ),
    ("trust.not_local", ["不是本機磁碟上的完整路徑", "not a full path on a local disk", "不是本机磁盘上的完整路径", "ローカルディスク上の完全なパスではありません"]),
    (
        "trust.redirected",
        [
            "路徑經過無法確認安全的連結（例如通往網路位置）、掛載點或對應的磁碟代號",
            "the path goes through a link that cannot be confirmed as safe (for example, one that leads to a network location), a mount point, or a mapped drive letter",
            "路径经过无法确认安全的链接（例如通往网络位置）、挂载点或映射的盘符",
            "パスが、安全性を確認できないリンク（ネットワーク上の場所を指すものなど）、マウントポイント、または割り当てられたドライブ文字を経由しています",
        ],
    ),
    ("trust.wrong_type", ["不是一般的檔案或資料夾", "not a regular file or folder", "不是普通的文件或文件夹", "通常のファイルまたはフォルダーではありません"]),
    ("trust.too_many", ["要檢查的檔案太多，無法逐一確認", "there are too many files to check one by one", "要检查的文件太多，无法逐一确认", "確認するファイルが多すぎるため、すべてを確認できません"]),
    ("trust.owner", ["擁有者不是系統管理員：{sid}", "the owner is not an administrator: {sid}", "所有者不是系统管理员：{sid}", "所有者が管理者ではありません：{sid}"]),
    ("trust.writable", ["非系統管理員可以更改它：{sid}", "it can be changed by non-administrators: {sid}", "非系统管理员可以更改它：{sid}", "管理者以外が変更できます：{sid}"]),
    ("trust.no_acl", ["沒有設定權限，任何人都能更改", "no permissions are set, so anyone can change it", "没有设置权限，任何人都能更改", "アクセス許可が設定されておらず、誰でも変更できます"]),
    ("trust.unknown_entry", ["含有無法判讀的權限設定", "it has a permission entry that cannot be interpreted", "含有无法解读的权限设置", "解釈できないアクセス許可の設定が含まれています"]),
    ("trust.unreadable", ["無法確認權限：{err}", "its permissions could not be checked: {err}", "无法确认权限：{err}", "アクセス許可を確認できません：{err}"]),
    (
        "err.unsafe_install",
        [
            "無法確認 rdswitch 的安裝位置只有系統管理員能更改，因此沒有啟動。\n\n程式：{exe}\n有問題的位置：{path}\n原因：{reason}\n\nrdswitch 以系統管理員權限執行，其他程式若能更改這裡的檔案，就能藉此取得系統管理員權限。\n\n處理方式：重新執行 rdswitch 的安裝程式，在選擇資料夾時改成\n{folder}\n安裝程式會先帶出原本的位置，請記得更改。安裝完成後，請刪除原本位置的 rdswitch.exe 與 uninstall.exe。伺服器清單與設定會保留。",
            "rdswitch did not start because it could not confirm that only administrators can change the location it is installed in.\n\nProgram: {exe}\nUnsafe location: {path}\nReason: {reason}\n\nrdswitch runs with administrator privileges, so any program that can change the files here could gain them too.\n\nWhat to do: run the rdswitch installer again and change the destination folder to\n{folder}\nThe installer fills in the previous location, so make sure to change it. After installing, delete rdswitch.exe and uninstall.exe from the previous location. Your servers and settings are kept.",
            "无法确认 rdswitch 的安装位置只有系统管理员能更改，因此没有启动。\n\n程序：{exe}\n有问题的位置：{path}\n原因：{reason}\n\nrdswitch 以管理员权限运行，其他程序如果能更改这里的文件，就能借此获得管理员权限。\n\n处理方法：重新运行 rdswitch 的安装程序，在选择文件夹时改为\n{folder}\n安装程序会先填入原来的位置，请记得更改。安装完成后，请删除原来位置的 rdswitch.exe 和 uninstall.exe。服务器列表和设置会保留。",
            "rdswitch のインストール先を変更できるのが管理者だけであることを確認できないため、起動しませんでした。\n\nプログラム：{exe}\n問題のある場所：{path}\n理由：{reason}\n\nrdswitch は管理者権限で実行されるため、ここにあるファイルを変更できるプログラムは管理者権限を取得できてしまいます。\n\n対処方法：rdswitch のインストーラーをもう一度実行し、インストール先フォルダーを次の場所に変更してください\n{folder}\nインストーラーには以前の場所が入力されているので、必ず変更してください。インストール後、以前の場所にある rdswitch.exe と uninstall.exe を削除してください。サーバーの一覧と設定は保持されます。",
        ],
    ),
    (
        "err.install_fix_location",
        [
            "無法確認 rdswitch 的安裝位置只有系統管理員能更改，因此沒有啟動。\n\n程式：{exe}\n有問題的位置：{path}\n原因：{reason}\n\nrdswitch 以系統管理員權限執行，其他程式若能更改這裡的檔案，就能藉此取得系統管理員權限。\n\n處理方式：rdswitch 已經安裝在建議的資料夾，不需要重新安裝或刪除檔案。請系統管理員依上述原因修正有問題的位置（例如移除其他帳號的修改權限），再啟動 rdswitch。",
            "rdswitch did not start because it could not confirm that only administrators can change the location it is installed in.\n\nProgram: {exe}\nUnsafe location: {path}\nReason: {reason}\n\nrdswitch runs with administrator privileges, so any program that can change the files here could gain them too.\n\nWhat to do: rdswitch is already installed in the recommended folder, so do not reinstall it or delete any files. Ask an administrator to correct the unsafe location according to the reason above (for example, by removing other accounts' permission to modify it), then start rdswitch again.",
            "无法确认 rdswitch 的安装位置只有系统管理员能更改，因此没有启动。\n\n程序：{exe}\n有问题的位置：{path}\n原因：{reason}\n\nrdswitch 以管理员权限运行，其他程序如果能更改这里的文件，就能借此获得管理员权限。\n\n处理方法：rdswitch 已经安装在建议的文件夹，不需要重新安装或删除文件。请系统管理员根据上述原因修正有问题的位置（例如移除其他账户的修改权限），再启动 rdswitch。",
            "rdswitch のインストール先を変更できるのが管理者だけであることを確認できないため、起動しませんでした。\n\nプログラム：{exe}\n問題のある場所：{path}\n理由：{reason}\n\nrdswitch は管理者権限で実行されるため、ここにあるファイルを変更できるプログラムは管理者権限を取得できてしまいます。\n\n対処方法：rdswitch はすでに推奨フォルダーにインストールされているため、再インストールもファイルの削除も不要です。上記の理由に従って問題のある場所を管理者が修正し（ほかのアカウントの変更権限を削除するなど）、rdswitch をもう一度起動してください。",
        ],
    ),
    (
        "err.install_linked",
        [
            "rdswitch 的安裝路徑經過連結，而無法確認只有系統管理員能更改這條路徑，因此沒有啟動。\n\n程式：{exe}\n有問題的位置：{path}\n原因：{reason}\n\n連結（例如把 Program Files 移到其他磁碟時留下的連結）若能由其他人更改，就可能被改指到別的地方。rdswitch 只接受通往本機磁碟、而且只有系統管理員能更改的連結。\n\n處理方式：重新執行 rdswitch 的安裝程式，在選擇資料夾時改成實際位置\n{folder}\n安裝程式會先帶出原本的位置，請記得更改。這兩個位置是同一個資料夾，安裝後請不要刪除裡面的檔案。伺服器清單與設定會保留。",
            "rdswitch did not start because its install path goes through a link, and it could not confirm that only administrators can change this path.\n\nProgram: {exe}\nUnsafe location: {path}\nReason: {reason}\n\nIf others can change a link (for example the one left behind when Program Files is moved to another drive), they could point it somewhere else. rdswitch only accepts links that lead to a local disk and that only administrators can change.\n\nWhat to do: run the rdswitch installer again and change the destination folder to the actual location\n{folder}\nThe installer fills in the previous location, so make sure to change it. Both locations are the same folder, so do not delete the files in it after installing. Your servers and settings are kept.",
            "rdswitch 的安装路径经过链接，而无法确认只有系统管理员能更改这条路径，因此没有启动。\n\n程序：{exe}\n有问题的位置：{path}\n原因：{reason}\n\n链接（例如把 Program Files 移到其他磁盘时留下的链接）如果能由其他人更改，就可能被改为指向别的地方。rdswitch 只接受通往本机磁盘、而且只有系统管理员能更改的链接。\n\n处理方法：重新运行 rdswitch 的安装程序，在选择文件夹时改为实际位置\n{folder}\n安装程序会先填入原来的位置，请记得更改。这两个位置是同一个文件夹，安装后请不要删除里面的文件。服务器列表和设置会保留。",
            "rdswitch のインストール先のパスがリンクを経由しており、このパスを変更できるのが管理者だけであることを確認できないため、起動しませんでした。\n\nプログラム：{exe}\n問題のある場所：{path}\n理由：{reason}\n\nリンク（Program Files を別のドライブに移動したときに残したリンクなど）をほかの人が変更できると、別の場所を指すように変えられるおそれがあります。rdswitch が受け付けるのは、ローカルディスクを指し、管理者だけが変更できるリンクのみです。\n\n対処方法：rdswitch のインストーラーをもう一度実行し、インストール先フォルダーを実際の場所に変更してください\n{folder}\nインストーラーには以前の場所が入力されているので、必ず変更してください。どちらの場所も同じフォルダーなので、インストール後に中のファイルを削除しないでください。サーバーの一覧と設定は保持されます。",
        ],
    ),
    (
        "err.install_in_use",
        [
            "rdswitch 的檔案正由其他程式使用，無法完成啟動前的安全檢查，因此沒有啟動。\n\n程式：{exe}\n使用中的檔案：{path}\n\n可能是防毒軟體或備份程式正在處理這個檔案。請稍候再啟動 rdswitch。如果一直發生，請關閉正在使用這個檔案的程式，或重新啟動電腦。",
            "rdswitch did not start because one of its files is in use by another program, so the safety check before starting could not be completed.\n\nProgram: {exe}\nFile in use: {path}\n\nAntivirus or backup software may be working on this file. Wait a moment and start rdswitch again. If this keeps happening, close the program that is using the file, or restart the computer.",
            "rdswitch 的文件正被其他程序使用，无法完成启动前的安全检查，因此没有启动。\n\n程序：{exe}\n使用中的文件：{path}\n\n可能是杀毒软件或备份程序正在处理这个文件。请稍候再启动 rdswitch。如果一直发生，请关闭正在使用这个文件的程序，或重新启动电脑。",
            "rdswitch のファイルが別のプログラムで使用されており、起動前の安全確認を完了できないため、起動しませんでした。\n\nプログラム：{exe}\n使用中のファイル：{path}\n\nウイルス対策ソフトやバックアップソフトがこのファイルを処理している可能性があります。しばらくしてから rdswitch をもう一度起動してください。繰り返し発生する場合は、このファイルを使用しているプログラムを終了するか、コンピューターを再起動してください。",
        ],
    ),
    (
        "err.install_download",
        [
            "安裝程式的下載網址（按 Ctrl+C 可複製這則訊息）：\n{url}",
            "Download the installer here (press Ctrl+C to copy this message):\n{url}",
            "安装程序的下载网址（按 Ctrl+C 可复制这条消息）：\n{url}",
            "インストーラーのダウンロード先（Ctrl+C でこのメッセージをコピーできます）：\n{url}",
        ],
    ),
    (
        "err.webview2_missing",
        [
            "這台電腦沒有安裝供所有使用者使用的 Microsoft Edge WebView2，因此 rdswitch 沒有啟動。\n\nrdswitch 以系統管理員權限執行，並使用 WebView2 顯示畫面。只安裝給個別使用者的 WebView2 可以由其他程式更改，其他程式能藉此取得系統管理員權限，所以不能使用。\n\n處理方式：下載微軟的 WebView2 安裝程式，在檔案上按右鍵並選擇「以系統管理員身分執行」，完成後再啟動 rdswitch。直接開啟安裝程式可能只會安裝給目前的使用者。\n\n下載網址（按 Ctrl+C 可複製這則訊息）：\n{url}",
            "rdswitch did not start because Microsoft Edge WebView2 is not installed for all users on this computer.\n\nrdswitch runs with administrator privileges and uses WebView2 to show its window. A WebView2 installed for a single user can be changed by other programs, which could gain administrator privileges that way, so it cannot be used.\n\nWhat to do: download Microsoft's WebView2 installer, right-click the file and choose “Run as administrator”, then start rdswitch again. Opening the installer directly may install it for the current user only.\n\nDownload it here (press Ctrl+C to copy this message):\n{url}",
            "这台电脑没有安装供所有用户使用的 Microsoft Edge WebView2，因此 rdswitch 没有启动。\n\nrdswitch 以管理员权限运行，并使用 WebView2 显示界面。只安装给单个用户的 WebView2 可以被其他程序更改，其他程序能借此获得管理员权限，所以不能使用。\n\n处理方法：下载微软的 WebView2 安装程序，右键点击文件并选择“以管理员身份运行”，完成后再启动 rdswitch。直接打开安装程序可能只会安装给当前用户。\n\n下载网址（按 Ctrl+C 可复制这条消息）：\n{url}",
            "すべてのユーザー向けの Microsoft Edge WebView2 がこのコンピューターにインストールされていないため、rdswitch は起動しませんでした。\n\nrdswitch は管理者権限で実行され、画面の表示に WebView2 を使用します。特定のユーザーだけにインストールされた WebView2 はほかのプログラムが変更でき、管理者権限を取得されるおそれがあるため、使用できません。\n\n対処方法：Microsoft の WebView2 インストーラーをダウンロードし、ファイルを右クリックして「管理者として実行」を選択してください。完了後、rdswitch をもう一度起動してください。インストーラーをそのまま開くと、現在のユーザーだけにインストールされることがあります。\n\nダウンロード先（Ctrl+C でこのメッセージをコピーできます）：\n{url}",
        ],
    ),
    (
        "err.webview2_outdated",
        [
            "這台電腦的 Microsoft Edge WebView2 版本太舊或無法辨識，因此 rdswitch 沒有啟動。\n\n目前使用的位置：{path}\n需要的版本：{min} 或更新\n\nrdswitch 以系統管理員權限執行。較舊的 WebView2 會採用其他程式可以更改的設定，其他程式能藉此取得系統管理員權限。\n\n處理方式：WebView2 平常會自動更新。如果沒有更新，請下載微軟的 WebView2 安裝程式，在檔案上按右鍵並選擇「以系統管理員身分執行」，完成後再啟動 rdswitch。更新由公司或學校管理的電腦，請聯絡系統管理員。\n\n下載網址（按 Ctrl+C 可複製這則訊息）：\n{url}",
            "rdswitch did not start because the version of Microsoft Edge WebView2 on this computer is too old or cannot be recognized.\n\nLocation in use: {path}\nRequired version: {min} or later\n\nrdswitch runs with administrator privileges. Older versions of WebView2 accept settings that other programs can change, and those programs could gain administrator privileges that way.\n\nWhat to do: WebView2 normally updates itself. If it has not, download Microsoft's WebView2 installer, right-click the file and choose “Run as administrator”, then start rdswitch again. If your company or school manages updates on this computer, contact your administrator.\n\nDownload it here (press Ctrl+C to copy this message):\n{url}",
            "这台电脑的 Microsoft Edge WebView2 版本太旧或无法识别，因此 rdswitch 没有启动。\n\n当前使用的位置：{path}\n需要的版本：{min} 或更新\n\nrdswitch 以管理员权限运行。较旧的 WebView2 会采用其他程序可以更改的设置，其他程序能借此获得管理员权限。\n\n处理方法：WebView2 平时会自动更新。如果没有更新，请下载微软的 WebView2 安装程序，右键点击文件并选择“以管理员身份运行”，完成后再启动 rdswitch。更新由公司或学校管理的电脑，请联系系统管理员。\n\n下载网址（按 Ctrl+C 可复制这条消息）：\n{url}",
            "このコンピューターの Microsoft Edge WebView2 のバージョンが古すぎるか認識できないため、rdswitch は起動しませんでした。\n\n使用中の場所：{path}\n必要なバージョン：{min} 以降\n\nrdswitch は管理者権限で実行されます。古い WebView2 はほかのプログラムが変更できる設定を受け入れるため、管理者権限を取得されるおそれがあります。\n\n対処方法：WebView2 は通常、自動的に更新されます。更新されていない場合は、Microsoft の WebView2 インストーラーをダウンロードし、ファイルを右クリックして「管理者として実行」を選択してください。完了後、rdswitch をもう一度起動してください。会社や学校が更新を管理しているコンピューターでは、管理者に連絡してください。\n\nダウンロード先（Ctrl+C でこのメッセージをコピーできます）：\n{url}",
        ],
    ),
    (
        "err.webview2_unsafe",
        [
            "無法確認 Microsoft Edge WebView2 只有系統管理員能更改，因此 rdswitch 沒有啟動。\n\n有問題的位置：{path}\n原因：{reason}\n\nrdswitch 以系統管理員權限執行，並使用 WebView2 顯示畫面，其他程式若能更改這裡的檔案，就能藉此取得系統管理員權限。\n\n處理方式：請系統管理員依上述原因修正有問題的位置（例如移除其他帳號的修改權限），再啟動 rdswitch。",
            "rdswitch did not start because it could not confirm that only administrators can change Microsoft Edge WebView2.\n\nUnsafe location: {path}\nReason: {reason}\n\nrdswitch runs with administrator privileges and uses WebView2 to show its window, so any program that can change the files here could gain them too.\n\nWhat to do: ask an administrator to correct the unsafe location according to the reason above (for example, by removing other accounts' permission to modify it), then start rdswitch again.",
            "无法确认 Microsoft Edge WebView2 只有系统管理员能更改，因此 rdswitch 没有启动。\n\n有问题的位置：{path}\n原因：{reason}\n\nrdswitch 以管理员权限运行，并使用 WebView2 显示界面，其他程序如果能更改这里的文件，就能借此获得管理员权限。\n\n处理方法：请系统管理员根据上述原因修正有问题的位置（例如移除其他账户的修改权限），再启动 rdswitch。",
            "Microsoft Edge WebView2 を変更できるのが管理者だけであることを確認できないため、rdswitch は起動しませんでした。\n\n問題のある場所：{path}\n理由：{reason}\n\nrdswitch は管理者権限で実行され、画面の表示に WebView2 を使用するため、ここにあるファイルを変更できるプログラムは管理者権限を取得できてしまいます。\n\n対処方法：上記の理由に従って問題のある場所を管理者が修正し（ほかのアカウントの変更権限を削除するなど）、rdswitch をもう一度起動してください。",
        ],
    ),
    (
        "err.webview2_data",
        [
            "無法準備只有系統管理員能存取的 Microsoft Edge WebView2 資料夾，因此 rdswitch 沒有啟動。\n\n有問題的位置：{path}\n原因：{reason}\n\nrdswitch 以系統管理員權限執行，並使用 WebView2 顯示畫面，其他程式若能更改這裡的檔案，就能藉此取得系統管理員權限。\n\n處理方式：請系統管理員依上述原因修正有問題的位置，再啟動 rdswitch。如果有問題的位置在 {folder} 資料夾，也可以刪除整個 {folder} 資料夾，rdswitch 會重新建立。profile 與設定不在裡面，不會遺失。",
            "rdswitch did not start because it could not prepare a Microsoft Edge WebView2 folder that only administrators can access.\n\nProblem location: {path}\nReason: {reason}\n\nrdswitch runs with administrator privileges and uses WebView2 to show its window, so any program that can change the files here could gain them too.\n\nWhat to do: ask an administrator to correct the location according to the reason above, then start rdswitch again. If the location is the {folder} folder or inside it, you can also delete the whole {folder} folder and rdswitch will create it again. Your profiles and settings are not stored there and will not be lost.",
            "无法准备只有系统管理员能访问的 Microsoft Edge WebView2 文件夹，因此 rdswitch 没有启动。\n\n有问题的位置：{path}\n原因：{reason}\n\nrdswitch 以管理员权限运行，并使用 WebView2 显示界面，其他程序如果能更改这里的文件，就能借此获得管理员权限。\n\n处理方法：请系统管理员根据上述原因修正有问题的位置，再启动 rdswitch。如果有问题的位置在 {folder} 文件夹，也可以删除整个 {folder} 文件夹，rdswitch 会重新创建。配置与设置不在里面，不会丢失。",
            "管理者だけがアクセスできる Microsoft Edge WebView2 のフォルダーを準備できないため、rdswitch は起動しませんでした。\n\n問題のある場所：{path}\n理由：{reason}\n\nrdswitch は管理者権限で実行され、画面の表示に WebView2 を使用するため、ここにあるファイルを変更できるプログラムは管理者権限を取得できてしまいます。\n\n対処方法：上記の理由に従って問題のある場所を管理者が修正し、rdswitch をもう一度起動してください。問題のある場所が {folder} フォルダーまたはその中にある場合は、{folder} フォルダーごと削除してもかまいません。rdswitch が作り直します。プロファイルと設定はここには保存されていないため、失われません。",
        ],
    ),
    (
        "err.webview2_in_use",
        [
            "Microsoft Edge WebView2 的檔案正由其他程式使用，無法完成啟動前的安全檢查，因此 rdswitch 沒有啟動。\n\n使用中的檔案：{path}\n\n可能是 WebView2 正在更新，或防毒軟體正在處理這個檔案。請稍候再啟動 rdswitch。如果一直發生，請重新啟動電腦。",
            "rdswitch did not start because a Microsoft Edge WebView2 file is in use by another program, so the safety check before starting could not be completed.\n\nFile in use: {path}\n\nWebView2 may be updating, or antivirus software may be working on this file. Wait a moment and start rdswitch again. If this keeps happening, restart the computer.",
            "Microsoft Edge WebView2 的文件正被其他程序使用，无法完成启动前的安全检查，因此 rdswitch 没有启动。\n\n使用中的文件：{path}\n\n可能是 WebView2 正在更新，或杀毒软件正在处理这个文件。请稍候再启动 rdswitch。如果一直发生，请重新启动电脑。",
            "Microsoft Edge WebView2 のファイルが別のプログラムで使用されており、起動前の安全確認を完了できないため、rdswitch は起動しませんでした。\n\n使用中のファイル：{path}\n\nWebView2 が更新中か、ウイルス対策ソフトがこのファイルを処理している可能性があります。しばらくしてから rdswitch をもう一度起動してください。繰り返し発生する場合は、コンピューターを再起動してください。",
        ],
    ),
    (
        "err.mismatch",
        [
            "切換後讀回的 {field} 為「{now}」，與預期「{expected}」不符",
            "After switching, {field} reads back as “{now}”, which does not match the expected “{expected}”",
            "切换后读回的 {field} 为“{now}”，与预期“{expected}”不符",
            "切り替え後に読み戻した {field} は「{now}」で、期待値「{expected}」と一致しません",
        ],
    ),
    (
        "err.option_unreadable",
        [
            "切換後無法讀回 {key}，不能確認設定是否生效",
            "Could not read back {key} after switching, so the change cannot be confirmed",
            "切换后无法读回 {key}，不能确认设置是否生效",
            "切り替え後に {key} を読み戻せず、設定が反映されたか確認できません",
        ],
    ),
    (
        "err.settings_disabled",
        [
            "RustDesk 的設定已被停用，無法讀取或變更伺服器設定。這通常是客製版 RustDesk 或管理者的限制，請洽提供或管理這套 RustDesk 的人員",
            "RustDesk's settings are disabled, so the server settings cannot be read or changed. This is usually a restriction set by a customized RustDesk build or an administrator; please contact whoever provides or manages this RustDesk",
            "RustDesk 的设置已被停用，无法读取或更改服务器设置。这通常是定制版 RustDesk 或管理员的限制，请联系提供或管理这套 RustDesk 的人员",
            "RustDesk の設定が無効化されているため、サーバー設定の読み取りや変更ができません。通常はカスタム版 RustDesk または管理者による制限です。この RustDesk の提供元または管理者にお問い合わせください",
        ],
    ),
    (
        "err.snapshot_failed",
        [
            "無法讀取 RustDesk 目前的 {key}，已取消切換（未做任何變更）",
            "Could not read the current {key} from RustDesk; switch cancelled (nothing was changed)",
            "无法读取 RustDesk 当前的 {key}，已取消切换（未做任何更改）",
            "RustDesk の現在の {key} を読み取れなかったため、切り替えを中止しました（変更は行われていません）",
        ],
    ),
    (
        "err.rolled_back",
        [
            "切換失敗，已還原成切換前的設定：{err}",
            "Switching failed and the previous settings were restored: {err}",
            "切换失败，已还原为切换前的设置：{err}",
            "切り替えに失敗したため、以前の設定に戻しました：{err}",
        ],
    ),
    (
        "err.rollback_failed",
        [
            "切換失敗，而且無法完全還原，目前可能是新舊混合的設定，請再切換一次：{err}（還原失敗：{detail}）",
            "Switching failed and the previous settings could not be fully restored; the current settings may be a mix of old and new, so please switch again: {err} (restore failed: {detail})",
            "切换失败，而且无法完全还原，当前可能是新旧混合的设置，请再切换一次：{err}（还原失败：{detail}）",
            "切り替えに失敗し、以前の設定に完全には戻せませんでした。新旧の設定が混在している可能性があるため、もう一度切り替えてください：{err}（復元の失敗：{detail}）",
        ],
    ),
    ("err.command_timeout", ["沒有在時限內完成", "it did not finish in time", "未在限定时间内完成", "時間内に完了しませんでした"]),
    ("err.command_output_held", ["已執行完畢，但無法取得完整的輸出", "it finished, but its complete output could not be read", "已执行完毕，但无法获取完整的输出", "実行は終了しましたが、出力をすべて取得できませんでした"]),
    ("err.run_rustdesk", ["無法執行 RustDesk：{err}", "Cannot run RustDesk: {err}", "无法运行 RustDesk：{err}", "RustDesk を実行できません：{err}"]),
    (
        "err.rustdesk_needs_admin",
        [
            "RustDesk 要求系統管理員權限，請以提升權限重新啟動本程式",
            "RustDesk requires administrator privileges; please restart this app elevated",
            "RustDesk 要求管理员权限，请以提升权限重新启动本程序",
            "RustDesk は管理者権限を要求しています。権限を昇格してこのアプリを再起動してください",
        ],
    ),
    (
        "err.option_failed",
        ["rustdesk --option {key} 失敗（{status}）", "rustdesk --option {key} failed ({status})", "rustdesk --option {key} 失败（{status}）", "rustdesk --option {key} が失敗しました（{status}）"],
    ),
    // 以下兩個是 {reason} 的內容，接在後面四個訊息的開頭，因此結尾不加標點
    (
        "account.other",
        [
            "登入 Windows 的帳號與執行 rdswitch 的系統管理員帳號不同",
            "The account signed in to Windows is not the administrator account running rdswitch",
            "登录 Windows 的账户与运行 rdswitch 的管理员账户不同",
            "Windows にサインインしているアカウントと、rdswitch を実行している管理者アカウントが異なります",
        ],
    ),
    (
        "account.unknown",
        [
            "無法確認登入 Windows 的帳號與執行 rdswitch 的帳號是否相同",
            "It could not be confirmed that rdswitch is running under the account signed in to Windows",
            "无法确认登录 Windows 的账户与运行 rdswitch 的账户是否相同",
            "Windows にサインインしているアカウントと、rdswitch を実行しているアカウントが同じかどうかを確認できません",
        ],
    ),
    (
        "warn.account_switch",
        [
            "{reason}。為避免改到另一個帳號的設定，已停用切換伺服器與「開機自動啟動」。請直接在 RustDesk 的設定中修改伺服器，或將 RustDesk 安裝為系統服務後再用本程式切換。",
            "{reason}. To avoid changing another account's settings, switching servers and “Start at login” are turned off. Change the server in RustDesk's own settings, or install RustDesk as a system service and then switch with this app.",
            "{reason}。为避免改到另一个账户的设置，已停用切换服务器与“开机自动启动”。请直接在 RustDesk 的设置中修改服务器，或将 RustDesk 安装为系统服务后再用本程序切换。",
            "{reason}。別のアカウントの設定を変更しないように、サーバーの切り替えと「ログイン時に起動」を無効にしました。RustDesk の設定でサーバーを直接変更するか、RustDesk をシステムサービスとしてインストールしてから、このアプリで切り替えてください。",
        ],
    ),
    (
        "warn.account_autostart",
        [
            "{reason}。已停用「開機自動啟動」，以免排程綁定到另一個帳號。切換伺服器不受影響。",
            "{reason}. “Start at login” is turned off so that the startup task is not tied to another account. Switching servers is not affected.",
            "{reason}。已停用“开机自动启动”，以免计划任务绑定到另一个账户。切换服务器不受影响。",
            "{reason}。スタートアップタスクが別のアカウントに関連付けられないように、「ログイン時に起動」を無効にしました。サーバーの切り替えには影響しません。",
        ],
    ),
    (
        "err.account_switch",
        [
            "{reason}，已取消切換，沒有變更任何設定。請直接在 RustDesk 的設定中修改伺服器，或將 RustDesk 安裝為系統服務後再切換",
            "{reason}, so the switch was cancelled and nothing was changed. Change the server in RustDesk's own settings, or install RustDesk as a system service and try again.",
            "{reason}，已取消切换，没有更改任何设置。请直接在 RustDesk 的设置中修改服务器，或将 RustDesk 安装为系统服务后再切换",
            "{reason}。切り替えを中止し、設定は変更していません。RustDesk の設定でサーバーを直接変更するか、RustDesk をシステムサービスとしてインストールしてから再度お試しください",
        ],
    ),
    (
        "err.account_autostart",
        [
            "{reason}，沒有建立開機排程，以免它綁定到另一個帳號",
            "{reason}, so the startup task was not created; it could be tied to another account.",
            "{reason}，没有创建开机计划任务，以免它绑定到另一个账户",
            "{reason}。別のアカウントに関連付けられないように、スタートアップタスクは作成しませんでした",
        ],
    ),
    (
        "err.autostart_no_user",
        [
            "無法取得目前的 Windows 帳號，已取消建立開機排程：{err}",
            "Could not determine the current Windows account; the startup task was not created: {err}",
            "无法获取当前的 Windows 账户，已取消创建开机计划任务：{err}",
            "現在の Windows アカウントを取得できなかったため、スタートアップタスクを作成しませんでした：{err}",
        ],
    ),
    (
        "err.autostart_unsafe_location",
        [
            "本程式位於一般使用者可寫入（或無法確認安全）的位置：{path}（{err}）。以最高權限在開機時執行它，會讓其他程式能藉由替換檔案取得管理員權限，因此拒絕建立開機排程。請將本程式安裝到 Program Files 後再開啟此功能",
            "This app is in a location that regular users can write to (or whose safety cannot be confirmed): {path} ({err}). Running it at login with the highest privileges would let other programs gain administrator rights by replacing the file, so the startup task was not created. Install the app under Program Files and try again.",
            "本程序位于普通用户可写入（或无法确认安全）的位置：{path}（{err}）。以最高权限在开机时运行它，会让其他程序能通过替换文件获得管理员权限，因此拒绝创建开机计划任务。请将本程序安装到 Program Files 后再开启此功能",
            "このアプリは一般ユーザーが書き込める（または安全性を確認できない）場所にあります：{path}（{err}）。ログイン時に最高権限で実行すると、ファイルを置き換えることで他のプログラムが管理者権限を得られるため、スタートアップタスクを作成しませんでした。Program Files にインストールしてから再度お試しください",
        ],
    ),
    (
        "err.autostart_query",
        ["無法確認目前是否已開機自動啟動，沒有變更：{err}", "Could not determine whether “Start at login” is on, so nothing was changed: {err}", "无法确认当前是否已开机自动启动，未做更改：{err}", "ログイン時の自動起動が有効かどうかを確認できなかったため、変更していません：{err}"],
    ),
    ("err.task_failed", ["排程工作操作失敗：{err}", "Scheduled task operation failed: {err}", "计划任务操作失败：{err}", "タスクスケジューラの操作に失敗しました：{err}"]),
    ("err.update_check", ["無法檢查更新：{err}", "Cannot check for updates: {err}", "无法检查更新：{err}", "更新を確認できません：{err}"]),
    ("err.update_install", ["更新失敗：{err}", "Update failed: {err}", "更新失败：{err}", "更新に失敗しました：{err}"]),
    (
        "err.update_missing",
        ["沒有可安裝的更新，請先檢查更新", "There is no update to install. Check for updates first.", "没有可安装的更新，请先检查更新", "インストールできる更新がありません。先に更新を確認してください"],
    ),
    (
        "err.update_unsafe_staging",
        [
            "無法把安裝檔放到只有系統管理員可寫入的位置（{path}）：{err}。為避免安裝檔被其他程式替換，已中止更新",
            "The installer could not be placed in a location that only administrators can write to ({path}): {err}. The update was stopped so that other programs cannot replace the installer.",
            "无法把安装文件放到只有系统管理员可写入的位置（{path}）：{err}。为避免安装文件被其他程序替换，已中止更新",
            "管理者だけが書き込める場所（{path}）にインストーラーを配置できませんでした：{err}。他のプログラムに置き換えられるのを防ぐため、更新を中止しました",
        ],
    ),
    (
        "err.update_invalid_temp",
        [
            "環境變數 {name} 的值不是有效的資料夾路徑，已中止更新。請修正後重新啟動本程式再試",
            "The environment variable {name} is not a valid folder path, so the update was stopped. Correct it, restart this app and try again.",
            "环境变量 {name} 的值不是有效的文件夹路径，已中止更新。请修正后重新启动本程序再试",
            "環境変数 {name} の値が有効なフォルダーのパスではないため、更新を中止しました。修正してからこのアプリを再起動し、もう一度お試しください",
        ],
    ),
    (
        "err.update_launch",
        ["無法啟動安裝程式：{err}", "Could not start the installer: {err}", "无法启动安装程序：{err}", "インストーラーを起動できませんでした：{err}"],
    ),
    (
        "err.update_tampered",
        [
            "安裝前發現更新檔與通過簽章驗證的內容不同，已中止更新，未做任何變更",
            "The update file no longer matched the content whose signature was verified. The update was stopped; nothing was changed.",
            "安装前发现更新文件与通过签名验证的内容不同，已中止更新，未做任何更改",
            "インストール前に、更新ファイルが署名を検証した内容と異なることを検出しました。更新を中止し、変更は行っていません",
        ],
    ),
    (
        "err.update_not_newer",
        [
            "電腦上已安裝相同或較新的版本，已中止更新，未做任何變更。請結束並重新開啟本程式",
            "The same or a newer version is already installed. The update was stopped; nothing was changed. Quit this app and open it again.",
            "电脑上已安装相同或较新的版本，已中止更新，未做任何更改。请退出并重新打开本程序",
            "同じかより新しいバージョンがすでにインストールされています。更新を中止し、変更は行っていません。このアプリを終了して、もう一度開いてください",
        ],
    ),
    (
        "err.update_no_pkexec",
        [
            "這個版本由系統套件（deb／rpm）安裝，更新需要系統管理員授權，但找不到 pkexec，無法自動安裝。請到 {url} 下載新版套件後自行安裝",
            "This copy was installed from a system package (deb/rpm), so updating needs administrator authorization, but pkexec was not found. Download the new package from {url} and install it yourself.",
            "这个版本由系统软件包（deb／rpm）安装，更新需要系统管理员授权，但找不到 pkexec，无法自动安装。请到 {url} 下载新版软件包后自行安装",
            "このアプリはシステムパッケージ（deb／rpm）でインストールされており、更新には管理者の認証が必要ですが、pkexec が見つかりません。{url} から新しいパッケージをダウンロードしてインストールしてください",
        ],
    ),
    (
        "err.update_location",
        [
            "App 所在的位置無法安全地自動更新（{path}：{err}）。請到 {url} 下載新版後自行安裝",
            "The app cannot be updated safely where it is ({path}: {err}). Download the new version from {url} and install it yourself.",
            "App 所在的位置无法安全地自动更新（{path}：{err}）。请到 {url} 下载新版后自行安装",
            "アプリの場所では安全に自動更新できません（{path}：{err}）。{url} から新しいバージョンをダウンロードしてインストールしてください",
        ],
    ),
    (
        "err.update_not_restored",
        [
            "無法放入新版，舊版也沒能放回原位。舊版保留在 {path}，請儘快移回",
            "The new version could not be put in place and the previous one could not be put back. The previous version is kept at {path}; move it back soon.",
            "无法放入新版，旧版也没能放回原位。旧版保留在 {path}，请尽快移回",
            "新しいバージョンを配置できず、以前のバージョンも元に戻せませんでした。以前のバージョンは {path} にあります。早めに元の場所へ戻してください",
        ],
    ),
    (
        "update.auth_prompt",
        ["rdswitch 要安裝更新。", "rdswitch wants to install an update.", "rdswitch 要安装更新。", "rdswitch が更新をインストールしようとしています。"],
    ),
    ("err.empty_input", ["內容是空的", "The input is empty", "内容为空", "入力が空です"]),
    (
        "err.unrecognized",
        [
            "無法辨識格式；支援 RustDesk 設定字串、JSON、或「標籤: 值」文字",
            "Unrecognized format. Supported: RustDesk config string, JSON, or “label: value” text.",
            "无法识别格式；支持 RustDesk 配置字符串、JSON，或“标签: 值”文本",
            "形式を認識できません。RustDesk の設定文字列、JSON、または「ラベル: 値」のテキストに対応しています",
        ],
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn placeholders(s: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut rest = s;
        while let Some(a) = rest.find('{') {
            let Some(b) = rest[a..].find('}') else { break };
            out.insert(rest[a + 1..a + b].to_string());
            rest = &rest[a + b + 1..];
        }
        out
    }

    #[test]
    fn every_key_is_translated_in_every_language_with_the_same_placeholders() {
        let mut seen = BTreeSet::new();
        for (key, vals) in TABLE {
            assert!(seen.insert(*key), "重複的鍵：{key}");
            let base = placeholders(vals[0]);
            for (lang, v) in ALL.iter().zip(vals.iter()) {
                assert!(!v.trim().is_empty(), "{key} 缺少 {} 翻譯", lang.code());
                assert_eq!(
                    placeholders(v),
                    base,
                    "{key} 的 {} 變數與繁中不一致：{v}",
                    lang.code()
                );
            }
        }
    }

    /// 只在特定平台用到的鍵（其他平台上的測試不會走到），確認確實存在於字典中。
    #[test]
    fn platform_specific_keys_exist() {
        for key in [
            "err.service_unsupported_macos",
            "err.unelevated_no_desktop",
            "err.unelevated_desktop_is_admin",
            "err.unelevated_failed",
            "err.untrusted_exe",
            "err.unprotected_exe",
            "account.other",
            "account.unknown",
            "warn.account_switch",
            "warn.account_autostart",
            "err.account_switch",
            "err.account_autostart",
            "tray.switch_blocked",
            "tray.unknown",
            "err.elevate_timeout",
            "err.elevate_unknown",
            "err.update_auth_timeout",
            "err.update_not_newer",
            "trust.not_local",
            "trust.redirected",
            "trust.wrong_type",
            "trust.too_many",
            "trust.owner",
            "trust.writable",
            "trust.no_acl",
            "trust.unknown_entry",
            "trust.unreadable",
            "err.unsafe_install",
            "err.install_fix_location",
            "err.install_linked",
            "err.install_in_use",
            "err.install_download",
            "err.webview2_missing",
            "err.webview2_outdated",
            "err.webview2_unsafe",
            "err.webview2_in_use",
            "err.webview2_data",
        ] {
            assert!(TABLE.iter().any(|(k, _)| *k == key), "缺少鍵：{key}");
        }
    }

    #[test]
    fn locale_mapping() {
        for (loc, want) in [
            ("zh-TW", Lang::ZhTw),
            ("zh_TW.UTF-8", Lang::ZhTw),
            ("zh-Hant-TW", Lang::ZhTw),
            ("zh-HK", Lang::ZhTw),
            ("zh-Hant", Lang::ZhTw),
            ("zh-CN", Lang::ZhCn),
            ("zh_CN.UTF-8", Lang::ZhCn),
            ("zh-Hans-CN", Lang::ZhCn),
            ("zh-SG", Lang::ZhCn),
            ("zh", Lang::ZhCn),
            ("ja-JP", Lang::Ja),
            ("ja_JP.UTF-8", Lang::Ja),
            ("en-US", Lang::En),
            ("en_GB", Lang::En),
            ("de-DE", Lang::En),
            ("", Lang::En),
            ("C", Lang::En),
        ] {
            assert_eq!(Lang::from_locale(loc), want, "{loc}");
        }
    }

    #[test]
    fn codes_roundtrip() {
        for l in ALL {
            assert_eq!(Lang::from_code(l.code()), Some(l));
        }
        assert_eq!(Lang::from_code("ZH-tw"), Some(Lang::ZhTw)); // 不分大小寫
        assert_eq!(Lang::from_code("auto"), None);
        assert_eq!(Lang::from_code("fr"), None);
    }

    #[test]
    fn missing_key_is_visible_and_vars_are_substituted() {
        assert_eq!(tr("no.such.key"), "no.such.key");
        // 不切換全域語言：測試平行執行，會影響其他比對訊息的測試
        let switched = |lang| fill(tr_in(lang, "toast.switched"), &[("name", "Lab")]);
        assert_eq!(switched(Lang::En), "Switched to “Lab”");
        assert_eq!(switched(Lang::Ja), "「Lab」に切り替えました");
    }
}
