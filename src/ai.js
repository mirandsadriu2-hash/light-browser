// Runs only when an AI app uses a tab, in a separate world the page cannot see or change.
(() => {
  if (globalThis.lb) return;
  const refs = new Map(), numbers = new WeakMap();
  let next = 1;
  const number = (e) => {
    if (!numbers.has(e)) { numbers.set(e, next); refs.set(next++, new WeakRef(e)); }
    return numbers.get(e);
  };
  const clean = (s) => (s || '').replace(/\s+/g, ' ').trim();
  const secret = (e) => e.type === 'password' || /^cc-|one-time-code|password/.test(e.autocomplete || '');
  const get = (n) => {
    const e = refs.get(n) && refs.get(n).deref();
    if (!e || !e.isConnected) throw new Error('Element ' + n + ' is no longer on the page. Use read_page again.');
    return e;
  };
  const ROLES = /^(button|link|tab|menuitem|menuitemcheckbox|menuitemradio|checkbox|radio|option|switch|combobox|textbox|searchbox|slider)$/;
  const kind = (e) => {
    const role = e.getAttribute('role');
    if (e.tagName === 'A' && e.href) return 'link';
    if (e.tagName === 'BUTTON' || e.tagName === 'SUMMARY') return 'button';
    if (e.tagName === 'SELECT') return 'list';
    if (e.tagName === 'TEXTAREA') return 'field';
    if (e.tagName === 'INPUT') return /^(button|submit|reset|image)$/.test(e.type) ? 'button' : /^(checkbox|radio)$/.test(e.type) ? e.type : e.type === 'hidden' ? '' : 'field';
    if (role && ROLES.test(role)) return role;
    if (e.isContentEditable && !(e.parentElement && e.parentElement.isContentEditable)) return 'field';
    return e.hasAttribute('onclick') ? 'button' : '';
  };
  const name = (e) => clean(
    e.getAttribute('aria-label') ||
    (e.labels && e.labels[0] && e.labels[0].innerText) ||
    (/^(INPUT|TEXTAREA|SELECT)$/.test(e.tagName) ? e.placeholder || (/^(button|submit|reset)$/.test(e.type) && e.value) || e.name : e.innerText) ||
    e.title || (e.querySelector && e.querySelector('img[alt]') && e.querySelector('img[alt]').alt)).slice(0, 150);
  const describe = (e, k) => {
    let s = '[' + number(e) + '] ' + k + ' "' + name(e) + '"';
    if (k === 'link') s += ' ' + (e.origin === location.origin ? e.pathname + e.search : e.href).slice(0, 120);
    if (k === 'checkbox' || k === 'radio') s += e.checked ? ' (on)' : ' (off)';
    if (k === 'list') s += ' = "' + clean(e.selectedOptions[0] && e.selectedOptions[0].text) + '" options: ' + [...e.options].slice(0, 30).map((o) => clean(o.text)).join(' | ');
    if (k === 'field') s += secret(e) ? ' (only the user may fill this)' : ' = "' + clean(e.value === undefined ? e.innerText : e.value).slice(0, 200) + '"';
    return e.disabled ? s + ' (disabled)' : s;
  };
  const read = () => {
    const out = [];
    let line = '';
    const end = () => { if (line.trim()) out.push(line.trim()); line = ''; };
    const walk = (n) => {
      if (n.nodeType === 3) { line += n.data.replace(/\s+/g, ' '); return; }
      if (n.nodeType !== 1 || /^(SCRIPT|STYLE|NOSCRIPT|TEMPLATE|HEAD)$/i.test(n.tagName) || n.tagName === 'svg') return;
      if (!n.checkVisibility({ visibilityProperty: true }) && getComputedStyle(n).display !== 'contents') return;
      const k = kind(n);
      if (k) { end(); out.push(describe(n, k)); return; }
      if (n.tagName === 'IFRAME') { end(); out.push('(embedded frame ' + clean(n.title || n.src).slice(0, 100) + ', not readable: use screenshot)'); return; }
      if (n.tagName === 'IMG') { if (n.alt) line += ' (image: ' + clean(n.alt).slice(0, 100) + ') '; return; }
      const h = /^H([1-6])$/.exec(n.tagName), block = !/^inline/.test(getComputedStyle(n).display);
      if (block) end();
      if (h) line = '#'.repeat(+h[1]) + ' ';
      if (n.tagName === 'LI') line = '- ';
      for (const c of (n.shadowRoot || n).childNodes) walk(c);
      if (n.tagName === 'BR' || block) end();
    };
    if (document.body) walk(document.body);
    end();
    return out.join('\n');
  };
  globalThis.lb = {
    read(from) {
      const all = read(), part = all.slice(from, from + 25000);
      return { title: document.title, url: location.href, text: part, total: all.length, next: from + part.length };
    },
    point(n) {
      const e = get(n);
      if (e.disabled) throw new Error('That element is disabled.');
      e.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
      const r = [...e.getClientRects()].find((r) => r.width > 0 && r.height > 0);
      if (!r) throw new Error('That element is not visible.');
      const x = r.x + r.width / 2, y = r.y + r.height / 2;
      let top = document.elementFromPoint(x, y);
      while (top && top.shadowRoot && top.shadowRoot.elementFromPoint(x, y) && top.shadowRoot.elementFromPoint(x, y) !== top) top = top.shadowRoot.elementFromPoint(x, y);
      const label = top && top.closest && top.closest('label');
      if (!top || !(e.contains(top) || top.contains(e) || (label && label.control === e) || top.getRootNode().host === e))
        throw new Error('Something covers that element: ' + (top ? '<' + top.tagName.toLowerCase() + '> "' + clean(top.innerText).slice(0, 80) + '"' : 'outside the screen') + '. Close it first.');
      return { x, y };
    },
    prepare(n, text) {
      const e = get(n);
      if (secret(e)) throw new Error('Passwords, codes and card details are not filled in by AI. Ask the user to type it in the browser.');
      if (e.disabled || e.readOnly) throw new Error('That field cannot be changed.');
      if (e.tagName === 'SELECT') {
        const o = [...e.options].find((o) => clean(o.text) === clean(text)) || [...e.options].find((o) => clean(o.text).toLowerCase().includes(clean(text).toLowerCase()));
        if (!o) throw new Error('No such option.');
        e.value = o.value;
        e.dispatchEvent(new Event('input', { bubbles: true }));
        e.dispatchEvent(new Event('change', { bubbles: true }));
        return { done: true };
      }
      if (e.tagName !== 'TEXTAREA' && !e.isContentEditable && !(e.tagName === 'INPUT' && kind(e) === 'field')) throw new Error('That is not a text field.');
      e.scrollIntoView({ block: 'center', behavior: 'instant' });
      e.focus();
      if (e.select) e.select(); else getSelection().selectAllChildren(e);
      return { done: false };
    },
    // Keys must not land in a secret field either.
    safeFocus() {
      let e = document.activeElement;
      while (e && e.shadowRoot && e.shadowRoot.activeElement) e = e.shadowRoot.activeElement;
      return !(e && secret(e));
    },
    scroll(dir, n) {
      if (n) get(n).scrollIntoView({ block: 'center', behavior: 'instant' });
      else if (dir === 'top') scrollTo({ top: 0, behavior: 'instant' });
      else if (dir === 'bottom') scrollTo({ top: document.documentElement.scrollHeight, behavior: 'instant' });
      else scrollBy({ top: innerHeight * 0.85 * (dir === 'up' ? -1 : 1), behavior: 'instant' });
      return { y: Math.round(scrollY), height: document.documentElement.scrollHeight, screen: innerHeight };
    },
    has: (text) => !!document.body && document.body.innerText.includes(text),
  };
})()
