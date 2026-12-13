// Helix Browser Bridge (Manifest V3 Service Worker)
// Maintains a persistent local WebSocket to Helix (/ws/chrome) with zero
// external remote-debugging approval popups across Chrome and Helix restarts.

const EXT_VERSION = "1.1.0";
const DEFAULT_PORT = 7700;
const KEEPALIVE_ALARM = "helix-bridge-keepalive";
const DEBUGGER_IDLE_MS = 300_000; // 5 min idle before auto-detach
const MAX_CONSOLE_ENTRIES = 100;
const MAX_BATCH_STEPS = 30;

let ws = null;
let connected = false;
let pingTimer = null;
let reconnectTimer = null;
let activeTabId = null;

// Track tabs where chrome.debugger is attached + idle auto-detach timers
const attachedTabs = new Map(); // tabId -> timeoutId
const consoleBuffers = new Map(); // tabId -> Array<{ ts, level, text }>

async function loadSettings() {
  const stored = await chrome.storage.local.get(["port", "token"]);
  const port = Number(stored.port) || DEFAULT_PORT;
  const token = (stored.token || "").trim();
  return { port, token };
}

function updateBadge(isOnline) {
  connected = isOnline;
  chrome.action.setBadgeText({ text: isOnline ? "ON" : "OFF" }).catch(() => {});
  chrome.action
    .setBadgeBackgroundColor({ color: isOnline ? "#10b981" : "#52525b" })
    .catch(() => {});
}

function scheduleReconnect(delayMs = 2000) {
  if (reconnectTimer) return;
  reconnectTimer = setTimeout(() => {
    reconnectTimer = null;
    connect();
  }, delayMs);
}

async function connect() {
  if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) {
    return;
  }
  const { port, token } = await loadSettings();
  const q = token ? `?token=${encodeURIComponent(token)}` : "";
  const url = `ws://127.0.0.1:${port}/ws/chrome${q}`;

  try {
    ws = new WebSocket(url);
  } catch (_) {
    updateBadge(false);
    scheduleReconnect(3000);
    return;
  }

  ws.onopen = () => {
    updateBadge(true);
    sendFrame({ type: "hello", version: EXT_VERSION });
    if (pingTimer) clearInterval(pingTimer);
    // Sending a frame every 20s keeps Chrome 116+ MV3 service workers alive while connected.
    pingTimer = setInterval(() => {
      if (ws && ws.readyState === WebSocket.OPEN) {
        sendFrame({ type: "ping" });
      }
    }, 20_000);
  };

  ws.onmessage = async (evt) => {
    let frame;
    try {
      frame = JSON.parse(evt.data);
    } catch (_) {
      return;
    }
    if (frame.type === "rpc_call") {
      const id = frame.id;
      const action = frame.action;
      const params = frame.params || {};
      let result;
      try {
        result = await dispatchAction(action, params);
      } catch (err) {
        result = { ok: false, error: String(err && err.message ? err.message : err) };
      }
      sendFrame({ type: "rpc_result", id, result });
    }
  };

  ws.onerror = () => {
    updateBadge(false);
  };

  ws.onclose = () => {
    if (pingTimer) {
      clearInterval(pingTimer);
      pingTimer = null;
    }
    ws = null;
    updateBadge(false);
    scheduleReconnect(2000);
  };
}

function sendFrame(obj) {
  if (ws && ws.readyState === WebSocket.OPEN) {
    ws.send(JSON.stringify(obj));
  }
}

// ------------------------------------------------------------------ Debugger & Console Capture

function pushConsoleEntry(tabId, level, text) {
  let buf = consoleBuffers.get(tabId);
  if (!buf) {
    buf = [];
    consoleBuffers.set(tabId, buf);
  }
  buf.push({
    ts: new Date().toISOString().slice(11, 23),
    level,
    text: String(text || "").slice(0, 600),
  });
  if (buf.length > MAX_CONSOLE_ENTRIES) {
    buf.splice(0, buf.length - MAX_CONSOLE_ENTRIES);
  }
}

function bumpDebuggerIdle(tabId) {
  const prev = attachedTabs.get(tabId);
  if (prev) clearTimeout(prev);
  const timer = setTimeout(() => {
    detachDebugger(tabId);
  }, DEBUGGER_IDLE_MS);
  attachedTabs.set(tabId, timer);
}

async function ensureDebugger(tabId) {
  if (!attachedTabs.has(tabId)) {
    await chrome.debugger.attach({ tabId }, "1.3");
    // Enable Runtime events so console errors/exceptions buffer passively while attached.
    await chrome.debugger.sendCommand({ tabId }, "Runtime.enable", {}).catch(() => {});
  }
  bumpDebuggerIdle(tabId);
}

async function detachDebugger(tabId) {
  const prev = attachedTabs.get(tabId);
  if (prev) clearTimeout(prev);
  attachedTabs.delete(tabId);
  try {
    await chrome.debugger.detach({ tabId });
  } catch (_) {}
}

chrome.debugger.onEvent.addListener((source, method, params) => {
  const tabId = source?.tabId;
  if (typeof tabId !== "number") return;
  if (method === "Runtime.consoleAPICalled") {
    const level = params?.type || "log";
    const parts = (params?.args || []).map((a) => {
      if (a.value !== undefined) return String(a.value);
      if (a.description) return a.description;
      return a.type || "";
    });
    pushConsoleEntry(tabId, level, parts.join(" "));
  } else if (method === "Runtime.exceptionThrown") {
    const det = params?.exceptionDetails || {};
    const msg = det.exception?.description || det.text || "uncaught_exception";
    pushConsoleEntry(tabId, "exception", msg);
  }
});

chrome.debugger.onDetach.addListener((source) => {
  if (source && typeof source.tabId === "number") {
    const prev = attachedTabs.get(source.tabId);
    if (prev) clearTimeout(prev);
    attachedTabs.delete(source.tabId);
  }
});

chrome.tabs.onRemoved.addListener((tabId) => {
  if (activeTabId === tabId) activeTabId = null;
  const prev = attachedTabs.get(tabId);
  if (prev) clearTimeout(prev);
  attachedTabs.delete(tabId);
  consoleBuffers.delete(tabId);
});

async function cdpCommand(tabId, method, params = {}) {
  await ensureDebugger(tabId);
  return await chrome.debugger.sendCommand({ tabId }, method, params);
}

// ------------------------------------------------------------------ Tab resolution

