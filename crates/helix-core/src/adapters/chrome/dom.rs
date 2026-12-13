//! JavaScript DOM, Shadow DOM, and same-origin iframe snapshot and locator builders.

pub(super) fn build_snapshot_script(
    filter: &str,
    viewport_only: bool,
    max_elements: usize,
    text_chars: usize,
) -> String {
    let filter_js = serde_json::to_string(filter).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(function() {{
  const filter = ({filter_js}).trim().toLowerCase();
  const viewportOnly = {viewport_only};
  const maxElements = {max_elements};
  const textChars = {text_chars};
  const vw = window.innerWidth || 1280;
  const vh = window.innerHeight || 800;

  window.__helixElements = Object.create(null);
  let counter = 0;
  const elements = [];
  const textParts = [];
  const seen = new Set();

  const INTERACTIVE_ROLES = new Set([
    'button','link','tab','menuitem','menuitemcheckbox','menuitemradio',
    'option','checkbox','radio','switch','textbox','searchbox','combobox',
    'listbox','treeitem','gridcell','slider','spinbutton'
  ]);

  function cleanText(s, maxLen) {{
    if (!s) return '';
    return String(s).replace(/\s+/g, ' ').trim().slice(0, maxLen);
  }}

  function getLabel(el, doc) {{
    const aria = el.getAttribute && el.getAttribute('aria-label');
    if (aria && aria.trim()) return cleanText(aria, 120);
    const labelledBy = el.getAttribute && el.getAttribute('aria-labelledby');
    if (labelledBy && doc) {{
      const txt = labelledBy.split(/\s+/).map(id => {{
        const n = doc.getElementById(id);
        return n ? n.innerText || n.textContent || '' : '';
      }}).join(' ');
      if (txt.trim()) return cleanText(txt, 120);
    }}
    if (el.id && doc) {{
      try {{
        const lbl = doc.querySelector('label[for="' + CSS.escape(el.id) + '"]');
        if (lbl) {{
          const t = cleanText(lbl.innerText || lbl.textContent, 120);
          if (t) return t;
        }}
      }} catch (_) {{}}
    }}
    const wrapLabel = el.closest ? el.closest('label') : null;
    if (wrapLabel && wrapLabel !== el) {{
      const t = cleanText(wrapLabel.innerText || wrapLabel.textContent, 120);
      if (t) return t;
    }}
    const ph = el.getAttribute && el.getAttribute('placeholder');
    if (ph && ph.trim()) return cleanText(ph, 120);
    const title = el.getAttribute && el.getAttribute('title');
    if (title && title.trim()) return cleanText(title, 120);
    const alt = el.getAttribute && el.getAttribute('alt');
    if (alt && alt.trim()) return cleanText(alt, 120);
    return cleanText(el.innerText || el.textContent || '', 120);
  }}

  function isInteractive(el, win) {{
    const tag = el.tagName;
    if (!tag) return false;
    if (tag === 'A' || tag === 'BUTTON' || tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || tag === 'SUMMARY') {{
      if (tag === 'INPUT' && (el.type || '').toLowerCase() === 'hidden') return false;
      return true;
    }}
    const role = (el.getAttribute('role') || '').toLowerCase();
    if (INTERACTIVE_ROLES.has(role)) return true;
    if (el.isContentEditable) {{
      const parentEditable = el.parentElement && el.parentElement.isContentEditable;
      return !parentEditable;
    }}
    if (el.hasAttribute('ng-click') || el.hasAttribute('data-action') || el.hasAttribute('onclick')) return true;
    const tabIdx = el.getAttribute('tabindex');
    if (tabIdx !== null && tabIdx !== '-1') return true;
    try {{
      const st = win.getComputedStyle(el);
      if (st.cursor === 'pointer' && el.children.length <= 3) {{
        const t = cleanText(el.innerText || el.textContent, 120);
        if (t.length > 0 && t.length <= 100) return true;
      }}
    }} catch (_) {{}}
    return false;
  }}

  function walkRoot(root, doc, win, offX, offY) {{
    if (!root || elements.length >= maxElements) return;
    if (root === doc && doc.body) {{
      const bodyTxt = cleanText(doc.body.innerText || '', textChars);
      if (bodyTxt) textParts.push(bodyTxt);
    }}
    const all = root.querySelectorAll ? root.querySelectorAll('*') : [];
    for (let i = 0; i < all.length; i++) {{
      if (elements.length >= maxElements) break;
      const el = all[i];
      if (seen.has(el)) continue;
      seen.add(el);

      if (el.shadowRoot) {{
        walkRoot(el.shadowRoot, doc, win, offX, offY);
      }}
      if (el.tagName === 'IFRAME') {{
        try {{
          const fdoc = el.contentDocument;
          const fwin = el.contentWindow;
          if (fdoc && fwin) {{
            const fr = el.getBoundingClientRect();
            const fst = win.getComputedStyle(el);
            const bl = parseFloat(fst.borderLeftWidth) || 0;
            const bt = parseFloat(fst.borderTopWidth) || 0;
            walkRoot(fdoc, fdoc, fwin, offX + fr.left + bl, offY + fr.top + bt);
          }}
        }} catch (_) {{}}
        continue;
      }}

      if (!isInteractive(el, win)) continue;

      let st;
      try {{ st = win.getComputedStyle(el); }} catch (_) {{ continue; }}
      if (st.display === 'none' || st.visibility === 'hidden' || parseFloat(st.opacity) === 0) continue;

      const r = el.getBoundingClientRect();
      if (r.width < 2 || r.height < 2) continue;

      const vx = Math.round(offX + r.left);
      const vy = Math.round(offY + r.top);
      const rw = Math.round(r.width);
      const rh = Math.round(r.height);
      const inVp = (vx + rw) > 0 && vx < vw && (vy + rh) > 0 && vy < vh;
      if (viewportOnly && !inVp) continue;

      const tag = el.tagName.toLowerCase();
      const role = (el.getAttribute('role') || '').toLowerCase();
      const inputType = tag === 'input' ? (el.type || 'text').toLowerCase() : '';
      const label = getLabel(el, doc);
      let value = '';
      if (tag === 'input' || tag === 'textarea') {{
        value = inputType === 'password' ? (el.value ? '••••' : '') : cleanText(el.value, 160);
      }} else if (tag === 'select') {{
        const opt = el.options && el.selectedIndex >= 0 ? el.options[el.selectedIndex] : null;
        value = opt ? cleanText(opt.text || opt.value, 120) : '';
      }} else if (el.isContentEditable) {{
        value = cleanText(el.innerText || el.textContent, 160);
      }}

      if (filter) {{
        const hay = (tag + ' ' + role + ' ' + inputType + ' ' + label + ' ' + value + ' ' + (el.id || '') + ' ' + (el.name || '')).toLowerCase();
        if (!hay.includes(filter)) continue;
      }}

      counter += 1;
      const uid = 'h' + counter;
      try {{ el.setAttribute('data-helix-uid', uid); }} catch (_) {{}}
      window.__helixElements[uid] = {{ el, offX, offY, doc, win }};

      const item = {{
        uid,
        tag,
        label,
        rect: {{ x: vx, y: vy, w: rw, h: rh }},
        in_viewport: inVp
      }};
      if (role) item.role = role;
      if (inputType) item.type = inputType;
      if (value) item.value = value;
      if (el.isContentEditable) item.contenteditable = true;
      if (el.disabled || el.getAttribute('aria-disabled') === 'true') item.disabled = true;
      if (typeof el.checked === 'boolean' && (inputType === 'checkbox' || inputType === 'radio')) item.checked = el.checked;
      if (tag === 'a' && el.href) item.href = String(el.href).slice(0, 180);
      if (tag === 'select' && el.options) {{
        item.options = Array.from(el.options).slice(0, 25).map(o => cleanText(o.text || o.value, 80));
      }}
      elements.push(item);
    }}
  }}

  walkRoot(document, document, window, 0, 0);

  const ae = document.activeElement;
  const activeElement = ae && ae !== document.body ? {{
    tag: (ae.tagName || '').toLowerCase(),
    uid: ae.getAttribute ? (ae.getAttribute('data-helix-uid') || '') : '',
    label: getLabel(ae, document)
  }} : null;

  return {{
    title: document.title || '',
    url: location.href || '',
    scroll: {{
      x: Math.round(window.scrollX || 0),
      y: Math.round(window.scrollY || 0),
      max_x: Math.max(0, Math.round((document.documentElement.scrollWidth || 0) - vw)),
      max_y: Math.max(0, Math.round((document.documentElement.scrollHeight || 0) - vh)),
      vw,
      vh
    }},
    active_element: activeElement,
    element_count: elements.length,
    elements,
    text_excerpt: textParts.join('\n\n').slice(0, textChars)
  }};
}})()"#
    )
}

