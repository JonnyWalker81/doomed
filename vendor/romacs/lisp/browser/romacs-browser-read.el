;;; romacs-browser-read.el --- A page read and driven as data  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; What reads a page and acts on it for a program rather than the user's
;; keys (the agents' browser tools, lisp/agents/romacs-agent-browser.el),
;; in an isolated world of its own: the page's scripts and CSP cannot see
;; or stop it, and the user's hints (romacs-browser-hint.el) keep theirs.
;;
;; - Elements: the document's interactive elements that show, each a
;;   line `REF ROLE NAME' with ` (CONTEXT)' when others share its role
;;   and name: the label of a box between it and its card, else the
;;   card's first heading, a row's own text, its first link or its
;;   text that shows; its card is the
;;   largest box below the main part it shares with none of them, or
;;   the row or list item around that; ` -> HREF', ` [x]',
;;   ` = VALUE' and ` {OPTION|...}' as it has them; a password's value
;;   never.  An open dialog's elements come first, then the main part's.
;;   A ref is the element's for as long as the world lives, and never
;;   another's while its page lives: a new document's refs go on from the
;;   last one's.  A link, or a button in a dialog or with a context, drawn
;;   again on the same page is found again when it is the only one of its
;;   role, name, link, context and dialog.  Nameless elements, a link to
;;   where an earlier one goes (but one to this page, an action's), and
;;   footnote marks are left out.
;; - Text: the text the document shows, its main part's when it marks
;;   one, its headings marked `#' as in Markdown, and its outline: each
;;   heading with its offset in it; a read-only text area's text (a code
;;   view's) follows it.
;; - Find: where all the words occur near each other in that text, else
;;   where the most of them do, each
;;   with the text around it and its section, and the elements whose
;;   name (with its context, when the name has one of them), else whose
;;   name and link, has them all.
;; - Acts: a click says whether it starts loading another document, opens
;;   a page, or has the page's own script go to another URL; a fill sets
;;   a field as typing or choosing would and gives its line after.
;; - Quiet: how long since the document last changed (its nodes, text,
;;   or an element's state: open, hidden, class...), for an answer that
;;   waits until a page's own scripts are done with it; and the dialog
;;   open, by its name.
;;
;; The world (`romacs-browser-world-call') lives as long as the page's
;; document; a call after makes a new one.

;;; Code:

(require 'cl-lib)
(require 'romacs-browser)

(defconst romacs-browser--read-script
  "(() => {
  if (window.__romacsRead) return window.__romacsRead.token;
  const ROLES = ['button', 'link', 'checkbox', 'radio', 'switch', 'tab', 'menuitem', 'menuitemcheckbox', 'menuitemradio',
                 'option', 'treeitem', 'combobox', 'textbox', 'searchbox', 'slider', 'spinbutton'];
  const SELECTOR = 'a[href], area[href], button, input:not([type=hidden]), textarea, select, summary, ' +
    '[contenteditable=\"\"], [contenteditable=true], [onclick], [tabindex]:not([tabindex=\"-1\"]), ' +
    ROLES.map((r) => `[role=${r}]`).join(', ');
  const TEXT_ROLES = new Set(ROLES);
  const SETTABLE = /^(date|datetime-local|month|week|time|number|range|color)$/;
  const squash = (s) => (s || '').replace(/\\s+/g, ' ').trim();
  const clip = (s, n) => s.length > n ? s.slice(0, n - 1) + '\\u2026' : s;
  const firstLine = (s) => squash((s || '').trim().split('\\n')[0]);
  const drawn = (el, opacity) => el.checkVisibility ? el.checkVisibility({checkOpacity: opacity, checkVisibilityCSS: true})
                                                   : el.getClientRects().length > 0;
  const shown = (el) => drawn(el, true) || (!!el.closest('dialog[open]') && drawn(el, false));
  const buttonLike = (el) => el.tagName === 'INPUT' && /^(button|submit|reset|image)$/.test(el.type);
  const field = (el) => /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName) && !buttonLike(el);
  const textField = (el) => el.tagName === 'TEXTAREA' || el.isContentEditable ||
    (el.tagName === 'INPUT' && !buttonLike(el) && !SETTABLE.test(el.type) && !/^(checkbox|radio|file)$/.test(el.type));
  const role = (el) => {
    const r = el.getAttribute('role');
    if (r && TEXT_ROLES.has(r)) return r;
    switch (el.tagName) {
      case 'A': case 'AREA': return 'link';
      case 'INPUT': return el.type;
      case 'TEXTAREA': return 'textarea';
      case 'SELECT': return 'select';
      case 'BUTTON': return 'button';
      case 'SUMMARY': return 'summary';
    }
    return el.isContentEditable ? 'textbox' : 'clickable';
  };
  const textOf = (node) => node ? (node.innerText || node.textContent || '') : '';
  const labelText = (label) => {
    const copy = label.cloneNode(true);
    copy.querySelectorAll('input, select, textarea, button').forEach((n) => n.remove());
    return squash(copy.textContent);
  };
  const name = (el) => {
    const by = el.getAttribute('aria-labelledby');
    const labelled = by && squash(by.split(/\\s+/).map((id) => textOf(document.getElementById(id))).join(' '));
    if (labelled) return labelled;
    const aria = squash(el.getAttribute('aria-label'));
    if (aria) return aria;
    if (buttonLike(el) && squash(el.value || el.alt)) return squash(el.value || el.alt);
    const label = el.labels && el.labels.length ? labelText(el.labels[0]) : '';
    if (label) return label;
    if (/^(A|AREA|BUTTON|SUMMARY)$/.test(el.tagName) || TEXT_ROLES.has(el.getAttribute('role'))) {
      const text = firstLine(el.innerText);
      if (text) return text;
    }
    const img = el.querySelector('img[alt]');
    if (img && squash(img.alt)) return squash(img.alt);
    const title = el.querySelector('svg title');
    if (title && squash(title.textContent)) return squash(title.textContent);
    return squash(el.getAttribute('title') || el.getAttribute('placeholder') || el.getAttribute('alt') ||
                  (field(el) ? el.getAttribute('name') : '')) ||
      (buttonLike(el) ? ({submit: 'Submit', image: 'Submit', reset: 'Reset'})[el.type] || '' : '');
  };
  const state = (el) => {
    if (el.tagName === 'SELECT')
      return {value: clip(squash(el.selectedOptions[0] ? el.selectedOptions[0].text : ''), 60),
              options: [...el.options].slice(0, 20).map((o) => clip(squash(o.text), 40))};
    if (el.tagName === 'INPUT' && /^(checkbox|radio)$/.test(el.type)) return {checked: el.checked};
    if (el.tagName === 'INPUT' && el.type === 'password') return {value: el.value ? `(${el.value.length} characters)` : ''};
    if (field(el)) return {value: clip(squash(el.value), 100)};
    if (el.isContentEditable) return {value: clip(squash(el.innerText), 100)};
    const checked = el.getAttribute('aria-checked');
    return checked ? {checked: checked === 'true'} : {};
  };
  const disabled = (el) => !!el.disabled || el.getAttribute('aria-disabled') === 'true';
  const footnote = (el, text) => /^(\\[[^\\]]{1,6}\\]|\\^|\\u2191|[a-z])$/i.test(text) && (el.getAttribute('href') || '').startsWith('#');
  const ids = new WeakMap(), elements = new Map(), keys = new Map();
  let nextId = 0;
  const keyOf = (item) => JSON.stringify([item.role, item.name, item.href, item.context || '', item.dialog || '']);
  const page = (url) => String(url).split('#')[0];
  const refOf = (el) => {
    if (!ids.has(el)) { ids.set(el, nextId); elements.set(nextId, new WeakRef(el)); nextId++; }
    return ids.get(el);
  };
  const remember = (ref, item) => {
    if (!('unique' in item)) return;
    if (item.unique) {
      keys.set(ref, {key: keyOf(item), at: page(location.href), within: item.box && new WeakRef(item.box)});
    }
    else keys.delete(ref);
  };
  const elementOf = (ref) => {
    const el = elements.has(ref) && elements.get(ref).deref();
    if (el && el.isConnected) return el;
    const was = keys.get(ref);
    if (!was || was.at !== page(location.href) || (was.within && was.within.deref() !== dialog())) return null;
    const same = items().filter((item) => item.unique && keyOf(item) === was.key);
    if (same.length !== 1 || (ids.has(same[0].el) && ids.get(same[0].el) !== ref)) return null;
    ids.set(same[0].el, ref);
    elements.set(ref, new WeakRef(same[0].el));
    return same[0].el;
  };
  const hrefOf = (el) => {
    if (typeof el.href === 'string') return el.href;
    const raw = el.href && el.href.baseVal;
    try { return raw ? new URL(raw, document.baseURI).href : ''; } catch (e) { return ''; }
  };
  const items = (plain) => {
    const out = [], hrefs = new Set();
    for (const el of document.querySelectorAll(SELECTOR)) {
      if (!shown(el)) continue;
      const r = role(el), n = clip(name(el), 80);
      if (!n && !field(el) && !el.isContentEditable) continue;
      let href = null, here = false;
      const url = r === 'link' ? hrefOf(el) : '';
      if (url && !/^javascript:/i.test(url)) {
        const key = `${url} ${el.getAttribute('target') || ''}`;
        const raw = (el.getAttribute('href') || '').trim();
        if (footnote(el, n)) continue;
        if (!(raw === '' || raw === '#' || url === location.href)) {
          if (hrefs.has(key)) continue;
          hrefs.add(key);
        }
        href = url;
        here = raw === '' || raw === '#' || page(url) === page(location.href);
      }
      out.push({el, role: r, name: n, href, here, disabled: disabled(el)});
    }
    const top = dialog(), root = main();
    const topName = top && dialogName(top);
    for (const item of out) if (top && top.contains(item.el)) { item.dialog = topName; item.box = top; }
    const alike = new Map();
    for (const item of out) {
      const key = `${item.role} ${item.name}`;
      if (alike.has(key)) alike.get(key).push(item); else alike.set(key, [item]);
    }
    for (const group of plain ? [] : alike.values()) {
      if (group.length < 2) continue;
      const cards = cardsOf(group);
      const apart = (labels, rows) => {
        const said = group.map((item, i) => context(item, cards[i], labels, rows));
        return new Set(said).size > 1 ? said : null;
      };
      const said = apart(true, true) || apart(false, true) || apart(false, false);
      if (said) group.forEach((item, i) => { if (said[i]) item.context = said[i]; });
    }
    const counts = new Map();
    for (const item of out) counts.set(keyOf(item), (counts.get(keyOf(item)) || 0) + 1);
    for (const item of out) {
      item.unique = counts.get(keyOf(item)) === 1 &&
        (item.href ? !item.here : item.role === 'button' && !!(item.context || item.dialog));
    }
    const rank = (item) => item.dialog ? 0 : root === document.body || root.contains(item.el) ? 1 : 2;
    return [0, 1, 2].flatMap((r) => out.filter((item) => rank(item) === r));
  };
  const DIALOGS = 'dialog[open], [aria-modal=true], [role=dialog], [role=alertdialog]';
  const dialog = () => {
    const open = [...document.querySelectorAll(DIALOGS)].filter((d) => d.tagName === 'DIALOG' ? d.open && drawn(d, false) : shown(d));
    const outer = open.filter((d) => !open.some((o) => o !== d && o.contains(d)));
    const modal = outer.filter((d) => d.tagName === 'DIALOG' || d.getAttribute('aria-modal') === 'true');
    const pick = modal.length ? modal : outer;
    return pick.length ? pick[pick.length - 1] : null;
  };
  const dialogIds = new WeakMap();
  let nextDialog = 0;
  const dialogId = (d) => {
    if (!dialogIds.has(d)) dialogIds.set(d, nextDialog++);
    return dialogIds.get(d);
  };
  const dialogName = (d) => {
    return clip(labelOf(d) || firstSeen(d.querySelectorAll(HEADINGS)) || 'dialog', 60);
  };
  const LINES = 'tr, li, [role=row], [role=listitem]';
  const ROWS = `${LINES}, article`;
  const TOPS = 'main, [role=main], body, html';
  const cardsOf = (group) => {
    const twins = new Map();
    for (const item of group) {
      for (let e = item.el; e; e = e.parentElement) twins.set(e, (twins.get(e) || 0) + 1);
    }
    return group.map((item) => {
      let card = null;
      for (let e = item.el.parentElement; e && twins.get(e) === 1 && !e.matches(TOPS); e = e.parentElement) card = e;
      const row = item.el.parentElement && item.el.parentElement.closest(ROWS);
      return row && (!card || (row !== card && row.contains(card) && onlyControls(card, item))) ? row : card;
    });
  };
  const onlyControls = (box, item) => !firstSeen(box.querySelectorAll(HEADINGS)) && ![...box.querySelectorAll(SELECTOR)]
    .filter((el) => el === item.el || el.tagName !== 'A').map((el) => squash(el.innerText)).filter(Boolean)
    .reduce((text, control) => text.split(control).join(' '), squash(box.innerText)).trim();
  const HEADINGS = 'h1, h2, h3, h4, h5, h6, [role=heading]';
  const seen = (el) => el && shown(el) ? squash(el.innerText) : '';
  const firstSeen = (els) => {
    for (const el of els) { const text = seen(el); if (text) return text; }
    return '';
  };
  const labelOf = (el) => {
    const ids = el.getAttribute('aria-labelledby');
    return squash(el.getAttribute('aria-label') || '') ||
      (ids ? squash(ids.split(/\\s+/).map((id) => textOf(document.getElementById(id))).join(' ')) : '') ||
      (el.tagName === 'FIELDSET' ? seen(el.querySelector(':scope > legend')) : '');
  };
  const context = (item, card, labels, rows) => {
    if (!card) return '';
    for (let e = item.el.parentElement; labels && e; e = e === card ? null : e.parentElement) {
      const label = labelOf(e);
      if (label) return clip(label, 60);
    }
    const own = () => item.name ? squash(seen(card).replace(pattern(item.name, true, 'giu'), ' ')) : seen(card);
    const row = rows && card.matches(LINES);
    const text = firstSeen(card.querySelectorAll(HEADINGS)) || (row && own()) ||
      firstSeen([...card.querySelectorAll('a[href]')].filter((a) => a !== item.el)) || (row ? '' : own());
    return clip(text, 60);
  };
  const bytes = (n) => n < 1000 ? `${n} B` : `${(n / 1000).toFixed(1)} kB`;
  const data = (url) => url.length <= 60 ? url
        : `${url.slice(0, Math.min(40, url.indexOf(',') < 0 ? 40 : url.indexOf(',') + 1))}\\u2026(${bytes(url.length)})`;
  const short = (href) => {
    if (/^data:/i.test(href)) return data(href);
    try {
      const u = new URL(href);
      return u.origin !== 'null' && u.origin === location.origin ? u.pathname + u.search + u.hash : href;
    } catch (e) { return href; }
  };
  const line = (item, unmarked) => {
    const s = state(item.el);
    const ref = refOf(item.el);
    remember(ref, item);
    let text = `${ref} ${item.role}`;
    if (item.name) text += ` ${item.name}`;
    if (item.context) text += ` (${item.context})`;
    if (item.href) text += ` -> ${clip(short(item.href), 120)}`;
    if ('checked' in s) text += s.checked ? ' [x]' : ' [ ]';
    if ('value' in s) text += ` = ${s.value}`;
    if (s.options) text += ` {${s.options.join('|')}}`;
    if (item.disabled) text += ' (disabled)';
    if (!unmarked && item.el === document.activeElement) text += ' [focused]';
    return text;
  };
  const lineOf = (el, unmarked) => line({el, role: role(el), name: clip(name(el), 80), disabled: disabled(el)}, unmarked);
  const encoder = new TextEncoder();
  const pack = (out, list, from, budget) => {
    const lines = [];
    let used = 0, at = from;
    for (; at < list.length; at++) {
      const text = line(list[at]), size = encoder.encode(text).length + 1;
      if (lines.length && used + size > budget) break;
      used += size;
      lines.push(text);
    }
    out.elements = lines.join('\\n');
    out.elementCount = list.length;
    out.next_from = at < list.length ? at : null;
  };
  const bare = (s) => s.replace(/[\\s\\[\\]|()]/g, '');
  const besides = (h) => h.parentElement ?
    [...h.parentElement.querySelectorAll('a, button')].filter((x) => !h.contains(x)).map(textOf).join('') : '';
  const main = () => {
    const root = document.querySelector('main, [role=main]');
    return root && (root.innerText || '').trim().length > 200 ? root : document.body;
  };
  const viewer = (area, first, root) => {
    let box = area.parentElement;
    for (let hops = 0; box && box !== root && hops < 4; hops++, box = box.parentElement) {
      const shown = box.innerText;
      if (shown.includes(first)) {
        return !box.querySelector('h1, h2, h3, h4, h5, h6') && shown.length <= 2 * area.value.length + 400 ?
          shown.trim() : '';
      }
    }
    return '';
  };
  const code = (text, root) => {
    for (const area of root.querySelectorAll('textarea[readonly], textarea[aria-readonly=true]')) {
      const value = area.value;
      if (!value.trim()) continue;
      const first = value.split('\\n').map((l) => l.trim()).find((l) => l.length > 8);
      const shown = first ? viewer(area, first, root) : '';
      const i = shown ? text.indexOf(shown) : -1;
      text = i >= 0 ? text.slice(0, i) + value + text.slice(i + shown.length)
        : text.includes(first || value.trim()) ? text : `${text}\\n\\n${value}`;
    }
    return text;
  };
  const reading = () => {
    const root = main();
    const text = root ? code(root.innerText, root) : '';
    const pieces = [], headings = [];
    let at = 0, length = 0;
    const put = (piece) => { pieces.push(piece); length += piece.length; };
    const lineEnd = (i) => { const end = text.indexOf('\\n', i); return end < 0 ? text.length : end; };
    for (const h of root ? [...root.querySelectorAll('h1, h2, h3, h4, h5, h6')].slice(0, 400) : []) {
      const heading = squash(h.innerText);
      if (!heading) continue;
      const alone = (i) => {
        const rest = text.slice(i + heading.length, lineEnd(i));
        return (i === 0 || text[i - 1] === '\\n') && (!rest.trim() || bare(rest) === bare(besides(h)));
      };
      let i = text.indexOf(heading, at);
      while (i >= 0 && !alone(i)) i = text.indexOf(heading, i + 1);
      if (i < 0) continue;
      const level = Number(h.tagName[1]);
      put(text.slice(at, i));
      headings.push({offset: length, level, text: heading});
      put(`${'#'.repeat(level)} ${heading}`);
      at = lineEnd(i);
    }
    put(text.slice(at));
    return {text: pieces.join(''), headings};
  };
  const pattern = (words, word, flags) => {
    const quoted = words.replace(/[.*+?^${}()|[\\]\\\\]/g, '\\\\$&');
    return new RegExp(word ? `(?<![\\\\p{L}\\\\p{N}_])${quoted}(?![\\\\p{L}\\\\p{N}_])` : quoted, flags);
  };
  const tokens = (words) => {
    const seen = new Set();
    return squash(words).split(' ').filter((w) => w && !seen.has(w.toLowerCase()) && seen.add(w.toLowerCase()));
  };
  const near = 60;
  const sectionOf = (doc, i) => {
    let at = -1;
    while (at + 1 < doc.headings.length && doc.headings[at + 1].offset <= i) at++;
    return at < 0 ? '' : ` [${at} ${clip(doc.headings[at].text, 40)}]`;
  };
  const windows = (text, start, end, re, score) => {
    const found = [];
    for (const m of text.slice(start, end).matchAll(re)) {
      const i = start + m.index, a = Math.max(start, i - near), b = Math.min(end, i + m[0].length + near);
      const n = score(text.slice(a, b));
      if (n) found.push({i, a, b, n});
    }
    return found;
  };
  const best = (found) => {
    const most = found.reduce((n, w) => Math.max(n, w.n), 0), kept = [];
    for (const w of found) if (w.n === most && !(kept.length && w.i < kept[kept.length - 1].b)) kept.push(w);
    return kept;
  };
  const textMatches = (out, o, doc, start, end) => {
    const text = doc.text, each = tokens(o.find).map((w) => pattern(w, o.word, 'iu'));
    const score = (s) => each.filter((re) => re.test(s)).length;
    const full = each.length ? windows(text, start, end, new RegExp(each[0].source, 'giu'), (s) => score(s) === each.length) : [];
    const some = !full.length && each.length > 1;
    const found = some ? best(windows(text, start, end, new RegExp(each.map((re) => re.source).join('|'), 'giu'), score)) : full;
    const shown = found.filter((w) => w.i >= o.offset);
    out.matches = shown.slice(0, o.matchLimit)
      .map(({i, a, b}) => `@${i}${sectionOf(doc, i)} ${a > start ? '\\u2026' : ''}${squash(text.slice(a, b))}${b < end ? '\\u2026' : ''}`)
      .join('\\n');
    out.matchCount = found.length;
    out.next = shown.length > o.matchLimit ? shown[o.matchLimit].i : null;
    if (some && found.length && found[0].n < each.length) out.matchBy = [found[0].n, each.length];
  };
  const elementMatches = (out, o, list) => {
    const each = tokens(o.find).map((w) => pattern(w, o.word, 'iu')), pool = each.length ? list : [];
    const has = (s) => each.every((re) => re.test(s)), some = (s) => each.some((re) => re.test(s));
    const named = pool.filter((item) => item.context ? (!item.name || some(item.name)) && has(`${item.name} ${item.context}`)
                                                      : has(item.name));
    pack(out, named.length ? named : pool.filter((item) => item.href && has(`${item.name} ${item.href}`)).slice(0, o.hrefLimit),
         o.from, o.budget);
  };
  const section = (doc, which) => {
    const hs = doc.headings, key = String(which).toLowerCase();
    const i = /^[0-9]+$/.test(key) ? Number(key) : hs.findIndex((h) => h.text.toLowerCase() === key);
    const at = i >= 0 && i < hs.length ? i : hs.findIndex((h) => h.text.toLowerCase().includes(key));
    if (at < 0) return null;
    const after = hs.slice(at + 1).find((h) => h.level <= hs[at].level);
    return {start: hs[at].offset, end: after ? after.offset : doc.text.length,
            heading: `${'#'.repeat(hs[at].level)} ${hs[at].text}`};
  };
  const likeliest = (doc, which) => {
    const each = tokens(String(which)).map((w) => pattern(w, false, 'giu'));
    if (!each.length) return null;
    const hs = doc.headings, edges = [0, ...hs.map((h) => h.offset), doc.text.length];
    let best = null, most = 0;
    for (let k = 0; k + 1 < edges.length; k++) {
      const chunk = doc.text.slice(edges[k], edges[k + 1]);
      const score = Math.min(...each.map((re) => (chunk.match(re) || []).length));
      if (score > most) { most = score; best = k; }
    }
    if (best === null) return null;
    const h = hs[best - 1];
    return {start: edges[best], end: edges[best + 1], heading: h ? `${'#'.repeat(h.level)} ${h.text}` : '(top)', likeliest: true};
  };
  const outline = (doc, budget) => {
    const lines = [];
    let used = 0;
    for (const [i, h] of doc.headings.entries()) {
      const text = `${i} @${h.offset} ${'#'.repeat(h.level)} ${h.text}`, size = encoder.encode(text).length + 1;
      if (budget && used + size > budget) { lines.push(`(${doc.headings.length - i} more)`); break; }
      used += size;
      lines.push(text);
    }
    return lines.join('\\n');
  };
  const STATES = ['open', 'hidden', 'class', 'disabled', 'value', 'aria-hidden', 'aria-expanded', 'aria-pressed',
                  'aria-checked', 'aria-selected', 'aria-disabled'];
  let mutations = 0, last = performance.now();
  const loaded = performance.getEntriesByType('navigation')[0];
  if (loaded && loaded.loadEventEnd > 0) last = loaded.loadEventEnd;
  const SHOWING = ['open', 'hidden', 'aria-hidden'];
  new MutationObserver((records) => {
    const real = records.filter((r) => r.type !== 'attributes' || r.target.getAttribute(r.attributeName) !== r.oldValue);
    mutations += real.length;
    if (real.some((r) => r.type !== 'attributes' || SHOWING.includes(r.attributeName))) last = performance.now();
  }).observe(document, {childList: true, subtree: true, characterData: true, attributeFilter: STATES, attributeOldValue: true});
  const token = Math.random().toString(36).slice(2);
  const focused = () => {
    const el = document.activeElement;
    return el && el !== document.body && el !== document.documentElement ? lineOf(el) : null;
  };
  const head = (focus) => {
    const top = dialog();
    const out = {url: location.href, title: document.title, mutations, quiet: Math.round(performance.now() - last), token};
    if (top) { out.dialog = dialogName(top); out.dialogId = dialogId(top); }
    if (focus) out.focus = focused();
    return out;
  };
  const opensPage = (target) => !!target && !/^_(self|top|parent)$/i.test(target);
  const click = (el) => {
    let navigated = null, submitted = null, clicked = null, downloads = false;
    const before = location.href;
    const hear = (e) => {
      if (e.downloadRequest != null) downloads = true;
      else if (!e.destination.sameDocument) navigated = e;
    };
    const submit = (e) => { submitted = e; };
    const press = (e) => { clicked = e; };
    if (window.navigation) navigation.addEventListener('navigate', hear);
    addEventListener('submit', submit, true);
    addEventListener('click', press, true);
    try { el.click(); } finally {
      if (window.navigation) navigation.removeEventListener('navigate', hear);
      removeEventListener('submit', submit, true);
      removeEventListener('click', press, true);
    }
    const link = el.closest('a[href], area[href]');
    const sent = submitted && !submitted.defaultPrevented;
    const target = sent ? (submitted.submitter && submitted.submitter.getAttribute('formtarget')) ||
                          submitted.target.getAttribute('target')
                        : link && link.getAttribute('target');
    const loads = (!!navigated && !navigated.defaultPrevented) || (!!sent && !opensPage(target));
    const routes = !loads && !!link && !!clicked && clicked.defaultPrevented && page(hrefOf(link)) !== page(before);
    return {loads, opens: opensPage(target) && (sent || (!!clicked && !clicked.defaultPrevented)), routes, downloads};
  };
  const setValue = (el, value) => {
    const prototype = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype
          : el.tagName === 'SELECT' ? HTMLSelectElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(prototype, 'value').set.call(el, value);
    el.dispatchEvent(new Event('input', {bubbles: true}));
    el.dispatchEvent(new Event('change', {bubbles: true}));
  };
  const choose = (el, value) => {
    const option = [...el.options].find((o) => o.value === value) || [...el.options].find((o) => squash(o.text) === value);
    if (!option) return {error: 'no-option', ...state(el)};
    setValue(el, option.value);
    return {};
  };
  const fill = (el, value) => {
    if (el.tagName === 'SELECT') return typeof value === 'boolean' ? {error: 'not-a-checkbox'} : choose(el, String(value));
    if (el.tagName === 'INPUT' && /^(checkbox|radio)$/.test(el.type)) {
      const want = value === true || /^(true|on|yes|1|checked)$/i.test(String(value));
      if (el.checked !== want) el.click();
      return {};
    }
    if (typeof value === 'boolean') return {error: 'not-a-checkbox'};
    if (el.tagName === 'INPUT' && SETTABLE.test(el.type)) { setValue(el, String(value)); return {}; }
    if (!textField(el)) return {error: 'not-a-field'};
    el.focus();
    if (value === '') {
      if (el.isContentEditable) { el.textContent = ''; el.dispatchEvent(new Event('input', {bubbles: true})); }
      else setValue(el, '');
      return {};
    }
    if (el.select) el.select(); else getSelection().selectAllChildren(el);
    return {type: true};
  };
  window.__romacsRead = {
    token,
    read(o) {
      const out = head();
      const list = o.include !== 'text' ? items(o.include === 'outline' && !o.find) : [];
      const doc = o.include !== 'elements' ? reading() : null;
      const part = doc && o.section != null ? section(doc, o.section) || likeliest(doc, o.section)
            : (doc && {start: 0, end: doc.text.length});
      if (doc && o.section != null) {
        if (!part) return {...out, error: 'no-section', outline: outline(doc, 1500),
                                elementCount: (o.include !== 'text' ? list : items(true)).length};
        out.section = part.heading;
        if (part.likeliest) out.sectionBy = 'words';
      }
      if (o.find) {
        if (doc) textMatches(out, o, doc, part.start, part.end);
        if (o.include !== 'text') elementMatches(out, o, list);
        return out;
      }
      if (o.include === 'elements' || o.include === 'both') pack(out, list, o.from, o.budget);
      if (o.include === 'text' || o.include === 'both') {
        const from = Math.max(part.start, o.offset);
        out.text = doc.text.slice(from, Math.min(part.end, from + o.textLimit));
        out.offset = from;
        out.next = from + o.textLimit < part.end ? from + o.textLimit : null;
      }
      if (o.include === 'outline') { out.outline = outline(doc, o.budget); out.elementCount = list.length; }
      if (doc) out.textLength = doc.text.length;
      return out;
    },
    act(ref, action, value) {
      const el = elementOf(ref);
      if (!el) return {gone: true};
      if (action === 'click') return click(el);
      if (action === 'focus') { el.focus(); return {}; }
      const did = fill(el, value);
      if (!did.error && !did.type && el.isConnected) did.line = lineOf(el, true);
      return did;
    },
    state(ref) {
      const el = elementOf(ref);
      return el ? {line: lineOf(el, true)} : {gone: true};
    },
    head,
    call(base, name, ...args) {
      if (nextId < base) nextId = base;
      const value = window.__romacsRead[name](...args);
      return {value, next: nextId};
    }
  };
  return token;
})()"
  "The read world's functions, installed once in it as
`window.__romacsRead': `read', `act', `state' and `head'.  Returns the
world's token, which its callers check it still has.")

(defconst romacs-browser--read-world
  (list "romacs-read" "__romacsRead" romacs-browser--read-script)
  "The read world, as `romacs-browser-world-call' takes it.")

(defvar romacs-browser--read-refs (make-hash-table)
  "Each page's next element ref: a new document's refs go on from its
last one's, so a ref names one element for the life of its page.")

(defun romacs-browser--read-call (page gesture timeout function &rest args)
  "Call the read world FUNCTION in PAGE with ARGS, JSON values, as the
user's own act when GESTURE, in TIMEOUT seconds at most (10 when nil),
and return its value (`romacs-browser-world-call').  Refs it gives go on
from PAGE's last (`romacs-browser--read-refs')."
  (let ((reply (romacs-browser-world-call page romacs-browser--read-world "call"
                                          (append (list (gethash page romacs-browser--read-refs 0) function) args)
                                          timeout gesture)))
    (puthash page (max (gethash page romacs-browser--read-refs 0) (plist-get reply :next)) romacs-browser--read-refs)
    (plist-get reply :value)))

(defun romacs-browser--read-forget (page type _plist)
  "Forget PAGE's refs once its event TYPE says it is closed."
  (when (eq type 'closed) (remhash page romacs-browser--read-refs)))

(add-hook 'romacs-browser-page-functions #'romacs-browser--read-forget)

(defun romacs-browser-read (page options &optional timeout)
  "PAGE's document as OPTIONS, a plist, ask, as a plist, in TIMEOUT
seconds at most (10 when nil): its :url, :title, :mutations and :quiet
\(`romacs-browser-read-head'), and as :include says, \"elements\",
\"text\", \"both\" or \"outline\":
- :elements, lines from the :from-th on while they take :budget bytes,
  :elementCount in all, :next_from the index of the rest or nil;
- :text, :textLimit characters from :offset, :textLength in all, :next
  the offset of the rest or nil;
- :outline, a line `INDEX @OFFSET # HEADING' a heading, while they take
  :budget bytes (0 for all), and :elementCount.
With :section, a heading's index or name, the text is that heading's
section, and :section its heading; else the stretch between two headings
where its words occur most, and :sectionBy \"words\"; else :error
`no-section', with :outline and :elementCount.  With :find, words (whole
words when :word), unless :include is \"elements\": :matches, a line
`@OFFSET [INDEX HEADING] TEXT' each of :matchLimit places from :offset
on where they all occur near each other (where none has them all,
those with the most of them, and :matchBy [MOST ALL]), :matchCount in
all, :next the offset of the rest or nil; unless :include is \"text\":
the :elements whose name has them all (with its context, when the name
has one of them), else the first :hrefLimit whose name and link have
them, paged as above."
  (romacs-browser--read-call page nil timeout "read" (romacs-browser--read-options options)))

(defun romacs-browser--read-options (options)
  "OPTIONS, a plist, as the JSON object `read' takes."
  (let ((object (make-hash-table :test #'equal)))
    (cl-loop for (key value) on options by #'cddr
             do (puthash (substring (symbol-name key) 1) (if (null value) :null value) object))
    object))

(defun romacs-browser-read-act (page ref action &optional value)
  "Do ACTION to PAGE's element REF as the user's own act, and return what
it did as a plist: `click' gives :loads when another document starts
loading, :opens when a page opens, :routes when the page took over a
link to another URL (as a script that routes in the page does), and
:downloads when it starts a download;
`focus' nothing; `fill' sets it to VALUE as typing or choosing would:
:type when VALUE is for the caller to type now (the field focused, its
text selected), else its elements :line after (none when the fill took
it away), or :error: `no-option'
\(with its :options), `not-a-checkbox' for a boolean VALUE, or
`not-a-field'.  :gone
when there is no element REF any more."
  (romacs-browser--read-call page (eq action 'click) nil "act" ref (symbol-name action) (or value :null)))

(defun romacs-browser-read-state (page ref)
  "PAGE's element REF as an elements line, (:line LINE), or (:gone t)."
  (romacs-browser--read-call page nil nil "state" ref))

(defun romacs-browser-read-head (page &optional timeout focus)
  "PAGE's :url and :title as its document says them, how many changes
the document had (:mutations) and for how many milliseconds it has had
none (:quiet), the :token of the world that read them, a new one for
each document, and with FOCUS the line of the element that has the
:focus, or nil; in TIMEOUT seconds at most (10 when nil)."
  (if focus
      (romacs-browser--read-call page nil timeout "head" t)
    (romacs-browser--read-call page nil timeout "head")))

(provide 'romacs-browser-read)
;;; romacs-browser-read.el ends here
