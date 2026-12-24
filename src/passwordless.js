// 伺服器切換服務（macOS）的對話框：只負責渲染與綁定事件，狀態與動作在 passwordless-vm.js。
// 由 app.js 建立，並沿用它的 DOM 小工具（$、esc、setHtml、setText、restoreFocus）。
//
//   api：交給 ViewModel 的後端命令
//   notify(text, isError)：對話框關閉時，用來顯示結果
function createPasswordlessView(api, notify) {
  const dialog = $("pwl");
  const vm = createPasswordlessVm(api, render);
  let active = null; // 送出動作的按鈕；停用後焦點會跑掉，完成時接回來

  function statusText(s) {
    if (!s.loaded) return s.error ? "" : t("pwl.loading");
    if (s.status === "ready") return s.enabled ? t("pwl.status_on") : t("pwl.status_off");
    if (s.status === "other_user") return t("pwl.status_other_user");
    if (s.status === "damaged") return t("pwl.status_damaged");
    return t("pwl.status_absent");
  }

  function noteText(s) {
    if (!s.loaded) return "";
    if (s.noService) return t("pwl.no_service");
    if (s.noPackage) return t("pwl.no_package");
    return s.install === "update" ? t("pwl.outdated") : "";
  }

  function doneText(s) {
    switch (s.done) {
      case "install":
        return t("pwl.done_install");
      case "reset":
        return t("pwl.done_reset");
      case "update":
        return t("pwl.done_update");
      case "uninstall":
        return t("pwl.done_uninstall");
      case "apply":
        return t("pwl.done_apply");
      default:
        return ""; // 開關本身就看得到結果
    }
  }

  // 名稱可以含有改變文字方向的字元；隔離起來，才不會把旁邊的字也重新排列
  const nameHtml = (name) => `<bdi>${esc(name)}</bdi>`;

  function messageHtml(s) {
    if (s.busy === "enable") return "";
    if (s.busy) return esc(t("pwl.waiting"));
    if (s.done) return esc(doneText(s));
    if (s.offering) return s.error ? "" : esc(t("pwl.offer"));
    const asked = (s.rows || []).find((r) => r.asked);
    if (!asked) return "";
    const text = asked.changed ? t("pwl.asked_changed") : t("pwl.asked");
    return esc(text).replace("{name}", () => nameHtml(s.asked));
  }

  function installText(s) {
    if (s.install === "update") return t("pwl.update");
    return s.install === "reinstall" ? t("pwl.reinstall") : t("pwl.install");
  }

  function badgeHtml(r) {
    if (r.locked && !r.approved) return `<span class="badge">${esc(t("pwl.with_install"))}</span>`;
    return r.changed ? `<span class="badge warn-badge">${esc(t("pwl.changed"))}</span>` : "";
  }

  function fieldHtml(f) {
    const blank = t("pwl.blank");
    const differs = f.was !== null;
    const was = differs ? `<span class="was">${esc(t("pwl.was", { value: f.was || blank }))}</span>` : "";
    return `<div${differs ? ' class="changed"' : ""}><dt>${esc(t("dlg." + f.key))}</dt><dd>${esc(f.value || blank)}${was}</dd></div>`;
  }

  // 四個欄位都要完整列出：核准的是全部內容，只看位址無法察覺中繼、API 或公鑰被改過
  function rowHtml(r) {
    const name = r.names.length ? r.names.map(nameHtml).join(" / ") : esc(t("pwl.orphan"));
    const details = `pwl-d-${esc(r.id)}`;
    const fields = r.official
      ? `<p class="check-fields" id="${details}">${esc(t("row.official"))}</p>`
      : `<dl class="check-fields" id="${details}">${r.fields.map(fieldHtml).join("")}</dl>`;
    return `<li${r.asked ? ' class="asked"' : ""}><label class="check"><input type="checkbox" data-id="${esc(r.id)}" aria-describedby="${details}">
      <span class="check-name">${name}${badgeHtml(r)}</span></label>${fields}</li>`;
  }

  function renderRows(s) {
    const rows = s.rows || [];
    $("pwl-servers").hidden = !rows.length;
    // 勾選與停用另外設定，不寫進 HTML：勾選時才不會重建整個清單而失去焦點
    setHtml($("pwl-list"), rows.map(rowHtml).join(""));
    for (const box of $("pwl-list").querySelectorAll("input")) {
      const r = rows.find((x) => x.id === box.dataset.id);
      box.checked = r.checked;
      box.disabled = r.locked || !!s.busy;
    }
  }

  function render() {
    const s = vm.snapshot();
    setText($("pwl-status"), statusText(s));
    setText($("pwl-note"), noteText(s));
    $("pwl-note").hidden = !noteText(s);
    $("pwl-enable-row").hidden = !s.installed;
    // 變更途中先保留使用者的選擇，完成後再回到實際的狀態
    if (s.busy !== "enable") $("pwl-enable").checked = !!s.enabled;
    $("pwl-enable").disabled = !s.canToggle;
    renderRows(s);
    setHtml($("pwl-message"), messageHtml(s)); // 沒有內容時仍保留元素，螢幕閱讀器才會播報之後的變化
    setText($("pwl-err"), s.error); // 後端字串只用 textContent，不當 HTML
    $("pwl-err").hidden = !s.error;
    $("pwl-install").hidden = !s.install;
    setText($("pwl-install"), installText(s));
    $("pwl-install").classList.toggle("pri", s.install !== "update");
    $("pwl-install").disabled = !!s.busy;
    $("pwl-apply").hidden = !s.canApply;
    $("pwl-apply").disabled = !!s.busy || !s.changed;
    $("pwl-uninstall").hidden = !s.canUninstall;
    $("pwl-uninstall").disabled = !!s.busy;
    setText($("pwl-close"), s.offering ? t("pwl.later") : t("pwl.close"));
    if (!s.busy) finish(s);
  }

  // 動作完成後：把焦點接回來；對話框已經關閉時改用提示訊息說明結果
  function finish(s) {
    if (!active) return;
    if (!dialog.open) {
      const text = s.error || doneText(s);
      if (text) notify(text, !!s.error);
      vm.reset();
    } else {
      restoreFocus(active.hidden || active.disabled ? $("pwl-close") : active);
    }
    active = null;
  }

  function act(button, action) {
    button.addEventListener("click", () => {
      active = button;
      action();
    });
  }
  act($("pwl-install"), () => vm.install());
  act($("pwl-apply"), () => vm.apply());
  act($("pwl-uninstall"), () => vm.uninstall());
  $("pwl-enable").addEventListener("change", (e) => {
    active = e.target;
    vm.enable(e.target.checked);
  });
  $("pwl-list").addEventListener("change", (e) => vm.toggle(e.target.dataset.id, e.target.checked));
  $("pwl-close").addEventListener("click", () => dialog.close());
  dialog.addEventListener("close", () => {
    if (!active) vm.reset(); // 進行中的動作完成後才清除
  });

  function open() {
    if (dialog.open) return;
    render();
    dialog.showModal();
    // 需要安裝時先看到內容與風險；其他情況收起來
    vm.refresh().then(() => {
      const s = vm.snapshot();
      $("pwl-about").open = ["install", "reinstall"].includes(s.install);
      if ((s.rows || []).some((r) => r.asked)) showAsked();
    });
  }

  // 清單很長時，要核對的那一列可能不在畫面內
  function showAsked() {
    const row = $("pwl-list").querySelector(".asked");
    row.querySelector("input").focus({ preventScroll: true });
    row.scrollIntoView({ block: "center" });
  }

  return {
    open,
    /** 第一次開啟程式時主動顯示一次安裝畫面；安裝仍要由使用者按下按鈕並授權。 */
    async offer() {
      if (await vm.offer()) open();
    },
    /** 切換到還沒有核准的伺服器時，開啟對話框請使用者先核准，並回傳 true。 */
    async askFirst(name) {
      if (!(await vm.needsApproval(name))) return false;
      open();
      return true;
    },
  };
}