pub(super) fn build_locate_element_script(
    uid: Option<&str>,
    selector: Option<&str>,
    text_or_label: Option<&str>,
    prefer_inputs: bool,
) -> String {
    let uid_js = serde_json::to_string(&uid.unwrap_or("")).unwrap_or_else(|_| "\"\"".into());
    let sel_js = serde_json::to_string(&selector.unwrap_or("")).unwrap_or_else(|_| "\"\"".into());
    let txt_js =
        serde_json::to_string(&text_or_label.unwrap_or("")).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(function() {{
  const uid = {uid_js}.trim();
  const selector = {sel_js}.trim();
  const query = {txt_js}.trim().toLowerCase();
  const preferInputs = {prefer_inputs};

  function computeOffset(el) {{
    let win = el.ownerDocument ? el.ownerDocument.defaultView : window;
    let offX = 0, offY = 0;
    while (win && win !== window) {{
      try {{
        const fe = win.frameElement;
        if (!fe) break;
        const r = fe.getBoundingClientRect();
        const st = fe.ownerDocument.defaultView.getComputedStyle(fe);
        offX += r.left + (parseFloat(st.borderLeftWidth) || 0);
        offY += r.top + (parseFloat(st.borderTopWidth) || 0);
        win = win.parent;
      }} catch (_) {{ break; }}
    }}
    return {{ offX, offY }};
  }}

  function findInRoots(matcher) {{
    const queue = [document];
    const visited = new Set();
    while (queue.length > 0) {{
      const root = queue.shift();
      if (!root || visited.has(root)) continue;
      visited.add(root);
      const found = matcher(root);
      if (found) return found;
      const all = root.querySelectorAll ? root.querySelectorAll('*') : [];
      for (let i = 0; i < all.length; i++) {{
        const n = all[i];
        if (n.shadowRoot) queue.push(n.shadowRoot);
        if (n.tagName === 'IFRAME') {{
          try {{ if (n.contentDocument) queue.push(n.contentDocument); }} catch (_) {{}}
        }}
      }}
    }}
    return null;
  }}

  let el = null;

  if (uid) {{
    if (window.__helixElements && window.__helixElements[uid] && window.__helixElements[uid].el && window.__helixElements[uid].el.isConnected) {{
      el = window.__helixElements[uid].el;
    }} else {{
      el = findInRoots(r => r.querySelector ? r.querySelector('[data-helix-uid="' + CSS.escape(uid) + '"]') : null);
    }}
  }} else if (selector) {{
    el = findInRoots(r => {{
      try {{ return r.querySelector ? r.querySelector(selector) : null; }} catch (_) {{ return null; }}
    }});
  }} else if (query) {{
    let best = null;
    let bestScore = -1;
    const candidatesSelector = preferInputs
      ? 'input, textarea, select, [contenteditable="true"], [contenteditable=""], [role="textbox"], [role="combobox"], [role="searchbox"]'
      : 'a, button, input, textarea, select, summary, [role="button"], [role="link"], [role="tab"], [role="menuitem"], [role="option"], [role="checkbox"], [role="radio"], [role="switch"], [role="treeitem"], [ng-click], [onclick], [data-action], [tabindex]';
    findInRoots(root => {{
      const list = root.querySelectorAll ? root.querySelectorAll(candidatesSelector) : [];
      const doc = root.ownerDocument || root;
      const win = doc.defaultView || window;
      for (let i = 0; i < list.length; i++) {{
        const n = list[i];
        const r = n.getBoundingClientRect();
        if (r.width < 2 || r.height < 2) continue;
        let st;
        try {{ st = win.getComputedStyle(n); }} catch (_) {{ continue; }}
        if (st.display === 'none' || st.visibility === 'hidden') continue;
        let lbl = (n.getAttribute('aria-label') || n.getAttribute('placeholder') || n.getAttribute('title') || n.innerText || n.textContent || '').replace(/\s+/g, ' ').trim().toLowerCase();
        if (!lbl && n.id && doc.querySelector) {{
          try {{
            const l = doc.querySelector('label[for="' + CSS.escape(n.id) + '"]');
            if (l) lbl = (l.innerText || l.textContent || '').replace(/\s+/g, ' ').trim().toLowerCase();
          }} catch (_) {{}}
        }}
        if (!lbl) continue;
        let score = -1;
        if (lbl === query) score = 100;
        else if (lbl.startsWith(query)) score = 70;
        else if (lbl.includes(query)) score = 40;
        if (score > bestScore) {{
          bestScore = score;
          best = n;
        }}
      }}
      return null;
    }});
    el = best;
  }} else if (preferInputs) {{
    el = document.activeElement;
    if (el && el.tagName === 'IFRAME') {{
      try {{ el = el.contentDocument.activeElement; }} catch (_) {{}}
    }}
  }}

  if (!el || el === document.body || el === document.documentElement) {{
    return {{ ok: false, error: 'element_not_found' }};
  }}

  try {{ el.scrollIntoView({{ block: 'center', inline: 'center', behavior: 'instant' }}); }} catch (_) {{}}
  const rect = el.getBoundingClientRect();
  const off = computeOffset(el);
  const cx = off.offX + rect.left + rect.width / 2;
  const cy = off.offY + rect.top + rect.height / 2;

  return {{
    ok: true,
    x: cx,
    y: cy,
    tag: (el.tagName || '').toLowerCase(),
    type: el.tagName === 'INPUT' ? (el.type || 'text').toLowerCase() : '',
    contenteditable: !!el.isContentEditable,
    text: (el.getAttribute('aria-label') || el.innerText || el.value || el.placeholder || '').replace(/\s+/g, ' ').trim().slice(0, 120),
    uid: el.getAttribute ? (el.getAttribute('data-helix-uid') || '') : ''
  }};
}})()"#
    )
}