function isInternalUrl(url) {
  const low = (url || "").toLowerCase();
  return (
    low.startsWith("chrome://") ||
    low.startsWith("devtools://") ||
    low.startsWith("chrome-extension://") ||
    low.startsWith("edge://") ||
    low === "about:blank"
  );
}

async function listAllTabs() {
  const tabs = await chrome.tabs.query({});
  return tabs.filter((t) => typeof t.id === "number");
}

function hasTabSelector(params) {
  return Boolean(
    params &&
      (params.target_id ||
        params.url_contains ||
        params.title_contains ||
        typeof params.tab === "number")
  );
}

async function resolveTab(params = {}) {
  const tabs = await listAllTabs();
  if (!tabs.length) throw new Error("no_open_tabs");

  const rawTid = (params.target_id || "").toString().trim();
  if (rawTid) {
    const num = Number(rawTid);
    const found = tabs.find((t) => String(t.id) === rawTid || (!Number.isNaN(num) && t.id === num));
    if (!found) throw new Error(`tab_not_found:target_id=${rawTid}`);
    activeTabId = found.id;
    return found;
  }

  const urlQ = (params.url_contains || "").toString().trim().toLowerCase();
  const titleQ = (params.title_contains || "").toString().trim().toLowerCase();
  if (urlQ || titleQ) {
    const found = tabs.find((t) => {
      const uOk = !urlQ || (t.url || "").toLowerCase().includes(urlQ);
      const tOk = !titleQ || (t.title || "").toLowerCase().includes(titleQ);
      return uOk && tOk;
    });
    if (!found) throw new Error("tab_not_found:no_matching_url_or_title");
    activeTabId = found.id;
    return found;
  }

  if (typeof params.tab === "number" && Number.isInteger(params.tab)) {
    const found = tabs[params.tab];
    if (!found) throw new Error(`tab_index_out_of_range:${params.tab}`);
    activeTabId = found.id;
    return found;
  }

  if (activeTabId !== null) {
    const remembered = tabs.find((t) => t.id === activeTabId);
    if (remembered) return remembered;
  }

  const currentActive = tabs.find((t) => t.active && !isInternalUrl(t.url));
  if (currentActive) {
    activeTabId = currentActive.id;
    return currentActive;
  }
  const webTab = tabs.find((t) => !isInternalUrl(t.url)) || tabs[0];
  activeTabId = webTab.id;
  return webTab;
}

// ------------------------------------------------------------------ Page Script Functions

