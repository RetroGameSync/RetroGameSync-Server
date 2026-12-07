// SPDX-License-Identifier: AGPL-3.0-or-later
// RetroGameSync dashboard. Plain JavaScript, no external resources, no tracking.
// All content is inserted with textContent (never innerHTML) so save names cannot inject markup.
"use strict";

(function () {
  const I18N = window.RGS_I18N;
  let lang = localStorage.getItem("rgs.lang") || ((navigator.language || "en").toLowerCase().startsWith("de") ? "de" : "en");
  let session = null; // { user, csrf_token }
  let view = "saves";

  // ---------- helpers ----------

  function t(key, vars) {
    let s = (I18N[lang] && I18N[lang][key]) || I18N.en[key] || key;
    for (const [k, v] of Object.entries(vars || {})) s = s.split("{" + k + "}").join(String(v));
    return s;
  }

  function el(tag, attrs, ...children) {
    const e = document.createElement(tag);
    for (const [k, v] of Object.entries(attrs || {})) {
      if (v === null || v === undefined || v === false) continue;
      if (k === "class") e.className = v;
      else if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
      else e.setAttribute(k, v === true ? "" : v);
    }
    for (const c of children.flat()) {
      if (c === null || c === undefined || c === false) continue;
      e.append(c instanceof Node ? c : document.createTextNode(String(c)));
    }
    return e;
  }

  function fmtTime(secs) {
    if (!secs) return t("devices.never");
    return new Date(secs * 1000).toLocaleString(lang === "de" ? "de-DE" : "en-GB");
  }

  function fmtSize(bytes) {
    const units = ["B", "KB", "MB", "GB", "TB"];
    let n = Number(bytes);
    let i = 0;
    while (n >= 1024 && i < units.length - 1) { n /= 1024; i++; }
    return (i === 0 ? n : n.toFixed(1)) + " " + units[i];
  }

  function flash(msg, kind) {
    const f = document.getElementById("flash");
    f.textContent = msg;
    f.className = kind || "info";
    f.hidden = false;
    clearTimeout(flash.timer);
    flash.timer = setTimeout(() => { f.hidden = true; }, 6000);
  }

  class ApiError extends Error {
    constructor(status, code, message) { super(message); this.status = status; this.code = code; }
  }

  function errorText(e) {
    if (e instanceof ApiError) {
      const key = "errors." + e.code;
      return I18N.en[key] ? t(key) : t("errors.generic", { code: e.code || e.status });
    }
    return String(e);
  }

  async function api(method, path, body) {
    const headers = {};
    if (body !== undefined) headers["Content-Type"] = "application/json";
    if (session && method !== "GET") headers["X-CSRF-Token"] = session.csrf_token;
    const resp = await fetch("/api/v1" + path, {
      method, headers, credentials: "same-origin",
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    if (resp.status === 204) return null;
    const data = await resp.json().catch(() => null);
    if (!resp.ok) {
      if (resp.status === 401 && path !== "/auth/login") { session = null; render(); }
      throw new ApiError(resp.status, data && data.code, data && data.message);
    }
    return data;
  }

  async function run(action, okMessage) {
    try {
      await action();
      if (okMessage) flash(okMessage, "info");
    } catch (e) {
      flash(errorText(e), "error");
    }
  }

  // ---------- shell ----------

  function renderShell() {
    document.documentElement.lang = lang;
    document.getElementById("lang").value = lang;
    const nav = document.getElementById("nav");
    const logout = document.getElementById("logout");
    const who = document.getElementById("whoami");
    nav.replaceChildren();
    if (!session) {
      nav.hidden = true;
      logout.hidden = true;
      who.textContent = "";
      return;
    }
    const tabs = ["saves", "devices", "settings", "activity"];
    if (session.user.role === "admin") tabs.push("admin");
    for (const tab of tabs) {
      nav.append(el("button", { class: tab === view ? "tab active" : "tab", onclick: () => { view = tab; render(); } }, t("nav." + tab)));
    }
    nav.hidden = false;
    logout.hidden = false;
    logout.textContent = t("logout");
    who.textContent = session.user.username;
  }

  async function render() {
    renderShell();
    const main = document.getElementById("main");
    main.replaceChildren();
    if (!session) return main.append(loginView());
    try {
      const views = { saves: savesView, devices: devicesView, settings: settingsView, activity: activityView, admin: adminView };
      main.append(await views[view]());
    } catch (e) {
      main.append(el("p", { class: "error" }, errorText(e)));
    }
  }

  // ---------- login ----------

  function loginView() {
    const user = el("input", { id: "u", autocomplete: "username", required: true });
    const pass = el("input", { id: "p", type: "password", autocomplete: "current-password", required: true });
    const form = el("form", { class: "card narrow" },
      el("h2", {}, t("login.title")),
      el("label", { for: "u" }, t("login.username")), user,
      el("label", { for: "p" }, t("login.password")), pass,
      el("button", { type: "submit" }, t("login.submit")));
    form.addEventListener("submit", (ev) => {
      ev.preventDefault();
      run(async () => {
        session = await api("POST", "/auth/login", { username: user.value, password: pass.value });
        view = "saves";
        await render();
      });
    });
    return form;
  }

  // ---------- saves ----------

  function unitTitle(u) {
    return u.display_name || u.game_hint || u.unit.unit_key;
  }

  async function savesView() {
    const units = await api("GET", "/units");
    const box = el("section", {}, el("p", { class: "notice-amber" }, t("notice.storage")));
    if (units.length === 0) return box.append(el("p", {}, t("saves.empty"))), box;
    const list = el("div", { class: "list" });
    for (const u of units) {
      list.append(el("button", { class: "row", onclick: () => renderUnit(u) },
        el("strong", {}, unitTitle(u)),
        el("span", { class: "muted" }, u.unit.adapter + " · " + u.unit.card_id + " · " + u.unit.unit_key),
        el("span", {}, u.head ? fmtTime(u.head.created_at) : ""),
        el("span", {}, u.version_count + " " + t("saves.versions")),
        el("span", {}, u.open_conflicts > 0 ? el("span", { class: "badge amber" }, u.open_conflicts + " " + t("saves.conflicts")) : "")));
    }
    box.append(list);
    return box;
  }

  async function renderUnit(u) {
    const main = document.getElementById("main");
    try {
      const versions = await api("GET", "/units/" + u.id + "/versions");
      const units = await api("GET", "/units");
      const fresh = units.find((x) => x.id === u.id) || u;
      const headId = fresh.head ? fresh.head.id : null;
      const box = el("section", {},
        el("button", { class: "secondary", onclick: () => render() }, "← " + t("saves.back")),
        el("h2", {}, unitTitle(fresh)),
        el("p", { class: "muted" }, fresh.unit.adapter + " · " + fresh.unit.card_id + " · " + fresh.unit.unit_key));
      for (const v of versions) box.append(await versionCard(fresh, v, headId));
      main.replaceChildren(box);
    } catch (e) {
      flash(errorText(e), "error");
    }
  }

  async function versionCard(u, v, headId) {
    const base = "/units/" + u.id + "/versions/" + v.id;
    const refresh = () => renderUnit(u);
    const tags = [];
    if (v.id === headId) tags.push(el("span", { class: "badge green" }, t("version.head")));
    if (v.pinned) tags.push(el("span", { class: "badge" }, t("version.pinned")));
    if (v.conflict_open) tags.push(el("span", { class: "badge amber" }, t("version.conflict")));
    if (v.deleted_at) tags.push(el("span", { class: "badge grey" }, t("version.deleted")));
    const actions = el("div", { class: "actions" });
    if (v.id !== headId) {
      actions.append(el("button", { onclick: () => { if (confirm(t("confirm.restore"))) run(async () => { await api("POST", base + "/restore", {}); refresh(); }); } }, t("action.restore")));
    }
    actions.append(el("button", { class: "secondary", onclick: () => run(async () => { await api("POST", base + "/pin", { pinned: !v.pinned }); refresh(); }) }, v.pinned ? t("action.unpin") : t("action.pin")));
    if (v.conflict_open) {
      actions.append(el("button", { class: "secondary", onclick: () => run(async () => { await api("POST", base + "/dismiss-conflict", {}); refresh(); }) }, t("action.keep_current")));
    }
    if (v.deleted_at) {
      actions.append(el("button", { class: "secondary", onclick: () => run(async () => { await api("POST", base + "/undelete", {}); refresh(); }) }, t("action.undelete")));
    } else if (v.id !== headId && !v.pinned) {
      actions.append(el("button", { class: "danger", onclick: () => { if (confirm(t("confirm.delete"))) run(async () => { await api("DELETE", base); refresh(); }); } }, t("action.delete")));
    }
    const files = el("details", {}, el("summary", {}, t("version.files") + " (" + v.file_count + ")"));
    files.addEventListener("toggle", async () => {
      if (!files.open || files.dataset.loaded) return;
      files.dataset.loaded = "1";
      const detail = await api("GET", base);
      const ul = el("ul", {});
      for (const f of detail.manifest.files) {
        const href = "/api/v1" + base + "/files/" + f.rel_path.split("/").map(encodeURIComponent).join("/");
        ul.append(el("li", {}, el("a", { href, download: f.rel_path.split("/").pop() }, f.rel_path), " · " + fmtSize(f.size)));
      }
      files.append(ul);
    });
    return el("div", { class: "card" + (v.deleted_at ? " faded" : "") },
      el("div", { class: "version-head" }, el("strong", {}, t("version.number") + " " + v.seq), ...tags),
      el("p", { class: "muted" },
        t("version.created") + ": " + fmtTime(v.created_at) + " · " + t("version.size") + ": " + fmtSize(v.size) +
        (v.restored_from ? " · " + t("version.restored_from") + " #" + v.restored_from : "") +
        (v.note ? " · " + v.note : "")),
      files, actions);
  }

  // ---------- devices ----------

  async function devicesView() {
    const devices = await api("GET", "/devices");
    const code = el("input", { id: "code", autocomplete: "off", placeholder: "ABCD-EFGH", required: true });
    const pair = el("form", { class: "card" },
      el("h2", {}, t("devices.pair_title")),
      el("p", { class: "muted" }, t("devices.pair_help")),
      el("label", { for: "code" }, t("devices.code")), code,
      el("button", { type: "submit" }, t("devices.pair")));
    pair.addEventListener("submit", (ev) => {
      ev.preventDefault();
      run(async () => { await api("POST", "/devices/pair", { code: code.value }); render(); });
    });
    const box = el("section", {}, pair);
    if (devices.length === 0) box.append(el("p", {}, t("devices.empty")));
    for (const d of devices) box.append(await deviceCard(d));
    return box;
  }

  async function deviceCard(d) {
    const card = el("div", { class: "card" },
      el("h3", {}, d.name),
      el("p", { class: "muted" }, t("devices.last_seen") + ": " + fmtTime(d.last_seen_at) + " · " +
        (d.confirm_until ? t("devices.confirm_until") + ": " + fmtTime(d.confirm_until) : t("devices.confirm_never_expires"))));
    if (d.confirmation_expired) card.append(el("p", { class: "notice-amber" }, t("devices.expired")));
    else if (d.confirmation_notice) card.append(el("p", { class: "notice-amber" }, t("devices.notice")));
    const actions = el("div", { class: "actions" },
      el("button", { onclick: () => run(async () => { await api("POST", "/devices/" + d.id + "/confirm", {}); render(); }) }, t("devices.confirm")),
      el("button", { class: "danger", onclick: () => { if (confirm(t("devices.revoke_confirm"))) run(async () => { await api("DELETE", "/devices/" + d.id); render(); }); } }, t("devices.revoke")));
    card.append(el("p", {}, d.remote_launch_enabled ? t("devices.launch_on") : t("devices.launch_off")));
    if (d.remote_launch_enabled) {
      actions.append(el("button", { class: "secondary", onclick: () => run(async () => { await api("POST", "/devices/" + d.id + "/remote-launch/disable", {}); render(); }) }, t("devices.launch_disable")));
      const entries = await api("GET", "/devices/" + d.id + "/launchables");
      if (entries.length === 0) card.append(el("p", { class: "muted" }, t("devices.no_launchables")));
      const ul = el("ul", { class: "launch-list" });
      for (const e of entries) {
        ul.append(el("li", {}, e.display_name, " ",
          el("button", { class: "secondary", disabled: d.confirmation_expired, onclick: () => run(() => api("POST", "/devices/" + d.id + "/launch", { entry_id: e.entry_id }), t("devices.launch_sent")) }, t("devices.launch"))));
      }
      card.append(ul);
    }
    card.append(actions);
    return card;
  }

  // ---------- settings ----------

  async function settingsView() {
    const [usage, retention] = await Promise.all([api("GET", "/usage"), api("GET", "/retention")]);
    const lim = (v, fmt) => (v === null || v === undefined ? t("settings.unlimited") : fmt(v));
    const usageCard = el("div", { class: "card" },
      el("h2", {}, t("settings.usage")),
      el("p", {}, t("settings.stored") + ": " + fmtSize(usage.stored_bytes) + " / " + lim(usage.max_bytes, fmtSize)),
      el("p", {}, t("settings.versions") + ": " + usage.version_count + " / " + lim(usage.max_versions, String)),
      el("p", {}, t("settings.devices") + ": " + usage.device_count + " / " + lim(usage.max_devices, String)));
    if (!usage.uploads_allowed) usageCard.append(el("p", { class: "notice-amber" }, t("settings.uploads_paused", { reason: usage.blocked_reason })));

    const keepLast = el("input", { id: "kl", type: "number", min: "0", value: String(retention.default_policy.keep_last) });
    const keepDays = el("input", { id: "kd", type: "number", min: "0", value: String(retention.default_policy.keep_days) });
    const result = el("p", {});
    const apply = el("button", { class: "danger", hidden: true }, t("settings.apply"));
    const change = () => ({ unit_id: null, policy: { keep_last: Number(keepLast.value), keep_days: Number(keepDays.value) } });
    const preview = el("button", { type: "button" }, t("settings.preview"));
    preview.addEventListener("click", () => run(async () => {
      const p = await api("POST", "/retention/preview", change());
      result.textContent = p.versions_to_delete === 0 ? t("settings.preview_none")
        : t("settings.preview_result", { n: p.versions_to_delete, size: fmtSize(p.bytes_freed_estimate), units: p.units_affected, grace: retention.soft_delete_grace_days });
      apply.textContent = t("settings.apply");
      apply.hidden = false;
    }));
    apply.addEventListener("click", () => run(async () => { await api("POST", "/retention/apply", change()); apply.hidden = true; result.textContent = ""; }, t("settings.applied")));
    [keepLast, keepDays].forEach((i) => i.addEventListener("input", () => { apply.hidden = true; result.textContent = ""; }));
    const retentionCard = el("div", { class: "card" },
      el("h2", {}, t("settings.retention")),
      el("p", { class: "muted" }, t("settings.retention_help")),
      el("label", { for: "kl" }, t("settings.keep_last")), keepLast,
      el("label", { for: "kd" }, t("settings.keep_days")), keepDays,
      el("div", { class: "actions" }, preview, apply), result);

    const exportCard = el("div", { class: "card" },
      el("h2", {}, t("settings.export")),
      el("p", { class: "muted" }, t("settings.export_help")),
      el("a", { class: "button", href: "/api/v1/export", download: "retrogamesync-export.tar" }, t("settings.export_button")));

    const cur = el("input", { id: "cp", type: "password", autocomplete: "current-password", required: true });
    const neu = el("input", { id: "np", type: "password", autocomplete: "new-password", minlength: "10", required: true });
    const pw = el("form", { class: "card" },
      el("h2", {}, t("settings.password")),
      el("label", { for: "cp" }, t("settings.current_password")), cur,
      el("label", { for: "np" }, t("settings.new_password")), neu,
      el("button", { type: "submit" }, t("settings.password")));
    pw.addEventListener("submit", (ev) => {
      ev.preventDefault();
      run(async () => { await api("POST", "/auth/password", { current_password: cur.value, new_password: neu.value }); cur.value = ""; neu.value = ""; }, t("settings.password_changed"));
    });
    return el("section", {}, usageCard, retentionCard, exportCard, pw);
  }

  // ---------- activity ----------

  async function activityView() {
    const entries = await api("GET", "/audit");
    const table = el("table", {}, el("tbody", {}, entries.map((e) =>
      el("tr", {}, el("td", {}, fmtTime(e.at)), el("td", {}, e.action), el("td", { class: "muted" }, e.device_id || ""), el("td", { class: "muted" }, e.detail)))));
    return el("section", {}, el("h2", {}, t("activity.title")), table);
  }

  // ---------- admin ----------

  async function adminView() {
    const users = await api("GET", "/admin/users");
    const name = el("input", { id: "nu", autocomplete: "off", required: true });
    const pass = el("input", { id: "npw", type: "password", autocomplete: "new-password", minlength: "10", required: true });
    const role = el("select", { id: "nr" }, el("option", { value: "member" }, t("admin.member")), el("option", { value: "admin" }, t("admin.admin")));
    const form = el("form", { class: "card" },
      el("h2", {}, t("admin.create")),
      el("label", { for: "nu" }, t("login.username")), name,
      el("label", { for: "npw" }, t("login.password")), pass,
      el("label", { for: "nr" }, t("admin.role")), role,
      el("button", { type: "submit" }, t("admin.create")));
    form.addEventListener("submit", (ev) => {
      ev.preventDefault();
      run(async () => { await api("POST", "/admin/users", { username: name.value, password: pass.value, role: role.value }); render(); });
    });
    const table = el("table", {}, el("tbody", {}, users.map((u) =>
      el("tr", {},
        el("td", {}, u.username), el("td", {}, t("admin." + u.role)), el("td", {}, u.disabled ? t("admin.disabled") : ""),
        el("td", {}, u.id === session.user.id ? "" : el("button", { class: u.disabled ? "secondary" : "danger",
          onclick: () => run(async () => { await api("POST", "/admin/users/" + u.id + "/disabled", { disabled: !u.disabled }); render(); }) },
          u.disabled ? t("admin.enable") : t("admin.disable")))))));
    return el("section", {}, el("h2", {}, t("admin.title")), table, form);
  }

  // ---------- start ----------

  document.getElementById("lang").addEventListener("change", (ev) => {
    lang = ev.target.value;
    localStorage.setItem("rgs.lang", lang);
    render();
  });
  document.getElementById("logout").addEventListener("click", () => run(async () => {
    await api("POST", "/auth/logout", {});
    session = null;
    render();
  }));

  api("GET", "/auth/me").then((s) => { session = s; }).catch(() => { session = null; }).finally(render);
})();
