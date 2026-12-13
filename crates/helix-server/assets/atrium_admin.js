// Native Atrium Audio Admin Control Center embedded inside Helix Desktop.
// Talks exclusively to Helix Core's server-side proxy (/api/atrium/*) so
// ATRIUM_ADMIN_TOKEN stays on Helix Core and never leaves the server.
(() => {
  const esc = (v) =>
    String(v ?? "").replace(/[&<>"']/g, (c) => ({
      "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
    }[c]));
  const todayStr = () => new Date().toLocaleDateString("en-CA");
  const addDays = (k) => new Date(Date.now() + k * 86400000).toLocaleDateString("en-CA");
  const fmtDate = (d) =>
    d
      ? new Date(d + "T12:00:00").toLocaleDateString(undefined, {
          month: "short",
          day: "numeric",
          year: d.slice(0, 4) === todayStr().slice(0, 4) ? undefined : "numeric",
        })
      : "";
  const fmtTs = (ms) =>
    ms ? new Date(ms).toLocaleDateString(undefined, { month: "short", day: "numeric", year: "numeric" }) : "";
  const fmtShort = (ms) =>
    ms ? new Date(ms).toLocaleDateString(undefined, { year: "2-digit", month: "short", day: "numeric" }) : "";
  const fmtInt = (x) => (x ?? 0).toLocaleString();
  const money = (c, cur = "usd", maxFrac = 0) =>
    (c / 100).toLocaleString(undefined, {
      style: "currency",
      currency: (cur || "usd").toUpperCase(),
      maximumFractionDigits: maxFrac,
    });
  const usd = (n) => {
    const v = n ?? 0;
    return "$" + v.toFixed(v < 1 ? 3 : 2);
  };
  const pct = (a, b) => (b > 0 ? Math.round((a / b) * 100) + "%" : "");
  const dayLabel = (d) => {
    const dt = d ? new Date(d + "T00:00:00Z") : null;
    return !dt ? "" : isNaN(dt) ? String(d) : dt.toLocaleDateString(undefined, { month: "short", day: "numeric", timeZone: "UTC" });
  };

  function inlineMd(s) {
    return s
      .replace(/`([^`]+)`/g, "<code>$1</code>")
      .replace(/\*\*([^*]+)\*\*/g, "<b>$1</b>")
      .replace(/(^|[\s(])[*_]([^*_\n]+)[*_](?=[\s).,;:!?]|$)/g, "$1<i>$2</i>")
      .replace(/\[([^\]]+)\]\((https?:\/\/[^)\s]+)\)/g, '<a href="$2" target="_blank" rel="noopener">$1</a>')
      .replace(/(^|\s)(https?:\/\/[^\s<]+)/g, '$1<a href="$2" target="_blank" rel="noopener">$2</a>');
  }

  function renderMd(src) {
    const lines = esc(src || "").replace(/\r/g, "").split("\n");
    const out = [];
    let i = 0;
    const isTable = (l) => /^\s*\|.*\|\s*$/.test(l);
    const isList = (l) => /^\s*([-*]|\d+\.)\s+/.test(l);
    while (i < lines.length) {
      const l = lines[i];
      if (!l.trim()) { i++; continue; }
      let m;
      if ((m = l.match(/^(#{1,3})\s+(.*)/))) {
        out.push(`<h${m[1].length}>${inlineMd(m[2])}</h${m[1].length}>`);
        i++;
        continue;
      }
      if (isTable(l)) {
        const rows = [];
        while (i < lines.length && isTable(lines[i])) rows.push(lines[i++]);
        const cells = (r) => r.trim().replace(/^\||\|$/g, "").split("|").map((c) => inlineMd(c.trim()));
        const [h, ...rest] = rows.filter((r) => !/^\s*\|[\s:|-]+\|\s*$/.test(r));
        out.push(
          `<table class="at-table"><thead><tr>${cells(h || "").map((c) => `<th>${c}</th>`).join("")}</tr></thead>` +
          `<tbody>${rest.map((r) => `<tr>${cells(r).map((c) => `<td>${c}</td>`).join("")}</tr>`).join("")}</tbody></table>`,
        );
        continue;
      }
      if (/^&gt;\s?/.test(l)) {
        const q = [];
        while (i < lines.length && /^&gt;\s?/.test(lines[i])) q.push(lines[i++].replace(/^&gt;\s?/, ""));
        out.push(`<blockquote>${inlineMd(q.join(" "))}</blockquote>`);
        continue;
      }
      if (isList(l)) {
        const ordered = /^\s*\d+\./.test(l);
        const items = [];
        while (i < lines.length && isList(lines[i])) {
          let t = lines[i++].replace(/^\s*([-*]|\d+\.)\s+/, "");
          t = t
            .replace(/^\[ \]\s*/, '<span class="at-faint">&#9744;</span> ')
            .replace(/^\[x\]\s*/i, '<span class="at-ok">&#9745;</span> ');
          items.push(`<li>${inlineMd(t)}</li>`);
        }
        out.push(ordered ? `<ol>${items.join("")}</ol>` : `<ul>${items.join("")}</ul>`);
        continue;
      }
      const p = [];
      while (i < lines.length && lines[i].trim() && !/^#{1,3}\s/.test(lines[i]) && !isTable(lines[i]) && !/^&gt;/.test(lines[i]) && !isList(lines[i])) {
        p.push(lines[i++]);
      }
      if (!p.length) p.push(lines[i++]);
      out.push(`<p>${inlineMd(p.join("<br>"))}</p>`);
    }
    return out.join("");
  }

  const OPT = {
    partnerKind: ["partner", "research", "investor", "press", "customer", "vendor", "other"],
    stage: ["lead", "contacted", "talking", "active", "paused", "closed"],
    taskKind: ["task", "roadmap"],
    status: ["todo", "doing", "done", "dropped"],
    priority: ["high", "normal", "low"],
    area: ["product", "growth", "ops", "research", "partners", "marketing"],
    docKind: ["plan", "note", "decision", "research"],
    contentStatus: ["idea", "drafting", "scheduled", "published"],
  };

  const FIELDS = {
    partners: [
      ["name", "Name", "text"], ["kind", "Kind", OPT.partnerKind], ["stage", "Stage", OPT.stage],
      ["contact_name", "Contacts", "text"], ["contact_email", "Email", "text"], ["website", "Website", "text"],
      ["next_step", "Next step", "text"], ["next_date", "Next step by", "date"], ["notes", "Notes", "md"],
    ],
    meetings: [
      ["title", "Title", "text"], ["date", "Date", "date"], ["partner_id", "Partner", "partner"],
      ["attendees", "Attendees", "text"], ["agenda", "Agenda", "md"], ["notes", "Notes", "md"],
      ["outcomes", "Outcomes and next steps", "md"],
    ],
    tasks: [
      ["title", "Title", "text"], ["status", "Status", OPT.status], ["priority", "Priority", OPT.priority],
      ["kind", "Kind", OPT.taskKind], ["area", "Area", OPT.area], ["due", "Due", "date"],
      ["partner_id", "Partner", "partner"], ["notes", "Notes", "md"],
    ],
    docs: [
      ["title", "Title", "text"], ["kind", "Kind", OPT.docKind], ["tags", "Tags", "text"],
      ["partner_id", "Partner", "partner"], ["body", "Body", "md"],
    ],
    content: [
      ["title", "Title", "text"], ["status", "Status", OPT.contentStatus], ["channel", "Channel", "text"],
      ["publish_date", "Publish date", "date"], ["url", "Link", "text"], ["notes", "Draft and notes", "md"],
    ],
  };

  const SINGULAR = { partners: "partner", meetings: "meeting", tasks: "task", docs: "doc", content: "content item" };
  const STAGE_TAG = { active: "ok", talking: "go", contacted: "cool" };
  const STATUS_TAG = { doing: "go", done: "ok", scheduled: "go", drafting: "cool", published: "ok" };

  const st = {
    mounted: false,
    configured: false,
    tab: "today",
    param: "",
    partners: [],
    metricsTimer: null,
    taskKind: "task",
  };

  const byId = (id) => document.getElementById(id);
  const partnerName = (id) => st.partners.find((p) => p.id === id)?.name || "";

  function toast(msg) {
    const t = byId("at-toast");
    if (!t) return;
    t.textContent = msg;
    t.classList.add("show");
    clearTimeout(t._h);
    t._h = setTimeout(() => t.classList.remove("show"), 2400);
  }

  async function api(path, opts = {}) {
    const res = await fetch(path, {
      ...opts,
      headers: { "content-type": "application/json", ...(opts.headers || {}) },
    });
    const body = await res.json().catch(() => ({}));
    if (res.status === 428 || res.status === 401) {
      st.configured = false;
      renderGate(body.error === "atrium_token_not_configured" ? "" : (body.error || "Atrium rejected the saved token."));
      throw new Error("unauthorized");
    }
    if (!res.ok) throw new Error(body.error || `HTTP ${res.status}`);
    return body;
  }

  const list = (r, qs = "") => api(`/api/atrium/ops/${r}${qs ? "?" + qs : ""}`).then((b) => b.rows || []);
  const getOne = (r, id) => api(`/api/atrium/ops/${r}/${encodeURIComponent(id)}`).then((b) => b.row);
  const refreshPartners = async () => { st.partners = await list("partners"); };

  const dateCell = (d, done) =>
    d ? `<span class="at-date ${!done && d < todayStr() ? "late" : ""}">${esc(fmtDate(d))}</span>` : "";

  const taskRow = (t) =>
    `<div class="at-row" data-r="tasks" data-id="${esc(t.id)}">` +
    `<span class="at-row-t">${esc(t.title)}${t.partner_id ? ` <span class="at-faint">/ ${esc(partnerName(t.partner_id))}</span>` : ""}</span>` +
    `${t.priority === "high" ? '<span class="at-tag hot">HIGH</span>' : ""}` +
    `<span class="at-tag ${STATUS_TAG[t.status] || ""}">${esc(t.status)}</span>` +
    `${dateCell(t.due, t.status === "done")}</div>`;

  const meetingRow = (m) =>
    `<div class="at-row" data-r="meetings" data-id="${esc(m.id)}">` +
    `<span class="at-row-t">${esc(m.title)}${m.partner_id ? ` <span class="at-faint">/ ${esc(partnerName(m.partner_id))}</span>` : ""}</span>` +
    `${m.date ? `<span class="at-date">${esc(fmtDate(m.date))}</span>` : ""}</div>`;

  const docRow = (d) =>
    `<div class="at-row" data-doclink="${esc(d.id)}">` +
    `<span class="at-row-t">${esc(d.title)}</span>` +
    `<span class="at-tag">${esc(d.kind)}</span>` +
    `<span class="at-date">${esc(fmtTs(d.updated_at))}</span></div>`;

  const partnerRow = (p) =>
    `<div class="at-row" data-r="partners" data-id="${esc(p.id)}">` +
    `<span class="at-row-t">${esc(p.name)} <span class="at-faint">${esc(p.next_step || "")}</span></span>` +
    `<span class="at-tag ${STAGE_TAG[p.stage] || ""}">${esc(p.stage)}</span>` +
    `${dateCell(p.next_date)}</div>`;

  const contentRow = (c) =>
    `<div class="at-row" data-r="content" data-id="${esc(c.id)}">` +
    `<span class="at-row-t">${esc(c.title)} <span class="at-faint">${esc(c.channel || "")}</span></span>` +
    `<span class="at-tag ${STATUS_TAG[c.status] || ""}">${esc(c.status)}</span>` +
    `${dateCell(c.publish_date, c.status === "published")}</div>`;

  const rowsHtml = (rows, fn, empty = "Nothing here.") =>
    rows.length ? `<div class="at-rows">${rows.map(fn).join("")}</div>` : `<div class="at-empty">${empty}</div>`;

  function wireRows(root) {
    root.querySelectorAll("[data-r][data-id]").forEach((el) => {
      el.onclick = (e) => {
        if (e.target.closest("select,button,a")) return;
        openEditor(el.dataset.r, el.dataset.id);
      };
    });
    root.querySelectorAll("[data-doclink]").forEach((el) => {
      el.onclick = () => {
        closeDrawer();
        goTab("docs", el.dataset.doclink);
      };
    });
  }

  function armButton(btn, armedLabel, action) {
    const idle = btn.textContent;
    btn.onclick = async () => {
      if (!btn.classList.contains("armed")) {
        btn.classList.add("armed");
        btn.textContent = armedLabel;
        setTimeout(() => { btn.classList.remove("armed"); btn.textContent = idle; }, 3200);
        return;
      }
      btn.disabled = true;
      try { await action(); } catch (e) { toast(e.message); } finally { btn.disabled = false; }
    };
  }

  function fieldHtml([name, label, type], row) {
    const v = row[name] ?? "";
    let input;
    if (Array.isArray(type)) {
      input = `<select class="at-in" name="${name}">${type.map((o) => `<option ${o === v ? "selected" : ""}>${o}</option>`).join("")}</select>`;
    } else if (type === "partner") {
      input = `<select class="at-in" name="${name}"><option value="">None</option>${st.partners.map((p) => `<option value="${esc(p.id)}" ${p.id === v ? "selected" : ""}>${esc(p.name)}</option>`).join("")}</select>`;
    } else if (type === "date") {
      input = `<input class="at-in" type="date" name="${name}" value="${esc(v)}">`;
    } else if (type === "md") {
      return `<div class="at-fld"><label>${label}</label>` +
        `<div class="at-md-tabs"><button type="button" class="on" data-mode="edit">Write</button><button type="button" data-mode="view">Preview</button></div>` +
        `<textarea class="at-in ${name === "body" || name === "notes" ? "tall" : ""}" name="${name}">${esc(v)}</textarea>` +
        `<div class="md at-md-preview" hidden></div></div>`;
    } else {
      input = `<input class="at-in" name="${name}" value="${esc(v)}" ${name === "title" || name === "name" ? "autofocus" : ""}>`;
    }
    return `<div class="at-fld"><label>${label}</label>${input}</div>`;
  }

  function wireMd(root) {
    root.querySelectorAll(".at-md-tabs").forEach((tabs) => {
      const ta = tabs.nextElementSibling;
      const view = ta.nextElementSibling;
      tabs.onclick = (e) => {
        const mode = e.target.dataset.mode;
        if (!mode) return;
        tabs.querySelectorAll("button").forEach((b) => b.classList.toggle("on", b === e.target));
        ta.hidden = mode === "view";
        view.hidden = mode !== "view";
        if (mode === "view") view.innerHTML = renderMd(ta.value) || '<span class="at-faint">Nothing yet.</span>';
      };
    });
  }

  function formValues(form, resource, original) {
    const out = {};
    for (const [name] of FIELDS[resource]) {
      const el = form.elements[name];
      if (!el) continue;
      const v = el.value;
      if (original && (original[name] ?? "") === v) continue;
      out[name] = v === "" ? null : v;
    }
    return out;
  }

  function closeDrawer() {
    byId("at-drawer")?.classList.remove("open");
    byId("at-drawer-bg")?.classList.remove("open");
  }

  async function openEditor(resource, id, defaults = {}) {
    const row = id ? await getOne(resource, id) : { ...defaults };
    const d = byId("at-drawer");
    d.innerHTML =
      `<div class="at-head"><h3>${id ? esc(row.title || row.name) : "New " + SINGULAR[resource]}</h3><button class="btn sm" id="at-d-close">Close</button></div>` +
      `<form class="at-form" id="at-d-form">${FIELDS[resource].map((f) => fieldHtml(f, row)).join("")}</form>` +
      `<div class="at-actions"><button class="btn sm primary" id="at-d-save">Save</button>` +
      `${id ? '<button class="btn sm danger" id="at-d-del">Delete</button>' : ""}` +
      `<span class="at-faint" style="font-size:11px;font-family:var(--font-mono)">CTRL+S SAVES</span><span class="at-err" id="at-d-err"></span></div>` +
      `<div id="at-d-related"></div>`;
    byId("at-drawer-bg").classList.add("open");
    d.classList.add("open");

    const form = byId("at-d-form");
    wireMd(form);
    form.querySelector("[autofocus]")?.focus();
    form.onsubmit = (e) => e.preventDefault();
    const save = async () => {
      byId("at-d-err").textContent = "";
      try {
        const vals = formValues(form, resource, id ? row : null);
        if (id && !Object.keys(vals).length) { closeDrawer(); return; }
        if (id) await api(`/api/atrium/ops/${resource}/${encodeURIComponent(id)}`, { method: "PATCH", body: JSON.stringify(vals) });
        else await api(`/api/atrium/ops/${resource}`, { method: "POST", body: JSON.stringify(vals) });
        if (resource === "partners") await refreshPartners();
        toast("Saved to Atrium D1");
        closeDrawer();
        renderActiveTab();
      } catch (e) {
        if (e.message !== "unauthorized") byId("at-d-err").textContent = e.message;
      }
    };
    byId("at-d-save").onclick = save;
    form.onkeydown = (e) => { if ((e.ctrlKey || e.metaKey) && e.key === "s") { e.preventDefault(); save(); } };
    byId("at-d-close").onclick = closeDrawer;
    if (id) {
      armButton(byId("at-d-del"), "Confirm Delete", async () => {
        await api(`/api/atrium/ops/${resource}/${encodeURIComponent(id)}`, { method: "DELETE" });
        if (resource === "partners") await refreshPartners();
        toast("Deleted");
        closeDrawer();
        renderActiveTab();
      });
      if (resource === "partners") relatedForPartner(id);
      if (resource === "meetings") relatedForMeeting(row);
    }
  }

  async function relatedForPartner(pid) {
    const [ms, ts, ds] = await Promise.all([
      list("meetings", "partner_id=" + encodeURIComponent(pid)),
      list("tasks", "partner_id=" + encodeURIComponent(pid)),
      list("docs", "partner_id=" + encodeURIComponent(pid)),
    ]);
    const box = byId("at-d-related");
    box.innerHTML =
      `<div class="at-sec-head"><span>Meetings</span><button class="btn sm" data-new="meetings">+ Add</button></div>${rowsHtml(ms, meetingRow)}` +
      `<div class="at-sec-head"><span>Tasks</span><button class="btn sm" data-new="tasks">+ Add</button></div>${rowsHtml(ts, taskRow)}` +
      `<div class="at-sec-head"><span>Docs</span><button class="btn sm" data-new="docs">+ Add</button></div>${rowsHtml(ds, docRow)}`;
    wireRows(box);
    box.querySelectorAll("[data-new]").forEach((b) => {
      b.onclick = () => openEditor(b.dataset.new, null, { partner_id: pid, date: todayStr() });
    });
  }

  async function relatedForMeeting(m) {
    const ts = await list("tasks", "meeting_id=" + encodeURIComponent(m.id));
    const box = byId("at-d-related");
    box.innerHTML =
      `<div class="at-sec-head"><span>Tasks from this meeting</span></div>${rowsHtml(ts, taskRow)}` +
      `<div class="at-actions"><input class="at-in" id="at-m-task" placeholder="Add a task from this meeting, then press Enter"></div>`;
    wireRows(box);
    byId("at-m-task").onkeydown = async (e) => {
      if (e.key !== "Enter" || !e.target.value.trim()) return;
      await api("/api/atrium/ops/tasks", {
        method: "POST",
        body: JSON.stringify({ title: e.target.value.trim(), meeting_id: m.id, partner_id: m.partner_id || null }),
      });
      toast("Task added");
      relatedForMeeting(m);
    };
  }

  // ---- Shared Metrics Helpers (ported from admin-metrics.html)
  const cell = (c) => {
    if (c && typeof c === "object" && "html" in c) return `<td class="${c.cls || ""}">${c.html}</td>`;
    if (c && typeof c === "object" && "r" in c) return `<td class="r num">${esc(c.r)}</td>`;
    return `<td>${esc(c)}</td>`;
  };
  const rCell = (v) => ({ r: v });
  function makeTable(cols, rows) {
    const th = cols.map((c) => (c.startsWith(">") ? `<th class="r">${esc(c.slice(1))}</th>` : `<th>${esc(c)}</th>`)).join("");
    return `<table class="at-table"><thead><tr>${th}</tr></thead><tbody>${rows.map((row) => `<tr>${row.map(cell).join("")}</tr>`).join("")}</tbody></table>`;
  }
  const shareCell = (n, total) => ({
    html: `<span class="at-share"><b><i style="width:${total > 0 ? Math.round((n / total) * 100) : 0}%"></i></b><span class="num">${esc(pct(n, total))}</span></span>`,
  });
  function distTable(items, { label = (k) => k, total, head = "Name" } = {}) {
    if (!items || !items.length) return '<div class="at-empty">No data yet.</div>';
    const tot = total ?? items.reduce((a, x) => a + (x.n || 0), 0);
    return makeTable([head, ">Count", "Share"], items.map((x) => [label(x.k), rCell(fmtInt(x.n)), shareCell(x.n, tot)]));
  }
  function renderChart(el, series, { total, totalLabel } = {}) {
    if (!el) return;
    if (!series || !series.length) { el.innerHTML = '<div class="at-empty">No data yet.</div>'; return; }
    const max = Math.max(1, ...series.map((x) => x.n));
    const sum = series.reduce((a, x) => a + x.n, 0);
    el.innerHTML =
      `<div class="at-chart-total num">${esc(fmtInt(total ?? sum))}<small>${esc(totalLabel || "in 30 days")}</small></div>` +
      `<div class="at-spark tall">${series.map((x) => `<i style="height:${Math.round((x.n / max) * 100)}%" title="${esc(dayLabel(x.day))}: ${esc(fmtInt(x.n))}"></i>`).join("")}</div>` +
      `<div class="at-axis"><span>${esc(dayLabel(series[0].day))}</span><span>peak ${esc(fmtInt(max))}/day</span><span>${esc(dayLabel(series[series.length - 1].day))}</span></div>`;
  }

  // ---- Views
  const VIEWS = {};

  VIEWS.today = async (body) => {
    body.innerHTML =
      `<div class="at-head"><h2>Today</h2><span class="at-faint" id="at-gen-at"></span></div>` +
      `<div class="at-kpis" id="at-kpis"><div class="at-kpi"><div class="l">Syncing Atrium Telemetry</div><div class="n">...</div></div></div>` +
      `<div class="at-grid2" style="margin-top:14px">` +
      `  <div class="card"><div class="card-head"><span class="card-title">Due This Week &amp; High Priority</span></div><div id="at-t-due"></div><div class="at-actions"><input class="at-in" id="at-quick-task" placeholder="Quick task for today, then press Enter"></div></div>` +
      `  <div class="card"><div class="card-head"><span class="card-title">Partner Next Steps</span></div><div id="at-t-partners"></div></div>` +
      `  <div class="card"><div class="card-head"><span class="card-title">Meetings</span></div><div id="at-t-meetings"></div></div>` +
      `  <div class="card"><div class="card-head"><span class="card-title">Content, Next Two Weeks</span></div><div id="at-t-content"></div></div>` +
      `</div>` +
      `<div class="card" style="margin-top:14px"><div class="card-head"><span class="card-title">Recently Edited Docs</span></div><div id="at-t-docs"></div></div>`;

    const [tasks, meetings, content, docs] = await Promise.all([
      list("tasks", "status=todo,doing&kind=task"),
      list("meetings", "limit=60"),
      list("content", "status=idea,drafting,scheduled"),
      list("docs", "limit=6"),
    ]);
    if (!byId("at-t-due")) return;
    const soon = addDays(7);
    byId("at-t-due").innerHTML = rowsHtml(
      tasks.filter((t) => (t.due && t.due <= soon) || (!t.due && t.priority === "high")),
      taskRow,
      "Nothing due this week.",
    );
    byId("at-t-partners").innerHTML = rowsHtml(
      st.partners.filter((p) => p.next_step && !["closed", "paused"].includes(p.stage)).slice(0, 8),
      partnerRow,
      "No open next steps.",
    );
    const upcoming = meetings.filter((m) => m.date && m.date >= todayStr()).reverse();
    const recent = meetings.filter((m) => !m.date || m.date < todayStr()).slice(0, 4);
    byId("at-t-meetings").innerHTML =
      `<div class="at-sub-lbl">COMING UP</div>${rowsHtml(upcoming, meetingRow, "None scheduled.")}` +
      `<div class="at-sub-lbl" style="margin-top:10px">RECENT</div>${rowsHtml(recent, meetingRow, "None yet.")}`;
    byId("at-t-content").innerHTML = rowsHtml(
      content.filter((c) => c.publish_date && c.publish_date <= addDays(14)),
      contentRow,
      "Nothing scheduled.",
    );
    byId("at-t-docs").innerHTML = rowsHtml(docs, docRow, "No docs yet.");
    wireRows(body);

    byId("at-quick-task").onkeydown = async (e) => {
      if (e.key !== "Enter" || !e.target.value.trim()) return;
      await api("/api/atrium/ops/tasks", {
        method: "POST",
        body: JSON.stringify({ title: e.target.value.trim(), due: todayStr() }),
      });
      toast("Task added");
      renderActiveTab();
    };
    loadTodayKpis();
  };

  async function loadTodayKpis() {
    let dash;
    try {
      dash = await api("/api/atrium/dashboard");
    } catch (e) {
      if (e.message !== "unauthorized" && byId("at-kpis")) {
        byId("at-kpis").innerHTML = `<div class="at-err">Numbers failed to load: ${esc(e.message)}</div>`;
      }
      return;
    }
    if (!byId("at-kpis")) return;
    const uniq = dash.installs?.unique;
    const snap = {
      mau: dash.active?.mau ?? 0,
      wau: dash.active?.wau ?? 0,
      installs30: uniq?.available ? uniq.last30 : (dash.installs?.last30 ?? 0),
      installs7: uniq?.available ? uniq.last7 : (dash.installs?.last7 ?? 0),
      downloads30: dash.downloads?.last30 ?? 0,
      accounts: dash.accounts?.total ?? 0,
      signups7: dash.accounts?.signups7 ?? 0,
      mrrCents: dash.stripe?.mrrCents ?? 0,
      activeSubs: dash.stripe?.activeCount ?? 0,
      trialing: dash.funnel?.trial?.now ?? 0,
      visitors7: dash.visitors?.last7 ?? 0,
    };
    api("/api/atrium/ops/snapshots", { method: "POST", body: JSON.stringify({ data: snap }) }).catch(() => {});
    let history = [];
    try { history = (await api("/api/atrium/ops/snapshots?days=90")).rows || []; } catch (_) {}
    const weekAgo = [...history].reverse().find((r) => r.day <= addDays(-7));
    const tile = (label, key, fmt = fmtInt, sub = "") => {
      const v = snap[key];
      const prev = weekAgo?.data?.[key];
      const delta =
        prev == null
          ? ""
          : v === prev
            ? "same as last week"
            : `<span class="${v > prev ? "up" : "down"}">${v > prev ? "+" : ""}${fmt(v - prev)}</span> vs last week`;
      const series = history.map((r) => r.data?.[key]).filter((x) => typeof x === "number").slice(-30);
      const max = Math.max(1, ...series);
      return `<div class="at-kpi"><div class="l">${label}</div><div class="n num">${fmt(v)}</div><div class="d">${delta || sub}</div>` +
        `${series.length > 2 ? `<div class="at-spark">${series.map((x) => `<i style="height:${Math.round((x / max) * 100)}%"></i>`).join("")}</div>` : ""}</div>`;
    };
    const cur = dash.stripe?.currency || "usd";
    byId("at-kpis").innerHTML = [
      tile("Installs (30d)", "installs30", fmtInt, `${fmtInt(snap.installs7)} in 7d`),
      tile("Signed-in (30d)", "mau", fmtInt, `${fmtInt(snap.wau)} in 7d`),
      tile("Downloads (30d)", "downloads30"),
      tile("Accounts", "accounts", fmtInt, `+${fmtInt(snap.signups7)} this week`),
      tile("MRR", "mrrCents", (c) => money(c, cur, 0), `${fmtInt(snap.activeSubs)} paying`),
      tile("In Trial", "trialing"),
      tile("Visitors (7d)", "visitors7"),
    ].join("");
    byId("at-gen-at").textContent = "UPDATED " + new Date(dash.generatedAt).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  }

  VIEWS.metrics = async (body) => {
    body.innerHTML =
      `<div class="at-head"><h2>Live Metrics</h2>` +
      `  <span class="at-faint" id="at-m-status" style="font-family:var(--font-mono);font-size:11px">LOADING...</span>` +
      `  <button class="btn sm" id="at-m-export">Export Research NDJSON</button>` +
      `  <button class="btn sm primary" id="at-m-refresh">Refresh</button>` +
      `</div>` +
      `<div class="at-kpis" id="at-m-kpis"></div>` +
      `<div class="at-sec-lbl">GROWTH (LAST 30 DAYS)</div>` +
      `<div class="at-grid2">` +
      `  <div class="card"><div class="card-head"><span class="card-title">Installs Active</span></div><div id="at-m-in"></div></div>` +
      `  <div class="card"><div class="card-head"><span class="card-title">Signed In</span></div><div id="at-m-au"></div></div>` +
      `  <div class="card"><div class="card-head"><span class="card-title">Downloads</span></div><div id="at-m-dl"></div></div>` +
      `  <div class="card"><div class="card-head"><span class="card-title">Website Page Views</span></div><div id="at-m-pv"></div></div>` +
      `</div>` +
      `<details class="at-how"><summary>How growth metrics are counted</summary><p id="at-m-growth-how"></p></details>` +
      `<div class="at-sec-lbl">FUNNEL</div>` +
      `<div class="card"><div id="at-m-funnel"></div><details class="at-how"><summary>How funnel steps are counted</summary><p id="at-m-funnel-how"></p></details></div>` +
      `<div class="at-sec-lbl">REVENUE</div>` +
      `<div class="card"><div class="card-head"><span class="card-title">Paying Customers</span><span class="at-faint" id="at-m-paycount"></span></div><div class="at-scroll" id="at-m-stripe"></div></div>` +
      `<div class="at-sec-lbl">TIMBRE AI COST // <span id="at-m-tmonth">THIS MONTH</span></div>` +
      `<div class="at-grid2" id="at-m-tplans"></div>` +
      `<div class="card" style="margin-top:12px"><div class="card-head"><span class="card-title">Timbre Cost by Month</span></div><div id="at-m-tmonths"></div><details class="at-how"><summary>How cost is estimated</summary><p id="at-m-thow"></p></details></div>` +
      `<div class="at-sec-lbl">AUDIENCE &amp; LISTENING</div>` +
      `<div class="at-grid3">` +
      `  <div class="card"><div class="card-head"><span class="card-title">Downloads by Country</span></div><div class="at-scroll" id="at-m-country"></div></div>` +
      `  <div class="card"><div class="card-head"><span class="card-title">Downloads by Source (30d)</span></div><div class="at-scroll" id="at-m-source"></div></div>` +
      `  <div class="card"><div class="card-head"><span class="card-title">Downloads by System (30d)</span></div><div class="at-scroll" id="at-m-client"></div></div>` +
      `</div>` +
      `<div class="at-grid2" style="margin-top:12px">` +
      `  <div class="card"><div class="card-head"><span class="card-title">Age Bands (30d)</span></div><div class="at-scroll" id="at-m-age"></div></div>` +
      `  <div class="card"><div class="card-head"><span class="card-title">Headphones (30d)</span></div><div class="at-scroll" id="at-m-hp"></div></div>` +
      `  <div class="card"><div class="card-head"><span class="card-title">Listening Volume (30d)</span></div><div class="at-scroll" id="at-m-vol"></div></div>` +
      `  <div class="card"><div class="card-head"><span class="card-title">Listening Time per Day (30d)</span></div><div class="at-scroll" id="at-m-listen"></div></div>` +
      `  <div class="card"><div class="card-head"><span class="card-title">Listening by Content (Accounts, 30d)</span></div><div class="at-scroll" id="at-m-lkind"></div></div>` +
      `  <div class="card"><div class="card-head"><span class="card-title">Top Listeners (Hours, 30d)</span></div><div class="at-scroll" id="at-m-ltop"></div></div>` +
      `</div>` +
      `<details class="at-how"><summary>How audience stats are counted</summary><p id="at-m-uhow"></p></details>` +
      `<div class="at-sec-lbl">ACCOUNTS</div>` +
      `<div class="card"><div class="card-head"><span class="card-title">Newest First</span><span class="at-faint" id="at-m-acctcount"></span></div><div class="at-scroll" style="max-height:460px" id="at-m-accts"></div></div>`;

    const loadMetrics = async () => {
      try {
        const d = await api("/api/atrium/dashboard");
        if (!byId("at-m-kpis")) return;
        renderFullMetrics(d);
        byId("at-m-status").textContent = "LIVE // " + new Date(d.generatedAt).toLocaleTimeString();
      } catch (e) {
        if (e.message !== "unauthorized" && byId("at-m-status")) {
          byId("at-m-status").textContent = "ERR: " + e.message;
        }
      }
    };
    byId("at-m-refresh").onclick = loadMetrics;
    byId("at-m-export").onclick = () => { window.location.href = "/api/atrium/research-export"; };
    await loadMetrics();
    clearInterval(st.metricsTimer);
    st.metricsTimer = setInterval(() => {
      if (st.tab === "metrics" && byId("at-m-kpis")) loadMetrics();
      else clearInterval(st.metricsTimer);
    }, 15000);
  };

  function renderFullMetrics(d) {
    const uniq = d.installs?.unique?.available;
    const t = d.timbre || { available: false };
    const tUsers = t.available ? t.byPlan.reduce((a, p) => a + p.users, 0) : 0;
    const tCost = t.available ? t.byPlan.reduce((a, p) => a + p.cost, 0) : 0;
    const kpis = [
      uniq ? ["Active Installs", fmtInt(d.installs.unique.last30), `distinct 30d; ${fmtInt(d.installs?.today ?? 0)} today`]
           : ["Install-Days", fmtInt(d.installs?.last30 ?? 0), "30d total"],
      ["Signed In", fmtInt(d.active?.mau ?? 0), `30d; ${fmtInt(d.active?.dau ?? 0)} today`],
      ["Accounts", fmtInt(d.accounts.total), `+${fmtInt(d.accounts.signups7)} this week`],
      ["Paying", fmtInt(d.stripe.activeCount), d.stripe.ok ? money(d.stripe.mrrCents, d.stripe.currency, 2) + "/mo" : "Stripe unavailable"],
      ["Downloads", fmtInt(d.downloads.total), `+${fmtInt(d.downloads.last7)} this week`],
      ["Timbre Cost", t.available ? usd(tCost) : "n/a", t.available ? `this month; ${fmtInt(tUsers)} users` : "no data yet"],
      ["Page Views", fmtInt(d.visitors.total), d.visitors.since ? `+${fmtInt(d.visitors.last7)} this week` : "just started"],
    ];
    byId("at-m-kpis").innerHTML = kpis
      .map(([l, n, sub]) => `<div class="at-kpi"><div class="l">${esc(l)}</div><div class="n num">${esc(n)}</div><div class="d">${esc(sub)}</div></div>`)
      .join("");

    renderChart(byId("at-m-in"), d.installs?.byDay ?? [], uniq
      ? { total: d.installs.unique.last30, totalLabel: "distinct installs" }
      : { total: d.installs?.last30 ?? 0, totalLabel: "install-days" });
    renderChart(byId("at-m-au"), d.active?.byDay ?? [], { total: d.active?.mau ?? 0, totalLabel: "people" });
    renderChart(byId("at-m-dl"), d.downloads.byDay, { total: d.downloads.last30, totalLabel: "downloads" });
    renderChart(byId("at-m-pv"), d.visitors.byDay, { totalLabel: "page views" });
    byId("at-m-growth-how").textContent =
      "Installs active counts every running 2.x install polling the update manifest on launch and every 4 hours (anonymous, with or without an account). " +
      "Signed in counts active desktop sessions" +
      (d.active ? ` (${fmtInt(d.active.mau)} across ${fmtInt(d.active.devices30)} live sessions this month)` : "") +
      ". Page views count website page loads without IPs or cookies.";

    const f = d.funnel || { available: false, steps: [] };
    const STEP_LABEL = {
      first_run: "Opened the app",
      assessment_complete: "Finished the hearing assessment",
      signature_heard: "Heard the difference",
      account_created: "Signed in to an account",
      checkout_opened: "Went to checkout",
    };
    if (!f.available) {
      byId("at-m-funnel").innerHTML = '<div class="at-empty">No funnel data yet.</div>';
      byId("at-m-funnel-how").textContent = "";
    } else {
      const rows = [
        { label: "Downloaded", total: d.downloads?.total ?? 0, last30: f.downloads_30d ?? 0 },
        ...f.steps.map((s) => ({ label: STEP_LABEL[s.event] || s.event, total: s.total, last30: s.last30 })),
      ];
      if (f.trial) rows.push({ label: "Started a trial", total: f.trial.total, last30: f.trial.last30 });
      if (f.paid) rows.push({ label: "Paying now", total: f.paid.total, last30: f.paid.last30 });
      const top = rows[0].total || 1;
      byId("at-m-funnel").innerHTML = makeTable(
        ["Step", ">All time", "Of downloads", ">Kept", ">Last 30d", ">Kept 30d"],
        rows.map((row, i) => {
          const prev = i > 0 ? rows[i - 1] : null;
          return [
            row.label, rCell(fmtInt(row.total)), shareCell(row.total, top),
            rCell(prev ? pct(row.total, prev.total) : ""), rCell(fmtInt(row.last30)), rCell(prev ? pct(row.last30, prev.last30) : ""),
          ];
        }),
      );
      byId("at-m-funnel-how").textContent = (f.note || "") + (f.paid?.truncated ? " Stripe returned >100 subscriptions; trial/paid capped." : "");
    }

    if (!d.stripe.ok) {
      byId("at-m-paycount").textContent = "";
      byId("at-m-stripe").innerHTML = `<div class="at-empty">Stripe unavailable: ${esc(d.stripe.error || "unknown")}</div>`;
    } else {
      byId("at-m-paycount").textContent = `${fmtInt(d.stripe.activeCount)} active // ${money(d.stripe.mrrCents, d.stripe.currency, 2)}/mo`;
      byId("at-m-stripe").innerHTML = d.stripe.customers.length
        ? makeTable(
            ["Email", "Plan", ">Amount", ">Since"],
            d.stripe.customers.map((c) => [
              c.email || "(no email)", c.interval ? c.interval + "ly" : "",
              rCell(money(c.amountCents, d.stripe.currency, 2)), rCell(fmtShort(c.created)),
            ]),
          )
        : '<div class="at-empty">No active subscriptions yet.</div>';
    }

    if (!t.available) {
      byId("at-m-tplans").innerHTML = `<div class="card"><div class="at-empty">No Timbre data yet${t.error ? ": " + esc(t.error) : ""}.</div></div>`;
      byId("at-m-tmonths").innerHTML = "";
      byId("at-m-thow").textContent = "";
    } else {
      byId("at-m-tmonth").textContent = new Date(t.month + "-01T00:00:00Z").toLocaleDateString(undefined, { month: "long", year: "numeric", timeZone: "UTC" }).toUpperCase();
      byId("at-m-tplans").innerHTML = t.byPlan.map((p) => {
        const kv = (k, v) => `<div><span>${esc(k)}</span><span class="num">${esc(v)}</span></div>`;
        return `<div class="card"><div class="card-head"><span class="card-title">${p.plan === "signature" ? "Signature Edition" : "Free"}</span><span class="at-big num">${esc(usd(p.cost))}</span></div>` +
          `<div class="at-stats">${kv("Users", fmtInt(p.users))}${kv("Asks", fmtInt(p.asks))}${kv("Asks / user", p.avgAsks.toFixed(1))}${kv("Cost / user", usd(p.avgCost))}` +
          `${kv("Median user", usd(p.medianCost))}${kv("90th pct", usd(p.p90Cost))}${kv("Heaviest user", usd(p.maxCost))}${kv(`At ${p.limit} limit`, `${fmtInt(p.atLimit)} / ${fmtInt(p.users)}`)}</div></div>`;
      }).join("");
      byId("at-m-tmonths").innerHTML = t.months.length
        ? makeTable(
            ["Month", ">Users", ">Asks", ">Cost", ">Per user", ">Per ask"],
            t.months.map((m) => [
              new Date(m.month + "-01T00:00:00Z").toLocaleDateString(undefined, { month: "short", year: "numeric", timeZone: "UTC" }),
              rCell(fmtInt(m.users)), rCell(fmtInt(m.asks)), rCell(usd(m.cost)),
              rCell(usd(m.users ? m.cost / m.users : 0)), rCell(usd(m.asks ? m.cost / m.asks : 0)),
            ]),
          )
        : '<div class="at-empty">No asks yet.</div>';
      byId("at-m-thow").textContent = t.note || "";
    }

    const SYSTEM_LABEL = { win11: "Windows 11", win10: "Windows 10", windows: "Windows", mac: "Mac", ios: "iOS", android: "Android", linux: "Linux", other: "Other" };
    byId("at-m-country").innerHTML = distTable(d.downloads.byCountry, { head: "Country", label: (k) => k || "Unknown" });
    byId("at-m-source").innerHTML = distTable(d.downloads.bySource || [], { head: "Source", label: (k) => k || "Direct" });
    byId("at-m-client").innerHTML = distTable(d.downloads.byClient || [], { head: "System", label: (k) => SYSTEM_LABEL[k] || k });

    const u = d.usage || { available: false, byAge: [], byHeadphone: [], reporting30: 0, ageKnown: 0 };
    const AGE_LABEL = { under25: "Under 25", "25_34": "25 to 34", "35_44": "35 to 44", "45_54": "45 to 54", "55_64": "55 to 64", "65plus": "65+", undisclosed: "Prefer not to say" };
    const totalRows = u.byAge.reduce((a, x) => a + x.n, 0);
    byId("at-m-age").innerHTML = u.available ? distTable(u.byAge, { head: "Age", label: (k) => AGE_LABEL[k] || k, total: totalRows }) : '<div class="at-empty">No data yet.</div>';
    byId("at-m-hp").innerHTML = u.available ? distTable(u.byHeadphone, { head: "Headphone", label: (k) => (k === "generic" ? "Generic / not set" : k), total: totalRows }) : '<div class="at-empty">No data yet.</div>';

    const vol = u.byVolume || [];
    byId("at-m-vol").innerHTML = vol.length ? distTable(vol, { head: "Volume", label: (k) => `${k.replace("-", " to ")}%`, total: vol.reduce((a, x) => a + x.n, 0) }) : '<div class="at-empty">No volume data yet.</div>';

    const LISTEN = [["0", "None", 0], ["1-14", "Under 15m", 7], ["15-59", "15 to 59m", 37], ["60-119", "1 to 2h", 90], ["120-239", "2 to 4h", 180], ["240-479", "4 to 8h", 360], ["480+", "8h+", 540]];
    const lis = LISTEN.map(([k]) => (u.byListen || []).find((x) => x.k === k)).filter(Boolean);
    const lisDays = lis.reduce((a, x) => a + x.n, 0);
    const lisMin = lis.reduce((a, x) => a + x.n * LISTEN.find(([k]) => k === x.k)[2], 0);
    byId("at-m-listen").innerHTML = lisDays
      ? `<div class="at-faint" style="font-size:12px;margin-bottom:8px">About ${fmtInt(Math.round(lisMin / 60))}h over ${fmtInt(lisDays)} days (${fmtInt(Math.round(lisMin / lisDays))}m/day avg).</div>` +
        distTable(lis, { head: "Listened", label: (k) => LISTEN.find(([id]) => id === k)[1], total: lisDays })
      : '<div class="at-empty">No listening time data yet.</div>';

    const L = d.listening || { available: false };
    const hrs = (s) => Math.round((s || 0) / 360) / 10;
    if (!L.available || !L.last30 || !L.last30.users) {
      byId("at-m-lkind").innerHTML = '<div class="at-empty">No account listening data yet.</div>';
      byId("at-m-ltop").innerHTML = '<div class="at-empty">No data yet.</div>';
    } else {
      const lt = L.last30;
      const kinds = [["Music", lt.music], ["Video & talk", lt.video], ["Calls", lt.calls], ["Other", lt.other]].map(([k, s]) => ({ k, n: Math.round(s / 60) }));
      const mins = kinds.reduce((a, x) => a + x.n, 0);
      byId("at-m-lkind").innerHTML =
        `<div class="at-faint" style="font-size:12px;margin-bottom:8px">${fmtInt(Math.round(mins / 60))}h from ${fmtInt(lt.users)} accounts (${fmtInt(Math.round(mins / Math.max(1, lt.userDays)))}m/day). All time: ${fmtInt(Math.round((L.allTime.secs || 0) / 3600))}h.</div>` +
        distTable(kinds, { head: "Content", total: Math.max(1, mins) });
      byId("at-m-ltop").innerHTML = distTable((L.top || []).map((x) => ({ k: x.k, n: hrs(x.secs) })), { head: "Account", total: Math.max(1, hrs(lt.music + lt.video + lt.calls + lt.other)) });
    }
    byId("at-m-uhow").textContent = u.available
      ? `${fmtInt(u.reporting30)} installs reported in 30 days (${fmtInt(u.ageKnown)} gave an age). Anonymous daily hash; no IP stored.`
      : "Waiting for first reports.";

    byId("at-m-acctcount").textContent = `${fmtInt(d.accounts.total)} total // +${fmtInt(d.accounts.signups30)} in 30d`;
    byId("at-m-accts").innerHTML = makeTable(
      ["Email", "Name", ">Joined", ""],
      d.accounts.list.map((a) => [
        a.email, { html: esc(a.name || ""), cls: "at-faint" }, rCell(fmtShort(a.created_at)),
        { html: a.has_stripe ? '<span class="at-tag ok">PAID</span>' : "" },
      ]),
    );
  }

  VIEWS.customers = async (body) => {
    body.innerHTML =
      `<div class="at-head"><h2>Customers &amp; Licences</h2></div>` +
      `<div class="at-grid2">` +
      `  <div class="card"><div class="card-head"><span class="card-title">Find an Account</span></div>` +
      `    <input class="at-in" id="at-cq" placeholder="Part of an email or name (Enter full email for Stripe-only)" autocomplete="off">` +
      `    <div id="at-c-matches" style="margin-top:8px"></div>` +
      `  </div>` +
      `  <div class="card"><div class="card-head"><span class="card-title">Issue Free Signature Licence</span></div>` +
      `    <div class="at-form"><div class="at-two"><div class="at-fld"><label>Email</label><input class="at-in" id="at-comp-email"></div><div class="at-fld"><label>Name</label><input class="at-in" id="at-comp-name"></div></div></div>` +
      `    <button class="btn sm primary" id="at-comp-go">Create Licence</button><div class="at-err" id="at-comp-err"></div><div id="at-comp-out"></div>` +
      `    <div class="at-faint" style="font-size:11.5px;margin-top:8px">Creates a Stripe Signature subscription with a 100% off coupon. Revoke anytime below.</div>` +
      `  </div>` +
      `</div>` +
      `<div id="at-c-detail" style="margin-top:14px"></div>`;

    let tmr;
    byId("at-cq").oninput = (e) => {
      clearTimeout(tmr);
      tmr = setTimeout(async () => {
        const q = e.target.value.trim();
        if (q.length < 2) { byId("at-c-matches").innerHTML = ""; return; }
        const { matches } = await api("/api/atrium/ops/customer?q=" + encodeURIComponent(q));
        byId("at-c-matches").innerHTML = rowsHtml(
          matches || [],
          (m) => `<div class="at-row" data-email="${esc(m.email)}"><span class="at-row-t">${esc(m.email)} <span class="at-faint">${esc(m.name || "")}</span></span><span class="at-date">${esc(fmtTs(m.created_at))}</span></div>`,
          "No accounts match. Type full email and press Enter for Stripe-only lookup.",
        );
        byId("at-c-matches").querySelectorAll("[data-email]").forEach((el) => { el.onclick = () => showCustomer(el.dataset.email); });
      }, 250);
    };
    byId("at-cq").onkeydown = (e) => { if (e.key === "Enter" && e.target.value.includes("@")) showCustomer(e.target.value.trim()); };
    byId("at-comp-go").onclick = async () => {
      byId("at-comp-err").textContent = "";
      byId("at-comp-out").innerHTML = "";
      const email = byId("at-comp-email").value.trim();
      if (!email) { byId("at-comp-err").textContent = "Email is required."; return; }
      byId("at-comp-go").disabled = true;
      try {
        const b = await api("/api/atrium/comp", {
          method: "POST",
          body: JSON.stringify({ email, name: byId("at-comp-name").value.trim() || undefined }),
        });
        byId("at-comp-out").innerHTML = `<div class="at-faint" style="margin-top:8px;font-size:12px">Licence key for ${esc(email)}:</div><div class="at-key">${esc(b.key)}</div>`;
        toast("Licence created");
      } catch (e) {
        if (e.message !== "unauthorized") byId("at-comp-err").textContent = e.message;
      } finally {
        byId("at-comp-go").disabled = false;
      }
    };
  };

  async function showCustomer(email) {
    const box = byId("at-c-detail");
    box.innerHTML = '<div class="card at-faint">Loading customer...</div>';
    const c = await api("/api/atrium/ops/customer?email=" + encodeURIComponent(email));
    const hrs = (s) => (s / 3600).toFixed(1) + "h";
    const L = c.listening;
    const subs = (c.stripe?.customers || []).flatMap((cu) => cu.subscriptions.map((s) => ({ ...s, customer: cu.id })));
    box.innerHTML =
      `<div class="at-grid3">` +
      `  <div class="card"><div class="card-head"><span class="card-title">Account</span></div>${c.account ? `<div>${esc(c.account.email)}</div><div class="at-faint">${esc(c.account.name || "")}</div><div class="at-faint" style="font-size:11.5px">Joined ${esc(fmtTs(c.account.created_at))}</div>` : '<div class="at-empty">No Atrium account.</div>'}</div>` +
      `  <div class="card"><div class="card-head"><span class="card-title">Listening (30d)</span></div>${L && L.days ? `<div>${hrs(L.music_s)} music / ${hrs(L.video_s)} video / ${hrs(L.calls_s)} calls</div><div class="at-faint" style="font-size:11.5px">${fmtInt(L.days)} days, last ${esc(fmtDate(L.last_day))}, ${fmtInt(L.installs)} install(s)</div>` : '<div class="at-empty">None recorded.</div>'}</div>` +
      `  <div class="card"><div class="card-head"><span class="card-title">Timbre This Month</span></div>${c.timbre ? `<div>${fmtInt(c.timbre.asks_month)} asks</div>` : '<div class="at-empty">None.</div>'}</div>` +
      `</div>` +
      `<div class="card" style="margin-top:12px"><div class="card-head"><span class="card-title">Stripe Subscriptions</span></div>` +
      `${c.stripe?.ok ? (subs.length ? `<table class="at-table"><thead><tr><th>Status</th><th>Plan</th><th>Started</th><th>Renews / Ends</th><th></th></tr></thead><tbody>${subs.map((s) => `<tr>` +
        `<td><span class="at-tag ${s.status === "active" ? "ok" : s.status === "trialing" ? "go" : ""}">${esc(s.status)}</span>${s.comp ? ' <span class="at-tag cool">COMP</span>' : ""}</td>` +
        `<td>${s.comp ? "Comp" : esc(money(s.amountCents, "usd", 2)) + " / " + esc(s.interval || "")}</td>` +
        `<td class="at-date">${esc(fmtTs(s.created))}</td>` +
        `<td class="at-date">${esc(fmtTs(s.trialEnd && s.status === "trialing" ? s.trialEnd : s.periodEnd))}${s.cancelAtPeriodEnd ? " (cancels)" : ""}</td>` +
        `<td>${["active", "trialing", "past_due"].includes(s.status) ? `<button class="btn sm danger" data-sub="${esc(s.id)}">Revoke</button>` : ""}</td></tr>`).join("")}</tbody></table>` : '<div class="at-empty">No Stripe subscriptions.</div>') : `<div class="at-err">Stripe: ${esc(c.stripe?.error)}</div>`}</div>`;

    box.querySelectorAll("[data-sub]").forEach((b) =>
      armButton(b, "Confirm Cancel Now", async () => {
        await api("/api/atrium/ops/customer", { method: "POST", body: JSON.stringify({ action: "revoke", subscriptionId: b.dataset.sub }) });
        toast("Subscription cancelled");
        showCustomer(email);
      }),
    );
  }

  const filterSel = (field, label, opts) =>
    `<select class="at-in at-sel-auto" data-filter="${field}"><option value="">${label}</option>${opts.map((o) => `<option>${o}</option>`).join("")}</select>`;

  function makeTableView(resource, title, cols, filters = "") {
    return async (body) => {
      body.innerHTML =
        `<div class="at-head"><h2>${title}</h2>${filters}<button class="btn sm primary" id="at-add">+ New</button></div>` +
        `<div class="card" id="at-tbl"><div class="at-faint">Loading...</div></div>`;
      const load = async () => {
        const qs = [...body.querySelectorAll("[data-filter]")]
          .map((s) => (s.value ? `${s.dataset.filter}=${encodeURIComponent(s.value)}` : ""))
          .filter(Boolean)
          .join("&");
        const rows = await list(resource, qs);
        byId("at-tbl").innerHTML = rows.length
          ? `<table class="at-table"><thead><tr>${cols.map((c) => `<th>${c[0]}</th>`).join("")}</tr></thead><tbody>` +
            rows.map((r) => `<tr data-r="${resource}" data-id="${esc(r.id)}">${cols.map((c) => `<td>${c[1](r)}</td>`).join("")}</tr>`).join("") +
            `</tbody></table>`
          : '<div class="at-empty">Nothing here yet.</div>';
        wireRows(byId("at-tbl"));
      };
      body.querySelectorAll("[data-filter]").forEach((s) => { s.onchange = load; });
      byId("at-add").onclick = () => openEditor(resource, null, resource === "meetings" ? { date: todayStr() } : {});
      await load();
    };
  }

  VIEWS.partners = makeTableView(
    "partners",
    "Partners",
    [
      ["Name", (p) => `<b>${esc(p.name)}</b><div class="at-faint" style="font-size:11.5px">${esc(p.kind)}</div>`],
      ["Stage", (p) => `<span class="at-tag ${STAGE_TAG[p.stage] || ""}">${esc(p.stage)}</span>`],
      ["Next Step", (p) => esc(p.next_step || "")],
      ["By", (p) => dateCell(p.next_date)],
      ["Contact", (p) => `<span class="at-faint">${esc(p.contact_name || "")}</span>`],
    ],
    filterSel("stage", "All stages", OPT.stage) + filterSel("kind", "All kinds", OPT.partnerKind),
  );

  VIEWS.meetings = makeTableView("meetings", "Meetings", [
    ["Date", (m) => `<span class="at-date">${esc(fmtDate(m.date))}</span>`],
    ["Meeting", (m) => `<b>${esc(m.title)}</b><div class="at-faint" style="font-size:11.5px">${esc(partnerName(m.partner_id))}</div>`],
    ["Outcomes", (m) => `<span class="at-faint">${esc((m.outcomes || "").slice(0, 160))}</span>`],
  ]);

  VIEWS.content = makeTableView(
    "content",
    "Content Calendar",
    [
      ["Title", (c) => `<b>${esc(c.title)}</b>`],
      ["Channel", (c) => esc(c.channel || "")],
      ["Status", (c) => `<span class="at-tag ${STATUS_TAG[c.status] || ""}">${esc(c.status)}</span>`],
      ["Date", (c) => dateCell(c.publish_date, c.status === "published")],
    ],
    filterSel("status", "All statuses", OPT.contentStatus),
  );

  VIEWS.tasks = async (body) => {
    body.innerHTML =
      `<div class="at-head"><h2>Tasks &amp; Roadmap</h2>` +
      `  <select class="at-in at-sel-auto" id="at-tkind"><option value="task">Tasks</option><option value="roadmap">Roadmap</option><option value="">Both</option></select>` +
      `  ${filterSel("area", "All areas", OPT.area)}` +
      `  <button class="btn sm primary" id="at-add">+ New</button>` +
      `</div>` +
      `<div style="margin-bottom:12px"><input class="at-in" id="at-qadd" placeholder="Add a ${st.taskKind === "roadmap" ? "roadmap item" : "task"}, then press Enter"></div>` +
      `<div class="at-board" id="at-board"></div>`;
    byId("at-tkind").value = st.taskKind;
    const areaSel = body.querySelector("[data-filter=area]");

    const load = async () => {
      const k = byId("at-tkind").value;
      const rows = await list("tasks", [k && "kind=" + k, areaSel.value && "area=" + areaSel.value, "status=todo,doing,done"].filter(Boolean).join("&"));
      const col = (statusKey, label) => {
        const items = rows.filter((r) => r.status === statusKey);
        return `<div class="at-col"><h4>${label} // ${items.length}</h4>` +
          (items.slice(0, statusKey === "done" ? 20 : 300).map((t) =>
            `<div class="at-tcard" data-r="tasks" data-id="${esc(t.id)}">` +
            `<div>${esc(t.title)}</div>` +
            `<div class="at-tmeta">${t.priority === "high" ? '<span class="at-tag hot">HIGH</span>' : ""}` +
            `<span class="at-tag">${esc(t.area)}</span>${t.kind === "roadmap" ? '<span class="at-tag cool">ROADMAP</span>' : ""}` +
            `${t.partner_id ? `<span class="at-faint" style="font-size:11px">${esc(partnerName(t.partner_id))}</span>` : ""}` +
            `${dateCell(t.due, statusKey === "done")}` +
            `<select class="at-in at-move" data-move="${esc(t.id)}">${OPT.status.map((s) => `<option ${s === statusKey ? "selected" : ""}>${s}</option>`).join("")}</select></div></div>`,
          ).join("") || '<div class="at-empty">Empty.</div>') +
          `</div>`;
      };
      byId("at-board").innerHTML = col("todo", "TO DO") + col("doing", "DOING") + col("done", "DONE");
      wireRows(byId("at-board"));
      byId("at-board").querySelectorAll("[data-move]").forEach((s) => {
        s.onchange = async () => {
          await api(`/api/atrium/ops/tasks/${encodeURIComponent(s.dataset.move)}`, {
            method: "PATCH",
            body: JSON.stringify({ status: s.value }),
          });
          load();
        };
      });
    };

    byId("at-tkind").onchange = () => { st.taskKind = byId("at-tkind").value; renderActiveTab(); };
    areaSel.onchange = load;
    byId("at-add").onclick = () => openEditor("tasks", null, { kind: byId("at-tkind").value || "task", area: areaSel.value || "ops" });
    byId("at-qadd").onkeydown = async (e) => {
      if (e.key !== "Enter" || !e.target.value.trim()) return;
      await api("/api/atrium/ops/tasks", {
        method: "POST",
        body: JSON.stringify({ title: e.target.value.trim(), kind: byId("at-tkind").value || "task", ...(areaSel.value ? { area: areaSel.value } : {}) }),
      });
      e.target.value = "";
      load();
    };
    await load();
  };

  VIEWS.docs = async (body, docId) => {
    body.innerHTML =
      `<div class="at-head"><h2>Docs</h2>${filterSel("kind", "All kinds", OPT.docKind)}<button class="btn sm primary" id="at-add">+ New Doc</button></div>` +
      `<div class="at-split"><div class="card at-doclist" id="at-dl"></div><div class="card" id="at-dv"><div class="at-empty">Select a document.</div></div></div>`;
    const kindSel = body.querySelector("[data-filter=kind]");
    const loadList = async () => {
      const rows = await list("docs", kindSel.value ? "kind=" + kindSel.value : "");
      byId("at-dl").innerHTML = rows.length
        ? `<div class="at-rows">${rows.map((d) => `<div class="at-row ${d.id === docId ? "sel" : ""}" data-doc="${esc(d.id)}"><span class="at-row-t">${esc(d.title)}<div class="at-faint" style="font-size:11px">${esc(d.kind)} / ${esc(fmtTs(d.updated_at))}</div></span></div>`).join("")}</div>`
        : '<div class="at-empty">No docs yet.</div>';
      byId("at-dl").querySelectorAll("[data-doc]").forEach((el) => { el.onclick = () => goTab("docs", el.dataset.doc); });
    };
    kindSel.onchange = loadList;
    byId("at-add").onclick = async () => {
      const { row } = await api("/api/atrium/ops/docs", { method: "POST", body: JSON.stringify({ title: "Untitled", kind: kindSel.value || "note" }) });
      goTab("docs", row.id);
    };
    await loadList();
    if (docId) showDoc(docId, loadList);
  };

  async function showDoc(id, onSaved) {
    const d = await getOne("docs", id);
    const box = byId("at-dv");
    box.innerHTML =
      `<div class="at-form"><div class="at-fld"><input class="at-in" name="title" value="${esc(d.title)}" style="font-size:17px;font-weight:650"></div>` +
      `<div class="at-two">${fieldHtml(["kind", "Kind", OPT.docKind], d)}${fieldHtml(["partner_id", "Partner", "partner"], d)}</div>${fieldHtml(["tags", "Tags", "text"], d)}` +
      `<div class="at-fld"><div class="at-md-tabs"><button type="button" data-mode="view" class="on">Read</button><button type="button" data-mode="edit">Edit</button></div>` +
      `<textarea class="at-in tall" name="body" hidden>${esc(d.body || "")}</textarea>` +
      `<div class="md">${renderMd(d.body) || '<span class="at-faint">Empty. Click Edit.</span>'}</div></div></div>` +
      `<div class="at-actions"><button class="btn sm primary" id="at-doc-save">Save</button><button class="btn sm danger" id="at-doc-del">Delete</button>` +
      `<span class="at-faint" id="at-doc-state" style="font-size:11.5px;font-family:var(--font-mono)">SAVED ${esc(fmtTs(d.updated_at))}</span><span class="at-err" id="at-doc-err"></span></div>`;

    const tabs = box.querySelector(".at-md-tabs");
    const ta = box.querySelector("textarea[name=body]");
    const view = ta.nextElementSibling;
    tabs.onclick = (e) => {
      const mode = e.target.dataset.mode;
      if (!mode) return;
      tabs.querySelectorAll("button").forEach((b) => b.classList.toggle("on", b === e.target));
      ta.hidden = mode === "view";
      view.hidden = mode !== "view";
      if (mode === "view") view.innerHTML = renderMd(ta.value) || '<span class="at-faint">Empty. Click Edit.</span>';
      else ta.focus();
    };
    const save = async () => {
      const vals = {};
      for (const k of ["title", "kind", "partner_id", "tags", "body"]) {
        const v = box.querySelector(`[name=${k}]`).value;
        if ((d[k] ?? "") !== v) vals[k] = v === "" ? null : v;
      }
      if (!Object.keys(vals).length) { byId("at-doc-state").textContent = "NO CHANGES"; return; }
      try {
        const { row } = await api(`/api/atrium/ops/docs/${encodeURIComponent(id)}`, { method: "PATCH", body: JSON.stringify(vals) });
        Object.assign(d, row);
        byId("at-doc-state").textContent = "SAVED";
        byId("at-doc-err").textContent = "";
        onSaved?.();
      } catch (e) {
        if (e.message !== "unauthorized") byId("at-doc-err").textContent = e.message;
      }
    };
    byId("at-doc-save").onclick = save;
    box.onkeydown = (e) => { if ((e.ctrlKey || e.metaKey) && e.key === "s") { e.preventDefault(); save(); } };
    box.oninput = () => { byId("at-doc-state").textContent = "UNSAVED CHANGES"; };
    armButton(byId("at-doc-del"), "Confirm Delete", async () => {
      await api(`/api/atrium/ops/docs/${encodeURIComponent(id)}`, { method: "DELETE" });
      toast("Doc deleted");
      goTab("docs", "");
    });
  }

  VIEWS.search = async (body, q) => {
    body.innerHTML = `<div class="at-head"><h2>Search: ${esc(q)}</h2></div><div class="at-grid2" id="at-sr"></div>`;
    const qs = "q=" + encodeURIComponent(q) + "&limit=20";
    const [p, m, t, d, c] = await Promise.all(["partners", "meetings", "tasks", "docs", "content"].map((r) => list(r, qs)));
    byId("at-sr").innerHTML = [
      ["Partners", p, partnerRow], ["Meetings", m, meetingRow], ["Tasks", t, taskRow],
      ["Docs", d, docRow], ["Content", c, contentRow],
    ]
      .map(([label, rows, fn]) => `<div class="card"><div class="card-head"><span class="card-title">${label} // ${rows.length}</span></div>${rowsHtml(rows, fn, "No matches.")}</div>`)
      .join("");
    wireRows(byId("at-sr"));
  };

  function renderGate(errMsg = "") {
    clearInterval(st.metricsTimer);
    const body = byId("at-body");
    if (!body) return;
    body.innerHTML =
      `<div class="card" style="max-width:460px;margin:48px auto;padding:22px 24px">` +
      `  <div class="card-head"><span class="card-title">Connect Atrium Audio Admin</span></div>` +
      `  <p style="font-size:13px;color:var(--fg-secondary);margin:0 0 14px">Enter your Atrium admin token once. Helix Core validates it against your configured <code>ATRIUM_BASE_URL</code> and stores it server-side in <code>~/helix/.env</code> so your laptop and phone stay signed in.</p>` +
      `  <input class="at-in" id="at-tok-in" type="password" placeholder="Atrium ADMIN_TOKEN" autocomplete="off" spellcheck="false">` +
      `  <div class="at-actions"><button class="btn sm primary" id="at-tok-save">Verify &amp; Save to Core</button><span class="at-err" id="at-tok-err">${esc(errMsg)}</span></div>` +
      `</div>`;
    const saveTok = async () => {
      const tok = byId("at-tok-in").value.trim();
      if (!tok) return;
      byId("at-tok-save").disabled = true;
      byId("at-tok-err").textContent = "Verifying...";
      try {
        const res = await fetch("/api/atrium/token", {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ token: tok }),
        });
        const data = await res.json().catch(() => ({}));
        if (!res.ok || !data.ok) {
          byId("at-tok-err").textContent = data.error || `HTTP ${res.status}`;
          return;
        }
        st.configured = true;
        toast("Atrium Admin connected");
        await refreshPartners();
        renderActiveTab();
      } catch (e) {
        byId("at-tok-err").textContent = e.message || String(e);
      } finally {
        if (byId("at-tok-save")) byId("at-tok-save").disabled = false;
      }
    };
    byId("at-tok-save").onclick = saveTok;
    byId("at-tok-in").onkeydown = (e) => { if (e.key === "Enter") saveTok(); };
  }

  async function renderActiveTab() {
    clearInterval(st.metricsTimer);
    if (!st.configured) { renderGate(); return; }
    const body = byId("at-body");
    if (!body) return;
    document.querySelectorAll("#at-tabs [data-at-tab]").forEach((b) => {
      b.classList.toggle("active", b.dataset.atTab === st.tab);
    });
    const fn = VIEWS[st.tab] || VIEWS.today;
    try {
      await fn(body, st.param);
    } catch (e) {
      if (e.message !== "unauthorized") {
        body.innerHTML = `<div class="card at-err">${esc(e.message)}</div>`;
      }
    }
  }

  function goTab(tab, param = "") {
    st.tab = tab;
    st.param = param;
    renderActiveTab();
  }

  window.HelixAtriumAdmin = {
    async open() {
      if (!st.mounted) {
        st.mounted = true;
        document.querySelectorAll("#at-tabs [data-at-tab]").forEach((b) => {
          b.onclick = () => goTab(b.dataset.atTab, "");
        });
        const searchEl = byId("at-search");
        if (searchEl) {
          searchEl.onkeydown = (e) => {
            if (e.key === "Enter" && e.target.value.trim()) goTab("search", e.target.value.trim());
          };
        }
        const lockBtn = byId("at-lock");
        if (lockBtn) {
          armButton(lockBtn, "Confirm Disconnect", async () => {
            await fetch("/api/atrium/token", { method: "DELETE" });
            st.configured = false;
            renderGate("Token cleared from Helix Core.");
          });
        }
        byId("at-drawer-bg").onclick = closeDrawer;
        document.addEventListener("keydown", (e) => { if (e.key === "Escape") closeDrawer(); });
      }
      const status = await fetch("/api/atrium/status").then((r) => r.json()).catch(() => ({ configured: false }));
      st.configured = Boolean(status.configured);
      if (!st.configured) {
        renderGate();
        return;
      }
      try {
        if (!st.partners.length) await refreshPartners();
        await renderActiveTab();
      } catch (_) {}
    },
  };
})();