function pageSnapshotFn(filterStr, viewportOnly, maxElements, textChars, compactMode) {
  const filter = (filterStr || "").trim().toLowerCase();
  const vw = window.innerWidth || 1280;
  const vh = window.innerHeight || 800;

  window.__helixElements = Object.create(null);
  let counter = 0;
  const elements = [];
  const compactLines = [];
  const textParts = [];
  const seen = new Set();

  const SKIP_TAGS = new Set([
    "SCRIPT",
    "STYLE",
    "NOSCRIPT",
    "META",
    "LINK",
    "HEAD",
    "TITLE",
    "BR",
    "HR",
    "SOURCE",
    "TRACK",
    "PATH",
    "CIRCLE",
    "RECT",
    "LINE",
    "POLYGON",
    "POLYLINE",
    "ELLIPSE",
    "DEFS",
    "CLIPPATH",
    "LINEARGRADIENT",
    "RADIALGRADIENT",
    "STOP",
    "MASK",
    "USE",
  ]);

  const INTERACTIVE_ROLES = new Set([
    "button",
    "link",
    "tab",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "option",
    "checkbox",
    "radio",
    "switch",
    "textbox",
    "searchbox",
    "combobox",
    "listbox",
    "treeitem",
    "gridcell",
    "slider",
    "spinbutton",
  ]);

  function cleanText(s, maxLen) {
    if (!s) return "";
    return String(s).replace(/\s+/g, " ").trim().slice(0, maxLen);
  }

  function getLabel(el, doc) {
    const aria = el.getAttribute && el.getAttribute("aria-label");
    if (aria && aria.trim()) return cleanText(aria, 100);
    const labelledBy = el.getAttribute && el.getAttribute("aria-labelledby");
    if (labelledBy && doc) {
      const txt = labelledBy
        .split(/\s+/)
        .map((id) => {
          const n = doc.getElementById(id);
          return n ? n.innerText || n.textContent || "" : "";
        })
        .join(" ");
      if (txt.trim()) return cleanText(txt, 100);
    }
    if (el.id && doc) {
      try {
        const lbl = doc.querySelector('label[for="' + CSS.escape(el.id) + '"]');
        if (lbl) {
          const t = cleanText(lbl.innerText || lbl.textContent, 100);
          if (t) return t;
        }
      } catch (_) {}
    }
    const wrapLabel = el.closest ? el.closest("label") : null;
    if (wrapLabel && wrapLabel !== el) {
      const t = cleanText(wrapLabel.innerText || wrapLabel.textContent, 100);
      if (t) return t;
    }
    const ph = el.getAttribute && el.getAttribute("placeholder");
    if (ph && ph.trim()) return cleanText(ph, 100);
    const title = el.getAttribute && el.getAttribute("title");
    if (title && title.trim()) return cleanText(title, 100);
    const alt = el.getAttribute && el.getAttribute("alt");
    if (alt && alt.trim()) return cleanText(alt, 100);
    if (el.tagName === "CANVAS") {
      return cleanText(el.id || el.className || "Canvas", 80);
    }
    return cleanText(el.innerText || el.textContent || "", 100);
  }

  function isInteractive(el, win) {
    const tag = el.tagName;
    if (!tag || SKIP_TAGS.has(tag)) return false;
    if (
      tag === "A" ||
      tag === "BUTTON" ||
      tag === "INPUT" ||
      tag === "TEXTAREA" ||
      tag === "SELECT" ||
      tag === "SUMMARY"
    ) {
      if (tag === "INPUT" && (el.type || "").toLowerCase() === "hidden") return false;
      return true;
    }
    if (tag === "CANVAS") {
      return (el.width || 0) >= 40 && (el.height || 0) >= 40;
    }
    const role = (el.getAttribute("role") || "").toLowerCase();
    if (INTERACTIVE_ROLES.has(role)) return true;
    if (el.isContentEditable) {
      const parentEditable = el.parentElement && el.parentElement.isContentEditable;
      return !parentEditable;
    }
    if (
      el.hasAttribute("ng-click") ||
      el.hasAttribute("data-action") ||
      el.hasAttribute("onclick") ||
      el.getAttribute("draggable") === "true"
    ) {
      return true;
    }
    const tabIdx = el.getAttribute("tabindex");
    if (tabIdx !== null && tabIdx !== "-1") return true;
    if (el.children.length <= 3) {
      const rawTxt = el.textContent || "";
      if (rawTxt.trim().length > 0 && rawTxt.length <= 120) {
        try {
          if (win.getComputedStyle(el).cursor === "pointer") return true;
        } catch (_) {}
      }
    }
    return false;
  }

  function walkRoot(root, doc, win, offX, offY) {
    if (!root || elements.length >= maxElements) return;
    if (textChars > 0 && root === doc && doc.body) {
      const bodyTxt = cleanText(doc.body.innerText || "", textChars);
      if (bodyTxt) textParts.push(bodyTxt);
    }
    const all = root.querySelectorAll ? root.querySelectorAll("*") : [];
    for (let i = 0; i < all.length; i++) {
      if (elements.length >= maxElements) break;
      const el = all[i];
      if (seen.has(el)) continue;
      seen.add(el);

      const tagUpper = el.tagName;
      if (!tagUpper || SKIP_TAGS.has(tagUpper)) continue;

      if (el.shadowRoot) walkRoot(el.shadowRoot, doc, win, offX, offY);
      if (tagUpper === "IFRAME") {
        try {
          const fdoc = el.contentDocument;
          const fwin = el.contentWindow;
          if (fdoc && fwin) {
            const fr = el.getBoundingClientRect();
            const fst = win.getComputedStyle(el);
            const bl = parseFloat(fst.borderLeftWidth) || 0;
            const bt = parseFloat(fst.borderTopWidth) || 0;
            walkRoot(fdoc, fdoc, fwin, offX + fr.left + bl, offY + fr.top + bt);
          }
        } catch (_) {}
        continue;
      }
      if (!isInteractive(el, win)) continue;
      const r = el.getBoundingClientRect();
      if (r.width < 2 || r.height < 2) continue;
      let st;
      try {
        st = win.getComputedStyle(el);
      } catch (_) {
        continue;
      }
      if (st.display === "none" || st.visibility === "hidden" || parseFloat(st.opacity) === 0) {
        continue;
      }

      const vx = Math.round(offX + r.left);
      const vy = Math.round(offY + r.top);
      const rw = Math.round(r.width);
      const rh = Math.round(r.height);
      const inVp = vx + rw > 0 && vx < vw && vy + rh > 0 && vy < vh;
      if (viewportOnly && !inVp) continue;

      const tag = tagUpper.toLowerCase();
      const role = (el.getAttribute("role") || "").toLowerCase();
      const inputType = tag === "input" ? (el.type || "text").toLowerCase() : "";
      const label = getLabel(el, doc);
      let value = "";
      if (tag === "input" || tag === "textarea") {
        value = inputType === "password" ? (el.value ? "••••" : "") : cleanText(el.value, 140);
      } else if (tag === "select") {
        const opt = el.options && el.selectedIndex >= 0 ? el.options[el.selectedIndex] : null;
        value = opt ? cleanText(opt.text || opt.value, 100) : "";
      } else if (el.isContentEditable) {
        value = cleanText(el.innerText || el.textContent, 140);
      }

      if (filter) {
        const hay = `${tag} ${role} ${inputType} ${label} ${value} ${el.id || ""} ${el.name || ""} ${el.getAttribute("data-testid") || ""}`.toLowerCase();
        if (!hay.includes(filter)) continue;
      }

      counter += 1;
      const uid = "h" + counter;
      try {
        el.setAttribute("data-helix-uid", uid);
      } catch (_) {}
      window.__helixElements[uid] = { el, offX, offY, doc, win, rect: { x: vx, y: vy, w: rw, h: rh } };

      const item = { uid, tag, label, rect: { x: vx, y: vy, w: rw, h: rh }, in_viewport: inVp };
      if (role) item.role = role;
      if (inputType) item.type = inputType;
      if (value) item.value = value;
      if (el.isContentEditable) item.contenteditable = true;
      if (el.getAttribute("draggable") === "true") item.draggable = true;
      if (el.disabled || el.getAttribute("aria-disabled") === "true") item.disabled = true;
      if (typeof el.checked === "boolean" && (inputType === "checkbox" || inputType === "radio")) {
        item.checked = el.checked;
      }
      if (tag === "a" && el.href) item.href = String(el.href).slice(0, 140);
      if (tag === "select" && el.options) {
        item.options = Array.from(el.options)
          .slice(0, 20)
          .map((o) => cleanText(o.text || o.value, 60));
      }
      elements.push(item);

      const kind = inputType ? `${tag}:${inputType}` : role && role !== tag ? `${tag}/${role}` : tag;
      const flags = [];
      if (value) flags.push(`val=${JSON.stringify(value)}`);
      if (item.checked !== undefined) flags.push(item.checked ? "checked" : "unchecked");
      if (item.disabled) flags.push("disabled");
      if (item.draggable) flags.push("drag");
      if (item.options) flags.push(`opts=[${item.options.slice(0, 8).join("|")}]`);
      const cx = vx + Math.round(rw / 2);
      const cy = vy + Math.round(rh / 2);
      const flagStr = flags.length ? " " + flags.join(" ") : "";
      compactLines.push(`${uid} [${kind}] ${JSON.stringify(label)}${flagStr} @(${cx},${cy} ${rw}x${rh})`);
    }
  }

  walkRoot(document, document, window, 0, 0);

  const ae = document.activeElement;
  const activeElement =
    ae && ae !== document.body
      ? {
          tag: (ae.tagName || "").toLowerCase(),
          uid: ae.getAttribute ? ae.getAttribute("data-helix-uid") || "" : "",
          label: getLabel(ae, document),
        }
      : null;

  const out = {
    ok: true,
    title: document.title || "",
    url: location.href || "",
    scroll: {
      x: Math.round(window.scrollX || 0),
      y: Math.round(window.scrollY || 0),
      max_x: Math.max(0, Math.round((document.documentElement.scrollWidth || 0) - vw)),
      max_y: Math.max(0, Math.round((document.documentElement.scrollHeight || 0) - vh)),
      vw,
      vh,
    },
    active_element: activeElement,
    element_count: elements.length,
  };
  if (compactMode) {
    out.elements_compact = compactLines;
  } else {
    out.elements = elements;
  }
  if (textChars > 0) {
    out.text_excerpt = textParts.join("\n\n").slice(0, textChars);
  }
  return out;
}

