// 伺服器切換服務（macOS）的 ViewModel：狀態、衍生資料與動作。
// 不碰 DOM，也沒有顯示文字；畫面（passwordless.js）依這裡的代號查翻譯。
//
//   api：後端命令 { view, install, uninstall, change, enable, offer }，都回傳 Promise
//   onChange：狀態改變時呼叫，讓畫面重畫
function createPasswordlessVm(api, onChange) {
  let view = null; // 後端回報的狀態；第一次讀取完成前是 null
  let busy = null; // 進行中的動作
  let error = ""; // 後端的錯誤訊息（已翻譯）
  let done = null; // 剛完成的動作
  let asked = null; // 使用者想切換、但還沒有核准的伺服器名稱
  let offered = false; // 這次是程式主動顯示的，不是使用者自己開啟
  const choice = new Map(); // 伺服器 ID -> 使用者改過、還沒套用的勾選

  const ready = () => view.status === "ready";

  // 核准的是四個欄位的全部內容，所以一定要全部交給畫面，不可只挑一個
  const FIELDS = ["server", "relay", "api", "key"];
  /** 欄位的內容；`was` 是最相近的已核准設定中不同的值，相同或沒有可比較的時是 null。 */
  const fieldsOf = (s) =>
    FIELDS.map((key) => {
      const differs = !!s.similar && s.similar[key] !== s.fields[key];
      return { key, value: s.fields[key], was: differs ? s.similar[key] : null };
    });

  function rows() {
    return view.servers.map((s) => {
      // 安裝時一定會核准（官方預設）或沿用的項目不可取消，畫面才會與安裝後的結果一致
      const locked = !ready() && (view.keeps_list ? s.approved : s.official);
      return {
        ...s,
        fields: fieldsOf(s),
        changed: !!s.similar,
        asked: asked !== null && s.names.includes(asked),
        locked,
        checked: locked || (choice.get(s.id) ?? s.approved),
      };
    });
  }

  const idsOf = (list) => list.map((r) => r.id);
  const toApprove = () => idsOf(rows().filter((r) => !r.locked && r.checked && !r.approved));
  const toRevoke = () => idsOf(rows().filter((r) => ready() && !r.checked && r.approved));

  /** 畫面需要的全部資料。 */
  function snapshot() {
    if (!view) return { loaded: false, busy, error, done, asked, offering: offered };
    const canInstall = view.service && view.packaged;
    let install = null;
    if (canInstall && view.status === "absent") install = "install";
    else if (canInstall && !ready()) install = "reinstall";
    else if (canInstall && view.outdated) install = "update";
    return {
      loaded: true,
      busy,
      error,
      done,
      asked,
      status: view.status,
      enabled: view.enabled,
      canToggle: !busy && (view.enabled || ready()), // 不能使用時仍可關閉
      noService: !view.service,
      noPackage: !view.packaged,
      install,
      installed: view.status !== "absent",
      offering: offered && view.status === "absent", // 安裝之後就不再是「要不要安裝」
      canUninstall: view.status !== "absent" && view.packaged,
      rows: ready() || canInstall ? rows() : [],
      canApply: ready(),
      changed: toApprove().length + toRevoke().length > 0,
    };
  }

  async function read() {
    view = await api.view();
    for (const [id, checked] of choice) {
      const s = view.servers.find((x) => x.id === id);
      if (!s || s.approved === checked) choice.delete(id);
    }
  }

  async function refresh() {
    try {
      await read();
    } catch (e) {
      error = error || String(e);
    }
    onChange();
  }

  // 失敗時也可能已經改變一部分，所以不論成敗都重新讀取
  async function run(action, work) {
    if (busy) return;
    busy = action;
    error = "";
    done = null;
    onChange();
    try {
      done = (await work()) || action;
      asked = null;
    } catch (e) {
      error = String(e);
    }
    busy = null;
    await refresh();
  }

  return {
    snapshot,
    refresh,
    toggle(id, checked) {
      choice.set(id, checked);
      onChange();
    },
    /** 關閉對話框：放棄還沒套用的勾選與上一次的結果。 */
    reset() {
      choice.clear();
      error = "";
      done = null;
      asked = null;
      offered = false;
    },
    /**
     * 第一次開啟程式時，要不要主動顯示安裝畫面。條件與「只有一次」都由後端決定並記住。
     * 失敗時不顯示：後端已經記錄原因，主畫面也一直有安裝的入口。
     */
    async offer() {
      try {
        offered = await api.offer();
      } catch {
        offered = false;
      }
      return offered;
    },
    /**
     * 切換之前確認。伺服器還沒有核准時標示它並回傳 true；其他問題由後端說明。
     * 不預先勾選：profiles.json 可能被別的程式改過，要由使用者核對內容後自己勾選。
     */
    async needsApproval(name) {
      try {
        await read();
      } catch {
        return false;
      }
      const s = view.servers.find((x) => x.names.includes(name));
      if (!s || s.approved || !view.service || !view.enabled || !ready()) return false;
      asked = name;
      return true;
    },
    install: () =>
      run("install", async () => {
        // 更新時清單維持原狀；還沒套用的勾選留著，由使用者另外套用
        const update = ready();
        const reset = await api.install(update ? [] : toApprove());
        if (reset) return "reset";
        return update ? "update" : "install";
      }),
    uninstall: () => run("uninstall", () => api.uninstall()),
    apply: () => run("apply", () => api.change(toApprove(), toRevoke())),
    enable: (on) => run("enable", () => api.enable(on).then(() => (on ? "on" : "off"))),
  };
}
