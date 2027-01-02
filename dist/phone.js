// ============================================================
// CollabVNC — the phone layout and touch input
// ============================================================
// Loaded after app.js and built on its functions and state, so the phone is
// the same app arranged for a hand: below about 700 px wide (or on a short
// touch screen) body.phone switches phone.css on, the session bar moves to the
// bottom with a few large buttons and a More sheet, chat and notes open as a
// sheet, and the back gesture closes whatever is on top. Touch input works on
// any touch screen: the same gestures as the browser client (one finger drags
// with the left button, two pan and pinch, three swipe between a Mac's
// desktops), plus a two-finger tap to right-click, two-finger scrolling while
// the view isn't zoomed in, and a trackpad mode with its own pointer.

(function () {
  'use strict';

  const PHONE_MQ = matchMedia('(max-width: 700px), (max-height: 500px) and (pointer: coarse)');
  const IS_ANDROID = /Android/i.test(navigator.userAgent);
  const POINTER_KEY = 'collabvnc.pointerMode';
  const el = (tag, cls, html) => { const e = document.createElement(tag); if (cls) e.className = cls; if (html != null) e.innerHTML = html; return e; };
  const ICON = {
    more: '<svg viewBox="0 0 24 24"><circle cx="5" cy="12" r="1.6"/><circle cx="12" cy="12" r="1.6"/><circle cx="19" cy="12" r="1.6"/></svg>',
    plus: '<svg viewBox="0 0 24 24"><path d="M12 5v14M5 12h14"/></svg>',
    trackpad: '<svg viewBox="0 0 24 24"><rect x="4" y="3" width="16" height="18" rx="3"/><path d="M4 15h16M12 15v6"/></svg>',
    touch: '<svg viewBox="0 0 24 24"><path d="M9 11V5.5a1.5 1.5 0 0 1 3 0V11m0-1.5a1.5 1.5 0 0 1 3 0V11m0-.5a1.5 1.5 0 0 1 3 0V15a6 6 0 0 1-6 6h-.5a6 6 0 0 1-5-2.7L4 15.5a1.5 1.5 0 0 1 2.4-1.8L9 16"/></svg>',
    keyboard: '<svg viewBox="0 0 24 24"><rect x="2.5" y="6" width="19" height="12" rx="2"/><path d="M6 9.5h0M9 9.5h0M12 9.5h0M15 9.5h0M18 9.5h0M8 14h8"/></svg>',
    hide: '<svg viewBox="0 0 24 24"><path d="M6 9l6 6 6-6"/></svg>',
  };

  let phone = false;

  // ---------- Phone or not ----------

  function applyPhone() {
    const on = PHONE_MQ.matches;
    if (on === phone) return;
    phone = on;
    document.body.classList.toggle('phone', on);
    if (on) {
      // The bar lives along the bottom on a phone; the desktop's chosen place
      // is kept for when the window is wide again.
      setToolbarEdge('bottom', false);
      if (expandedConn) setSidebarOpen(false);
    } else {
      closeSheet(moreSheet);
      stopTyping();
      const saved = localStorage.getItem('collabvnc.toolbarDock');
      setToolbarEdge(TOOLBAR_PLACES.includes(saved) ? saved : 'left', false);
    }
    if (expandedConn) requestAnimationFrame(() => { if (fitView) resetZoom(); else applyTransform(); });
  }

  // ---------- The session bar: a few big buttons, the rest under More ----------

  const KEEP = ['expandCloseBtn', 'oskBtn', 'collabBtn', 'termBtn', 'clipBtn', 'filesBtn', 'drawModeBtn'];
  let moreBtn, moreSheet, scrim;
  // Each More row's refresh, run as the sheet opens (what's shown on the bar
  // changes while it's closed, and while the session view was hidden).
  const syncs = [];

  function buildBar() {
    const bar = $('sessionBar');
    for (const id of KEEP) {
      const b = $(id);
      if (!b) continue;
      (id === 'expandCloseBtn' ? b.closest('.win-controls') : b).classList.add('phone-keep');
    }
    moreBtn = el('button', 'btn btn-ghost phone-keep', ICON.more);
    moreBtn.id = 'phoneMoreBtn';
    moreBtn.title = 'More';
    moreBtn.setAttribute('aria-label', 'More');
    moreBtn.addEventListener('click', () => (isOpen(moreSheet) ? closeSheet(moreSheet) : openSheet(moreSheet)));
    bar.appendChild(moreBtn);
    // On a phone the keyboard button opens the system keyboard with a row of
    // the keys it lacks; the app's own full keyboard is under More.
    $('oskBtn').addEventListener('click', (e) => {
      if (!phone) return;
      e.stopImmediatePropagation();
      typing ? stopTyping() : startTyping();
    }, true);
  }

  // A row in More stands in for a button on the desktop bar: tapping it taps
  // that button, and it shows and lights up when the button does.
  function proxyRow(id, label, opts = {}) {
    const src = $(id);
    if (!src) return null;
    const row = el('button', 'phone-row' + (opts.wide ? ' wide' : ''));
    const icon = src.querySelector('svg:not(.ic-on):not(.ic-exit)') || src.querySelector('svg');
    row.innerHTML = (opts.icon || (icon ? icon.outerHTML : '')) + '<span></span>';
    const text = row.querySelector('span');
    const sync = () => {
      const hiddenBy = opts.visibleWith ? $(opts.visibleWith) : src;
      row.hidden = !!(hiddenBy && (hiddenBy.hidden || hiddenBy.closest('[hidden]'))) || src.disabled;
      row.classList.toggle('active', src.classList.contains('active'));
      text.textContent = typeof label === 'function' ? label(src) : label;
    };
    new MutationObserver(sync).observe(src, { attributes: true, attributeFilter: ['hidden', 'class', 'disabled'] });
    if (opts.visibleWith) new MutationObserver(sync).observe($(opts.visibleWith), { attributes: true, attributeFilter: ['hidden'] });
    if (opts.watchText) new MutationObserver(sync).observe($(opts.watchText), { childList: true, characterData: true, subtree: true });
    syncs.push(sync);
    row.addEventListener('click', () => {
      closeSheet(moreSheet);
      // After the sheet has gone, so a pop-up anchored to the screen isn't
      // dismissed by this same tap.
      setTimeout(() => src.click(), opts.delay || 0);
    });
    sync();
    return row;
  }

  function buildMore() {
    scrim = el('div', 'phone-sheet-scrim');
    scrim.addEventListener('click', () => closeTopSheet());
    document.body.appendChild(scrim);

    moreSheet = el('div', 'phone-sheet glass-strong');
    moreSheet.id = 'phoneMore';
    moreSheet.setAttribute('role', 'dialog');
    moreSheet.setAttribute('aria-label', 'More');
    moreSheet.appendChild(sheetHandle(moreSheet));
    const list = el('div', 'phone-more-list');

    const rows = [
      proxyRow('deskmapBtn', 'Desktop map'),
      proxyRow('pictureBtn', 'Picture', { delay: 60 }),
      proxyRow('audioBtn', (b) => (b.classList.contains('active') ? 'Sound on' : 'Sound off')),
      proxyRow('zoomResetBtn', 'Fit to screen'),
      proxyRow('zoomNativeBtn', 'Actual size', { icon: '<svg viewBox="0 0 24 24"><rect x="3.5" y="3.5" width="17" height="17" rx="2"/><path d="M9 9.5l1.5-1v7M14 9.5l1.5-1v7"/></svg>' }),
      proxyRow('fullscreenBtn', (b) => (b.classList.contains('active') ? 'Leave full screen' : 'Full screen')),
      proxyRow('cadBtn', () => ($('cadLabel') ? $('cadLabel').textContent : 'Ctrl+Alt+Del'), { watchText: 'cadLabel' }),
      proxyRow('deskPrevBtn', 'Previous desktop', { visibleWith: 'deskSwitch' }),
      proxyRow('deskNextBtn', 'Next desktop', { visibleWith: 'deskSwitch' }),
    ];
    for (const r of rows) if (r) list.appendChild(r);

    // Volume, while the host's sound is on.
    const vol = $('audioVol');
    if (vol) {
      const row = el('label', 'phone-row wide', '<svg viewBox="0 0 24 24"><path d="M4 9.5h3.5L12 5.5v13l-4.5-4H4z"/><path d="M15.5 9a4 4 0 0 1 0 6"/></svg>');
      const r = el('input'); r.type = 'range'; r.min = vol.min; r.max = vol.max; r.step = vol.step;
      r.setAttribute('aria-label', 'Volume');
      row.appendChild(r);
      const sync = () => { row.hidden = vol.hidden; r.value = vol.value; };
      r.addEventListener('input', () => { vol.value = r.value; vol.dispatchEvent(new Event('input', { bubbles: true })); });
      new MutationObserver(sync).observe(vol, { attributes: true, attributeFilter: ['hidden'] });
      vol.addEventListener('input', sync);
      syncs.push(sync);
      sync();
      list.appendChild(row);
    }

    // Which display the host captures.
    const mon = $('monitorSelect'), monWrap = $('monitorWrap');
    if (mon && monWrap) {
      const row = el('label', 'phone-row wide', monWrap.querySelector('svg').outerHTML);
      const sel = el('select');
      sel.setAttribute('aria-label', 'Display');
      row.appendChild(sel);
      const sync = () => {
        row.hidden = monWrap.hidden;
        sel.innerHTML = mon.innerHTML;
        sel.value = mon.value;
      };
      sel.addEventListener('change', () => { mon.value = sel.value; mon.dispatchEvent(new Event('change', { bubbles: true })); });
      new MutationObserver(sync).observe(monWrap, { attributes: true, attributeFilter: ['hidden'] });
      new MutationObserver(sync).observe(mon, { childList: true, subtree: true, attributes: true });
      mon.addEventListener('change', sync);
      syncs.push(sync);
      sync();
      list.appendChild(row);
    }

    // How touch works: tap where you mean, or a trackpad with its own pointer.
    const modeRow = el('button', 'phone-row wide');
    const syncMode = () => {
      modeRow.innerHTML = (trackpad ? ICON.trackpad : ICON.touch) +
        '<span>' + (trackpad ? 'Pointer: trackpad (tap to switch)' : 'Pointer: touch (tap to switch)') + '</span>';
    };
    modeRow.addEventListener('click', () => { setTrackpad(!trackpad); syncMode(); });
    syncMode();
    list.appendChild(modeRow);

    // The app's own full keyboard: F-keys aside, everything the system one
    // can't send, laid out like the desktop's.
    const oskRow = el('button', 'phone-row wide', ICON.keyboard + '<span>Full keyboard</span>');
    oskRow.addEventListener('click', () => { closeSheet(moreSheet); stopTyping(); setOsk(!oskOn); });
    list.appendChild(oskRow);

    moreSheet.appendChild(list);
    document.body.appendChild(moreSheet);
  }

  // ---------- Sheets ----------

  function isOpen(sheet) { return !!sheet && sheet.classList.contains('open'); }
  function openSheet(sheet) {
    if (sheet === moreSheet) for (const f of syncs) f();
    sheet.classList.add('open');
    scrim.classList.add('show');
    guardBack();
  }
  function closeSheet(sheet) {
    if (!sheet) return;
    sheet.classList.remove('open');
    sheet.style.transform = '';
    if (!isOpen(moreSheet)) scrim.classList.remove('show');
  }
  function closeTopSheet() { closeSheet(moreSheet); }

  // A handle along a sheet's top: drag down to close it, or (for the chat
  // panel) up to make it full height. A tap toggles the height.
  function sheetHandle(sheet, { onClose, onFull } = {}) {
    const h = el('div', 'phone-handle');
    h.setAttribute('aria-hidden', 'true');
    let start = null;
    h.addEventListener('pointerdown', (e) => {
      start = { y: e.clientY, t: performance.now(), moved: false };
      sheet.classList.add('dragging');
      try { h.setPointerCapture(e.pointerId); } catch (_) {}
    });
    h.addEventListener('pointermove', (e) => {
      if (!start) return;
      const dy = e.clientY - start.y;
      if (Math.abs(dy) > 4) start.moved = true;
      sheet.style.transform = dy > 0 ? `translateY(${dy}px)` : '';
    });
    const end = (e) => {
      if (!start) return;
      const dy = e.clientY - start.y, fast = (performance.now() - start.t) < 250;
      sheet.classList.remove('dragging');
      sheet.style.transform = '';
      if (!start.moved) { if (onFull) onFull(); }
      else if (dy > 70 || (fast && dy > 25)) (onClose || (() => closeSheet(sheet)))();
      else if (dy < -40 && onFull) onFull(true);
      start = null;
    };
    h.addEventListener('pointerup', end);
    h.addEventListener('pointercancel', end);
    return h;
  }

  // Chat, notes and the terminal: the side panel, as a sheet with a handle.
  function buildPanelSheet() {
    const side = $('sidebar');
    if (!side) return;
    const handle = sheetHandle(side, {
      onClose: () => { side.classList.remove('full'); setSidebarOpen(false); },
      onFull: (up) => side.classList.toggle('full', up === undefined ? !side.classList.contains('full') : up),
    });
    handle.classList.add('phone-only');
    side.insertBefore(handle, side.firstChild);
    new MutationObserver(() => { if (phone && sidebarOpen()) guardBack(); })
      .observe(document.body, { attributes: true, attributeFilter: ['class'] });
  }

  // ---------- Back: closes what's on top ----------
  // Android's back gesture goes back in the web view's history. One history
  // entry stands guard while anything can be closed; back takes it, the top
  // layer closes, and the guard returns if more is open.

  let guarded = false, dropping = false;
  const visible = (id) => { const e = $(id); return !!e && !e.hidden; };
  const LAYERS = [
    { open: () => visible('connModal'), close: () => clickFirst('#connModal [data-act="cancel"], #connModal .btn-ghost') },
    { open: () => visible('ftWindowModal'), close: () => $('ftwCloseBtn').click() },
    { open: () => visible('settingsModal'), close: () => $('settingsCloseBtn').click() },
    { open: () => visible('picturePop'), close: () => $('pictureBtn').click() },
    { open: () => isOpen(moreSheet), close: () => closeSheet(moreSheet) },
    { open: () => typing, close: () => stopTyping() },
    { open: () => oskOn, close: () => setOsk(false) },
    { open: () => !!expandedConn && sidebarOpen(), close: () => setSidebarOpen(false) },
    { open: () => visible('deskmap'), close: () => $('deskmapBtn').click() },
    { open: () => !!expandedConn && isFullscreen(), close: () => toggleFullscreen() },
    { open: () => !!expandedConn && !$('expandView').hidden, close: () => $('expandCloseBtn').click() },
  ];
  function clickFirst(sel) { const b = document.querySelector(sel); if (b) b.click(); }
  function anyOpen() { return LAYERS.some((l) => l.open()); }
  function guardBack() {
    if (!phone || guarded || !anyOpen()) return;
    history.pushState({ collabvncGuard: true }, '');
    guarded = true;
  }
  window.addEventListener('popstate', () => {
    if (dropping) { dropping = false; return; }
    guarded = false;
    const top = LAYERS.find((l) => l.open());
    if (top) top.close();
    setTimeout(guardBack, 0);
  });
  // Something was closed on screen: take the guard back off, so back doesn't
  // need pressing twice later.
  function dropGuardIfIdle() {
    if (guarded && !anyOpen()) { guarded = false; dropping = true; history.back(); }
  }
  function watchLayers() {
    const mo = new MutationObserver(() => { if (!phone) return; guardBack(); dropGuardIfIdle(); });
    for (const id of ['connModal', 'ftWindowModal', 'settingsModal', 'picturePop', 'expandView', 'deskmap']) {
      const e = $(id);
      if (e) mo.observe(e, { attributes: true, attributeFilter: ['hidden'] });
    }
    mo.observe(document.body, { attributes: true, attributeFilter: ['class'] });
    if (moreSheet) mo.observe(moreSheet, { attributes: true, attributeFilter: ['class'] });
  }

  // A session opens with the screen to itself; chat is a tap away.
  function watchSession() {
    new MutationObserver(() => {
      if (phone && !$('expandView').hidden) setSidebarOpen(false);
    }).observe($('expandView'), { attributes: true, attributeFilter: ['hidden'] });
  }

  // ---------- Home: an Add button where a thumb reaches ----------

  function buildHome() {
    const add = el('button', 'btn btn-primary phone-add', ICON.plus + 'Add');
    add.title = 'Add a connection to this workspace';
    add.addEventListener('click', () => {
      const t = document.querySelector('.tile-add');
      (t || $('emptyAddBtn')).click();
    });
    document.querySelector('.toolbar').appendChild(add);
  }

  // ---------- Files: the phone's own picker ----------
  // A phone can't browse its storage the way a computer can, so the files
  // window gets the system picker for sending files to the host. Fetched
  // files land in the phone's Download folder, where the local pane starts.

  function buildFiles() {
    const pane = $('ftwLocal');
    if (!pane) return;
    const pick = el('input');
    pick.type = 'file';
    pick.multiple = true;
    pick.hidden = true;
    const btn = el('button', 'btn btn-primary phone-upload phone-only-inline',
      '<svg viewBox="0 0 24 24"><path d="M12 16V4M6 10l6-6 6 6M4 20h16"/></svg>Send from phone');
    btn.title = 'Choose files on this phone to send to the host’s folder';
    btn.addEventListener('click', () => pick.click());
    pick.addEventListener('change', async () => {
      const files = [...pick.files];
      pick.value = '';
      for (const f of files) await uploadFile(f);
      renderTransfers();
      startFtPoll();
    });
    pane.querySelector('.ftw-pane-head').appendChild(btn);
    pane.appendChild(pick);
    // "This computer" is a phone here.
    const title = $('ftwLocalTitle');
    const syncTitle = () => { title.textContent = PHONE_MQ.matches ? 'This phone' : 'This computer'; };
    PHONE_MQ.addEventListener('change', syncTitle);
    syncTitle();
  }

  function uploadFile(f) {
    const s = expandedSession();
    if (!s) return Promise.resolve();
    return new Promise((resolve) => {
      const r = new FileReader();
      r.onerror = () => { toast('Could not read ' + f.name, 'error'); resolve(); };
      r.onload = async () => {
        const data = String(r.result);
        try {
          const id = await invoke('ft_upload', {
            sid: s.sid, destPath: ftw.remote.path || '', name: f.name,
            dataB64: data.slice(data.indexOf(',') + 1),
          });
          ftTransfers.set(id, { kind: 'upload', name: f.name, total: f.size, received: 0, done: false, ok: false });
        } catch (e) { toast('Could not send ' + f.name + ': ' + e, 'error'); }
        resolve();
      };
      r.readAsDataURL(f);
    });
  }

  // ---------- Pairing: a QR code from the server's "Connect a phone" ----------
  // The code holds collabvnc://pair?h=<host>&p=<port>&c=<collab port>&n=<name>
  // &fp=<TLS identity>[&pw=1]. Reading it trusts that identity (so there's no
  // first-connection guess) and fills in the Add form.

  function buildPairing() {
    if (!IS_ANDROID) return;
    const actions = document.querySelector('#connModal .modal-actions');
    const scan = el('button', 'btn btn-ghost phone-scan',
      '<svg viewBox="0 0 24 24"><path d="M4 8V5a1 1 0 0 1 1-1h3M16 4h3a1 1 0 0 1 1 1v3M20 16v3a1 1 0 0 1-1 1h-3M8 20H5a1 1 0 0 1-1-1v-3M8 12h8"/></svg>Scan QR code');
    scan.title = 'Scan the QR code from the server’s menu: Connect a phone';
    scan.addEventListener('click', scanPairCode);
    actions.insertBefore(scan, actions.firstChild);
    // A code scanned with the phone's own camera opens the app with its link.
    invoke('plugin:deep-link|get_current').then((urls) => { if (urls && urls.length) openPairLink(urls[0]); }).catch(() => {});
    const ev = window.__TAURI__ && window.__TAURI__.event;
    if (ev && ev.listen) ev.listen('deep-link://new-url', (e) => { const u = e.payload; if (u && u.length) openPairLink(u[0]); });
  }

  async function scanPairCode() {
    try {
      let perm = await invoke('plugin:barcode-scanner|check_permissions');
      if (perm && perm.camera !== 'granted') perm = await invoke('plugin:barcode-scanner|request_permissions');
      if (perm && perm.camera !== 'granted') { toast('CollabVNC needs the camera to scan the code', 'error'); return; }
      const r = await invoke('plugin:barcode-scanner|scan', { windowed: false, formats: ['QR_CODE'] });
      if (r && r.content) openPairLink(r.content);
    } catch (e) {
      if (!/cancel/i.test(String(e))) toast('Could not scan: ' + e, 'error');
    }
  }

  async function openPairLink(url) {
    let u;
    try { u = new URL(url); } catch (_) { u = null; }
    if (!u || u.protocol !== 'collabvnc:' || !/^(\/\/)?pair/.test(u.pathname + u.host)) {
      toast('That isn’t a CollabVNC pairing code', 'error');
      return;
    }
    const q = u.searchParams;
    const host = q.get('h'), port = parseInt(q.get('p'), 10) || 5900;
    const collab = parseInt(q.get('c'), 10) || port + 1;
    if (!host) { toast('That pairing code has no address', 'error'); return; }
    if (q.get('fp')) {
      try { await invoke('pin_server_identity', { host, port: collab, fingerprint: q.get('fp') }); }
      catch (e) { toast(String(e), 'error'); return; }
    }
    openConnModal();
    $('cLabel').value = q.get('n') || host;
    $('cHost').value = host;
    $('cPort').value = port;
    $('cCollabPort').value = collab === port + 1 ? '' : collab;
    if (q.get('pw') === '1') { $('cPassword').focus(); toast('Enter the server’s password, then Save'); }
    else $('connSaveBtn').focus();
  }

  // ---------- Keyboard: the system one, plus the keys it lacks ----------

  let typing = false, ime, keysRow;
  const KEYS = [
    ['Esc', 0xff1b], ['Tab', 0xff09], ['Ctrl', MOD_CTRL, 'mod'], ['Alt', MOD_ALT, 'mod'], ['Shift', MOD_SHIFT, 'mod'],
    ['Win', 0xffeb], ['←', 0xff51], ['↑', 0xff52], ['↓', 0xff54], ['→', 0xff53],
    ['Home', 0xff50], ['End', 0xff57], ['PgUp', 0xff55], ['PgDn', 0xff56], ['Del', 0xffff],
    ['F1', 0xffbe], ['F2', 0xffbf], ['F3', 0xffc0], ['F4', 0xffc1], ['F5', 0xffc2], ['F6', 0xffc3],
    ['F7', 0xffc4], ['F8', 0xffc5], ['F9', 0xffc6], ['F10', 0xffc7], ['F11', 0xffc8], ['F12', 0xffc9],
  ];
  // What the textarea holds between keystrokes, so a backspace on "empty"
  // still arrives as an edit to read.
  const IME_FILL = '\u200b\u200b';

  function buildKeys() {
    ime = el('textarea', 'phone-ime');
    ime.setAttribute('autocapitalize', 'off');
    ime.setAttribute('autocomplete', 'off');
    ime.setAttribute('autocorrect', 'off');
    ime.setAttribute('spellcheck', 'false');
    ime.setAttribute('aria-label', 'Type on the host');
    ime.value = IME_FILL;
    document.body.appendChild(ime);

    keysRow = el('div', 'phone-keys glass');
    keysRow.setAttribute('aria-label', 'Extra keys');
    for (const [label, sym, kind] of KEYS) {
      const k = el('button', 'phone-key' + (kind ? ' ' + kind : ''));
      k.textContent = label;
      k.dataset.sym = sym;
      if (kind === 'mod') k.title = OSK_MOD_TITLE;
      // Taps on the row must not take focus from the textarea, or the system
      // keyboard closes.
      k.addEventListener('pointerdown', (e) => e.preventDefault());
      k.addEventListener('click', () => {
        if (kind === 'mod') { oskCycleMod(sym); syncMods(); }
        else { oskType(sym); syncMods(); }
        ime.focus({ preventScroll: true });
      });
      keysRow.appendChild(k);
    }
    const hide = el('button', 'phone-key', ICON.hide);
    hide.title = 'Hide the keyboard';
    hide.addEventListener('pointerdown', (e) => e.preventDefault());
    hide.addEventListener('click', stopTyping);
    keysRow.appendChild(hide);
    document.body.appendChild(keysRow);

    ime.addEventListener('beforeinput', onImeInput);
    ime.addEventListener('keydown', onImeKey);
    ime.addEventListener('blur', () => { if (typing) setTimeout(() => { if (typing && document.activeElement !== ime) stopTyping(); }, 150); });
  }

  function syncMods() {
    for (const k of keysRow.querySelectorAll('.phone-key.mod')) {
      const st = oskModState(+k.dataset.sym);
      k.classList.toggle('active', st === MOD_ARMED);
      k.classList.toggle('locked', st === MOD_LOCKED);
    }
  }

  function startTyping() {
    if (!expandedConn) return;
    if (oskOn) setOsk(false);
    typing = true;
    document.body.classList.add('phone-typing');
    $('oskBtn').classList.add('active');
    ime.value = IME_FILL;
    ime.focus({ preventScroll: true });
    // The super key is Cmd on a Mac host.
    const sup = keysRow.querySelector('[data-sym="65515"]');
    if (sup) sup.textContent = hostOs === 'macos' ? '⌘' : 'Win';
    syncMods();
    guardBack();
  }
  function stopTyping() {
    if (!typing) return;
    typing = false;
    document.body.classList.remove('phone-typing');
    $('oskBtn').classList.remove('active');
    oskReleaseMods();
    if (keysRow) syncMods();
    if (ime) ime.blur();
  }

  // The system keyboard's edits, as keys for the host. Android keyboards send
  // keydown 229 for nearly everything, so the edit itself is what's read.
  function onImeInput(e) {
    e.preventDefault();
    const t = e.inputType;
    if (t === 'deleteContentBackward' || t === 'deleteWordBackward') oskType(0xff08);
    else if (t === 'deleteContentForward') oskType(0xffff);
    else if (t === 'insertLineBreak' || t === 'insertParagraph') oskType(0xff0d);
    else if (e.data) for (const ch of e.data) oskTypeChar(ch);
    syncMods();
    ime.value = IME_FILL;
  }
  // Hardware keys pressed while the system keyboard is up (a Bluetooth
  // keyboard): Enter, arrows and the like arrive as real keydowns.
  function onImeKey(e) {
    const map = { Enter: 0xff0d, Backspace: 0xff08, Tab: 0xff09, Escape: 0xff1b,
      ArrowLeft: 0xff51, ArrowUp: 0xff52, ArrowRight: 0xff53, ArrowDown: 0xff54 };
    if (e.keyCode === 229 || !map[e.key]) return;
    e.preventDefault();
    oskType(map[e.key]);
    syncMods();
  }

  // ---------- Touch on the remote screen ----------

  // Trackpad unless the user chose touch: it's the more precise of the two
  // on a phone, and works anywhere on the screen.
  let trackpad = localStorage.getItem(POINTER_KEY) !== 'touch';
  function setTrackpad(on) {
    trackpad = on;
    localStorage.setItem(POINTER_KEY, on ? 'trackpad' : 'touch');
    hint(on ? 'Trackpad: drag to move the pointer, tap to click' : 'Touch: tap where you want to click');
    if (on) centrePointer();
    else $('vncCursor').hidden = true;
  }

  let hintEl, hintTimer;
  function hint(text) {
    if (!hintEl) { hintEl = el('div', 'phone-pointer-hint'); document.body.appendChild(hintEl); }
    hintEl.textContent = text;
    hintEl.classList.add('show');
    clearTimeout(hintTimer);
    hintTimer = setTimeout(() => hintEl.classList.remove('show'), 2200);
  }

  const TAP_SLOP = 8, HOLD_MS = 500, DBL_MS = 330, SWIPE_PX = 60, SCROLL_STEP = 28;
  let g = null;              // the gesture in progress
  let tp = { x: 0, y: 0 };  // trackpad pointer, in host pixels
  let lastTap = { t: 0, x: 0, y: 0 };

  const fbFromClient = (x, y) => fbCoords({ clientX: x, clientY: y });
  function clientFromFb(fx, fy) {
    const r = bigCanvas.getBoundingClientRect();
    return { x: r.left + fx / (bigCanvas.width || 1) * r.width, y: r.top + fy / (bigCanvas.height || 1) * r.height };
  }
  const zoomedIn = () => transformScale() > 1.0001;
  const centre = (ts) => { let x = 0, y = 0; for (const t of ts) { x += t.clientX; y += t.clientY; } return { x: x / ts.length, y: y / ts.length }; };
  const spread = (ts) => (ts.length < 2 ? 0 : Math.hypot(ts[0].clientX - ts[1].clientX, ts[0].clientY - ts[1].clientY));
  const click = (mask, x, y) => { sendPointer(mask, x, y); sendPointer(0, x, y); };

  function showPointer() {
    const c = clientFromFb(tp.x, tp.y);
    lastCursorClientX = c.x; lastCursorClientY = c.y;
    $('vncCursor').hidden = false;
    positionCursor();
  }
  function centrePointer() {
    if (!bigCanvas.width) return;
    tp = { x: bigCanvas.width / 2, y: bigCanvas.height / 2 };
    showPointer();
    sendPointer(0, Math.round(tp.x), Math.round(tp.y));
  }
  function panBy(dx, dy) {
    if (!zoomedIn()) return;
    fitView = false;
    panX += dx; panY += dy;
    applyTransform();
  }

  // Touches count on the picture and on the empty stage round it, not on what
  // sits over it (notes, scrollbars, the drawing tools).
  let stage, wrap;
  const onStage = (t) => t === bigCanvas || t === wrap || t === stage;

  function onTouchStart(e) {
    if (drawMode || panMode) return; // drawing has its own layer; pan mode pans
    if (!g && !onStage(e.target)) return;
    e.preventDefault();
    const n = e.touches.length;
    if (g && g.kind === 'done') return; // wait for every finger to lift
    if (n === 3) {
      endDrag();
      g = { kind: 'three', start: centre(e.touches), last: centre(e.touches), moved: false };
      return;
    }
    if (n === 2) {
      endDrag();
      const c = centre(e.touches);
      g = { kind: 'two', start: c, last: c, spread: spread(e.touches), moved: false, scroll: 0, t: performance.now() };
      return;
    }
    if (n !== 1) return;
    const t = e.touches[0];
    // Off the picture, one finger only moves the trackpad pointer: a touch
    // there has nothing to click or pin a note to.
    if (!trackpad && e.target !== bigCanvas) return;
    if (noteMode) { placeNoteAt({ clientX: t.clientX, clientY: t.clientY }); g = { kind: 'done' }; return; }
    if (trackpad) {
      const now = performance.now();
      const again = now - lastTap.t < DBL_MS && Math.hypot(t.clientX - lastTap.x, t.clientY - lastTap.y) < 40;
      g = { kind: again ? 'tpdrag' : 'tp', sx: t.clientX, sy: t.clientY, lx: t.clientX, ly: t.clientY, moved: false, held: false };
      if (again) sendPointer(1, Math.round(tp.x), Math.round(tp.y));
      else g.timer = setTimeout(() => { if (g && !g.moved) { g.held = true; click(4, Math.round(tp.x), Math.round(tp.y)); } }, HOLD_MS);
      return;
    }
    // Touch: the left button goes down where the finger is, at once.
    const p = fbFromClient(t.clientX, t.clientY);
    g = { kind: 'drag', sx: t.clientX, sy: t.clientY };
    lastCursorClientX = t.clientX; lastCursorClientY = t.clientY;
    sendPointer(1, p.x, p.y);
  }

  function onTouchMove(e) {
    if (!g || drawMode || panMode) return;
    e.preventDefault();
    if (g.kind === 'three' && e.touches.length === 3) {
      g.last = centre(e.touches);
      return;
    }
    if (g.kind === 'two' && e.touches.length >= 2) {
      const c = centre(e.touches), d = spread(e.touches);
      const dx = c.x - g.last.x, dy = c.y - g.last.y;
      if (Math.hypot(c.x - g.start.x, c.y - g.start.y) > TAP_SLOP || Math.abs(d - g.spread) > TAP_SLOP) g.moved = true;
      // Pinch zooms about the fingers; spread changes under a few pixels are a
      // pan's wobble, not a pinch.
      if (g.spread > 0 && Math.abs(d - g.spread) > 6) {
        setZoom(zoom * (d / g.spread), c.x, c.y);
        g.spread = d;
        g.pinched = true;
      }
      if (zoomedIn() || g.pinched) panBy(dx, dy);
      else {
        // Fitted: nothing to pan, so two fingers scroll the host.
        g.scroll += dy;
        const p = fbFromClient(c.x, c.y);
        while (Math.abs(g.scroll) >= SCROLL_STEP) {
          click(g.scroll > 0 ? 8 : 16, p.x, p.y);
          g.scroll -= Math.sign(g.scroll) * SCROLL_STEP;
        }
      }
      g.last = c;
      return;
    }
    const t = e.touches[0];
    if (!t) return;
    if (g.kind === 'tp' || g.kind === 'tpdrag') {
      const dx = t.clientX - g.lx, dy = t.clientY - g.ly;
      g.lx = t.clientX; g.ly = t.clientY;
      if (Math.hypot(t.clientX - g.sx, t.clientY - g.sy) > TAP_SLOP) { g.moved = true; clearTimeout(g.timer); }
      const r = bigCanvas.getBoundingClientRect(), k = bigCanvas.width / (r.width || 1);
      tp.x = Math.max(0, Math.min(bigCanvas.width - 1, tp.x + dx * k));
      tp.y = Math.max(0, Math.min(bigCanvas.height - 1, tp.y + dy * k));
      showPointer();
      sendPointer(g.kind === 'tpdrag' ? 1 : 0, Math.round(tp.x), Math.round(tp.y));
      return;
    }
    if (g.kind === 'drag') {
      const p = fbFromClient(t.clientX, t.clientY);
      sendPointer(1, p.x, p.y);
    }
  }

  function onTouchEnd(e) {
    if (!g || drawMode || panMode) return;
    e.preventDefault();
    if (e.touches.length) {
      // Fingers still down: a multi-finger gesture waits for all of them.
      if (g.kind === 'drag') endDrag();
      return;
    }
    const was = g;
    g = null;
    if (was.kind === 'three') {
      const dx = was.last.x - was.start.x, dy = was.last.y - was.start.y;
      if (Math.abs(dx) > SWIPE_PX && Math.abs(dx) > Math.abs(dy) && hostOs === 'macos') switchDesktop(dx < 0 ? 1 : -1);
      else if (Math.hypot(dx, dy) < TAP_SLOP * 2) (typing ? stopTyping : startTyping)();
      return;
    }
    if (was.kind === 'two') {
      // A two-finger tap is a right-click, where the fingers were (or at the
      // trackpad pointer).
      if (!was.moved && performance.now() - was.t < 400) {
        const p = trackpad ? { x: Math.round(tp.x), y: Math.round(tp.y) } : fbFromClient(was.start.x, was.start.y);
        click(4, p.x, p.y);
      }
      return;
    }
    if (was.kind === 'tp') {
      clearTimeout(was.timer);
      if (!was.moved && !was.held) {
        click(1, Math.round(tp.x), Math.round(tp.y));
        lastTap = { t: performance.now(), x: was.sx, y: was.sy };
      }
      return;
    }
    if (was.kind === 'tpdrag') {
      sendPointer(0, Math.round(tp.x), Math.round(tp.y));
      lastTap = { t: 0, x: 0, y: 0 };
      return;
    }
    if (was.kind === 'drag') endDrag(was);
  }
  function endDrag(was = g) {
    if (!was || was.kind !== 'drag') return;
    sendPointer(0, lastPtr.x, lastPtr.y);
    if (g === was) g = null;
  }

  function wireTouch() {
    const opts = { passive: false };
    wrap = $('canvasWrap');
    stage = wrap.parentElement;
    stage.addEventListener('touchstart', onTouchStart, opts);
    stage.addEventListener('touchmove', onTouchMove, opts);
    stage.addEventListener('touchend', onTouchEnd, opts);
    stage.addEventListener('touchcancel', onTouchEnd, opts);
  }

  // ---------- In the background ----------
  // Leaving the app stops the pictures straight away: no host sends any while
  // it's out of sight, which saves battery and data. Sound, chat and
  // terminals carry on. Coming back brings a whole picture at once.

  let bgVideo = false;
  function onVisibility() {
    if (!IS_ANDROID) return;
    if (document.hidden) {
      for (const s of live.values()) {
        if (s.status !== 'connected' || !s.sid) continue;
        s.tilesPaused = true;
        invoke('set_tiles_paused', { sid: s.sid, paused: true }).catch(() => {});
      }
      bgVideo = videoActive || videoStarted;
      if (bgVideo) stopVideo();
    } else {
      for (const s of live.values()) {
        if (s.status !== 'connected' || !s.sid) continue;
        s.tilesPaused = false;
        s.lastFrame = 0;
        invoke('set_tiles_paused', { sid: s.sid, paused: false }).catch(() => {});
      }
      // Tiles the view doesn't read stay paused, as on the desktop.
      const ws = activeWs();
      if (ws) syncTilePause(ws);
      if (bgVideo && expandedConn) {
        const conn = findConn(expandedConn), s = expandedSession();
        if (conn && s) startVideo(conn, s);
      }
      bgVideo = false;
      // Back from a while away: anything waiting to reconnect tries now.
      for (const id of [...reconnecting.keys()]) reconnectNow(id);
    }
  }

  // While any desktop is connected, Android keeps the app running in the
  // background (with a "Connected to 2 desktops" notification), so sound,
  // chat and terminals carry on. Told only when the list changes.
  let lastSessions = '';
  function reportSessions() {
    const bridge = window.CollabVNCAndroid;
    if (!bridge) return;
    const names = [];
    // One that's reconnecting counts too, or Android could close the app first.
    const ids = new Set(reconnecting.keys());
    for (const [id, s] of live) if (s.status === 'connected') ids.add(id);
    for (const id of ids) {
      const c = findConn(id);
      names.push(c ? c.label || c.host : 'Desktop');
    }
    const key = names.sort().join(', ');
    if (key === lastSessions) return;
    lastSessions = key;
    try { bridge.sessions(names.length, key); } catch (_) {}
  }

  // ---------- Start ----------

  function init() {
    if (IS_ANDROID) document.body.classList.add('android');
    buildBar();
    buildMore();
    buildPanelSheet();
    buildHome();
    buildKeys();
    buildFiles();
    buildPairing();
    wireTouch();
    watchLayers();
    watchSession();
    applyPhone();
    PHONE_MQ.addEventListener('change', applyPhone);
    document.addEventListener('visibilitychange', onVisibility);
    // A phone's network comes and goes: sessions reconnect by themselves.
    if (IS_ANDROID) autoReconnect = true;
    if (window.CollabVNCAndroid) setInterval(reportSessions, 2000);
    // Opening a session in trackpad mode starts with the pointer in the middle.
    new MutationObserver(() => {
      if (trackpad && !$('expandView').hidden) setTimeout(centrePointer, 300);
    }).observe($('expandView'), { attributes: true, attributeFilter: ['hidden'] });
  }

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
  else init();
})();