function pageOverlaySetFn(show) {
  const existing = document.getElementById("__helix_som_overlay");
  if (existing) existing.remove();
  if (!show || !window.__helixElements) return { ok: true, count: 0 };

  const host = document.createElement("div");
  host.id = "__helix_som_overlay";
  host.style.cssText =
    "position:fixed;inset:0;pointer-events:none;z-index:2147483647;overflow:hidden;font-family:monospace;";

  const vw = window.innerWidth || 1280;
  const vh = window.innerHeight || 800;
  let count = 0;
  for (const [uid, meta] of Object.entries(window.__helixElements)) {
    const r = meta?.rect;
    if (!r) continue;
    if (r.x + r.w <= 0 || r.x >= vw || r.y + r.h <= 0 || r.y >= vh) continue;

    const box = document.createElement("div");
    box.style.cssText =
      `position:fixed;left:${Math.max(0, r.x)}px;top:${Math.max(0, r.y)}px;` +
      `width:${Math.max(4, Math.min(r.w, vw - Math.max(0, r.x)))}px;` +
      `height:${Math.max(4, Math.min(r.h, vh - Math.max(0, r.y)))}px;` +
      "border:1.5px solid rgba(16,185,129,0.85);box-sizing:border-box;pointer-events:none;";

    const badge = document.createElement("div");
    badge.textContent = uid;
    badge.style.cssText =
      `position:fixed;left:${Math.max(0, Math.min(vw - 34, r.x))}px;` +
      `top:${Math.max(0, Math.min(vh - 16, r.y > 15 ? r.y - 14 : r.y))}px;` +
      "background:#059669;color:#ffffff;font-size:10px;font-weight:700;line-height:12px;" +
      "padding:1px 3px;border-radius:3px;box-shadow:0 1px 2px rgba(0,0,0,0.6);pointer-events:none;";

    host.appendChild(box);
    host.appendChild(badge);
    count += 1;
  }
  document.documentElement.appendChild(host);
  return { ok: true, count };
}

function pageReadFn(maxChars) {
  const parts = [];
  function collect(doc) {
    if (!doc || !doc.body) return;
    const t = (doc.body.innerText || "").trim();
    if (t) parts.push(t);
    for (const f of doc.querySelectorAll("iframe")) {
      try {
        if (f.contentDocument) collect(f.contentDocument);
      } catch (_) {}
    }
  }
  collect(document);
  return {
    ok: true,
    title: document.title || "",
    url: location.href || "",
    text: parts.join("\n\n").slice(0, maxChars),
  };
}

function pageLocateFn(uidRaw, selectorRaw, textRaw, preferInputs) {
  const uid = (uidRaw || "").trim();
  const selector = (selectorRaw || "").trim();
  const query = (textRaw || "").trim().toLowerCase();

  function computeOffset(el) {
    let win = el.ownerDocument ? el.ownerDocument.defaultView : window;
    let offX = 0;
    let offY = 0;
    while (win && win !== window) {
      try {
        const fe = win.frameElement;
        if (!fe) break;
        const r = fe.getBoundingClientRect();
        const st = fe.ownerDocument.defaultView.getComputedStyle(fe);
        offX += r.left + (parseFloat(st.borderLeftWidth) || 0);
        offY += r.top + (parseFloat(st.borderTopWidth) || 0);
        win = win.parent;
      } catch (_) {
        break;
      }
    }
    return { offX, offY };
  }

  function findInRoots(matcher) {
    const queue = [document];
    const visited = new Set();
    while (queue.length > 0) {
      const root = queue.shift();
      if (!root || visited.has(root)) continue;
      visited.add(root);
      const found = matcher(root);
      if (found) return found;
      const all = root.querySelectorAll ? root.querySelectorAll("*") : [];
      for (let i = 0; i < all.length; i++) {
        const n = all[i];
        if (n.shadowRoot) queue.push(n.shadowRoot);
        if (n.tagName === "IFRAME") {
          try {
            if (n.contentDocument) queue.push(n.contentDocument);
          } catch (_) {}
        }
      }
    }
    return null;
  }

  let el = null;
  if (uid) {
    if (window.__helixElements && window.__helixElements[uid]?.el?.isConnected) {
      el = window.__helixElements[uid].el;
    } else {
      el = findInRoots((r) =>
        r.querySelector ? r.querySelector(`[data-helix-uid="${CSS.escape(uid)}"]`) : null
      );
    }
  } else if (selector) {
    el = findInRoots((r) => {
      try {
        return r.querySelector ? r.querySelector(selector) : null;
      } catch (_) {
        return null;
      }
    });
  } else if (query) {
    let best = null;
    let bestScore = -1;
    const candidatesSelector = preferInputs
      ? 'input, textarea, select, [contenteditable="true"], [contenteditable=""], [role="textbox"], [role="combobox"], [role="searchbox"]'
      : 'a, button, input, textarea, select, summary, canvas, [draggable="true"], [role="button"], [role="link"], [role="tab"], [role="menuitem"], [role="option"], [role="checkbox"], [role="radio"], [role="switch"], [role="treeitem"], [ng-click], [onclick], [data-action], [data-testid], [tabindex]';
    findInRoots((root) => {
      const list = root.querySelectorAll ? root.querySelectorAll(candidatesSelector) : [];
      const doc = root.ownerDocument || root;
      const win = doc.defaultView || window;
      for (let i = 0; i < list.length; i++) {
        const n = list[i];
        const r = n.getBoundingClientRect();
        if (r.width < 2 || r.height < 2) continue;
        let st;
        try {
          st = win.getComputedStyle(n);
        } catch (_) {
          continue;
        }
        if (st.display === "none" || st.visibility === "hidden") continue;
        let lbl = (
          n.getAttribute("aria-label") ||
          n.getAttribute("placeholder") ||
          n.getAttribute("title") ||
          n.getAttribute("data-testid") ||
          n.getAttribute("name") ||
          n.innerText ||
          n.textContent ||
          ""
        )
          .replace(/\s+/g, " ")
          .trim()
          .toLowerCase();
        if (!lbl && n.id && doc.querySelector) {
          try {
            const l = doc.querySelector(`label[for="${CSS.escape(n.id)}"]`);
            if (l) lbl = (l.innerText || l.textContent || "").replace(/\s+/g, " ").trim().toLowerCase();
          } catch (_) {}
        }
        if (!lbl) continue;
        let score = -1;
        if (lbl === query) score = 100;
        else if (lbl.startsWith(query)) score = 70;
        else if (lbl.includes(query)) score = 40;
        if (score > bestScore) {
          bestScore = score;
          best = n;
        }
      }
      return null;
    });
    el = best;
  } else if (preferInputs) {
    el = document.activeElement;
    if (el && el.tagName === "IFRAME") {
      try {
        el = el.contentDocument.activeElement;
      } catch (_) {}
    }
  }

  if (!el || el === document.body || el === document.documentElement) {
    return { ok: false, error: "element_not_found" };
  }

  try {
    el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
  } catch (_) {}
  const rect = el.getBoundingClientRect();
  const off = computeOffset(el);
  return {
    ok: true,
    x: off.offX + rect.left + rect.width / 2,
    y: off.offY + rect.top + rect.height / 2,
    tag: (el.tagName || "").toLowerCase(),
    type: el.tagName === "INPUT" ? (el.type || "text").toLowerCase() : "",
    contenteditable: !!el.isContentEditable,
    text: (el.getAttribute("aria-label") || el.innerText || el.value || el.placeholder || "")
      .replace(/\s+/g, " ")
      .trim()
      .slice(0, 120),
    uid: el.getAttribute ? el.getAttribute("data-helix-uid") || "" : "",
  };
}

