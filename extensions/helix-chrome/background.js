// Helix Browser Bridge (Manifest V3 Service Worker)
// Maintains a persistent local WebSocket to Helix (/ws/chrome) with zero
// external remote-debugging approval popups across Chrome and Helix restarts.

const EXT_VERSION = "1.0.0";
const DEFAULT_PORT = 7700;
const KEEPALIVE_ALARM = "helix-bridge-keepalive";
const DEBUGGER_IDLE_MS = 60_000;

let ws = null;
let connected = false;
let pingTimer = null;
let reconnectTimer = null;
let activeTabId = null;

// Track tabs where chrome.debugger is attached + idle auto-detach timers
const attachedTabs = new Map(); // tabId -> timeoutId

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

function scheduleReconnect(delayMs = 3000) {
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
    scheduleReconnect(4000);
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
    scheduleReconnect(3000);
  };
}

function sendFrame(obj) {
  if (ws && ws.readyState === WebSocket.OPEN) {
    ws.send(JSON.stringify(obj));
  }
}

// ------------------------------------------------------------------ Debugger helper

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

function pageSnapshotFn(filterStr, viewportOnly, maxElements, textChars) {
  const filter = (filterStr || "").trim().toLowerCase();
  const vw = window.innerWidth || 1280;
  const vh = window.innerHeight || 800;

  window.__helixElements = Object.create(null);
  let counter = 0;
  const elements = [];
  const textParts = [];
  const seen = new Set();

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
    if (aria && aria.trim()) return cleanText(aria, 120);
    const labelledBy = el.getAttribute && el.getAttribute("aria-labelledby");
    if (labelledBy && doc) {
      const txt = labelledBy
        .split(/\s+/)
        .map((id) => {
          const n = doc.getElementById(id);
          return n ? n.innerText || n.textContent || "" : "";
        })
        .join(" ");
      if (txt.trim()) return cleanText(txt, 120);
    }
    if (el.id && doc) {
      try {
        const lbl = doc.querySelector('label[for="' + CSS.escape(el.id) + '"]');
        if (lbl) {
          const t = cleanText(lbl.innerText || lbl.textContent, 120);
          if (t) return t;
        }
      } catch (_) {}
    }
    const wrapLabel = el.closest ? el.closest("label") : null;
    if (wrapLabel && wrapLabel !== el) {
      const t = cleanText(wrapLabel.innerText || wrapLabel.textContent, 120);
      if (t) return t;
    }
    const ph = el.getAttribute && el.getAttribute("placeholder");
    if (ph && ph.trim()) return cleanText(ph, 120);
    const title = el.getAttribute && el.getAttribute("title");
    if (title && title.trim()) return cleanText(title, 120);
    const alt = el.getAttribute && el.getAttribute("alt");
    if (alt && alt.trim()) return cleanText(alt, 120);
    return cleanText(el.innerText || el.textContent || "", 120);
  }

  function isInteractive(el, win) {
    const tag = el.tagName;
    if (!tag) return false;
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
    const role = (el.getAttribute("role") || "").toLowerCase();
    if (INTERACTIVE_ROLES.has(role)) return true;
    if (el.isContentEditable) {
      const parentEditable = el.parentElement && el.parentElement.isContentEditable;
      return !parentEditable;
    }
    if (el.hasAttribute("ng-click") || el.hasAttribute("data-action") || el.hasAttribute("onclick")) {
      return true;
    }
    const tabIdx = el.getAttribute("tabindex");
    if (tabIdx !== null && tabIdx !== "-1") return true;
    try {
      const st = win.getComputedStyle(el);
      if (st.cursor === "pointer" && el.children.length <= 3) {
        const t = cleanText(el.innerText || el.textContent, 120);
        if (t.length > 0 && t.length <= 100) return true;
      }
    } catch (_) {}
    return false;
  }

  function walkRoot(root, doc, win, offX, offY) {
    if (!root || elements.length >= maxElements) return;
    if (root === doc && doc.body) {
      const bodyTxt = cleanText(doc.body.innerText || "", textChars);
      if (bodyTxt) textParts.push(bodyTxt);
    }
    const all = root.querySelectorAll ? root.querySelectorAll("*") : [];
    for (let i = 0; i < all.length; i++) {
      if (elements.length >= maxElements) break;
      const el = all[i];
      if (seen.has(el)) continue;
      seen.add(el);

      if (el.shadowRoot) walkRoot(el.shadowRoot, doc, win, offX, offY);
      if (el.tagName === "IFRAME") {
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
      let st;
      try {
        st = win.getComputedStyle(el);
      } catch (_) {
        continue;
      }
      if (st.display === "none" || st.visibility === "hidden" || parseFloat(st.opacity) === 0) {
        continue;
      }
      const r = el.getBoundingClientRect();
      if (r.width < 2 || r.height < 2) continue;

      const vx = Math.round(offX + r.left);
      const vy = Math.round(offY + r.top);
      const rw = Math.round(r.width);
      const rh = Math.round(r.height);
      const inVp = vx + rw > 0 && vx < vw && vy + rh > 0 && vy < vh;
      if (viewportOnly && !inVp) continue;

      const tag = el.tagName.toLowerCase();
      const role = (el.getAttribute("role") || "").toLowerCase();
      const inputType = tag === "input" ? (el.type || "text").toLowerCase() : "";
      const label = getLabel(el, doc);
      let value = "";
      if (tag === "input" || tag === "textarea") {
        value = inputType === "password" ? (el.value ? "••••" : "") : cleanText(el.value, 160);
      } else if (tag === "select") {
        const opt = el.options && el.selectedIndex >= 0 ? el.options[el.selectedIndex] : null;
        value = opt ? cleanText(opt.text || opt.value, 120) : "";
      } else if (el.isContentEditable) {
        value = cleanText(el.innerText || el.textContent, 160);
      }

      if (filter) {
        const hay = `${tag} ${role} ${inputType} ${label} ${value} ${el.id || ""} ${el.name || ""}`.toLowerCase();
        if (!hay.includes(filter)) continue;
      }

      counter += 1;
      const uid = "h" + counter;
      try {
        el.setAttribute("data-helix-uid", uid);
      } catch (_) {}
      window.__helixElements[uid] = { el, offX, offY, doc, win };

      const item = { uid, tag, label, rect: { x: vx, y: vy, w: rw, h: rh }, in_viewport: inVp };
      if (role) item.role = role;
      if (inputType) item.type = inputType;
      if (value) item.value = value;
      if (el.isContentEditable) item.contenteditable = true;
      if (el.disabled || el.getAttribute("aria-disabled") === "true") item.disabled = true;
      if (typeof el.checked === "boolean" && (inputType === "checkbox" || inputType === "radio")) {
        item.checked = el.checked;
      }
      if (tag === "a" && el.href) item.href = String(el.href).slice(0, 180);
      if (tag === "select" && el.options) {
        item.options = Array.from(el.options)
          .slice(0, 25)
          .map((o) => cleanText(o.text || o.value, 80));
      }
      elements.push(item);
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

  return {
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
    elements,
    text_excerpt: textParts.join("\n\n").slice(0, textChars),
  };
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
      : 'a, button, input, textarea, select, summary, [role="button"], [role="link"], [role="tab"], [role="menuitem"], [role="option"], [role="checkbox"], [role="radio"], [role="switch"], [role="treeitem"], [ng-click], [onclick], [data-action], [tabindex]';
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

function pageScrollFn(selector, dir, dx, dy) {
  const target = selector ? document.querySelector(selector) : null;
  if (target) {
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

// ------------------------------------------------------------------ Action Dispatcher

async function dispatchAction(action, params) {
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
      const tab = await resolveTab(params);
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
      const waitMs = Math.min(Number(params.wait_ms ?? 1200), 8000);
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
      const tab = await resolveTab(params);
      await chrome.tabs.remove(tab.id);
      if (activeTabId === tab.id) activeTabId = null;
      return { ok: true, closed_target_id: String(tab.id), title: tab.title || "", url: tab.url || "" };
    }

    case "navigate": {
      const tab = await resolveTab(params);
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
      await sleep(350);
      while (Date.now() < deadline) {
        const cur = await chrome.tabs.get(tab.id).catch(() => null);
        if (!cur || cur.status === "complete") break;
        await sleep(250);
      }
      const updated = await chrome.tabs.get(tab.id).catch(() => tab);
      return { ok: true, target_id: String(updated.id), title: updated.title || "", url: updated.url || "" };
    }

    case "snapshot": {
      const tab = await resolveTab(params);
      const filter = params.filter || "";
      const viewportOnly = !!params.viewport_only;
      const maxElements = Math.max(10, Math.min(400, Number(params.max_elements || 180)));
      const textChars = Math.max(500, Math.min(16000, Number(params.text_chars || 3500)));
      const snap = await execInTab(tab.id, pageSnapshotFn, [filter, viewportOnly, maxElements, textChars]);
      if (!snap) return { ok: false, error: "snapshot_failed" };
      snap.target_id = String(tab.id);
      return snap;
    }

    case "read": {
      const tab = await resolveTab(params);
      const maxChars = Math.max(500, Math.min(40000, Number(params.max_chars || 16000)));
      const res = await execInTab(tab.id, pageReadFn, [maxChars]);
      if (!res) return { ok: false, error: "read_failed" };
      res.target_id = String(tab.id);
      return res;
    }

    case "click": {
      const tab = await resolveTab(params);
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
        await sleep(35);
      }
      await dispatchMouseClick(tab.id, x, y, button, doubleClick);
      await sleep(80);
      const updated = await chrome.tabs.get(tab.id).catch(() => tab);
      return {
        ok: true,
        target_id: String(tab.id),
        clicked: info,
        title: updated.title || "",
        url: updated.url || "",
      };
    }

    case "fill": {
      const tab = await resolveTab(params);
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
      await sleep(35);
      await dispatchMouseClick(tab.id, loc.x, loc.y, "left", false);
      await sleep(60);
      if (clear) {
        const isMac = navigator.userAgent.includes("Mac");
        await dispatchKeyPress(tab.id, "a", { ctrl: !isMac, meta: isMac });
        await dispatchKeyPress(tab.id, "Backspace");
        await sleep(25);
      }
      if (text.length > 0) {
        await cdpCommand(tab.id, "Input.insertText", { text });
      }
      if (submit) {
        await sleep(30);
        await dispatchKeyPress(tab.id, "Enter");
      }
      return {
        ok: true,
        target_id: String(tab.id),
        filled: { tag: loc.tag, uid: loc.uid || "", chars: text.length, cleared: clear, submitted: submit },
      };
    }

    case "press_key": {
      const tab = await resolveTab(params);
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
      const tab = await resolveTab(params);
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
      const tab = await resolveTab(params);
      const dir = params.direction || "";
      const dx = Number(params.dx || 0);
      const dy = params.dy !== undefined ? Number(params.dy) : dir === "up" ? -650 : dir === "down" ? 650 : 0;
      return await execInTab(tab.id, pageScrollFn, [params.selector || "", dir, dx, dy]);
    }

    case "wait": {
      const tab = await resolveTab(params);
      if (typeof params.ms === "number") {
        const capped = Math.min(params.ms, 10_000);
        await sleep(capped);
        return { ok: true, waited_ms: capped };
      }
      const wantText = (params.text || "").trim().toLowerCase();
      const wantSel = (params.selector || "").trim();
      const wantUrl = (params.url_match || "").trim().toLowerCase();
      if (!wantText && !wantSel && !wantUrl) {
        await sleep(800);
        return { ok: true, waited_ms: 800 };
      }
      const timeoutMs = Math.max(300, Math.min(15_000, Number(params.timeout_ms || 8000)));
      const start = Date.now();
      while (Date.now() - start < timeoutMs) {
        const matched = await execInTab(tab.id, pageCheckConditionFn, [wantText, wantSel, wantUrl]).catch(
          () => false
        );
        if (matched) return { ok: true, matched: true, elapsed_ms: Date.now() - start };
        await sleep(250);
      }
      return { ok: false, error: "wait_timeout", elapsed_ms: Date.now() - start };
    }

    case "screenshot": {
      const tab = await resolveTab(params);
      const fmt = params.format === "png" ? "png" : "jpeg";
      if (params.full_page) {
        const res = await cdpCommand(tab.id, "Page.captureScreenshot", {
          format: fmt,
          quality: fmt === "jpeg" ? 78 : undefined,
          captureBeyondViewport: true,
        });
        return {
          ok: true,
          target_id: String(tab.id),
          title: tab.title || "",
          url: tab.url || "",
          format: fmt,
          data: res.data,
        };
      }
      // Viewport screenshot via native chrome.tabs.captureVisibleTab (zero debugger banner!)
      await chrome.tabs.update(tab.id, { active: true });
      await sleep(60);
      const dataUrl = await chrome.tabs.captureVisibleTab(tab.windowId, {
        format: fmt,
        quality: fmt === "jpeg" ? 78 : undefined,
      });
      const comma = dataUrl.indexOf(",");
      const b64 = comma >= 0 ? dataUrl.slice(comma + 1) : dataUrl;
      return {
        ok: true,
        target_id: String(tab.id),
        title: tab.title || "",
        url: tab.url || "",
        format: fmt,
        data: b64,
      };
    }

    case "eval": {
      const tab = await resolveTab(params);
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
