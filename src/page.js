(() => {
  if (globalThis.__at) return;
  const refs = new Map();
  const documentPrefix = Math.random().toString(36).slice(2, 7);
  let nextRef = 1, armed = null, generation = 0;
  const norm = s => (s || '').replace(/\s+/g, ' ').trim();
  const fail = (kind, message, extra) => ({ err: { kind, message, ...extra } });

  function* roots(root = document) {
    yield root;
    for (const el of root.querySelectorAll('*')) {
      if (el.shadowRoot) yield* roots(el.shadowRoot);
      if (el.localName === 'iframe' || el.localName === 'frame') {
        let doc = null;
        try { doc = el.contentDocument; } catch {}
        if (doc) yield* roots(doc);
      }
    }
  }
  const foreignFrames = () => [...document.querySelectorAll('iframe')].filter(f => {
    try { return !f.contentDocument; } catch { return true; }
  }).length;
  function frameOffsetInTopViewport(el) {
    let x = 0, y = 0;
    for (let w = el.ownerDocument.defaultView; w && w !== window; w = w.parent) {
      const f = w.frameElement; if (!f) break;
      const b = f.getBoundingClientRect();
      x += b.x + f.clientLeft; y += b.y + f.clientTop;
    }
    return [x, y];
  }
  const styleOf = el => el.ownerDocument.defaultView.getComputedStyle(el);
  const shown = el => el.getClientRects().length > 0 && styleOf(el).visibility === 'visible' &&
    el.checkVisibility({ opacityProperty: true, visibilityProperty: true });

  const inputRole = t => ({ button: 'button', submit: 'button', reset: 'button', image: 'button', checkbox: 'checkbox',
    radio: 'radio', range: 'slider', number: 'spinbutton', search: 'searchbox', hidden: '' }[t] ?? 'textbox');
  function role(el) {
    const r = el.getAttribute('role'); if (r) return r.split(' ')[0];
    switch (el.localName) {
      case 'button': case 'summary': return 'button';
      case 'a': case 'area': return el.hasAttribute('href') ? 'link' : '';
      case 'input': return inputRole(el.type);
      case 'textarea': return 'textbox';
      case 'select': return el.multiple || el.size > 1 ? 'listbox' : 'combobox';
      case 'option': return 'option';
      case 'h1': case 'h2': case 'h3': case 'h4': case 'h5': case 'h6': return 'heading';
      case 'img': return 'img'; case 'dialog': return 'dialog'; case 'output': return 'status';
      default: return el.isContentEditable && !el.parentElement?.isContentEditable ? 'textbox' : '';
    }
  }
  function name(el) {
    const by = el.getAttribute('aria-labelledby');
    if (by) {
      const s = norm(by.split(/\s+/).map(i => el.getRootNode().getElementById?.(i)?.textContent).join(' '));
      if (s) return s;
    }
    const own = norm(el.getAttribute('aria-label')); if (own) return own;
    if (el.labels?.length) return norm([...el.labels].map(l => l.textContent).join(' '));
    if (el.localName === 'input' && /^(button|submit|reset)$/.test(el.type)) return norm(el.value) || el.type;
    if (el.localName === 'img' || el.type === 'image') return norm(el.alt);
    if (!/^(input|textarea|select)$/.test(el.localName)) {
      const t = norm(el.innerText ?? el.textContent) || norm(el.querySelector('img[alt]')?.alt); if (t) return t;
    }
    return norm(el.getAttribute('title')) || norm(el.getAttribute('placeholder'));
  }
  const CONTROL = 'a[href],button,input:not([type=hidden]),textarea,select,summary,[role],[contenteditable],[tabindex]';
  const rowText = el => norm(el.closest('li,tr,[role=row],[role=listitem]')?.textContent).slice(0, 200);
  const rowFingerprint = el => role(el) + '|' + name(el) + '|' + rowText(el);
  const describe = el => {
    const n = name(el);
    return el.localName + (el.id ? '#' + el.id : '') + (role(el) ? ` role=${role(el)}` : '') + (n ? ` "${n.slice(0, 60)}"` : '');
  };
  function refOf(el) {
    for (const [k, v] of refs) if (v.el.deref() === el) { v.rowFingerprint = rowFingerprint(el); return k; }
    const k = documentPrefix + '-' + nextRef++; refs.set(k, { el: new WeakRef(el), rowFingerprint: rowFingerprint(el) }); return k;
  }

  function find(loc) {
    if (loc.ref) {
      const r = refs.get(loc.ref), el = r?.el.deref();
      if (!r) return fail('stale_ref', `${loc.ref} does not belong to the document now on screen; observe again`,
        loc.ref.startsWith(documentPrefix + '-') ? {} : { gone: true });
      if (!el || !el.isConnected) return fail('stale_ref', `${loc.ref} (${r.rowFingerprint.split('|', 2).join(' ')}) was removed from the page; observe again`, { gone: true });
      const now = rowFingerprint(el);
      if (now !== r.rowFingerprint) return fail('stale_ref', `${loc.ref} now shows something else; observe again`, { was: r.rowFingerprint, now });
      return { el };
    }
    const out = new Set();
    for (const root of roots()) {
      if (loc.css) {
        let list; try { list = root.querySelectorAll(loc.css); } catch { return fail('bad_locator', `invalid CSS selector ${loc.css}`); }
        for (const e of list) out.add(e);
      } else if (loc.role) {
        for (const e of root.querySelectorAll(CONTROL + ',h1,h2,h3,h4,h5,h6,img,dialog,output'))
          if (role(e) === loc.role && (loc.name == null || name(e) === norm(loc.name)) && shown(e)) out.add(e);
      } else if (loc.label != null) {
        for (const e of root.querySelectorAll('input,textarea,select,[role],[contenteditable]'))
          if (name(e) === norm(loc.label) && shown(e)) out.add(e);
      } else if (loc.text != null) {
        for (const e of root.querySelectorAll('body *'))
          if (norm(e.textContent) === norm(loc.text) && shown(e) && ![...e.children].some(c => norm(c.textContent) === norm(loc.text))) out.add(e);
      } else return fail('bad_locator', 'locator needs css, role, label, text or ref');
    }
    if (out.size > 1) return fail('ambiguous', `${out.size} elements match ${JSON.stringify(loc)}`, { matches: [...out].slice(0, 5).map(describe), visible: [...out].filter(shown).length });
    return out.size ? { el: [...out][0] } : null;
  }

  function until(ms, step) {
    const end = performance.now() + ms, gen = generation;
    return new Promise(done => {
      let timer, queued = false, over = false;
      const wake = () => { if (!queued && !over) { queued = true; setTimeout(tick, 4); } };
      const mo = new MutationObserver(wake);
      const events = ['transitionend', 'animationend', 'load', 'scroll', 'resize'];
      const finish = v => { over = true; clearTimeout(timer); mo.disconnect(); events.forEach(e => removeEventListener(e, wake, true)); done(v); };
      const tick = () => {
        queued = false; if (over) return; clearTimeout(timer);
        if (gen !== generation) return finish(fail('cancelled', 'cancelled'));
        const last = performance.now() >= end;
        let v; try { v = step(last); } catch (e) { v = fail('page_script', String(e)); }
        if (v || last) return finish(v || fail('timeout', 'deadline reached'));
        const unobservedChangeInterval = 60;
        timer = setTimeout(tick, unobservedChangeInterval);
      };
      mo.observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
      events.forEach(e => addEventListener(e, wake, true));
      tick();
    });
  }
  const ready = () => ({ readyState: document.readyState, busy: !!document.querySelector('[aria-busy=true]') });
  const deepHit = (el, x, y) => {
    let hit = el.ownerDocument.elementFromPoint(x, y);
    while (hit?.shadowRoot) { const inner = hit.shadowRoot.elementFromPoint(x, y); if (!inner || inner === hit) break; hit = inner; }
    return hit;
  };
  const inside = (el, node) => { for (let n = node; n; n = n.parentNode || n.host) if (n === el) return true; return false; };

  function includePointerTransparentLayers() {
    const undo = [...roots()].map(root => {
      const sheet = new (root.ownerDocument || root).defaultView.CSSStyleSheet();
      sheet.replaceSync('*{pointer-events:auto!important}');
      root.adoptedStyleSheets = [...root.adoptedStyleSheets, sheet];
      return () => { root.adoptedStyleSheets = [...root.adoptedStyleSheets].filter(s => s !== sheet); };
    });
    return () => undo.forEach(f => f());
  }
  function* stack(root, x, y) {
    for (const el of root.elementsFromPoint(x, y)) {
      if (el.getRootNode() !== root) continue;
      if (el.shadowRoot) yield* stack(el.shadowRoot, x, y);
      yield el;
    }
  }
  function opaque(el) {
    let o = 1;
    for (let n = el; n; n = n.parentElement || n.getRootNode().host) o *= +styleOf(n).opacity;
    if (/^(img|video|canvas)$/.test(el.localName)) return o >= 0.9;
    const c = styleOf(el).backgroundColor, a = c.match(/\/\s*([\d.]+)\)$/) || c.match(/^rgba\(.*,\s*([\d.]+)\)$/);
    return o * (a ? +a[1] : 1) >= 0.9;
  }
  function opaqueCoverAt(el, x, y) {
    for (;;) {
      for (const top of stack(el.ownerDocument, x, y)) {
        if (inside(el, top) || inside(top, el)) break;
        if (opaque(top)) return top;
      }
      const w = el.ownerDocument.defaultView; if (w === window) return null;
      el = w.frameElement;
      const b = el.getBoundingClientRect(); x += b.x + el.clientLeft; y += b.y + el.clientTop;
    }
  }

  const report = m => globalThis.__atEvent?.(JSON.stringify(m));
  const GUARDED = ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click'];
  function guard(e) {
    const a = armed; if (!a || !e.isTrusted) return;
    const target = e.composedPath()[0] || e.target;
    if (a.kind === 'click' && GUARDED.includes(e.type)) {
      const onTarget = inside(a.el, target) || (a.el.localName === 'label' && e.type === 'click');
      if (a.blocked || !(onTarget || a.down)) {
        e.preventDefault(); e.stopImmediatePropagation();
        if (!a.blocked) { a.blocked = true; report({ token: a.token, hit: false, by: describe(target), pressed: a.pressed }); }
      } else if (e.type === 'click') {
        if (onTarget) { report({ token: a.token, hit: true }); armed = null; }
      } else if (e.type === 'pointerdown' || e.type === 'mousedown') {
        a.down ||= e.type === 'mousedown'; a.pressed = true; report({ token: a.token, down: true });
      }
    } else if (a.kind === 'fill' && e.type === 'beforeinput') {
      if (inside(a.el, target)) report({ token: a.token, hit: true });
      else { e.preventDefault(); e.stopImmediatePropagation(); report({ token: a.token, hit: false, by: describe(target) }); }
      armed = null;
    }
  }
  const guardFrameInput = w => [...GUARDED, 'beforeinput'].forEach(t => w.addEventListener(t, guard, true));
  guardFrameInput(window);

  function prep(kind, loc, ms, token, empty) {
    let why = null, box = null;
    armed = null;
    return until(ms, last => {
      const give = (k, m, x) => { why = [k, m, x]; return last ? fail(k, m, { ...x, ...ready() }) : null; };
      if (document.readyState !== 'complete') return give('still_loading', 'the page has not finished loading, so its handlers may be missing');
      const f = find(loc);
      if (f?.err) return f;
      if (!f) return give('not_found', `nothing matches ${JSON.stringify(loc)}`, foreignFrames() ? { cross_origin_frames: foreignFrames() } : {});
      const el = f.el;
      if (!shown(el)) return give('not_visible', `${describe(el)} is not visible`);
      if (el.matches(':disabled') || el.getAttribute('aria-disabled') === 'true') return give('disabled', `${describe(el)} is disabled`);
      if (kind === 'fill') {
        const text = el.matches('textarea') || el.isContentEditable ||
          (el.localName === 'input' && /^(text|search|email|password|number|tel|url)$/.test(el.type));
        if (!text) return fail('not_editable', `${describe(el)} does not take text`);
        if (el.readOnly) return give('disabled', `${describe(el)} is read-only`);
        el.focus({ preventScroll: false });
        if (el.isContentEditable) el.ownerDocument.defaultView.getSelection().selectAllChildren(el); else el.select();
        if (el.getRootNode().activeElement !== el) return give('not_editable', `${describe(el)} does not keep focus`);
        if (empty && !(el.value ?? el.textContent)) return { done: true };
      } else {
        const r0 = el.getBoundingClientRect(), v = el.ownerDocument.defaultView;
        if (r0.top < 0 || r0.left < 0 || r0.bottom > v.innerHeight || r0.right > v.innerWidth)
          el.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' });
      }
      const r = el.getClientRects()[0], key = [r.x, r.y, r.width, r.height].join();
      const moving = document.getAnimations().some(a => a.playState === 'running' && inside(a.effect?.target ?? document, el));
      if (moving && key !== box) { box = key; return give('moving', `${describe(el)} is still moving`); }
      const x = r.x + r.width / 2, y = r.y + r.height / 2;
      if (kind === 'click') {
        const hit = deepHit(el, x, y);
        if (!hit || !inside(el, hit)) return give('occluded', `${describe(el)} is covered by ${hit ? describe(hit) : 'nothing on screen'}`);
      }
      for (const root of roots()) {
        const w = root.defaultView;
        if (w && w !== window && !w.__atWatched) { guardFrameInput(w); w.__atWatched = true; }
      }
      const [ox, oy] = frameOffsetInTopViewport(el);
      armed = { kind, el, token, down: false, blocked: false };
      return { x: x + ox, y: y + oy, target: describe(el) };
    });
  }
  const value = (loc, ms) => until(ms, last => {
    const f = find(loc);
    if (f?.el) return { value: f.el.value ?? f.el.textContent };
    return f || (last ? fail('not_found', `nothing matches ${JSON.stringify(loc)}`) : null);
  });

  function clipOf(el, rect) {
    let r = { l: rect.left, t: rect.top, r: rect.right, b: rect.bottom }, by = null;
    const cut = (l, t, rr, b, who) => {
      const n = { l: Math.max(r.l, l), t: Math.max(r.t, t), r: Math.min(r.r, rr), b: Math.min(r.b, b) };
      if (n.l > r.l + 0.5 || n.t > r.t + 0.5 || n.r < r.r - 0.5 || n.b < r.b - 0.5) by = who;
      r = n;
    };
    const doc = el.ownerDocument;
    for (let n = el; n && n !== doc.documentElement; n = n.parentElement || n.getRootNode().host) {
      const s = styleOf(n);
      if (n === doc.body || s.display === 'inline') continue;
      const paint = /paint|strict|content/.test(s.contain);
      const cutX = paint || s.overflowX !== 'visible', cutY = paint || s.overflowY !== 'visible';
      if (cutX || cutY) {
        const b = n.getBoundingClientRect(), x = b.left + n.clientLeft, y = b.top + n.clientTop;
        cut(cutX ? x : -1e9, cutY ? y : -1e9, cutX ? x + n.clientWidth : 1e9, cutY ? y + n.clientHeight : 1e9,
          `${describe(n).split(' ')[0]} overflow:${s.overflow} ${Math.round(n.clientWidth)}x${Math.round(n.clientHeight)}`);
      }
    }
    const view = doc.defaultView;
    if (view !== window) cut(0, 0, view.innerWidth, view.innerHeight, 'the edge of its iframe');
    return { r, by };
  }
  function words(el, want) {
    let all = []; const w = el.ownerDocument.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    for (let n; (n = w.nextNode());) {
      if (styleOf(n.parentElement || el).visibility !== 'visible') continue;
      for (const m of n.data.matchAll(/\S+/g)) all.push([m[0], n, m.index]);
    }
    const screenReaderOnly = p => { const r = p.getBoundingClientRect(); return r.width <= 1 && r.height <= 1 && styleOf(p).overflow !== 'visible'; };
    const meant = all.filter(([, n]) => !n.parentElement || !screenReaderOnly(n.parentElement));
    if (meant.length) all = meant;
    const joined = all.map(t => t[0]).join(' '), at = want ? joined.indexOf(want) : -1;
    if (at >= 0) all = all.slice(joined.slice(0, at).split(' ').length - 1).slice(0, want.split(' ').length);
    const out = []; let looked = 0;
    for (const [word, n, i] of all) {
      if (out.length >= 80) break;
      looked++;
      const range = el.ownerDocument.createRange(); range.setStart(n, i); range.setEnd(n, i + word.length);
      for (const r of range.getClientRects()) if (r.width && r.height) out.push([word, r, n.parentElement]);
    }
    return [out, looked < all.length];
  }
  function measure(spec) {
    const f = find(spec.loc);
    if (f?.err) return f;
    if (!f) return { miss: 'not_found' };
    const el = f.el, field = /^(input|textarea|select)$/.test(el.localName);
    const observed = field ? el.value : norm(el.innerText ?? el.textContent);
    if (spec.gone && !shown(el)) return { miss: 'hidden' };
    if (spec.text != null && (spec.contains ? !observed.includes(norm(spec.text)) : observed !== norm(spec.text)))
      return { miss: 'text_mismatch', observed: observed.slice(0, 400), rect: el.getBoundingClientRect() };
    if (!shown(el)) return { miss: 'hidden', observed };
    const [parts, partial] = field ? [[], false] : words(el, spec.contains && spec.text != null ? norm(spec.text) : null);
    const around = el.parentElement || el.getRootNode().host || el;
    const boxes = parts.length ? parts : [[null, el.getBoundingClientRect(), around]];
    const why = field ? 'a form control is checked by its value, not by its pixels'
      : partial ? 'only the first 80 words were looked at' : parts.length ? undefined : 'there are no words to look for in the pixels';
    const [ox, oy] = frameOffsetInTopViewport(el);
    let L = 1e9, T = 1e9, R = -1e9, B = -1e9, total = 0, seen = 0, by = null, cover = null; const rects = [];
    const conceal = includePointerTransparentLayers();
    for (const [word, r, parent] of boxes) {
      L = Math.min(L, r.left); T = Math.min(T, r.top); R = Math.max(R, r.right); B = Math.max(B, r.bottom);
      const blankLeading = word ? r.height * 0.12 : 0;
      const ink = { left: r.left, right: r.right, top: r.top + blankLeading, bottom: r.bottom - blankLeading };
      const c = clipOf(parent, ink), area = (ink.right - ink.left) * (ink.bottom - ink.top);
      const vis = Math.max(0, c.r.r - c.r.l) * Math.max(0, c.r.b - c.r.t);
      total += area; seen += vis; if (c.by && vis < area * 0.98) by = c.by;
      const over = vis > 0 && opaqueCoverAt(el, (c.r.l + c.r.r) / 2, (c.r.t + c.r.b) / 2);
      if (over) cover = describe(over);
      if (word) rects.push([word, r.left + ox, r.top + oy, r.width, r.height]);
    }
    conceal();
    return { observed, target: describe(el), rect: { x: L + ox, y: T + oy, width: R - L, height: B - T }, fraction: total ? seen / total : 0, by, cover, words: rects, why, scroll: [scrollX, scrollY] };
  }
  const animating = () => document.getAnimations().some(a => a.playState === 'running' && a.effect?.getComputedTiming().endTime !== Infinity);
  function outsideScrollableFrame(el) {
    const v = el.ownerDocument.defaultView, d = el.ownerDocument, r = el.getBoundingClientRect();
    if (v === window || (r.top >= 0 && r.bottom <= v.innerHeight)) return false;
    return ![d.documentElement, d.body].some(n => /hidden|clip/.test(styleOf(n).overflowY));
  }
  function toView(m, el) {
    const r = m.rect; if (!r) return false;
    if (r.y >= 0 && r.y + r.height <= innerHeight && r.x >= 0 && !outsideScrollableFrame(el)) return false;
    el.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' }); return true;
  }
  let beforeScreenshot = null;
  function expect(spec, ms) {
    let unreadableSince = null, key = null;
    return until(ms, last => {
      let m = measure(spec);
      if (spec.gone) {
        if (m.miss === 'not_found' || m.miss === 'hidden' || m.err?.gone || m.err?.visible === 0) return { gone: true };
        if (m.err && m.err.kind !== 'ambiguous') return m;
        return last ? fail('still_present', `${JSON.stringify(spec.loc)} is still visible`, { observed: m.observed, ...ready() }) : null;
      }
      if (m.err) return m;
      if (m.miss) return last ? fail(m.miss, m.miss === 'text_mismatch' ? 'the text on the page differs' : `no visible match for ${JSON.stringify(spec.loc)}`,
        { observed: m.observed ?? null, rect: m.rect, ...ready(), ...(foreignFrames() ? { cross_origin_frames: foreignFrames() } : {}) }) : null;
      if (toView(m, find(spec.loc).el)) m = measure(spec);
      const bad = m.fraction < 0.98 || m.cover;
      if (!bad) { if (animating() && !last) return null; beforeScreenshot = JSON.stringify(m); return m; }
      const k = JSON.stringify(m), now = performance.now();
      if (k !== key || animating() || document.readyState !== 'complete') { key = k; unreadableSince = now; }
      if (last || now - unreadableSince > (spec.settle ?? 300)) return fail(m.cover ? 'covered' : 'clipped',
        m.cover ? `the text is in the DOM but ${m.cover} covers it` : `the text is in the DOM but only ${Math.round(m.fraction * 100)}% of it is visible, cut by ${m.by}`, m);
      return null;
    });
  }
  const confirm = spec => { const m = measure(spec); return { same: !m.miss && !m.err && JSON.stringify(m) === beforeScreenshot }; };

  let pendingGroup;
  const group = (steps, ms) => expect({ loc: steps[0].expect, text: steps[0].text, contains: steps[0].contains }, ms)
    .then(first => first.err ? first : together(steps));
  function together(steps) {
    const specs = [], seen = [];
    if (animating()) return {};
    for (const step of steps) {
      const spec = { loc: step.expect, text: step.text, contains: step.contains };
      const m = measure(spec), r = m.rect;
      if (m.err || m.miss || m.cover || m.fraction < 0.98 || !r || r.x < 0 || r.y < 0 ||
          r.x + r.width > innerWidth || r.y + r.height > innerHeight ||
          find(spec.loc).el.ownerDocument !== document) break;
      specs.push(spec);
      seen.push(m);
    }
    if (!seen.length) return {};
    const x = Math.min(...seen.map(m => m.rect.x)), y = Math.min(...seen.map(m => m.rect.y));
    const width = Math.max(...seen.map(m => m.rect.x + m.rect.width)) - x;
    const height = Math.max(...seen.map(m => m.rect.y + m.rect.height)) - y;
    pendingGroup = { specs, before: JSON.stringify(seen) };
    return { seen, rect: { x, y, width, height } };
  }
  function confirmGroup() {
    return { same: !!pendingGroup && JSON.stringify(pendingGroup.specs.map(measure)) === pendingGroup.before };
  }

  function view(maxText, maxControls) {
    const controls = [], seenText = []; let more = 0, budget = maxText;
    for (const root of roots()) for (const el of root.querySelectorAll(CONTROL)) {
      const r = role(el); if (!r || !shown(el)) continue;
      if (controls.length >= maxControls) { more++; continue; }
      const c = { ref: refOf(el), role: r, name: name(el).slice(0, 80) };
      if (/^(input|textarea|select)$/.test(el.localName) && el.type !== 'password') c.value = String(el.value).slice(0, 80);
      if (el.matches(':disabled')) c.disabled = true;
      if (el.checked) c.checked = true;
      controls.push(c);
    }
    const w = document.createTreeWalker(document.body || document, NodeFilter.SHOW_TEXT);
    let cut = false;
    for (let n; (n = w.nextNode());) {
      const p = n.parentElement, t = norm(n.data);
      if (!t || !p || /^(script|style|noscript|template)$/.test(p.localName) || !shown(p) || p.closest('button,a[href],label,select')) continue;
      if (t.length > budget) { cut = true; break; }
      budget -= t.length + 1; seenText.push(t);
    }
    return { url: location.href, title: document.title, readyState: document.readyState, controls, more_controls: more || undefined,
      text: seenText.join('\n'), text_truncated: cut || undefined, cross_origin_frames: foreignFrames() || undefined };
  }
  const build = () => document.querySelector('meta[name="build"],meta[name="build-id"]')?.content ?? null;
  const awaitBuild = (want, ms) => until(ms, last => build() === want && document.readyState === 'complete' ? { build: want } :
    last ? fail('stale_build', `expected build ${want}, but the page shows ${build() ?? 'no build marker'}`, { observed: build() }) : null);

  function digest() {
    let h = 5381;
    const add = s => { for (let i = 0; i < s.length; i++) h = (h * 33 ^ s.charCodeAt(i)) >>> 0; };
    for (const root of roots()) {
      add((root.body || root).textContent || '');
      for (const el of root.querySelectorAll('input,textarea,select,dialog,details')) add(`${el.value}|${el.checked}|${el.open}|${el.disabled}`);
    }
    return `${h}@${Math.round(scrollX)},${Math.round(scrollY)}`;
  }
  const park = () => ({ url: location.href, digest: digest(), storage: { ...sessionStorage } });
  const resume = (want, ms) => {
    const [x, y] = want.split('@')[1].split(',');
    return until(ms, last => { scrollTo(+x, +y); return digest() === want ? { same: true } : last ? { same: false } : null; });
  };

  globalThis.__at = { disarm: () => { armed = null; }, park, resume, view, prep, expect, confirm, group, confirmGroup, value, awaitBuild, abort: () => { generation++; armed = null; } };
})();