function pageSelectOptionFn(uid, selector, wantText) {
  const want = (wantText || "").toString();
  const wantLower = want.toLowerCase();
  let el = uid && window.__helixElements?.[uid]?.el ? window.__helixElements[uid].el : null;
  if (!el && selector) el = document.querySelector(selector);
  if (!el) return { ok: false, error: "select_not_found" };
  const opts = Array.from(el.options || []);
  const pick =
    opts.find((o) => o.value === want || (o.text || "").trim() === want) ||
    opts.find(
      (o) => o.value.toLowerCase() === wantLower || (o.text || "").trim().toLowerCase() === wantLower
    ) ||
    opts.find((o) => (o.text || "").toLowerCase().includes(wantLower));
  if (!pick) return { ok: false, error: "option_not_found", options: opts.map((o) => o.text) };
  el.value = pick.value;
  el.dispatchEvent(new Event("input", { bubbles: true }));
  el.dispatchEvent(new Event("change", { bubbles: true }));
  return { ok: true, value: pick.value, text: pick.text };
}

function pageScrollFn(uid, selector, dir, dx, dy) {
  let target = null;
  if (uid && window.__helixElements?.[uid]?.el?.isConnected) {
    target = window.__helixElements[uid].el;
  } else if (selector) {
    target = document.querySelector(selector);
  }
  if (target) {
    const scrollable = target.scrollHeight > target.clientHeight + 2 || target.scrollWidth > target.clientWidth + 2;
    if (!scrollable && !dir && dx === 0 && dy === 0) {
      target.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
      return { ok: true, scrolled_into_view: true };
    }
    if (dir === "top") target.scrollTop = 0;
    else if (dir === "bottom") target.scrollTop = target.scrollHeight;
    else target.scrollBy(dx, dy);
    return {
      ok: true,
      x: Math.round(target.scrollLeft),
      y: Math.round(target.scrollTop),
      max_y: Math.max(0, Math.round(target.scrollHeight - target.clientHeight)),
    };
  }
  if (dir === "top") window.scrollTo(0, 0);
  else if (dir === "bottom") window.scrollTo(0, document.documentElement.scrollHeight);
  else window.scrollBy(dx, dy);
  return {
    ok: true,
    x: Math.round(window.scrollX || 0),
    y: Math.round(window.scrollY || 0),
    max_y: Math.max(0, Math.round((document.documentElement.scrollHeight || 0) - (window.innerHeight || 0))),
  };
}

function pageCheckConditionFn(wantText, wantSel, wantUrl) {
  if (wantUrl && !(location.href || "").toLowerCase().includes(wantUrl)) return false;
  if (wantSel) {
    try {
      if (!document.querySelector(wantSel)) return false;
    } catch (_) {
      return false;
    }
  }
  if (wantText && !((document.body ? document.body.innerText : "") || "").toLowerCase().includes(wantText)) {
    return false;
  }
  return true;
}

async function execInTab(tabId, func, args = []) {
  const results = await chrome.scripting.executeScript({
    target: { tabId },
    func,
    args,
  });
  return results?.[0]?.result;
}

// ------------------------------------------------------------------ Input helpers

function resolveKeySpec(raw) {
  const t = (raw || "").trim();
  switch (t.toLowerCase()) {
    case "enter":
    case "return":
      return { key: "Enter", code: "Enter", vk: 13, text: "\r" };
    case "tab":
      return { key: "Tab", code: "Tab", vk: 9, text: null };
    case "escape":
    case "esc":
      return { key: "Escape", code: "Escape", vk: 27, text: null };
    case "backspace":
      return { key: "Backspace", code: "Backspace", vk: 8, text: null };
    case "delete":
    case "del":
      return { key: "Delete", code: "Delete", vk: 46, text: null };
    case "space":
    case " ":
      return { key: " ", code: "Space", vk: 32, text: " " };
    case "arrowup":
    case "up":
      return { key: "ArrowUp", code: "ArrowUp", vk: 38, text: null };
    case "arrowdown":
    case "down":
      return { key: "ArrowDown", code: "ArrowDown", vk: 40, text: null };
    case "arrowleft":
    case "left":
      return { key: "ArrowLeft", code: "ArrowLeft", vk: 37, text: null };
    case "arrowright":
    case "right":
      return { key: "ArrowRight", code: "ArrowRight", vk: 39, text: null };
    case "home":
      return { key: "Home", code: "Home", vk: 36, text: null };
    case "end":
      return { key: "End", code: "End", vk: 35, text: null };
    case "pageup":
      return { key: "PageUp", code: "PageUp", vk: 33, text: null };
    case "pagedown":
      return { key: "PageDown", code: "PageDown", vk: 34, text: null };
    default:
      if (t.length === 1) {
        const up = t.toUpperCase();
        const isAlpha = /^[A-Z]$/.test(up);
        const isDigit = /^[0-9]$/.test(t);
        return {
          key: t,
          code: isAlpha ? `Key${up}` : isDigit ? `Digit${t}` : t,
          vk: isAlpha || isDigit ? up.charCodeAt(0) : 0,
          text: t,
        };
      }
      return { key: t, code: t, vk: 0, text: null };
  }
}

