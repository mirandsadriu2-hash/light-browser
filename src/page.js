// Runs at the start of every page and frame. Tells the browser five things: a link was
// middle-clicked, whether something typed here would be lost if the tab unloaded, and
// whether a call, camera or microphone is running (the engine does not protect those itself),
// how far a video has played, so it can continue there next time, and that "Add to Chrome" was
// pressed in the Chrome Web Store, where the button would otherwise wait for Chrome forever.
// KEY is random per tab, so pages cannot fake these messages.
(() => {
  const w = window.chrome && window.chrome.webview;
  if (!w || (window !== top && parent !== top)) return;
  const post = w.postMessage.bind(w);
  const KEY = '__KEY__';

  const typed = new Set();
  let dirty = false;
  const isSearch = (e) =>
    e.type === 'search' || /^(searchbox|combobox)$/.test(e.getAttribute('role') || '') ||
    /^(q|query|search|search_query)$/i.test(e.name || '') || !!e.closest('[role=search]');
  const check = () => {
    let now = false;
    for (const e of typed) {
      const text = e.value === undefined ? e.textContent : e.value;
      if (e.isConnected && text && text.trim()) now = true;
    }
    if (now !== dirty) {
      dirty = now;
      post(KEY + (now ? '+' : '-'));
    }
  };
  addEventListener('input', (e) => {
    const t = e.composedPath()[0];
    if (!e.isTrusted || !t || !t.getAttribute || isSearch(t)) return;
    if (/^(checkbox|radio|range|button|submit)$/.test(t.type || '')) return;
    typed.add(t);
    if (!dirty) check();
  }, true);
  // A sent chat message or cleared box no longer counts.
  document.addEventListener('visibilitychange', () => { if (document.hidden) check(); });

  const live = new Set();
  let calling = false;
  const setLive = (o, on) => {
    if (on) live.add(o); else live.delete(o);
    if (calling !== live.size > 0) {
      calling = !calling;
      post(KEY + (calling ? 'c' : 'x'));
    }
  };
  const wrap = (type, name, before) => {
    const proto = type && type.prototype;
    const real = proto && proto[name];
    if (!real) return;
    proto[name] = function (...args) {
      const after = before(this);
      const result = real.apply(this, args);
      if (after && result && result.then) result.then(after, () => {});
      return result;
    };
  };
  const seen = new WeakSet();
  wrap(window.RTCPeerConnection, 'setLocalDescription', (pc) => {
    if (seen.has(pc)) return;
    seen.add(pc);
    pc.addEventListener('connectionstatechange', () => setLive(pc, pc.connectionState === 'connected'));
  });
  wrap(window.RTCPeerConnection, 'close', (pc) => setLive(pc, false));
  wrap(window.MediaStreamTrack, 'stop', (track) => setLive(track, false));
  const capture = () => (stream) => {
    for (const track of stream.getTracks()) {
      setLive(track, true);
      track.addEventListener('ended', () => setLive(track, false));
    }
  };
  wrap(window.MediaDevices, 'getUserMedia', capture);
  wrap(window.MediaDevices, 'getDisplayMedia', capture);

  // These players remember the place themselves, and break if somebody else moves them.
  const ownResume = /(^|\.)(netflix|disneyplus|primevideo|max|hbomax|hulu)\.com$/.test(location.hostname);
  const videoKey = () => {
    const u = new URL(location.href);
    if (/(^|\.)youtube(-nocookie)?\.com$/.test(u.hostname)) {
      const id = u.searchParams.get('v') || (/^\/(?:embed|shorts|live)\/([\w-]+)/.exec(u.pathname) || [])[1];
      return id && 'https://www.youtube.com/watch?v=' + id;
    }
    for (const k of [...u.searchParams.keys()]) if (/^(t|start|time_continue|utm_.*|fbclid|gclid)$/.test(k)) u.searchParams.delete(k);
    u.hash = '';
    return u.href;
  };
  const asksForTime = () => /[?&#](t|start|time_continue)=/.test(location.href);
  const reloaded = () => (performance.getEntriesByType('navigation')[0] || {}).type === 'reload';
  let now = null;
  const onVideo = (e) => {
    const v = e.target;
    if (ownResume || !(v instanceof HTMLVideoElement) || !(v.duration >= 60) || v.duration === Infinity) return;
    const box = v.getBoundingClientRect(), key = videoKey();
    if (!key || document.querySelector('.ad-showing')) return;
    if (!now || now.v !== v || now.key !== key || Math.abs(now.dur - v.duration) > 1) {
      if (box.width < 300 || box.height < 150) return;
      now = { v, key, dur: v.duration, ready: 0, asked: Date.now(), saved: 0 };
      post(KEY + '?' + key + '\n' + v.duration);
      return;
    }
    const t = Date.now();
    // Until the old place is known, do not overwrite it.
    if (!now.ready && t - now.asked > 5000) now.ready = t;
    if (!now.ready || t - now.ready < 2000) return;
    if (e.type === 'timeupdate' && t - now.saved < 5000) return;
    now.saved = t;
    post(KEY + 'v' + key + '\n' + v.duration + '\n' + (v.ended ? v.duration : v.currentTime));
  };
  for (const type of ['timeupdate', 'pause', 'seeked', 'ended']) addEventListener(type, onVideo, true);
  w.addEventListener('message', (e) => {
    const m = e.data;
    if (!now || now.ready || !m || m.lbVideo !== now.key) return;
    now.ready = Date.now();
    // A link to a certain moment wins, unless this is the same page coming back.
    if (asksForTime() && !reloaded() && !m.back) return;
    if (m.pos && now.v.currentTime < m.pos - 3) now.v.currentTime = m.pos;
  });

  const link = (e) => {
    if (!e.isTrusted || e.defaultPrevented || e.shiftKey || e.altKey) return;
    const middle = e.type === 'auxclick' && e.button === 1;
    const ctrl = e.type === 'click' && e.button === 0 && e.ctrlKey;
    if (!middle && !ctrl) return;
    const a = e.composedPath().find((n) => (n.tagName === 'A' || n.tagName === 'AREA') && n.href);
    if (!a || !/^https?:/.test(a.href) || a.hasAttribute('download')) return;
    e.preventDefault();
    post(KEY + '>' + a.href + '\n' + (a.textContent || '').trim().slice(0, 200));
  };
  addEventListener('click', link);
  addEventListener('auxclick', link);

  if (location.hostname === 'chromewebstore.google.com') {
    addEventListener('click', (e) => {
      if (!e.isTrusted || !location.pathname.startsWith('/detail/')) return;
      // The word is the same in every language.
      const b = e.composedPath().find((n) => n.tagName === 'BUTTON');
      if (!b || !/\bChrome\b/.test(b.textContent)) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      post(KEY + 'i');
    }, true);
  }
})();