async function dispatchMouseClick(tabId, x, y, button = "left", doubleClick = false) {
  const btn = button === "right" ? "right" : button === "middle" ? "middle" : "left";
  const mask = btn === "right" ? 2 : btn === "middle" ? 4 : 1;
  await cdpCommand(tabId, "Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
  const count = doubleClick ? 2 : 1;
  for (let i = 1; i <= count; i++) {
    await cdpCommand(tabId, "Input.dispatchMouseEvent", {
      type: "mousePressed",
      x,
      y,
      button: btn,
      buttons: mask,
      clickCount: i,
    });
    await cdpCommand(tabId, "Input.dispatchMouseEvent", {
      type: "mouseReleased",
      x,
      y,
      button: btn,
      buttons: 0,
      clickCount: i,
    });
  }
}

async function dispatchMouseDrag(tabId, x1, y1, x2, y2, steps = 12) {
  const n = Math.max(3, Math.min(40, Number(steps) || 12));
  await cdpCommand(tabId, "Input.dispatchMouseEvent", { type: "mouseMoved", x: x1, y: y1 });
  await sleep(20);
  await cdpCommand(tabId, "Input.dispatchMouseEvent", {
    type: "mousePressed",
    x: x1,
    y: y1,
    button: "left",
    buttons: 1,
    clickCount: 1,
  });
  await sleep(35);
  for (let i = 1; i <= n; i++) {
    const t = i / n;
    const cx = x1 + (x2 - x1) * t;
    const cy = y1 + (y2 - y1) * t;
    await cdpCommand(tabId, "Input.dispatchMouseEvent", {
      type: "mouseMoved",
      x: cx,
      y: cy,
      button: "left",
      buttons: 1,
    });
    await sleep(10);
  }
  await sleep(25);
  await cdpCommand(tabId, "Input.dispatchMouseEvent", {
    type: "mouseReleased",
    x: x2,
    y: y2,
    button: "left",
    buttons: 0,
    clickCount: 1,
  });
  await sleep(60);
}

async function dispatchKeyPress(tabId, keyName, { ctrl = false, shift = false, alt = false, meta = false } = {}) {
  const spec = resolveKeySpec(keyName);
  let modifiers = 0;
  if (alt) modifiers |= 1;
  if (ctrl) modifiers |= 2;
  if (meta) modifiers |= 4;
  if (shift) modifiers |= 8;

  const emitText = !(ctrl || alt || meta) && spec.text !== null;
  const down = {
    type: emitText ? "keyDown" : "rawKeyDown",
    key: spec.key,
    code: spec.code,
    windowsVirtualKeyCode: spec.vk,
    nativeVirtualKeyCode: spec.vk,
    modifiers,
  };
  if (emitText) {
    down.text = spec.text;
    down.unmodifiedText = spec.text;
  }
  await cdpCommand(tabId, "Input.dispatchKeyEvent", down);
  await cdpCommand(tabId, "Input.dispatchKeyEvent", {
    type: "keyUp",
    key: spec.key,
    code: spec.code,
    windowsVirtualKeyCode: spec.vk,
    nativeVirtualKeyCode: spec.vk,
    modifiers,
  });
}

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

async function resolvePoint(tabId, prefix, params) {
  const xKey = `${prefix}x`;
  const yKey = `${prefix}y`;
  if (typeof params[xKey] === "number" && typeof params[yKey] === "number") {
    return { ok: true, x: params[xKey], y: params[yKey] };
  }
  const uid = params[`${prefix}uid`] || "";
  const selector = params[`${prefix}selector`] || "";
  const text = params[`${prefix}text`] || "";
  if (!uid && !selector && !text) {
    return { ok: false, error: `missing_${prefix}target` };
  }
  return await execInTab(tabId, pageLocateFn, [uid, selector, text, false]);
}

// ------------------------------------------------------------------ Action Dispatcher

async function dispatchAction(action, params, pinnedTab = null) {
  const getTab = async () => {
    if (pinnedTab && !hasTabSelector(params)) return pinnedTab;
    return await resolveTab(params);
  };

  switch (action) {
    case "tabs": {
      const tabs = await listAllTabs();
      return {
        ok: true,
        transport: "chrome_extension",
        tab_count: tabs.length,
        tabs: tabs.map((t, i) => ({
          index: i,
          target_id: String(t.id),
          title: t.title || "",
          url: t.url || "",
          active: activeTabId === t.id || (activeTabId === null && !!t.active),
        })),
      };
    }

    case "focus": {
      const tab = await getTab();
      await chrome.tabs.update(tab.id, { active: true });
      if (typeof tab.windowId === "number") {
        await chrome.windows.update(tab.windowId, { focused: true }).catch(() => {});
      }
      return { ok: true, target_id: String(tab.id), title: tab.title || "", url: tab.url || "" };
    }

    case "open": {
      let url = (params.url || "").trim();
      if (!url) return { ok: false, error: "missing_url" };
      if (!url.includes("://")) url = "https://" + url;
      const created = await chrome.tabs.create({ url, active: true });
      activeTabId = created.id;
      if (typeof created.windowId === "number") {
        await chrome.windows.update(created.windowId, { focused: true }).catch(() => {});
      }
      const waitMs = Math.min(Number(params.wait_ms ?? 1000), 8000);
      if (waitMs > 0) await sleep(waitMs);
      const updated = await chrome.tabs.get(created.id).catch(() => created);
      return {
        ok: true,
        target_id: String(updated.id),
        title: updated.title || "",
        url: updated.url || url,
      };
    }

    case "close_tab": {
      const tab = await getTab();
      await chrome.tabs.remove(tab.id);
      if (activeTabId === tab.id) activeTabId = null;
      return { ok: true, closed_target_id: String(tab.id), title: tab.title || "", url: tab.url || "" };
    }

    case "navigate": {
      const tab = await getTab();
      const act = params.action || "";
      if (act === "back") {
        await chrome.tabs.goBack(tab.id);
      } else if (act === "forward") {
        await chrome.tabs.goForward(tab.id);
      } else if (act === "reload") {
        await chrome.tabs.reload(tab.id);
      } else {
        let url = (params.url || "").trim();
        if (!url) return { ok: false, error: "missing_url_or_action" };
        if (!url.includes("://")) url = "https://" + url;
        await chrome.tabs.update(tab.id, { url });
      }
      const deadline = Date.now() + 6000;
      await sleep(250);
      while (Date.now() < deadline) {
        const cur = await chrome.tabs.get(tab.id).catch(() => null);
        if (!cur || cur.status === "complete") break;
        await sleep(200);
      }
      const updated = await chrome.tabs.get(tab.id).catch(() => tab);
      return { ok: true, target_id: String(updated.id), title: updated.title || "", url: updated.url || "" };
    }

    case "snapshot": {
      const tab = await getTab();
      const filter = params.filter || "";
      const viewportOnly = !!params.viewport_only;
      const maxElements = Math.max(10, Math.min(400, Number(params.max_elements || 160)));
      const textChars = Math.max(0, Math.min(16000, Number(params.text_chars ?? 2200)));
      const compactMode = params.compact !== false;
      const snap = await execInTab(tab.id, pageSnapshotFn, [
        filter,
        viewportOnly,
        maxElements,
        textChars,
        compactMode,
      ]);
      if (!snap) return { ok: false, error: "snapshot_failed" };
      snap.target_id = String(tab.id);
      return snap;
    }

    case "read": {
      const tab = await getTab();
      const maxChars = Math.max(500, Math.min(40000, Number(params.max_chars || 16000)));
      const res = await execInTab(tab.id, pageReadFn, [maxChars]);
      if (!res) return { ok: false, error: "read_failed" };
      res.target_id = String(tab.id);
      return res;
    }

    case "click": {
      const tab = await getTab();
      const button = params.button || "left";
      const doubleClick = !!params.double_click;
      let x, y, info;
      if (typeof params.x === "number" && typeof params.y === "number") {
        x = params.x;
        y = params.y;
        info = { x, y };
      } else {
        if (!params.uid && !params.selector && !params.text) {
          return { ok: false, error: "missing_click_target: provide uid, selector, text, or x+y" };
        }
        const loc = await execInTab(tab.id, pageLocateFn, [
          params.uid || "",
          params.selector || "",
          params.text || "",
          false,
        ]);
        if (!loc || !loc.ok) return { ok: false, error: loc?.error || "element_not_found" };
        x = loc.x;
        y = loc.y;
        info = loc;
        await sleep(20);
      }
      await dispatchMouseClick(tab.id, x, y, button, doubleClick);
      await sleep(45);
      const updated = pinnedTab ? tab : await chrome.tabs.get(tab.id).catch(() => tab);
      return {
        ok: true,
        target_id: String(tab.id),
        clicked: info,
        title: updated.title || "",
        url: updated.url || "",
      };
    }

    case "drag": {
      const tab = await getTab();
      const from = await resolvePoint(tab.id, "from_", params);
      if (!from || !from.ok) {
        return { ok: false, error: from?.error || "drag_start_not_found" };
      }
      let toX, toY;
      if (typeof params.dx === "number" || typeof params.dy === "number") {
        toX = from.x + Number(params.dx || 0);
        toY = from.y + Number(params.dy || 0);
      } else {
        const to = await resolvePoint(tab.id, "to_", params);
        if (!to || !to.ok) {
          return { ok: false, error: to?.error || "drag_end_not_found" };
        }
        toX = to.x;
        toY = to.y;
      }
      await dispatchMouseDrag(tab.id, from.x, from.y, toX, toY, params.steps || 12);
      return {
        ok: true,
        target_id: String(tab.id),
        from: { x: Math.round(from.x), y: Math.round(from.y) },
        to: { x: Math.round(toX), y: Math.round(toY) },
      };
    }

    case "fill": {
      const tab = await getTab();
      const text = (params.text ?? "").toString();
      const clear = params.clear !== false;
      const submit = !!params.submit;
      const loc = await execInTab(tab.id, pageLocateFn, [
        params.uid || "",
        params.selector || "",
        params.label || "",
        true,
      ]);
      if (!loc || !loc.ok) return { ok: false, error: loc?.error || "input_not_found" };
      if (loc.tag === "select") {
        return await execInTab(tab.id, pageSelectOptionFn, [
          params.uid || loc.uid || "",
          params.selector || "",
          text,
        ]);
      }
      await sleep(20);
      await dispatchMouseClick(tab.id, loc.x, loc.y, "left", false);
      await sleep(40);
      if (clear) {
        const isMac = navigator.userAgent.includes("Mac");
        await dispatchKeyPress(tab.id, "a", { ctrl: !isMac, meta: isMac });
        await dispatchKeyPress(tab.id, "Backspace");
        await sleep(15);
      }
      if (text.length > 0) {
        await cdpCommand(tab.id, "Input.insertText", { text });
      }
      if (submit) {
        await sleep(25);
        await dispatchKeyPress(tab.id, "Enter");
      }
      return {
        ok: true,
        target_id: String(tab.id),
        filled: { tag: loc.tag, uid: loc.uid || "", chars: text.length, cleared: clear, submitted: submit },
      };
    }

    case "press_key": {
      const tab = await getTab();
      const key = (params.key || "").trim();
      if (!key) return { ok: false, error: "missing_key" };
      await dispatchKeyPress(tab.id, key, {
        ctrl: !!params.ctrl,
        shift: !!params.shift,
        alt: !!params.alt,
        meta: !!params.meta,
      });
      return { ok: true, target_id: String(tab.id), key };
    }

    case "hover": {
      const tab = await getTab();
      let x, y;
      if (typeof params.x === "number" && typeof params.y === "number") {
        x = params.x;
        y = params.y;
      } else {
        const loc = await execInTab(tab.id, pageLocateFn, [
          params.uid || "",
          params.selector || "",
          params.text || "",
          false,
        ]);
        if (!loc || !loc.ok) return { ok: false, error: "element_not_found" };
        x = loc.x;
        y = loc.y;
      }
      await cdpCommand(tab.id, "Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
      return { ok: true, target_id: String(tab.id), x, y };
    }

    case "scroll": {
      const tab = await getTab();
      const dir = params.direction || "";
      const dx = Number(params.dx || 0);
      const dy = params.dy !== undefined ? Number(params.dy) : dir === "up" ? -650 : dir === "down" ? 650 : 0;
      return await execInTab(tab.id, pageScrollFn, [params.uid || "", params.selector || "", dir, dx, dy]);
    }

    case "wait": {
      const tab = await getTab();
      if (typeof params.ms === "number") {
        const capped = Math.min(params.ms, 10_000);
        await sleep(capped);
        return { ok: true, waited_ms: capped };
      }
      const wantText = (params.text || "").trim().toLowerCase();
      const wantSel = (params.selector || "").trim();
      const wantUrl = (params.url_match || "").trim().toLowerCase();
      if (!wantText && !wantSel && !wantUrl) {
        await sleep(600);
        return { ok: true, waited_ms: 600 };
      }
      const timeoutMs = Math.max(300, Math.min(15_000, Number(params.timeout_ms || 8000)));
      const start = Date.now();
      while (Date.now() - start < timeoutMs) {
        const matched = await execInTab(tab.id, pageCheckConditionFn, [wantText, wantSel, wantUrl]).catch(
          () => false
        );
        if (matched) return { ok: true, matched: true, elapsed_ms: Date.now() - start };
        await sleep(200);
      }
      return { ok: false, error: "wait_timeout", elapsed_ms: Date.now() - start };
    }

    case "screenshot": {
      const tab = await getTab();
      const fmt = params.format === "png" ? "png" : "jpeg";
      const annotate = !!params.annotate;
      let annotatedSnap = null;
      try {
        if (annotate) {
          annotatedSnap = await execInTab(tab.id, pageSnapshotFn, ["", true, 160, 0, true]).catch(() => null);
          await execInTab(tab.id, pageOverlaySetFn, [true]).catch(() => {});
          await sleep(50);
        }

        if (params.full_page) {
          const res = await cdpCommand(tab.id, "Page.captureScreenshot", {
            format: fmt,
            quality: fmt === "jpeg" ? 76 : undefined,
            captureBeyondViewport: true,
          });
          const out = {
            ok: true,
            target_id: String(tab.id),
            title: tab.title || "",
            url: tab.url || "",
            format: fmt,
            annotated: annotate,
            data: res.data,
          };
          if (annotatedSnap?.elements_compact) out.elements_compact = annotatedSnap.elements_compact;
          return out;
        }

        // Viewport screenshot via native chrome.tabs.captureVisibleTab (zero debugger banner!)
        await chrome.tabs.update(tab.id, { active: true });
        await sleep(45);
        const dataUrl = await chrome.tabs.captureVisibleTab(tab.windowId, {
          format: fmt,
          quality: fmt === "jpeg" ? 76 : undefined,
        });
        const comma = dataUrl.indexOf(",");
        const b64 = comma >= 0 ? dataUrl.slice(comma + 1) : dataUrl;
        const out = {
          ok: true,
          target_id: String(tab.id),
          title: tab.title || "",
          url: tab.url || "",
          format: fmt,
          annotated: annotate,
          data: b64,
        };
        if (annotatedSnap?.elements_compact) out.elements_compact = annotatedSnap.elements_compact;
        return out;
      } finally {
        if (annotate) {
          await execInTab(tab.id, pageOverlaySetFn, [false]).catch(() => {});
        }
      }
    }

    case "eval": {
      const tab = await getTab();
      const expr = (params.expression || "").trim();
      if (!expr) return { ok: false, error: "missing_expression" };
      const res = await cdpCommand(tab.id, "Runtime.evaluate", {
        expression: expr,
        returnByValue: true,
        awaitPromise: true,
        userGesture: true,
      });
      if (res.exceptionDetails) {
        const desc = res.exceptionDetails.exception?.description || res.exceptionDetails.text || "js_exception";
        return { ok: false, error: `js_exception:${desc}` };
      }
      return { ok: true, target_id: String(tab.id), value: res.result?.value ?? null };
    }

    case "console": {
      const tab = await getTab();
      if (params.attach) {
        await ensureDebugger(tab.id);
      }
      const level = (params.level || "all").toLowerCase();
      const raw = consoleBuffers.get(tab.id) || [];
      const filtered =
        level === "error"
          ? raw.filter((e) => e.level === "error" || e.level === "exception")
          : level === "warning"
            ? raw.filter((e) => e.level === "warning" || e.level === "error" || e.level === "exception")
            : raw;
      const entries = filtered.slice(-50);
      if (params.clear) {
        consoleBuffers.set(tab.id, []);
      }
      return {
        ok: true,
        target_id: String(tab.id),
        attached: attachedTabs.has(tab.id),
        count: entries.length,
        entries,
      };
    }

    case "batch": {
      const steps = Array.isArray(params.steps) ? params.steps : [];
      if (!steps.length) return { ok: false, error: "missing_steps" };
      if (steps.length > MAX_BATCH_STEPS) {
        return { ok: false, error: `too_many_steps:max_${MAX_BATCH_STEPS}` };
      }
      const stopOnError = params.stop_on_error !== false;
      const tab = await getTab();
      const results = [];
      let allOk = true;

      for (let i = 0; i < steps.length; i++) {
        const st = steps[i] || {};
        const act = (st.action || "").trim();
        if (!act || act === "batch" || act === "screenshot") {
          const err = { step: i, action: act, ok: false, error: "unsupported_batch_action" };
          results.push(err);
          allOk = false;
          if (stopOnError) break;
          continue;
        }
        let res;
        try {
          res = await dispatchAction(act, st, tab);
        } catch (err) {
          res = { ok: false, error: String(err && err.message ? err.message : err) };
        }
        results.push({ step: i, action: act, ...res });
        if (!res || res.ok === false) {
          allOk = false;
          if (stopOnError) break;
        }
      }

      const out = {
        ok: allOk,
        target_id: String(tab.id),
        completed: results.length,
        total: steps.length,
        results,
      };
      if (params.final_snapshot) {
        const vp = params.snapshot_viewport_only !== false;
        out.snapshot = await execInTab(tab.id, pageSnapshotFn, ["", vp, 140, 1600, true]).catch(() => null);
      }
      return out;
    }

    default:
      return { ok: false, error: `unknown_action:${action}` };
  }
}

// ------------------------------------------------------------------ Lifecycle & Popup Messages

chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
  if (msg?.type === "get_status") {
    loadSettings().then((settings) => {
      sendResponse({
        connected,
        port: settings.port,
        hasToken: Boolean(settings.token),
        version: EXT_VERSION,
        activeTabId,
      });
    });
    return true;
  }
  if (msg?.type === "reconnect") {
    if (ws) {
      try {
        ws.close();
      } catch (_) {}
      ws = null;
    }
    connect().then(() => sendResponse({ ok: true }));
    return true;
  }
  return false;
});

chrome.alarms.onAlarm.addListener((alarm) => {
  if (alarm.name === KEEPALIVE_ALARM) {
    connect();
  }
});

function boot() {
  chrome.alarms.create(KEEPALIVE_ALARM, { periodInMinutes: 0.5 });
  connect();
}

chrome.runtime.onInstalled.addListener(boot);
chrome.runtime.onStartup.addListener(boot);
boot();
