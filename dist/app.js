// ============================================================
// CollabVNC frontend — workspaces of concurrent VNC sessions
// Binary frames via `frame://` protocol: ?sid=N&last=M →
// 20-byte LE header + raw RGBA region. No JSON, no base64.
// ============================================================

'use strict';

const $ = (id) => document.getElementById(id);
const uid = () => Math.random().toString(36).slice(2, 10) + Date.now().toString(36);

function log(msg) {
  const el = $('debugLog');
  if (!el) return;
  const line = document.createElement('div');
  line.textContent = new Date().toLocaleTimeString() + '  ' + msg;
  el.appendChild(line);
  while (el.childNodes.length > 400) el.removeChild(el.firstChild);
  el.scrollTop = el.scrollHeight;
}

// ---------- Theme ----------
// A theme is a set of CSS custom properties (--bg, --accent, …) from a TOML
// file; see THEMES.md. The chosen theme's colours are cached so the next start
// paints in them at once, before the theme list has loaded.
const THEME_KEY = 'collabvnc.theme', THEME_VARS_KEY = 'collabvnc.themeVars';
let themes = [];
let themeId = localStorage.getItem(THEME_KEY);
const themeRgb = new Map();   // key -> [r, g, b, a], for canvas drawing

function applyThemeColors(colors) {
  const root = document.documentElement.style;
  for (const k in colors) root.setProperty('--' + k, colors[k]);
  themeRgb.clear();
}
try {
  if (themeId) applyThemeColors(JSON.parse(localStorage.getItem(THEME_VARS_KEY) || '{}'));
} catch (_) { /* no cached colours: the stylesheet's defaults stand */ }

// A theme colour as rgba() with `alpha` applied, for canvas drawing (canvas
// can't use CSS variables). Normalised through a canvas, so a theme may use
// any CSS colour syntax.
const themeProbe = document.createElement('canvas').getContext('2d');
function themeRgba(key, alpha = 1) {
  let c = themeRgb.get(key);
  if (!c) {
    const v = getComputedStyle(document.documentElement).getPropertyValue('--' + key).trim();
    themeProbe.fillStyle = '#000';
    themeProbe.fillStyle = v || '#000';
    const s = themeProbe.fillStyle;
    if (s[0] === '#') {
      c = [parseInt(s.slice(1, 3), 16), parseInt(s.slice(3, 5), 16), parseInt(s.slice(5, 7), 16), 1];
    } else {
      const n = s.match(/[\d.]+/g).map(Number);
      c = [n[0], n[1], n[2], n.length > 3 ? n[3] : 1];
    }
    themeRgb.set(key, c);
  }
  return 'rgba(' + c[0] + ',' + c[1] + ',' + c[2] + ',' + c[3] * alpha + ')';
}

function setTheme(id, remember) {
  const t = themes.find((x) => x.id === id) || themes[0];
  if (!t) return;
  themeId = t.id;
  applyThemeColors(t.colors);
  if (remember) {
    localStorage.setItem(THEME_KEY, t.id);
    localStorage.setItem(THEME_VARS_KEY, JSON.stringify(t.colors));
  }
  if (typeof onThemeChanged === 'function') onThemeChanged();
}

// The themes come from the backend: the built-in ones plus the app-data
// themes folder. A theme file with a mistake is skipped and named here.
async function loadThemes() {
  try {
    const r = await invoke('list_themes');
    themes = r.themes || [];
    for (const e of r.errors || []) log('theme skipped: ' + e);
    if (r.errors && r.errors.length) toast('Theme skipped — ' + r.errors.join('; '), 'error');
    if (themeId && !themes.some((t) => t.id === themeId)) {
      log('theme ' + themeId + ' is gone; using ' + themes[0].name);
      localStorage.removeItem(THEME_KEY);
      localStorage.removeItem(THEME_VARS_KEY);
      themeId = null;
    }
    setTheme(themeId || themes[0].id, !!themeId);
  } catch (e) {
    log('list_themes failed: ' + e);
  }
}

function onThemeChanged() {
  if (!$('deskmap').hidden) drawDeskmap();
  syncWindowFrame();
  if (!$('settingsModal').hidden) renderThemeGrid();
}

// Settings → Appearance: one card per theme, previewed in its own colours.
function renderThemeGrid() {
  const grid = $('themeGrid');
  grid.replaceChildren(...themes.map((t) => {
    const c = t.colors || {};
    const b = document.createElement('button');
    b.className = 'theme-choice';
    b.setAttribute('role', 'radio');
    b.setAttribute('aria-checked', String(t.id === themeId));
    if (t.description) b.title = t.description;
    const sw = document.createElement('span');
    sw.className = 'theme-swatch';
    sw.style.background = c.bg || '#000';
    const panel = document.createElement('span');
    panel.className = 'sw-panel';
    panel.style.background = c.panel || c.menu || 'transparent';
    sw.appendChild(panel);
    [[9, 46, 'text'], [18, 30, 'text-dim'], [27, 38, 'text-dim']].forEach(([top, w, key]) => {
      const l = document.createElement('span');
      l.className = 'sw-line';
      l.style.top = top + 'px';
      l.style.width = w + '%';
      l.style.background = c[key] || c.text || '#888';
      sw.appendChild(l);
    });
    const acc = document.createElement('span');
    acc.className = 'sw-accent';
    acc.style.background = c.accent || '#888';
    sw.appendChild(acc);
    const name = document.createElement('span');
    name.className = 'theme-name';
    name.textContent = t.name;
    b.append(sw, name);
    b.addEventListener('click', () => setTheme(t.id, true));
    return b;
  }));
}

// The HD video module (Settings): hardware H.264 decode via WebCodecs can crash
// the WebView2 GPU process on some GPUs/drivers, the kind of failure that only
// appears on certain machines. Off, the expanded view skips the video pipeline
// and stays on the frame:// transport. It used to be a ⋯ menu switch of its
// own ('collabvnc.noVideo'); a viewer who had it set keeps video off.
if (localStorage.getItem('collabvnc.noVideo') === '1') {
  CollabModules.setEnabled('video', false);
  localStorage.removeItem('collabvnc.noVideo');
}
function videoDisabled() { return !CollabModules.enabled('video'); }

function toast(msg, kind, ms) {
  const t = document.createElement('div');
  t.className = 'toast' + (kind ? ' ' + kind : '');
  t.textContent = msg;
  $('toastRegion').appendChild(t);
  setTimeout(() => {
    t.style.transition = 'opacity 0.3s';
    t.style.opacity = '0';
    setTimeout(() => t.remove(), 350);
  }, ms || 2800);
}

/// A toast with a button, for something the person can fix right there. Stays
/// up longer than a plain one.
/// A toast with a button. `sticky` ones stay until acted on or closed (×):
/// for problems that leave something not working until the person decides.
/// `key` replaces an earlier toast with the same key rather than stacking.
function toastAction(msg, label, onClick, kind, sticky, key) {
  if (key) document.querySelectorAll('.toast[data-key="' + CSS.escape(key) + '"]').forEach((o) => o.remove());
  const t = document.createElement('div');
  t.className = 'toast has-action' + (kind ? ' ' + kind : '');
  if (key) t.dataset.key = key;
  const span = document.createElement('span');
  span.textContent = msg;
  const b = document.createElement('button');
  b.className = 'toast-action';
  b.textContent = label;
  b.addEventListener('click', () => { t.remove(); onClick(); });
  t.append(span, b);
  if (sticky) {
    const x = document.createElement('button');
    x.className = 'toast-close';
    x.title = 'Dismiss';
    x.setAttribute('aria-label', 'Dismiss');
    x.textContent = '×';
    x.addEventListener('click', () => t.remove());
    t.append(x);
  } else {
    setTimeout(() => t.remove(), 12000);
  }
  $('toastRegion').appendChild(t);
}

function escapeHtml(s) {
  return String(s).replace(/[&<>"']/g, (c) =>
    ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}

// ---------- Platform ----------
// macOS needs its own keyboard translation (keysymFor / handleKey) and its own
// shortcut glyphs. navigator.platform is deprecated but remains the dependable
// signal inside WKWebView, where userAgentData isn't available.
const IS_MAC = /Mac|iPhone|iPad|iPod/i.test(navigator.platform || '') ||
               /Mac OS X/.test(navigator.userAgent || '');
// The peek chord as it's pressed on THIS keyboard. Keys that are sent to the
// host (Ctrl+Alt+Del, the on-screen Ctrl / Alt) keep their host names.
const PEEK_CHORD = IS_MAC ? '⌃⌥⇧' : 'Ctrl+Alt+Shift';

// ---------- Tauri bridge ----------
let _invoke = null;

function findTauriBridge() {
  if (typeof window.__TAURI_INVOKE__ === 'function') { _invoke = window.__TAURI_INVOKE__; return true; }
  if (window.__TAURI__) {
    // Tauri 2
    if (window.__TAURI__.core && typeof window.__TAURI__.core.invoke === 'function') {
      _invoke = window.__TAURI__.core.invoke; return true;
    }
    // Tauri 1
    if (window.__TAURI__.tauri && typeof window.__TAURI__.tauri.invoke === 'function') {
      _invoke = window.__TAURI__.tauri.invoke; return true;
    }
    if (typeof window.__TAURI__.invoke === 'function') { _invoke = window.__TAURI__.invoke; return true; }
  }
  return false;
}

function invoke(cmd, args) {
  if (!_invoke) return Promise.reject(new Error('Tauri bridge not available'));
  return _invoke(cmd, args);
}

// The version badge beside the wordmark, e.g. "Alpha 0.0.1".
async function showVersion() {
  try {
    const v = await invoke('app_version');
    const el = $('appVersion');
    el.textContent = v;
    el.title = 'CollabVNC ' + v;
    el.hidden = false;
    $('settingsVersion').textContent = 'CollabVNC ' + v;
    log('CollabVNC ' + v);
  } catch (e) {
    log('app_version failed: ' + e);
  }
}

// The name field. Until a name is typed in, it shows and uses the signed-in
// account's name (loadAccountName), which isn't saved, so it follows a
// rename. Clearing the field goes back to it.
function initNameInput() {
  const input = $('userNameInput');
  input.value = userName;
  input.addEventListener('change', () => setUserName(input.value));
}

// Takes a name typed here or in the tour. Empty, or the account's name, means
// "use the account's name" (and follow it if it's renamed).
function setUserName(typed) {
  typed = typed.trim().slice(0, 24);
  if (typed && typed !== accountName) localStorage.setItem('collabvnc.name', typed);
  else localStorage.removeItem('collabvnc.name');
  userName = typed || accountName;
  $('userNameInput').value = userName;
}

async function loadAccountName() {
  const input = $('userNameInput');
  try {
    accountName = await invoke('account_name');
  } catch (e) {
    log('account_name failed: ' + e);
    return;
  }
  if (!localStorage.getItem('collabvnc.name')) {
    userName = accountName;
    if (document.activeElement !== input) input.value = accountName;
  }
}

// ---------- App state ----------
let workspaces = [];            // [{id, name, connections:[{id,label,host,port,display,password}]}]
let activeWsId = localStorage.getItem('collabvnc.activeWs') || null;
// The collaboration name: the one typed in, else the signed-in account's name
// (filled in once the backend is up; see loadAccountName).
let userName = localStorage.getItem('collabvnc.name') || '';
let accountName = '';

// Per-connection chat-notification mute, persisted locally by connection id.
let mutedSet = new Set(JSON.parse(localStorage.getItem('collabvnc.muted') || '[]'));
function isMuted(connId) { return mutedSet.has(connId); }

// connId → live session runtime
// { sid, status: 'connecting'|'connected', fbW, fbH, lastFrame, fetching,
//   tileCanvas, tileCtx }
const live = new Map();

// connId → DOM refs for cheap status updates
const els = new Map();
// wsId → unread-chat badge element on that workspace's tab
const wsBadges = new Map();

let expandedConn = null;
let gridDrag = null; // { connId, tileEl, startX, startY, active, target, after }
let frameUrl = null;
let noteMode = false;
let notes = [];
let chat = [];

// Whiteboard annotation state.
let annoCanvas = null, annoCtx = null;
let annoStrokes = [];
let curStroke = null;
let drawMode = false;
let drawColor = '#ff5a5a';
let drawWidthPx = 4;

// Zoom / pan state for the expanded view (client-side canvas transform).
let zoom = 1, panX = 0, panY = 0;
let fitView = true; // true = fit/fill-to-window (re-fills on resize); false = manual zoom
let panMode = false;
let panning = null; // { startX, startY, baseX, baseY } while dragging the view
// `zoom` is CSS px per server pixel. What the user sees as a percentage is per
// DEVICE pixel (zoomPct): 100% = one server pixel on one real screen pixel, so
// on a Retina display 100% is zoom 0.5. Counting CSS px instead drew a 1080p
// host twice its true size, stretched and blurry, at "100%". "Fit to window" is
// whatever scale the canvas is actually displayed at, tracked via fitScale().
const ZOOM_MAX = 8;
// The lowest percentage that can be typed in (the buttons stop at fit or 100%).
const ZOOM_PCT_MIN = 10, ZOOM_PCT_MAX = 800;
function pxRatio() { return window.devicePixelRatio || 1; }
function zoomPct(z = zoom) { return z * pxRatio() * 100; }
function zoomFromPct(pct) { return pct / 100 / pxRatio(); }

// Expanded-view layout: true = "collaboration view" (screen scaled with the
// chat/notes/files sidebar docked beside it), false = fill the whole window.
// Each connection remembers its own last-chosen layout; new connections
// default to the collaboration view.
let layoutScaled = true; // current view's layout, resolved per-connection on open

// connId → 2D context of its thumbnail canvas in the scaled-view dock.
const dockThumbs = new Map();

// File-transfer state (expanded view "Files" tab).
const ftTransfers = new Map();   // transfer_id → last TransferStatus
let ftPollTimer = null;

// Where the app serves frames: https on Windows, http on Android, its own
// scheme on macOS and Linux.
const FRAME_URLS = ['https://frame.localhost/poll', 'http://frame.localhost/poll', 'frame://localhost/poll'];

let bigCanvas, bigCtx;

function activeWs() { return workspaces.find((w) => w.id === activeWsId) || null; }
function findConn(connId) {
  for (const ws of workspaces) {
    const c = ws.connections.find((c) => c.id === connId);
    if (c) return c;
  }
  return null;
}

// ---------- Persistence ----------
let saveWsTimer = null;
function persistWorkspaces() {
  clearTimeout(saveWsTimer);
  saveWsTimer = setTimeout(() => {
    invoke('save_workspaces', { workspaces }).catch((e) => log('save_workspaces failed: ' + e));
  }, 400);
}

async function loadWorkspaces() {
  try {
    workspaces = await invoke('list_workspaces');
  } catch (e) {
    log('list_workspaces failed: ' + e);
    workspaces = [];
  }
  if (!workspaces.length) {
    workspaces = [{ id: uid(), name: 'Main', connections: [] }];
    persistWorkspaces();
  }
  if (!workspaces.find((w) => w.id === activeWsId)) activeWsId = workspaces[0].id;
  renderAll();
  setTimeout(maybeAppTour, 500); // once the window has laid out
  connectAll();
}

// ---------- Export / import workspace files ----------
function exportWorkspaces() {
  try {
    const json = JSON.stringify(workspaces, null, 2);
    const blob = new Blob([json], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = 'collabvnc-workspaces-' + new Date().toISOString().slice(0, 10) + '.json';
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
    toast('Workspaces exported', 'success');
  } catch (e) {
    toast('Export failed: ' + (e.message || e), 'error');
  }
}

/// Import a .json file: validates, regenerates ids (so it never clobbers
/// existing entries), appends the workspaces, and switches to the first one.
async function importWorkspacesFile(file) {
  try {
    const parsed = JSON.parse(await file.text());
    const arr = Array.isArray(parsed)
      ? parsed
      : (parsed && Array.isArray(parsed.workspaces) ? parsed.workspaces : null);
    if (!arr) throw new Error('not a workspaces file');

    let added = 0;
    let firstNewId = null;
    for (const w of arr) {
      if (!w || typeof w !== 'object') continue;
      const conns = (Array.isArray(w.connections) ? w.connections : [])
        .map((c) => ({
          id: uid(),
          label: String(c.label || c.host || 'Connection'),
          host: String(c.host || ''),
          port: parseInt(c.port, 10) || 5900,
          display: c.display || ':0',
          password: c.password || null,
          collab_port: c.collab_port ? parseInt(c.collab_port, 10) : null,
        }))
        .filter((c) => c.host);
      const id = uid();
      if (!firstNewId) firstNewId = id;
      workspaces.push({ id, name: String(w.name || 'Imported'), connections: conns });
      added++;
    }
    if (!added) throw new Error('no workspaces found');

    persistWorkspaces();
    activeWsId = firstNewId;
    localStorage.setItem('collabvnc.activeWs', activeWsId);
    renderAll();
    toast('Imported ' + added + ' workspace' + (added > 1 ? 's' : ''), 'success');
  } catch (e) {
    toast('Import failed: ' + (e.message || e), 'error');
  }
}

// ============================================================
// Rendering
// ============================================================

function renderAll() {
  renderTabs();
  renderRail();
  renderGrid();
}

function renderTabs() {
  const nav = $('wsTabs');
  nav.innerHTML = '';
  wsBadges.clear();
  for (const ws of workspaces) {
    const tab = document.createElement('div');
    tab.className = 'ws-tab' + (ws.id === activeWsId ? ' active' : '');

    const name = document.createElement('span');
    name.className = 'ws-tab-name';
    name.textContent = ws.name;
    tab.appendChild(name);

    // Unread-chat count for this workspace (filled by updateChatBadges).
    const unread = document.createElement('span');
    unread.className = 'ws-unread';
    unread.hidden = true;
    unread.title = 'Unread chat messages in this workspace';
    tab.appendChild(unread);
    wsBadges.set(ws.id, unread);

    const liveCount = ws.connections.filter((c) => {
      const s = live.get(c.id);
      return s && s.status === 'connected';
    }).length;
    if (liveCount > 0) {
      const badge = document.createElement('span');
      badge.className = 'ws-live';
      badge.textContent = liveCount;
      tab.appendChild(badge);
    }

    const rename = document.createElement('button');
    rename.className = 'ws-rename';
    rename.textContent = '✎';
    rename.title = 'Rename workspace';
    rename.addEventListener('click', (e) => {
      e.stopPropagation();
      renameWorkspace(ws, tab, name);
    });
    tab.appendChild(rename);

    const close = document.createElement('button');
    close.className = 'ws-close';
    close.textContent = '×';
    close.title = 'Delete workspace';
    close.addEventListener('click', (e) => {
      e.stopPropagation();
      deleteWorkspace(ws.id);
    });
    tab.appendChild(close);

    tab.title = 'Double-click to rename';
    tab.addEventListener('click', () => switchWorkspace(ws.id));
    tab.addEventListener('dblclick', () => renameWorkspace(ws, tab, name));
    nav.appendChild(tab);
  }
  updateChatBadges();
  syncTabInk();
  const active = nav.querySelector('.ws-tab.active');
  if (active) active.scrollIntoView({ block: 'nearest', inline: 'nearest', behavior: 'smooth' });
}

// ---------- Workspace tab selector ----------
// The tabs sit in one pill-shaped track. A pill in the accent colour rests on
// the active tab and glides to whichever tab the mouse is over. The pill is a
// second copy of the tabs (.ws-tabs-ink: accent background, --on-accent text)
// clipped to the pill's shape, so the text flips colour exactly at its edge.
let tabInkOn = null;   // the tab the pill is on: the hovered one, else the active one

function tabsOf(nav) { return [...nav.children].filter((c) => c.classList.contains('ws-tab')); }

// Rebuilds the pill's copy of the tabs; after anything changes their size.
function syncTabInk() {
  const nav = $('wsTabs');
  let ink = nav.querySelector(':scope > .ws-tabs-ink');
  if (!ink) {
    ink = document.createElement('div');
    ink.className = 'ws-tabs-ink';
    ink.setAttribute('aria-hidden', 'true');
    nav.appendChild(ink);
  }
  // Keep a click pop that is still playing.
  ink.replaceChildren(...tabsOf(nav).map((t) => t.cloneNode(true)), ...ink.querySelectorAll(':scope > .ws-pop'));
  const on = tabInkOn && tabInkOn.parentNode === nav ? tabInkOn : nav.querySelector('.ws-tab.active');
  moveTabInk(on, false);
}

// The pill's clip, inset from the ink layer's edges to the tab's. The edges are
// snapped to device pixels: the track can sit at a fractional position (it is
// centred in the bar), and its background snaps to whole pixels while a
// clip-path does not, which would leave the pill's flat top and bottom as
// half-covered grey lines.
function pillInset(ink, tab) {
  const d = window.devicePixelRatio || 1;
  const snap = (v) => Math.round(v * d) / d;
  const r = ink.getBoundingClientRect(), t = tab.getBoundingClientRect();
  return [snap(t.top) - r.top, r.right - snap(t.right), r.bottom - snap(t.bottom), snap(t.left) - r.left];
}

function moveTabInk(tab, animate = true) {
  const nav = $('wsTabs');
  const ink = nav.querySelector(':scope > .ws-tabs-ink');
  if (!ink) return;
  tabInkOn = tab;
  if (!tab) { ink.style.opacity = '0'; return; }
  const i = tabsOf(nav).indexOf(tab);
  [...ink.children].forEach((c, j) => c.classList.toggle('hover', j === i && tab.matches(':hover')));
  const [top, right, bottom, left] = pillInset(ink, tab);
  ink.classList.toggle('no-anim', !animate);
  if (!animate) void ink.offsetWidth; // apply the jump before re-enabling the transition
  ink.style.clipPath = 'inset(' + top + 'px ' + right + 'px ' + bottom + 'px ' + left + 'px round 999px)';
  ink.style.opacity = '1';
  if (!animate) requestAnimationFrame(() => ink.classList.remove('no-anim'));
}

function initTabSelector() {
  const nav = $('wsTabs');
  nav.addEventListener('mouseover', (e) => {
    const tab = e.target.closest('.ws-tab');
    if (!tab || tab.parentNode !== nav) return;
    if (tab !== tabInkOn) moveTabInk(tab);
    // The pill hides the real ✎ / × under it; light up its copy instead.
    const i = tabsOf(nav).indexOf(tab);
    const copy = nav.querySelector(':scope > .ws-tabs-ink').children[i];
    const hot = e.target.closest('button');
    copy.querySelectorAll('button').forEach((b) =>
      b.classList.toggle('hot', !!hot && b.className.split(' ')[0] === hot.className.split(' ')[0]));
    copy.classList.add('hover');
  });
  // Click pop. Switching workspace rebuilds the tabs and the pill, so the press
  // is noted on pointerdown and the pop played on the new pill once the click
  // (handled by the tab itself, first) is done.
  let press = null;
  nav.addEventListener('pointerdown', (e) => {
    const tab = e.target.closest('.ws-tab');
    press = tab && tab.parentNode === nav && !e.target.closest('button, input')
      ? { i: tabsOf(nav).indexOf(tab), x: e.clientX, y: e.clientY } : null;
  });
  nav.addEventListener('click', () => {
    if (!press) return;
    const { i, x, y } = press;
    press = null;
    const tab = tabsOf(nav)[i];
    const ink = nav.querySelector(':scope > .ws-tabs-ink');
    if (!tab || !ink || nav.classList.contains('renaming')) return;
    if (tab !== tabInkOn) moveTabInk(tab, false);
    const r = ink.getBoundingClientRect();
    const pop = document.createElement('span');
    pop.className = 'ws-pop';
    pop.style.left = (x - r.left) + 'px';
    pop.style.top = (y - r.top) + 'px';
    pop.addEventListener('animationend', () => pop.remove());
    ink.appendChild(pop);
    ink.classList.remove('pop');
    void ink.offsetWidth; // restart the flash on a quick second click
    ink.classList.add('pop');
  });
  nav.addEventListener('animationend', (e) => {
    if (e.target.classList.contains('ws-tabs-ink')) e.target.classList.remove('pop');
  });
  nav.addEventListener('mouseleave', () => {
    const ink = nav.querySelector(':scope > .ws-tabs-ink');
    if (ink) ink.querySelectorAll('.hover, .hot').forEach((c) => c.classList.remove('hover', 'hot'));
    moveTabInk(nav.querySelector('.ws-tab.active'));
  });

  // A mouse wheel scrolls the tabs sideways, smoothly, when they overflow.
  let target = null, settle = null;
  nav.addEventListener('wheel', (e) => {
    if (nav.scrollWidth <= nav.clientWidth || Math.abs(e.deltaX) > Math.abs(e.deltaY)) return;
    e.preventDefault();
    const max = nav.scrollWidth - nav.clientWidth;
    target = Math.max(0, Math.min(max, (target === null ? nav.scrollLeft : target) + e.deltaY));
    nav.scrollTo({ left: target, behavior: 'smooth' });
    clearTimeout(settle);
    settle = setTimeout(() => { target = null; }, 300);
  }, { passive: false });

  // Fonts loading or the window resizing can change the tabs' widths.
  new ResizeObserver(() => syncTabInk()).observe(nav);
}

function renameWorkspace(ws, tab, nameEl) {
  const input = document.createElement('input');
  input.value = ws.name;
  input.maxLength = 30;
  tab.replaceChild(input, nameEl);
  $('wsTabs').classList.add('renaming');
  input.focus();
  input.select();
  const commit = () => {
    ws.name = input.value.trim() || ws.name;
    $('wsTabs').classList.remove('renaming');
    persistWorkspaces();
    renderTabs();
  };
  input.addEventListener('blur', commit);
  input.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') input.blur();
    if (e.key === 'Escape') { input.value = ws.name; input.blur(); }
    e.stopPropagation();
  });
}

function switchWorkspace(id) {
  // The open workspace's own tab takes a session view back to its grid.
  if (id === activeWsId) { if (expandedConn) closeExpand(); return; }
  closeExpand();
  activeWsId = id;
  localStorage.setItem('collabvnc.activeWs', id);
  renderAll();
  connectAll();
}

function deleteWorkspace(id) {
  const ws = workspaces.find((w) => w.id === id);
  if (!ws) return;
  if (ws.connections.length && !confirm('Delete workspace "' + ws.name + '" and its saved connections?')) return;
  for (const c of ws.connections) disconnectConn(c.id, true);
  workspaces = workspaces.filter((w) => w.id !== id);
  if (!workspaces.length) workspaces = [{ id: uid(), name: 'Main', connections: [] }];
  if (activeWsId === id) activeWsId = workspaces[0].id;
  persistWorkspaces();
  renderAll();
}

function renderRail() {
  const rail = $('connRail');
  rail.innerHTML = '';
  const ws = activeWs();
  if (!ws) return;
  for (const conn of ws.connections) {
    const item = document.createElement('div');
    item.className = 'rail-item';
    item.innerHTML =
      '<svg viewBox="0 0 24 24"><rect x="2" y="3" width="20" height="14" rx="2"/><path d="M8 21h8M12 17v4"/></svg>';
    const dot = document.createElement('span');
    dot.className = 'status-dot';
    const label = document.createElement('span');
    label.className = 'rail-label';
    label.textContent = conn.label || conn.host;
    item.appendChild(label);
    item.appendChild(dot);
    item.addEventListener('click', () => {
      const ref = els.get(conn.id);
      if (ref && ref.tile) {
        ref.tile.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
        ref.tile.classList.remove('flash');
        void ref.tile.offsetWidth; // restart animation
        ref.tile.classList.add('flash');
      }
    });
    item.addEventListener('dblclick', () => {
      const s = live.get(conn.id);
      if (s && s.status === 'connected') openExpand(conn.id);
      else connectConn(conn.id);
    });
    rail.appendChild(item);

    const ref = els.get(conn.id) || {};
    ref.railItem = item;
    ref.railDot = dot;
    els.set(conn.id, ref);
  }
  updateStatusUI();
}

function renderGrid() {
  const grid = $('grid');
  grid.innerHTML = '';
  const ws = activeWs();
  const conns = ws ? ws.connections : [];
  $('wsEmpty').hidden = conns.length > 0;

  for (const conn of conns) {
    const tile = document.createElement('div');
    tile.className = 'tile';
    tile.dataset.conn = conn.id;

    // --- drag to reorder (pointer-based; HTML5 DnD is flaky in WebView2 and
    //     the tile's <canvas> hijacks it as an image drag) ---
    tile.addEventListener('pointerdown', (e) => {
      if (e.button !== 0) return;
      if (e.target.closest('button')) return; // let footer controls work
      gridDrag = {
        connId: conn.id,
        tileEl: tile,
        startX: e.clientX,
        startY: e.clientY,
        active: false,
        target: null,
        after: false,
      };
    });

    // --- view area ---
    const view = document.createElement('div');
    view.className = 'tile-view';

    const canvas = document.createElement('canvas');
    canvas.width = 800;
    canvas.height = 500;
    view.appendChild(canvas);

    const ph = document.createElement('div');
    ph.className = 'tile-placeholder';
    ph.innerHTML =
      '<svg viewBox="0 0 24 24"><rect x="2" y="3" width="20" height="14" rx="2"/><path d="M8 21h8M12 17v4"/></svg>' +
      '<span class="ph-text">Not connected</span>';
    const phBtn = document.createElement('button');
    phBtn.className = 'btn btn-primary';
    phBtn.textContent = 'Connect';
    phBtn.addEventListener('click', (e) => { e.stopPropagation(); connectConn(conn.id); });
    ph.appendChild(phBtn);
    view.appendChild(ph);

    // Unread-chat badge (corner pill on the view)
    const chatBadge = document.createElement('div');
    chatBadge.className = 'tile-chat-badge';
    chatBadge.hidden = true;
    chatBadge.title = 'New chat messages — click to open';
    chatBadge.innerHTML =
      '<svg viewBox="0 0 24 24"><path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/></svg>' +
      '<span class="tcb-count">0</span>';
    chatBadge.addEventListener('click', (e) => {
      e.stopPropagation();
      const s = live.get(conn.id);
      if (s && s.status === 'connected') openExpand(conn.id);
    });
    view.appendChild(chatBadge);

    // Who's connected (people, and AI agents while they work): a pill in the
    // top-left corner, kept up to date by pollAllChats.
    const peoplePill = document.createElement('div');
    peoplePill.className = 'tile-people';
    peoplePill.hidden = true;
    view.appendChild(peoplePill);

    view.addEventListener('dblclick', () => {
      const s = live.get(conn.id);
      if (s && s.status === 'connected') openExpand(conn.id);
      else connectConn(conn.id);
    });

    // --- footer ---
    const foot = document.createElement('div');
    foot.className = 'tile-foot';

    const dot = document.createElement('span');
    dot.className = 'status-dot';
    foot.appendChild(dot);

    const label = document.createElement('span');
    label.className = 'tile-label';
    label.textContent = conn.label || conn.host;
    foot.appendChild(label);

    const host = document.createElement('span');
    host.className = 'tile-host';
    host.textContent = conn.host + ':' + conn.port;
    foot.appendChild(host);

    const mutedIcon = document.createElement('span');
    mutedIcon.className = 'tile-muted';
    mutedIcon.title = 'Chat notifications muted';
    mutedIcon.hidden = !isMuted(conn.id);
    mutedIcon.innerHTML =
      '<svg viewBox="0 0 24 24"><path d="M3 9v6h4l5 5V4L7 9H3zM16 9l4 6m0-6l-4 6"/></svg>';
    foot.appendChild(mutedIcon);

    const expandBtn = document.createElement('button');
    expandBtn.className = 'tile-btn';
    expandBtn.title = 'Open (double-click tile)';
    expandBtn.innerHTML = '<svg viewBox="0 0 24 24"><path d="M15 3h6v6M9 21H3v-6M21 3l-7 7M3 21l7-7"/></svg>';
    expandBtn.addEventListener('click', () => {
      const s = live.get(conn.id);
      if (s && s.status === 'connected') openExpand(conn.id);
      else toast('Connect first', 'error');
    });
    foot.appendChild(expandBtn);

    const kebab = document.createElement('button');
    kebab.className = 'tile-btn kebab';
    kebab.title = 'Options';
    kebab.innerHTML = '<svg viewBox="0 0 24 24"><circle cx="12" cy="5" r="1.7"/><circle cx="12" cy="12" r="1.7"/><circle cx="12" cy="19" r="1.7"/></svg>';
    kebab.addEventListener('click', (e) => {
      e.stopPropagation();
      openTileMenu(conn.id, e.clientX, e.clientY);
    });
    foot.appendChild(kebab);

    tile.appendChild(view);
    tile.appendChild(foot);
    grid.appendChild(tile);

    const ref = els.get(conn.id) || {};
    ref.tile = tile;
    ref.tileDot = dot;
    ref.placeholder = ph;
    ref.chatBadge = chatBadge;
    ref.mutedIcon = mutedIcon;
    ref.peoplePill = peoplePill;
    els.set(conn.id, ref);
    updatePeoplePill(conn.id);

    // Bind (or rebind) the live session's canvas; force a full repaint.
    const s = live.get(conn.id);
    if (s) {
      const old = s.tileCanvas;
      s.tileCanvas = canvas;
      s.tileCtx = canvas.getContext('2d', { alpha: false }); // opaque framebuffer, see bigCtx
      if (s.fbW) { canvas.width = s.fbW; canvas.height = s.fbH; }
      s.lastFrame = 0;
      // Browser-decode sessions only ever receive changed tiles, and the
      // old canvas holds the only full picture: carry it over, or the new
      // tile stays black where the screen hasn't changed since.
      if (s.browserDecode && old && old !== canvas && old.width) {
        try { s.tileCtx.drawImage(old, 0, 0); } catch (_) {}
      }
    }
  }

  // The last cell adds a connection. It isn't a .tile, so dragging ignores it;
  // a tile dropped after the last one lands before it. An empty workspace has
  // its own prompt instead.
  if (conns.length) {
    const add = document.createElement('button');
    add.className = 'tile-add';
    add.title = 'Add a VNC connection to this workspace';
    add.innerHTML = '<span class="tile-add-icon"><svg viewBox="0 0 24 24"><path d="M12 5v14M5 12h14"/></svg></span>' +
      '<span class="tile-add-label">New connection</span>';
    add.addEventListener('click', () => openConnModal(null));
    grid.appendChild(add);
  }
  updateStatusUI();
  updateChatBadges();
}

function clearDropMarkers() {
  document.querySelectorAll('.tile.drop-before, .tile.drop-after')
    .forEach((t) => t.classList.remove('drop-before', 'drop-after'));
}

// Lift the tile out of the grid into a free-floating "ghost" that tracks the
// cursor, leaving a placeholder to hold its slot so the grid doesn't reflow.
function beginGridDrag() {
  gridDrag.active = true;
  const tile = gridDrag.tileEl;
  const r = tile.getBoundingClientRect();
  gridDrag.offsetX = gridDrag.startX - r.left;
  gridDrag.offsetY = gridDrag.startY - r.top;

  const ph = document.createElement('div');
  ph.className = 'tile-drag-slot';
  ph.style.height = r.height + 'px';
  tile.parentNode.insertBefore(ph, tile);
  gridDrag.placeholder = ph;

  tile.classList.add('drag-ghost');
  tile.style.position = 'fixed';
  tile.style.margin = '0';
  tile.style.width = r.width + 'px';
  tile.style.height = r.height + 'px';
  tile.style.left = r.left + 'px';
  tile.style.top = r.top + 'px';
  document.body.classList.add('grid-dragging');
}

// Slide the placeholder to the prospective drop position, animating every other
// tile into its new cell (FLIP) so the future order is previewed live.
function previewSlot(targetTile, after) {
  const grid = $('grid');
  const ref = after ? targetTile.nextElementSibling : targetTile;
  // Already in that position? Nothing to do.
  if (ref === gridDrag.placeholder || gridDrag.placeholder.nextElementSibling === ref) return;

  const movers = [...grid.children].filter((el) => el !== gridDrag.tileEl);
  // FIRST: current visual position (may include an in-flight transform).
  const first = new Map();
  for (const el of movers) first.set(el, el.getBoundingClientRect());

  grid.insertBefore(gridDrag.placeholder, ref); // ref === null appends

  // LAST: natural new-cell position, transforms cleared.
  for (const el of movers) {
    el.style.transition = 'none';
    el.style.transform = '';
  }
  void grid.offsetWidth; // force reflow so the cleared transforms apply

  // INVERT: offset each element back to where it visually was.
  for (const el of movers) {
    const f = first.get(el);
    const l = el.getBoundingClientRect();
    const dx = f.left - l.left;
    const dy = f.top - l.top;
    if (dx || dy) el.style.transform = `translate(${dx}px, ${dy}px)`;
  }

  // PLAY: glide to the new cell.
  requestAnimationFrame(() => {
    for (const el of movers) {
      el.style.transition = 'transform 0.2s cubic-bezier(0.2, 0.8, 0.2, 1)';
      el.style.transform = '';
    }
  });
}

function onGridPointerMove(e) {
  if (!gridDrag) return;
  if (!gridDrag.active) {
    // Only begin a drag after a deliberate movement, so plain clicks /
    // double-clicks (to connect / expand) still work.
    if (Math.hypot(e.clientX - gridDrag.startX, e.clientY - gridDrag.startY) < 6) return;
    beginGridDrag();
  }

  // The ghost follows the cursor (anchored at the original grab point).
  const tile = gridDrag.tileEl;
  tile.style.left = (e.clientX - gridDrag.offsetX) + 'px';
  tile.style.top = (e.clientY - gridDrag.offsetY) + 'px';

  // The ghost is pointer-events:none, so this finds the tile underneath.
  const el = document.elementFromPoint(e.clientX, e.clientY);
  const targetTile = el && el.closest('.tile');
  if (targetTile && targetTile !== tile && targetTile.dataset.conn) {
    const r = targetTile.getBoundingClientRect();
    const after = (e.clientX - r.left) > r.width / 2;
    if (gridDrag.target !== targetTile.dataset.conn || gridDrag.after !== after) {
      gridDrag.target = targetTile.dataset.conn;
      gridDrag.after = after;
      previewSlot(targetTile, after);
    }
  }
}

function onGridPointerUp() {
  if (!gridDrag) return;
  const st = gridDrag;
  gridDrag = null;
  document.body.classList.remove('grid-dragging');
  if (!st.active) return;

  // Restore the lifted tile + clear any residual FLIP transforms (a reorder
  // re-renders the grid anyway, so this only matters for a no-op drop).
  const tile = st.tileEl;
  tile.classList.remove('drag-ghost');
  for (const p of ['position', 'margin', 'width', 'height', 'left', 'top']) {
    tile.style.removeProperty(p);
  }
  if (st.placeholder && st.placeholder.parentNode) st.placeholder.remove();
  for (const el of $('grid').children) {
    el.style.transform = '';
    el.style.transition = '';
  }
  if (st.target) reorderConn(st.connId, st.target, st.after);
}

/// Move connection `srcId` to just before/after `targetId` within the active
/// workspace, persist the new order, and re-render.
function reorderConn(srcId, targetId, after) {
  if (!srcId || srcId === targetId) return;
  const ws = activeWs();
  if (!ws) return;
  const from = ws.connections.findIndex((c) => c.id === srcId);
  if (from < 0) return;
  const [moved] = ws.connections.splice(from, 1);
  const to = ws.connections.findIndex((c) => c.id === targetId);
  if (to < 0) ws.connections.push(moved);
  else ws.connections.splice(after ? to + 1 : to, 0, moved);
  persistWorkspaces();
  renderGrid();
  renderRail();
}

/// Refresh status dots / placeholders / tab badges without rebuilding DOM.
function updateStatusUI() {
  // The collaboration name is only for CollabVNC servers' chat, notes and
  // presence: show it while one is connected.
  document.body.classList.toggle('no-collab',
    ![...live.values()].some((s) => s.status === 'connected' && s.collab));
  const ws = activeWs();
  if (!ws) return;
  for (const conn of ws.connections) {
    const ref = els.get(conn.id);
    if (!ref) continue;
    const s = live.get(conn.id);
    const status = s ? s.status : 'off';
    const dotClass = 'status-dot' +
      (status === 'connected' ? ' connected' : status === 'connecting' ? ' connecting' : '');
    if (ref.tileDot) ref.tileDot.className = dotClass;
    if (ref.railDot) ref.railDot.className = dotClass;
    if (ref.placeholder) ref.placeholder.hidden = status === 'connected';
    if (ref.tile) ref.tile.classList.toggle('live', status === 'connected');
    if (ref.railItem) ref.railItem.classList.toggle('live', status === 'connected');
    updatePeoplePill(conn.id);
  }
}

// ---------- Tile kebab menu ----------
let menuEl = null;

function closeTileMenu() {
  if (menuEl) { menuEl.remove(); menuEl = null; }
}

function openTileMenu(connId, x, y) {
  closeTileMenu();
  const conn = findConn(connId);
  if (!conn) return;
  const s = live.get(connId);
  const connected = s && s.status === 'connected';

  menuEl = document.createElement('div');
  menuEl.className = 'tile-menu';

  const mk = (text, fn, danger) => {
    const b = document.createElement('button');
    b.textContent = text;
    if (danger) b.className = 'danger';
    b.addEventListener('click', () => { closeTileMenu(); fn(); });
    menuEl.appendChild(b);
  };

  if (connected) {
    mk('Open session', () => openExpand(connId));
    mk('Disconnect', () => disconnectConn(connId));
  } else {
    mk('Connect', () => connectConn(connId));
  }
  if (connected && s.collab) {
    mk(isMuted(connId) ? 'Unmute chat notifications' : 'Mute chat notifications', () => toggleMute(connId));
  }
  mk('Edit connection…', () => openConnModal(connId));
  mk('Remove from workspace', () => removeConn(connId), true);

  document.body.appendChild(menuEl);
  const rect = menuEl.getBoundingClientRect();
  menuEl.style.left = Math.min(x, window.innerWidth - rect.width - 8) + 'px';
  menuEl.style.top = Math.min(y, window.innerHeight - rect.height - 8) + 'px';
}

document.addEventListener('click', (e) => {
  if (menuEl && !menuEl.contains(e.target)) closeTileMenu();
});

// ============================================================
// Connections lifecycle
// ============================================================

async function resolveFrameUrl() {
  for (const base of FRAME_URLS) {
    try {
      const r = await fetch(base + '?sid=0&last=0', { cache: 'no-store' });
      if (r.status === 200 || r.status === 204) return base;
    } catch (_) { /* try next */ }
  }
  return null;
}

// `quiet`: a reconnect attempt, which reports its own outcome.
async function connectConn(connId, quiet = false) {
  const conn = findConn(connId);
  if (!conn) return;
  const existing = live.get(connId);
  if (existing && existing.status !== 'off') return;

  live.set(connId, { sid: 0, status: 'connecting', fbW: 0, fbH: 0, lastFrame: 0, fetching: false });
  updateStatusUI();
  renderTabs();

  try {
    const canBrowserDecode =
      typeof createImageBitmap === 'function' && typeof DecompressionStream === 'function';
    const res = await invoke('connect_vnc', {
      host: conn.host,
      port: conn.port,
      display: conn.display || ':0',
      password: conn.password || null,
      collabPort: conn.collab_port || null,
      name: userName || 'Guest',
      browserDecode: canBrowserDecode,
      label: conn.label || null, // what the clipboard history calls it
    });
    const s = live.get(connId);
    if (!s) { invoke('disconnect_vnc', { sid: res.sid }).catch(() => {}); return; }
    s.sid = res.sid;
    s.inUse = undefined; // who's using the host: not heard yet
    s.status = 'connected';
    clipHere(); // the open session, back on a new connection
    s.fbW = res.width;
    s.fbH = res.height;
    s.collab = !!res.collab;
    s.browserDecode = !!res.browser_decode; // backend forwards compressed tiles
    s.lastFrame = 0;
    // The server's password, when it has one, admits the video socket too.
    s.ticket = res.ticket || '';
    s.commands = !!res.commands;
    s.fileTransfer = res.file_transfer !== false;
    // The server shares its sound on this port (none: it doesn't).
    s.audioPort = res.audio_port || 0;
    s.encrypted = !!res.encrypted;
    if (res.collab_error) collabProblem(connId, conn, res);
    else document.querySelectorAll('.toast[data-key="collab-' + connId + '"]').forEach((t) => t.remove());
    // Server pushes (terminal output, command notices, who's using the host).
    termListen();
    if (s.collab) {
      invoke('who_is_using', { sid: res.sid })
        .then((info) => { if (info && s.inUse === undefined) inUseUpdate(connId, info); })
        .catch(() => {});
    }
    if (s.browserDecode) log('browser-side tile decode active (sid ' + res.sid + ')');
    const ref = els.get(connId);
    if (ref && ref.tile) {
      const canvas = ref.tile.querySelector('canvas');
      s.tileCanvas = canvas;
      s.tileCtx = canvas.getContext('2d', { alpha: false }); // opaque framebuffer, see bigCtx
      canvas.width = res.width;
      canvas.height = res.height;
    }
    if (!frameUrl) {
      frameUrl = await resolveFrameUrl();
      if (!frameUrl) toast('Frame transport unavailable', 'error');
      else log('frame transport: ' + frameUrl);
    }
    if (!quiet) toast((conn.label || conn.host) + ' connected', 'success');
  } catch (err) {
    live.delete(connId);
    const msg = String(err.message || err);
    if (quiet) {
      log('reconnect failed (' + conn.host + '): ' + msg);
      updateStatusUI();
      renderTabs();
      return;
    }
    if (/needs a password|wrong password/.test(msg)) {
      const why = /wrong/.test(msg) ? 'The password is wrong' : 'This server needs a password';
      toastAction(why + ' for ' + (conn.label || conn.host) + '.', 'Enter it', () => openConnModal(connId), 'error');
    } else {
      toast('Connect failed: ' + msg, 'error');
    }
    log('connect error (' + conn.host + '): ' + (err.message || err));
  }
  updateStatusUI();
  renderTabs();
}

/// The session connected, but its collaboration channel refused it: say why,
/// and offer the fix when there is one.
function collabProblem(connId, conn, res) {
  const name = conn.label || conn.host;
  log('collab hub (' + conn.host + '): ' + res.collab_error);
  if (res.collab_error_kind === 'identity') {
    // Chat, notes, files and every module wait on this, so it stays up.
    toastAction(name + ': chat, notes, files and modules are off: the server\'s identity changed since last ' +
      'time. If it was reinstalled or moved to a new data folder, trust it; otherwise someone may be ' +
      'intercepting the connection.', 'Trust the new identity', async () => {
      await invoke('forget_server_identity', { host: conn.host, port: res.hub_port }).catch(() => {});
      await disconnectConn(connId, true);
      connectConn(connId);
    }, 'error', true, 'collab-' + connId);
  } else if (res.collab_error_kind === 'password' || res.collab_error_kind === 'login') {
    toastAction(name + ': chat, notes and files need the server\'s password (' + res.collab_error + ').',
      'Enter it', () => openConnModal(connId), 'error', true, 'collab-' + connId);
  } else {
    toast(name + ': no collaboration (' + res.collab_error + ')', 'error');
  }
}

async function disconnectConn(connId, silent) {
  const s = live.get(connId);
  if (!s) return;
  termDispose(connId);
  // Close the expanded view BEFORE dropping the session: closeExpand releases
  // any modifier the on-screen keyboard is holding down, and that needs a
  // session it can still send to.
  if (expandedConn === connId) closeExpand();
  live.delete(connId);
  if (s.sid) { try { await invoke('disconnect_vnc', { sid: s.sid }); } catch (_) {} }
  if (!silent) {
    const conn = findConn(connId);
    toast((conn ? conn.label || conn.host : 'session') + ' disconnected');
  }
  updateStatusUI();
  renderTabs();
}

function removeConn(connId) {
  disconnectConn(connId, true);
  const ws = activeWs();
  if (!ws) return;
  ws.connections = ws.connections.filter((c) => c.id !== connId);
  els.delete(connId);
  persistWorkspaces();
  renderAll();
}

// Opening a workspace (at start-up, or by its tab) connects everything in it
// that isn't already connected or connecting.
async function connectAll() {
  const ws = activeWs();
  if (!ws || !ws.connections.length || !_invoke) return;
  await Promise.allSettled(ws.connections.map((c) => connectConn(c.id)));
}

// Detect sessions whose backend frame loop died.
setInterval(async () => {
  if (!live.size || !_invoke) return;
  try {
    const statuses = await invoke('poll_sessions');
    const bySid = new Map(statuses.map((s) => [s.sid, s]));
    for (const [connId, s] of [...live.entries()]) {
      if (s.status !== 'connected') continue;
      const st = bySid.get(s.sid);
      if (!st || !st.running) {
        log('session ' + s.sid + ' ended');
        const reopen = expandedConn === connId;
        disconnectConn(connId, autoReconnect);
        if (autoReconnect) reconnectSoon(connId, reopen);
      }
    }
  } catch (_) {}
}, 3000);

// Reconnecting by itself (phone.js turns it on: a phone's network comes and
// goes, Wi-Fi to mobile data and back). Tries for about two minutes, sooner
// when the network returns, and reopens the session if it was open.
let autoReconnect = false;
const reconnecting = new Map(); // connId → { timer, reopen, attempt }
function reconnectSoon(connId, reopen, attempt = 0) {
  const conn = findConn(connId);
  if (!conn) return;
  const name = conn.label || conn.host;
  if (attempt === 0) {
    if (reconnecting.has(connId)) return;
    toast('Lost ' + name + '; reconnecting…');
  }
  const delay = Math.min(15000, 1000 * 2 ** attempt);
  const timer = setTimeout(() => reconnectNow(connId), delay);
  reconnecting.set(connId, { timer, reopen, attempt });
}
async function reconnectNow(connId) {
  const r = reconnecting.get(connId);
  if (!r) return;
  clearTimeout(r.timer);
  reconnecting.delete(connId);
  const conn = findConn(connId);
  // Removed meanwhile, or connected by hand.
  if (!conn || live.has(connId)) return;
  await connectConn(connId, true);
  const s = live.get(connId);
  if (s && s.status === 'connected') {
    toast((conn.label || conn.host) + ' reconnected', 'success');
    if (r.reopen && !expandedConn) openExpand(connId);
  } else if (r.attempt < 9) {
    reconnectSoon(connId, r.reopen, r.attempt + 1);
  } else {
    toastAction('Could not reconnect to ' + (conn.label || conn.host) + '.', 'Try again', () => connectConn(connId), 'error');
  }
}
window.addEventListener('online', () => { for (const id of [...reconnecting.keys()]) reconnectNow(id); });

// Surface new chat messages from every connected session (badges + toasts).
setInterval(pollAllChats, 2500);

// ============================================================
// Frame loop — one rAF loop drives every live session.
// Expanded session: every tick (~60fps). Thumbnails: every 4th (~15fps).
// ============================================================

let tick = 0;

async function fetchFrame(connId, s) {
  if (s.fetching || !s.sid || !frameUrl) return;
  s.fetching = true;
  try {
    if (s.browserDecode) {
      await fetchTiles(connId, s);
      return;
    }
    const r = await fetch(frameUrl + '?sid=' + s.sid + '&last=' + s.lastFrame, { cache: 'no-store' });
    if (r.status !== 200) return;
    const buf = await r.arrayBuffer();
    if (buf.byteLength < 20) return;

    const dv = new DataView(buf);
    const frame = dv.getUint32(0, true);
    const x = dv.getUint16(4, true);
    const y = dv.getUint16(6, true);
    const w = dv.getUint16(8, true);
    const h = dv.getUint16(10, true);
    const fbw = dv.getUint16(12, true);
    const fbh = dv.getUint16(14, true);
    const full = dv.getUint16(16, true) & 1;
    if (fbw === 0 || fbh === 0 || buf.byteLength < 20 + w * h * 4) return;

    const isExpanded = expandedConn === connId;

    // Desktop resize / first frame
    if (s.fbW !== fbw || s.fbH !== fbh) {
      s.fbW = fbw;
      s.fbH = fbh;
      if (s.tileCanvas) { s.tileCanvas.width = fbw; s.tileCanvas.height = fbh; }
      if (isExpanded) { bigCanvas.width = fbw; bigCanvas.height = fbh; renderNotesOverlay(); }
      if (!full) { s.lastFrame = 0; return; }
    }

    const pixels = new Uint8ClampedArray(buf, 20, w * h * 4);
    const img = new ImageData(pixels, w, h);
    if (s.tileCtx) s.tileCtx.putImageData(img, x, y);
    if (isExpanded) {
      if (bigCanvas.width !== fbw) { bigCanvas.width = fbw; bigCanvas.height = fbh; }
      bigCtx.putImageData(img, x, y);
      fpsCount++;
    }
    s.lastFrame = frame;
  } catch (_) {
    // transient — frame protocol hiccup
  } finally {
    s.fetching = false;
  }
}

// ---------- Browser-side tile decode ----------
// The backend forwards COMPRESSED tiles; we decode (createImageBitmap / zlib)
// and composite onto the session canvas, never touching raw RGBA on the wire.
const TILE_FILL = 0, TILE_JPEG = 1, TILE_ZLIB_RGB = 2, TILE_RAW_RGBA = 3,
      TILE_DESKTOP = 4, TILE_RGB24 = 5, TILE_COPYRECT = 6;

async function inflateDeflate(u8) {
  const stream = new Blob([u8]).stream().pipeThrough(new DecompressionStream('deflate'));
  return new Uint8Array(await new Response(stream).arrayBuffer());
}

function rgb24ToImageData(rgb, w, h) {
  const out = new Uint8ClampedArray(w * h * 4);
  for (let i = 0, j = 0; i < w * h; i++, j += 4) {
    out[j] = rgb[i * 3];
    out[j + 1] = rgb[i * 3 + 1];
    out[j + 2] = rgb[i * 3 + 2];
    out[j + 3] = 255;
  }
  return new ImageData(out, w, h);
}

async function fetchTiles(connId, s) {
  const url = frameUrl.replace('/poll', '/tiles') + '?sid=' + s.sid;
  const r = await fetch(url, { cache: 'no-store' });
  if (r.status !== 200) return;
  const buf = await r.arrayBuffer();
  if (buf.byteLength < 4) return;

  const dv = new DataView(buf);
  let off = 0;
  const count = dv.getUint32(off, true); off += 4;

  // Parse all tiles, kicking off async decodes in parallel.
  const ops = [];
  for (let i = 0; i < count; i++) {
    if (off + 13 > buf.byteLength) break;
    const kind = dv.getUint8(off); off += 1;
    const x = dv.getUint16(off, true); off += 2;
    const y = dv.getUint16(off, true); off += 2;
    const w = dv.getUint16(off, true); off += 2;
    const h = dv.getUint16(off, true); off += 2;
    const len = dv.getUint32(off, true); off += 4;
    if (off + len > buf.byteLength) break;
    const data = new Uint8Array(buf, off, len); off += len;
    ops.push({ kind, x, y, w, h, data });
  }

  await Promise.all(ops.map(async (op) => {
    try {
      if (op.kind === TILE_JPEG) {
        op.bmp = await createImageBitmap(new Blob([op.data], { type: 'image/jpeg' }));
      } else if (op.kind === TILE_ZLIB_RGB) {
        op.img = rgb24ToImageData(await inflateDeflate(op.data), op.w, op.h);
      } else if (op.kind === TILE_RGB24) {
        op.img = rgb24ToImageData(op.data, op.w, op.h);
      } else if (op.kind === TILE_RAW_RGBA) {
        op.img = new ImageData(new Uint8ClampedArray(op.data.slice().buffer), op.w, op.h);
      }
    } catch (e) { op.err = true; log('tile decode failed: ' + e); }
  }));

  // Composite in receive order onto the session canvas (+ big canvas if open).
  const isExpanded = expandedConn === connId;
  const ctxs = [];
  if (s.tileCtx) ctxs.push(s.tileCtx);
  if (isExpanded && bigCtx) ctxs.push(bigCtx);

  for (const op of ops) {
    if (op.err) continue;
    if (op.kind === TILE_DESKTOP) { s.fbW = op.w; s.fbH = op.h; }
    for (const ctx of ctxs) drawTileOp(ctx, op);
  }
  if (isExpanded) fpsCount++;
}

function drawTileOp(ctx, op) {
  switch (op.kind) {
    case TILE_FILL:
      ctx.fillStyle = 'rgb(' + op.data[0] + ',' + op.data[1] + ',' + op.data[2] + ')';
      ctx.fillRect(op.x, op.y, op.w, op.h);
      break;
    case TILE_JPEG:
      if (op.bmp) ctx.drawImage(op.bmp, op.x, op.y);
      break;
    case TILE_ZLIB_RGB:
    case TILE_RGB24:
    case TILE_RAW_RGBA:
      if (op.img) ctx.putImageData(op.img, op.x, op.y);
      break;
    case TILE_COPYRECT: {
      const sx = (op.data[0] << 8) | op.data[1];
      const sy = (op.data[2] << 8) | op.data[3];
      ctx.drawImage(ctx.canvas, sx, sy, op.w, op.h, op.x, op.y, op.w, op.h);
      break;
    }
    case TILE_DESKTOP:
      if (ctx.canvas.width !== op.w || ctx.canvas.height !== op.h) {
        ctx.canvas.width = op.w;
        ctx.canvas.height = op.h;
      }
      break;
  }
}

let fpsCount = 0;
let fpsTime = 0;

// Browser-decode tiles are deltas queued in the backend, and the queue drops
// its oldest when nothing drains it — losing parts of the picture. So pause a
// session's tiles while the loop below doesn't read them (the expanded
// session while H.264 drives the view, sessions in other workspaces); resuming
// brings a full frame that repaints the tile.
function syncTilePause(ws) {
  const shown = new Set(ws.connections.map((c) => c.id));
  for (const [connId, s] of live) {
    if (!s.browserDecode || !s.sid || s.status !== 'connected') continue;
    const paused = !shown.has(connId) || (connId === expandedConn && videoActive);
    if (paused === !!s.tilesPaused) continue;
    s.tilesPaused = paused;
    invoke('set_tiles_paused', { sid: s.sid, paused }).catch((e) => log('set_tiles_paused failed: ' + e));
  }
}

function frameLoop() {
  requestAnimationFrame(frameLoop);
  tick++;

  const ws = activeWs();
  if (!ws || !frameUrl) return;
  if (tick % 4 === 0) syncTilePause(ws);

  for (const conn of ws.connections) {
    const s = live.get(conn.id);
    if (!s || s.status !== 'connected') continue;
    const isExpanded = expandedConn === conn.id;
    // When the H.264 video pipeline is driving the expanded canvas, skip the
    // frame:// fetch for it (the hidden thumbnail doesn't need updating).
    if (isExpanded && videoActive) continue;
    if (isExpanded || tick % 4 === 0) fetchFrame(conn.id, s);
  }

  // Live previews in the right-edge switcher drawer.
  if (expandedConn && dockThumbs.size && tick % 4 === 0) renderDockThumbs();

  // FPS badge for the expanded session
  if (expandedConn) {
    const now = performance.now();
    if (now - fpsTime >= 1000) {
      $('fpsBadge').textContent = Math.round(fpsCount * 1000 / (now - fpsTime || 1)) + ' fps';
      fpsCount = 0;
      fpsTime = now;
    }
  }
}

// ============================================================
// Chat notifications — bubble new messages up to the grid
// ============================================================

let chatNotifBusy = false;

function toggleMute(connId) {
  if (mutedSet.has(connId)) mutedSet.delete(connId);
  else mutedSet.add(connId);
  localStorage.setItem('collabvnc.muted', JSON.stringify([...mutedSet]));
  const ref = els.get(connId);
  if (ref && ref.mutedIcon) ref.mutedIcon.hidden = !mutedSet.has(connId);
}

/// Refresh per-tile unread pills (active workspace) and the per-workspace-tab
/// unread badge, so each tab shows the count of new chats originating in it.
function updateChatBadges() {
  let badgesChanged = false;
  for (const ws of workspaces) {
    let wsTotal = 0;
    for (const conn of ws.connections) {
      const s = live.get(conn.id);
      const n = (s && s.unread) || 0;
      wsTotal += n;
      if (ws.id === activeWsId) {
        const ref = els.get(conn.id);
        if (ref && ref.chatBadge) {
          ref.chatBadge.hidden = n === 0;
          const c = ref.chatBadge.querySelector('.tcb-count');
          if (c) c.textContent = n > 99 ? '99+' : String(n);
        }
      }
    }
    const wb = wsBadges.get(ws.id);
    if (wb) {
      const text = wsTotal > 99 ? '99+' : String(wsTotal);
      if (wb.hidden !== (wsTotal === 0) || wb.textContent !== text) {
        wb.hidden = wsTotal === 0;
        wb.textContent = text;
        badgesChanged = true;
      }
    }
  }
  if (badgesChanged) syncTabInk();
}

/// Auto-dismissing pop-up for a new chat message; click opens that session.
function chatToast(conn, msg) {
  const region = $('toastRegion');
  if (!region) return;
  const t = document.createElement('div');
  t.className = 'toast chat-toast';
  t.innerHTML =
    '<div class="ct-icon"><svg viewBox="0 0 24 24"><path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/></svg></div>' +
    '<div class="ct-body">' +
      '<div class="ct-head"><span class="ct-from">' + escapeHtml(msg.author || 'Guest') + '</span>' +
      '<span class="ct-where">' + escapeHtml(conn.label || conn.host) + '</span></div>' +
      '<div class="ct-text">' + escapeHtml(msg.text) + '</div>' +
    '</div>';
  t.addEventListener('click', () => {
    dismiss();
    const s = live.get(conn.id);
    if (s && s.status === 'connected') {
      if (activeWsId !== findWsOf(conn.id)) switchWorkspace(findWsOf(conn.id));
      openExpand(conn.id);
    }
  });
  let gone = false;
  const dismiss = () => {
    if (gone) return;
    gone = true;
    t.style.opacity = '0';
    setTimeout(() => t.remove(), 350);
  };
  region.appendChild(t);
  setTimeout(dismiss, 5500);
}

function findWsOf(connId) {
  const ws = workspaces.find((w) => w.connections.some((c) => c.id === connId));
  return ws ? ws.id : activeWsId;
}

/// Poll chat for every connected session so new messages surface even when
/// that session isn't open. Baselines on first sight (no backfill spam).
async function pollAllChats() {
  if (chatNotifBusy || !live.size || !_invoke) return;
  chatNotifBusy = true;
  try {
    for (const [connId, s] of [...live.entries()]) {
      if (!s || s.status !== 'connected' || !s.sid || !s.collab) { // no hub → no chat
        if (s) { s.people = null; s.agents = null; }
        updatePeoplePill(connId);
        continue;
      }
      try {
        const st = await invoke('collab_status', { sid: s.sid });
        s.people = st.users || [];
        s.agents = st.agents || [];
      } catch (_) {}
      updatePeoplePill(connId);
      let msgs;
      try { msgs = await invoke('list_chat', { sid: s.sid }); } catch (_) { continue; }
      const isExpanded = expandedConn === connId;

      if (s.chatSeen == null) { s.chatSeen = msgs.length; if (isExpanded) s.unread = 0; continue; }
      if (msgs.length < s.chatSeen) s.chatSeen = msgs.length; // history trimmed

      if (isExpanded) { s.chatSeen = msgs.length; s.unread = 0; continue; }

      const fresh = msgs.slice(s.chatSeen);
      s.chatSeen = msgs.length;
      if (!fresh.length) continue;
      const conn = findConn(connId);
      for (const m of fresh) {
        if (m.author === userName) continue; // don't notify on our own messages
        s.unread = (s.unread || 0) + 1;
        if (conn && !isMuted(connId)) chatToast(conn, m);
      }
    }
  } finally {
    chatNotifBusy = false;
    updateChatBadges();
  }
}

// ============================================================
// Whiteboard annotations (shared marker strokes over the screen)
// ============================================================

function setDrawMode(on) {
  if (on && collabOff) return; // no collab hub → drawing is disabled
  drawMode = on;
  const btn = $('drawModeBtn');
  if (btn) btn.classList.toggle('active', on);
  $('canvasWrap').classList.toggle('draw-mode', on);
  $('drawTools').hidden = !on;
  if (on) { setNoteMode(false); $('vncCursor').hidden = true; }
}

function annoNorm(e) {
  const r = annoCanvas.getBoundingClientRect();
  return [
    Math.max(0, Math.min(1, (e.clientX - r.left) / r.width)),
    Math.max(0, Math.min(1, (e.clientY - r.top) / r.height)),
  ];
}

/// Redraw the whole annotation layer (synced to the framebuffer canvas size).
function renderAnno() {
  if (!annoCanvas || !annoCtx) return;
  if (annoCanvas.width !== bigCanvas.width || annoCanvas.height !== bigCanvas.height) {
    annoCanvas.width = bigCanvas.width;
    annoCanvas.height = bigCanvas.height;
  }
  const W = annoCanvas.width, H = annoCanvas.height;
  annoCtx.clearRect(0, 0, W, H);
  annoCtx.lineJoin = 'round';
  annoCtx.lineCap = 'round';
  const drawOne = (s) => {
    if (!s || !s.points || !s.points.length) return;
    annoCtx.strokeStyle = s.color || '#ff5a5a';
    annoCtx.lineWidth = Math.max(1, (s.width || 0.004) * W);
    annoCtx.beginPath();
    annoCtx.moveTo(s.points[0][0] * W, s.points[0][1] * H);
    for (let i = 1; i < s.points.length; i++) annoCtx.lineTo(s.points[i][0] * W, s.points[i][1] * H);
    if (s.points.length === 1) annoCtx.lineTo(s.points[0][0] * W + 0.01, s.points[0][1] * H); // dot
    annoCtx.stroke();
  };
  for (const s of annoStrokes) drawOne(s);
  drawOne(curStroke);
}

async function refreshStrokes() {
  const s = expandedSession();
  if (!s) return;
  try {
    const fresh = await invoke('list_strokes', { sid: s.sid });
    if (JSON.stringify(fresh) !== JSON.stringify(annoStrokes)) {
      annoStrokes = fresh;
      renderAnno();
    }
  } catch (_) {}
}

function wireAnnotation() {
  annoCanvas = $('annoCanvas');
  if (!annoCanvas) return;
  annoCtx = annoCanvas.getContext('2d');
  let drawing = false;

  annoCanvas.addEventListener('pointerdown', (e) => {
    if (!drawMode) return;
    drawing = true;
    try { annoCanvas.setPointerCapture(e.pointerId); } catch (_) {}
    const r = annoCanvas.getBoundingClientRect();
    curStroke = { color: drawColor, width: drawWidthPx / Math.max(1, r.width), points: [annoNorm(e)] };
    renderAnno();
    e.preventDefault();
  });
  annoCanvas.addEventListener('pointermove', (e) => {
    if (!drawing || !curStroke) return;
    curStroke.points.push(annoNorm(e));
    renderAnno();
  });
  const finish = () => {
    if (!drawing) return;
    drawing = false;
    if (curStroke && curStroke.points.length) {
      annoStrokes.push(curStroke);
      const s = expandedSession();
      if (s) {
        invoke('add_stroke', {
          sid: s.sid,
          stroke: { id: '', color: curStroke.color, width: curStroke.width, points: curStroke.points, author: userName || 'Guest', created_at: 0 },
        }).catch(() => {});
      }
    }
    curStroke = null;
    renderAnno();
  };
  annoCanvas.addEventListener('pointerup', finish);
  annoCanvas.addEventListener('pointercancel', finish);
}

function clearStrokes() {
  const s = expandedSession();
  annoStrokes = [];
  curStroke = null;
  renderAnno();
  if (s) invoke('clear_strokes', { sid: s.sid }).catch(() => {});
}

// ============================================================
// Expanded session view (input + chat + notes live here)
// ============================================================

function expandedSession() { return expandedConn ? live.get(expandedConn) : null; }

function openExpand(connId) {
  clearAgentPointers();
  const conn = findConn(connId);
  const s = live.get(connId);
  if (!conn || !s || s.status !== 'connected') return;

  releaseHostInput(); // nothing held carries over from another session
  expandedConn = connId;
  clipHere();
  $('expandTitle').textContent = (conn.label || conn.host) + '  ·  ' + conn.host + ':' + conn.port;
  $('expandDot').className = 'status-dot connected';
  $('expandView').hidden = false;
  bigCanvas.width = s.fbW || 800;
  bigCanvas.height = s.fbH || 600;
  s.lastFrame = 0; // force full repaint into the big canvas (raw path)
  // Browser-decode tiles are deltas — seed the big canvas from the live
  // thumbnail so the expanded view starts complete, then deltas apply to both.
  if (s.browserDecode && s.tileCanvas) {
    try { bigCtx.drawImage(s.tileCanvas, 0, 0); } catch (_) {}
  }
  fpsCount = 0;
  fpsTime = performance.now();
  $('canvasWrap').focus();

  notes = [];
  chat = [];
  renderNotesOverlay();
  renderNotesList();
  renderChat();
  refreshMonitors();
  // A plain VNC server has no collab hub: show none of the collab UI, from the
  // first frame (connect found out whether there is one).
  // It sets up the Terminal tab too (servers that allow commands).
  setCollabAvailable(!!s.collab);
  annoStrokes = [];
  curStroke = null;
  setDrawMode(false);
  // The chat / notes / files panel starts closed, so the screen gets the
  // room; the toolbar's Collaborate button opens it beside the screen.
  layoutScaled = false;
  applyLayout();
  setSidebarOpen(false, false);
  renderExpandDock();
  resetZoom();
  // Re-fit once layout has settled (stage size can be 0 the instant the view
  // is unhidden), so the framebuffer fills the window on first open.
  setTimeout(() => { if (expandedConn) { resetZoom(); placeFloatingBar(); } }, 60);
  setTimeout(maybeSessionTour, 400);
  // Reset the file window for the new session.
  ftTransfers.clear();
  stopFtPoll();
  closeFtWindow();
  ftw.remote.path = ''; ftw.remote.entries = []; ftw.remote.sel.clear();
  renderTransfers();
  renderAnno();
  if (!collabOff) {
    refreshStrokes();
    loadCollab();
  }
  refreshPresence();
  startChatPolling();

  // Opening a session marks its chat as read.
  s.unread = 0;
  updateChatBadges();

  // Try the low-latency H.264 pipeline; frame:// keeps running as fallback.
  log('expand sid ' + s.sid + ': fb ' + s.fbW + 'x' + s.fbH +
      ', canvas ' + bigCanvas.width + 'x' + bigCanvas.height +
      ', browserDecode=' + !!s.browserDecode + ', video=' + (videoDisabled() ? 'off' : 'on'));
  startVideo(conn, s);
  // The host's sound, on its own socket, if it was on last time.
  if (s.audioPort && audioOn.has(conn.id)) startAudio(conn, s);
  else updateAudioUI();
  // The host's picture setting (frame rate against sharpness).
  pictureLoad(s);
}

function closeExpand() {
  clearAgentPointers();
  if (!expandedConn) return;
  const s = live.get(expandedConn);
  // Release held modifiers while the session is still addressable — clearing
  // expandedConn first would leave a locked Ctrl stuck down on the host.
  oskReleaseMods();
  releaseHostInput();
  expandedConn = null;
  clipHere();
  closeFtWindow();
  if (isFullscreen()) { setOsFullscreen(false).catch(() => {}); applyFullscreenUI(false); }
  stopVideo();
  stopAudio();
  pictureApply(null);
  stopChatPolling();
  setNoteMode(false);
  setDrawMode(false);
  setOsk(false);
  hideDeskmap();
  $('monitorWrap').hidden = true;
  $('deskSwitch').hidden = true;
  hostOs = '';
  syncCadButton();
  resetZoom();
  dockThumbs.clear();
  $('expandDock').innerHTML = '';
  $('expandDock').classList.remove('show', 'open');
  document.body.classList.remove('dock-open');
  $('expandView').hidden = true;
  if (s) s.lastFrame = 0; // tile gets a fresh full frame
}

// ============================================================
// H.264 / WebCodecs video pipeline (expanded session)
// ============================================================

let videoWS = null;
let videoDecoder = null;
let videoActive = false;   // true once a stream is up (suppresses frame:// for the expanded tile)
let videoStarted = false;  // true once the first keyframe has been decoded
let videoTs = 0;
// Connections whose stream this PC's hardware decoder rejected: they decode
// in software from then on (until the app restarts).
const videoSoftwareOnly = new Set();

/// Attempt to stream H.264 for the expanded session via WebCodecs. Returns
/// silently and leaves the frame:// path running if anything is unavailable.
function startVideo(conn, s) {
  stopVideo();
  if (videoDisabled()) {
    log('HD video module is off — using frame:// transport');
    return;
  }
  if (typeof window.VideoDecoder === 'undefined' || typeof window.EncodedVideoChunk === 'undefined') {
    log('WebCodecs unavailable — using frame:// transport');
    return;
  }
  const port = conn.video_port || (conn.port + 2);
  let ws;
  try {
    ws = new WebSocket('ws://' + conn.host + ':' + port);
  } catch (e) {
    log('video ws failed: ' + e);
    return;
  }
  ws.binaryType = 'arraybuffer';
  // A server with a password wants the ticket the login gave us, first.
  ws.onopen = () => { if (s.ticket) ws.send(JSON.stringify({ type: 'auth', ticket: s.ticket })); };
  videoWS = ws;
  videoStarted = false;
  videoTs = 0;
  let decoder = null;

  ws.onmessage = async (ev) => {
    if (ws !== videoWS) return; // stale socket
    if (typeof ev.data === 'string') {
      let cfg;
      try { cfg = JSON.parse(ev.data); } catch (_) { return; }
      if (cfg.type !== 'config') return;
      // Ask for the platform's hardware decoder explicitly — VideoToolbox on
      // macOS (the media engine on Apple silicon), Media Foundation on Windows.
      // The default, 'no-preference', lets the engine quietly pick a software
      // decoder. Software is kept only as the fallback when no hardware decoder
      // accepts this stream.
      let decConfig = { codec: cfg.codec, optimizeForLatency: true, hardwareAcceleration: 'prefer-hardware' };
      let hwDecode = !videoSoftwareOnly.has(conn.id);
      if (!hwDecode) decConfig = { codec: cfg.codec, optimizeForLatency: true, hardwareAcceleration: 'prefer-software' };
      try {
        let sup = await VideoDecoder.isConfigSupported(decConfig);
        if (hwDecode && (!sup || !sup.supported)) {
          hwDecode = false;
          decConfig = { codec: cfg.codec, optimizeForLatency: true };
          sup = await VideoDecoder.isConfigSupported(decConfig);
        }
        if (!sup || !sup.supported) { log('codec ' + cfg.codec + ' unsupported — frame:// fallback'); stopVideo(); return; }
      } catch (_) { stopVideo(); return; }
      decoder = new VideoDecoder({
        output: (frame) => { drawVideoFrame(frame); },
        error: (e) => {
          if (ws !== videoWS) return;
          // The support check can't know the frame size, so a hardware decoder
          // can accept the codec and then fail on the first frame: typically a
          // stream past what it handles (many stop near 4096x2304). Try the
          // software decoder once before giving up on video.
          if (hwDecode && expandedConn === conn.id) {
            log('video decode error with the hardware decoder (' + e + ') — the stream (' +
                (s.fbW || '?') + 'x' + (s.fbH || '?') + ') may be larger than it supports; retrying in software');
            videoSoftwareOnly.add(conn.id);
            startVideo(conn, s);
            return;
          }
          log('video decode error: ' + e + ' — frame:// fallback');
          stopVideo();
        },
      });
      try { decoder.configure(decConfig); } catch (e) { log('configure failed: ' + e); stopVideo(); return; }
      videoDecoder = decoder;
      videoActive = true;
      log('H.264 video stream active (' + cfg.codec + ', ' + (hwDecode ? 'hardware' : 'software') + ' decode)');
      return;
    }
    // Binary: [1-byte keyframe flag][Annex-B access unit]
    if (!videoDecoder) return;
    const bytes = new Uint8Array(ev.data);
    const key = bytes[0] === 1;
    if (!videoStarted && !key) return; // wait for the first keyframe
    videoStarted = true;
    try {
      const chunk = new EncodedVideoChunk({
        type: key ? 'key' : 'delta',
        timestamp: videoTs,
        data: bytes.subarray(1),
      });
      videoTs += 33333; // ~30fps in µs; only needs to be monotonic
      videoDecoder.decode(chunk);
    } catch (e) {
      log('chunk decode threw: ' + e);
    }
  };
  ws.onerror = () => { if (ws === videoWS) log('video ws error — frame:// fallback'); };
  ws.onclose = () => { if (ws === videoWS) { videoActive = false; if (s) s.lastFrame = 0; } };
}

function drawVideoFrame(frame) {
  try {
    if (expandedConn && bigCtx && videoActive) {
      const w = frame.displayWidth || frame.codedWidth;
      const h = frame.displayHeight || frame.codedHeight;
      if (bigCanvas.width !== w || bigCanvas.height !== h) {
        bigCanvas.width = w;
        bigCanvas.height = h;
      }
      bigCtx.drawImage(frame, 0, 0);
      fpsCount++;
    }
  } finally {
    frame.close();
  }
}

function stopVideo() {
  if (videoWS) { try { videoWS.close(); } catch (_) {} videoWS = null; }
  if (videoDecoder) { try { videoDecoder.close(); } catch (_) {} videoDecoder = null; }
  videoActive = false;
  videoStarted = false;
  // Force the frame:// path to repaint the canvas if we fell back.
  const s = expandedSession();
  if (s) s.lastFrame = 0;
}

// ---------- Audio: the host's sound, on its own socket ----------
//
// The server sends its sound (with `--audio`) on a WebSocket of its own,
// default :5903, separate from VNC, the tiles and the H.264 video, so audio
// can't hold up a frame and a frame can't hold up audio. Protocol: an optional
// `{"type":"auth","ticket":...}` from us, then a `config` text message
// (codec, sampleRate, channels), then binary packets of
// [u64 capture µs, LE][16-bit LE interleaved samples].
//
// Playback schedules each packet as an AudioBuffer right after the last one,
// about 80 ms ahead of the clock (the jitter buffer). It runs dry → silence
// and refill; it gets more than 300 ms ahead (clocks drifting, a backlog) →
// packets are dropped until it's back. Works in plain http:// pages too,
// unlike AudioWorklet and WebCodecs.
// ---------- The host's sound, through the app ----------
//
// A WebSocket the page opens itself doesn't get out of the Mac app's WebKit
// view to another computer, while the app's own connections do. So in the
// app the audio stream is opened by Rust (audio_bridge.rs), which hands each
// message to the page as an `audio-bridge` event. BridgeSocket looks enough
// like a WebSocket for AudioStream to use it unchanged.
class BridgeSocket {
  static open = new Map();     // id → socket
  static early = new Map();    // id → events that came before its id was known
  static listening = null;

  static listen() {
    if (!BridgeSocket.listening) {
      const ev = window.__TAURI__ && window.__TAURI__.event;
      BridgeSocket.listening = ev
        ? ev.listen('audio-bridge', (e) => {
            const p = e.payload || {};
            const s = BridgeSocket.open.get(p.id);
            if (s) { s.deliver(p); return; }
            const q = BridgeSocket.early.get(p.id) || [];
            if (q.length < 64) q.push(p);
            BridgeSocket.early.set(p.id, q);
          })
        : Promise.reject(new Error('no app events'));
    }
    return BridgeSocket.listening;
  }

  static available() { return IN_APP && !!(window.__TAURI__ && window.__TAURI__.event) && (!!_invoke || findTauriBridge()); }

  constructor(url) {
    this.url = url;
    this.id = 0;
    this.readyState = 0; // CONNECTING
    this.binaryType = 'arraybuffer';
    this.onopen = this.onmessage = this.onerror = this.onclose = null;
    BridgeSocket.listen()
      .then(() => invoke('audio_open', { url }))
      .then((id) => {
        this.id = id;
        if (this.readyState === 3) { invoke('audio_close', { id }).catch(() => {}); return; }
        BridgeSocket.open.set(id, this);
        const q = BridgeSocket.early.get(id) || [];
        BridgeSocket.early.delete(id);
        q.forEach((p) => this.deliver(p));
      })
      .catch((e) => this.deliver({ kind: 'error', data: String((e && e.message) || e) }));
  }

  deliver(p) {
    if (this.readyState === 3) return;
    switch (p.kind) {
      case 'open':
        this.readyState = 1;
        if (this.onopen) this.onopen({});
        break;
      case 'text':
        if (this.onmessage) this.onmessage({ data: p.data });
        break;
      case 'bin': {
        const s = atob(p.data || '');
        const b = new Uint8Array(s.length);
        for (let i = 0; i < s.length; i++) b[i] = s.charCodeAt(i);
        if (this.onmessage) this.onmessage({ data: b.buffer });
        break;
      }
      case 'error':
        this.finish();
        if (this.onerror) this.onerror({ message: p.data || '' });
        if (this.onclose) this.onclose({});
        break;
      case 'close':
        this.finish();
        if (this.onclose) this.onclose({});
        break;
    }
  }

  finish() {
    this.readyState = 3;
    if (this.id) BridgeSocket.open.delete(this.id);
  }

  send(text) {
    if (this.readyState === 1 && this.id) invoke('audio_send', { id: this.id, text: String(text) }).catch(() => {});
  }

  close() {
    if (this.readyState === 3) return;
    const id = this.id;
    this.finish();
    if (id) invoke('audio_close', { id }).catch(() => {});
  }
}

class AudioStream {
  constructor(url, ticket, opts) {
    this.url = url;
    this.ticket = ticket || '';
    this.onState = (opts && opts.onState) || (() => {});
    this.log = (opts && opts.log) || (() => {});
    this.volume = (opts && opts.volume != null) ? opts.volume : 1;
    // Opens the stream: a WebSocket, or the app's stand-in for one.
    this.socket = (opts && opts.socket) || ((url) => new WebSocket(url));
    this.ws = null;
    this.ctx = null;
    this.gain = null;
    this.cfg = null;
    this.nextTime = 0;
    this.closed = false;
  }

  static LEAD = 0.08;     // seconds of sound kept queued
  static MAX_LEAD = 0.3;  // beyond this, drop packets to catch up

  // Call from a click (or another user gesture): browsers only let a page
  // start sound in answer to one.
  start() {
    this.closed = false;
    this.ensureContext(48000);
    let ws;
    try { ws = this.socket(this.url); } catch (e) { this.fail('cannot open ' + this.url); return; }
    ws.binaryType = 'arraybuffer';
    this.ws = ws;
    this.onState('connecting');
    ws.onopen = () => {
      if (this.ticket) ws.send(JSON.stringify({ type: 'auth', ticket: this.ticket }));
      this.onState('on');
    };
    ws.onmessage = (ev) => {
      if (ws !== this.ws) return;
      if (typeof ev.data === 'string') {
        let m; try { m = JSON.parse(ev.data); } catch (_) { return; }
        if (m.type === 'auth_failed') { this.fail('the server refused the login'); return; }
        if (m.type !== 'config') return;
        if (m.codec !== 'pcm_s16le') { this.fail('unsupported audio codec ' + m.codec); return; }
        this.cfg = { rate: m.sampleRate, ch: Math.max(1, m.channels | 0) };
        this.ensureContext(m.sampleRate);
        this.log('audio stream: ' + m.sampleRate + ' Hz, ' + this.cfg.ch + ' ch');
        return;
      }
      this.play(ev.data);
    };
    ws.onerror = (e) => {
      if (ws === this.ws) this.fail('no audio stream at ' + this.url + (e && e.message ? ' (' + e.message + ')' : ''));
    };
    ws.onclose = () => { if (ws === this.ws && !this.closed) this.fail('audio stream closed'); };
  }

  ensureContext(rate) {
    if (this.ctx && this.ctx.sampleRate === rate) { this.resume(); return; }
    if (this.ctx) { try { this.ctx.close(); } catch (_) {} }
    const AC = window.AudioContext || window.webkitAudioContext;
    if (!AC) { this.fail('this browser has no Web Audio'); return; }
    try {
      this.ctx = new AC({ sampleRate: rate, latencyHint: 'interactive' });
    } catch (_) {
      this.ctx = new AC({ latencyHint: 'interactive' }); // resamples each buffer
    }
    this.gain = this.ctx.createGain();
    this.gain.gain.value = this.volume;
    this.gain.connect(this.ctx.destination);
    this.nextTime = 0;
    this.resume();
  }

  // Browsers (Safari and the Mac app's WebKit most strictly) only start
  // sound in answer to a click or key. When playback began without one (a
  // remembered "sound on" when a session reopens), start at the next one.
  resume() {
    const ctx = this.ctx;
    if (!ctx || ctx.state !== 'suspended') return;
    ctx.resume().catch(() => {});
    if (this.waitingForGesture) return;
    this.waitingForGesture = true;
    const kick = () => {
      this.waitingForGesture = false;
      document.removeEventListener('pointerdown', kick, true);
      document.removeEventListener('keydown', kick, true);
      if (this.ctx && this.ctx.state === 'suspended') this.ctx.resume().catch(() => {});
    };
    document.addEventListener('pointerdown', kick, true);
    document.addEventListener('keydown', kick, true);
  }

  play(buf) {
    const ctx = this.ctx, cfg = this.cfg;
    if (!ctx || !cfg || buf.byteLength <= 8) return;
    const ch = cfg.ch;
    const frames = Math.floor((buf.byteLength - 8) / (2 * ch));
    if (!frames) return;
    const now = ctx.currentTime;
    if (this.nextTime < now + 0.005) {
      this.nextTime = now + AudioStream.LEAD; // first packet, or ran dry: refill
    } else if (this.nextTime > now + AudioStream.MAX_LEAD) {
      return; // too far ahead: drop this one
    }
    const pcm = new Int16Array(buf, 8, frames * ch);
    const ab = ctx.createBuffer(ch, frames, cfg.rate);
    for (let c = 0; c < ch; c++) {
      const out = ab.getChannelData(c);
      for (let i = 0, j = c; i < frames; i++, j += ch) out[i] = pcm[j] / 32768;
    }
    const src = ctx.createBufferSource();
    src.buffer = ab;
    src.connect(this.gain);
    src.start(this.nextTime);
    this.nextTime += ab.duration;
  }

  setVolume(v) {
    this.volume = v;
    if (this.gain) this.gain.gain.setTargetAtTime(v, this.ctx.currentTime, 0.02);
  }

  fail(why) {
    this.log('audio: ' + why);
    this.stop();
    this.onState('error', why);
  }

  stop() {
    this.closed = true;
    const ws = this.ws;
    this.ws = null;
    if (ws) { try { ws.close(); } catch (_) {} }
    if (this.ctx) { try { this.ctx.close(); } catch (_) {} this.ctx = null; }
    this.cfg = null;
    this.onState('off');
  }
}

// The expanded session's audio, while its sound is on. Which connections
// have sound on is remembered, so reopening one picks it back up.
let audioStream = null;
const audioOn = new Set(JSON.parse(localStorage.getItem('collabvnc.audioOn') || '[]'));
let audioVolume = parseFloat(localStorage.getItem('collabvnc.audioVol') || '1');
if (!(audioVolume >= 0 && audioVolume <= 1)) audioVolume = 1;

function saveAudioOn() { localStorage.setItem('collabvnc.audioOn', JSON.stringify([...audioOn])); }

function updateAudioUI() {
  const s = expandedSession();
  const avail = !!(s && s.audioPort) && CollabModules.enabled('audio');
  const on = avail && !!audioStream;
  const btn = $('audioBtn'), vol = $('audioVol');
  btn.hidden = !avail;
  btn.classList.toggle('active', on);
  btn.title = on ? "Mute this computer's sound" : "Hear this computer's sound";
  vol.hidden = !on;
  vol.value = String(Math.round(audioVolume * 100));
}

/// Start the host's sound for the expanded session. Returns false when it
/// can't (no audio from this server, or it's this computer).
function startAudio(conn, s) {
  stopAudio();
  if (!conn || !s || !s.audioPort || !CollabModules.enabled('audio')) return false;
  if (isLoopback(conn.host)) {
    toast("This is this computer: its sound would loop back into itself, so it isn't played here");
    return false;
  }
  const host = conn.host.includes(':') && !conn.host.startsWith('[') ? '[' + conn.host + ']' : conn.host;
  const a = new AudioStream('ws://' + host + ':' + s.audioPort, s.ticket, {
    volume: audioVolume,
    log,
    // In the app, Rust opens the stream (see BridgeSocket).
    socket: BridgeSocket.available() ? (url) => new BridgeSocket(url) : undefined,
    onState: (st, why) => {
      if (a !== audioStream) return;
      if (st === 'error') {
        audioStream = null;
        toast("Couldn't play this computer's sound: " + why, 'error');
      }
      updateAudioUI();
    },
  });
  audioStream = a;
  a.start();
  updateAudioUI();
  return true;
}

function stopAudio() {
  const a = audioStream;
  audioStream = null;
  if (a) a.stop();
  updateAudioUI();
}

function toggleAudio() {
  const conn = findConn(expandedConn);
  const s = expandedSession();
  if (!conn || !s) return;
  if (audioStream) {
    stopAudio();
    audioOn.delete(conn.id);
  } else if (startAudio(conn, s)) {
    audioOn.add(conn.id);
  }
  saveAudioOn();
}

function setAudioVolume(v) {
  audioVolume = Math.max(0, Math.min(1, v));
  localStorage.setItem('collabvnc.audioVol', String(audioVolume));
  if (audioStream) audioStream.setVolume(audioVolume);
}

// ---------- Picture setting: frame rate against sharpness ----------
//
// The host's server offers a few steps, from sharpest (fewer frames, each
// crisp) to fastest (more frames, each lighter), in its `video_settings`
// message. All viewers share the one encoder, so the setting is the host's:
// moving the slider changes the picture for everyone, and everyone's slider
// follows. Servers without it send nothing and the button stays hidden.
const picture = { settings: null, send: null, me: () => '' };

function pictureApply(settings, announce) {
  const s = settings && Array.isArray(settings.presets) && settings.presets.length ? settings : null;
  picture.settings = s;
  $(PICTURE_IDS.btn).hidden = !s;
  if (!s) { pictureClose(); return; }
  const range = $(PICTURE_IDS.range);
  range.max = String(s.presets.length - 1);
  range.value = String(s.current);
  pictureShow(s.current);
  const p = s.presets[s.current];
  $(PICTURE_IDS.btn).title = 'Picture: ' + (p ? p.label : '') + ' — sharper or smoother';
  if (announce && s.by && s.by !== picture.me() && p) toast(s.by + ' set the picture to ' + p.label);
}

/// Show step `i`'s name and what it means, while dragging too.
function pictureShow(i) {
  const s = picture.settings;
  const p = s && s.presets[i];
  if (!p) return;
  $(PICTURE_IDS.label).textContent = p.label;
  $(PICTURE_IDS.hint).textContent = p.hint;
}

function pictureOpen() {
  const pop = $(PICTURE_IDS.pop), btn = $(PICTURE_IDS.btn);
  if (!picture.settings) return;
  pop.hidden = false;
  // Next to the button, wherever the toolbar is docked, kept on screen.
  const b = btn.getBoundingClientRect(), r = pop.getBoundingClientRect();
  let x = b.left + b.width / 2 - r.width / 2;
  let y = b.bottom + 8;
  if (y + r.height > innerHeight - 8) y = b.top - r.height - 8;
  if (y < 8) { y = Math.max(8, b.top); x = b.right + 8; if (x + r.width > innerWidth - 8) x = b.left - r.width - 8; }
  pop.style.left = Math.round(Math.max(8, Math.min(x, innerWidth - r.width - 8))) + 'px';
  pop.style.top = Math.round(Math.max(8, Math.min(y, innerHeight - r.height - 8))) + 'px';
  btn.classList.add('active');
  $(PICTURE_IDS.range).focus();
}

function pictureClose() {
  const pop = $(PICTURE_IDS.pop);
  if (pop) pop.hidden = true;
  const btn = $(PICTURE_IDS.btn);
  if (btn) btn.classList.remove('active');
}

function pictureInit() {
  const btn = $(PICTURE_IDS.btn), pop = $(PICTURE_IDS.pop), range = $(PICTURE_IDS.range);
  btn.addEventListener('click', (e) => { e.stopPropagation(); if (pop.hidden) pictureOpen(); else pictureClose(); });
  range.addEventListener('input', () => pictureShow(parseInt(range.value, 10)));
  // Sent on release, not on every step of a drag: each change restarts the
  // host's encoder.
  range.addEventListener('change', () => {
    const i = parseInt(range.value, 10);
    if (picture.settings && i !== picture.settings.current && picture.send) picture.send(i);
  });
  document.addEventListener('pointerdown', (e) => {
    if (!pop.hidden && !pop.contains(e.target) && !btn.contains(e.target)) pictureClose();
  }, true);
  document.addEventListener('keydown', (e) => { if (e.key === 'Escape' && !pop.hidden) { pictureClose(); e.stopPropagation(); } }, true);
}

const PICTURE_IDS = { btn: 'pictureBtn', pop: 'picturePop', range: 'pictureRange', label: 'pictureLabel', hint: 'pictureHint' };
picture.me = () => userName || 'Guest';
picture.send = (index) => {
  const s = expandedSession();
  if (s) invoke('set_video_preset', { sid: s.sid, index }).catch((e) => toast("Couldn't change the picture: " + e, 'error'));
};

/// The expanded session's picture setting, from its server.
function pictureLoad(s) {
  pictureApply(null);
  if (!s || !s.collab) return;
  invoke('video_settings', { sid: s.sid })
    .then((v) => { if (expandedSession() === s) pictureApply(v); })
    .catch(() => {});
}

// ---------- Input forwarding (expanded only) ----------

let mouseButtons = 0;
let lastMoveSent = 0;
// The session the held buttons went down on, and the last place sent, so a
// release that can't come from a mouseup still reaches the host.
let mouseSid = null;
let lastPtr = { x: 0, y: 0 };

function fbCoords(e) {
  const rect = bigCanvas.getBoundingClientRect();
  return {
    x: Math.max(0, Math.min(bigCanvas.width - 1, Math.round((e.clientX - rect.left) * bigCanvas.width / rect.width))),
    y: Math.max(0, Math.min(bigCanvas.height - 1, Math.round((e.clientY - rect.top) * bigCanvas.height / rect.height))),
  };
}

function sendPointer(buttons, x, y) {
  const s = expandedSession();
  if (!s) return;
  lastPtr = { x, y };
  if (buttons) mouseSid = s.sid;
  invoke('send_input', { sid: s.sid, buttonMask: buttons, x, y }).catch(() => {});
}

// Let go of any button still held on the host, for when its mouseup can't
// arrive (the window lost focus mid-drag, the session closed).
function releaseMouseButtons() {
  if (!mouseButtons) return;
  mouseButtons = 0;
  if (mouseSid !== null) {
    invoke('send_input', { sid: mouseSid, buttonMask: 0, x: lastPtr.x, y: lastPtr.y }).catch(() => {});
  }
  mouseSid = null;
}

const KEYSYMS = {
  Backspace: 0xff08, Tab: 0xff09, Enter: 0xff0d, Escape: 0xff1b,
  Insert: 0xff63, Delete: 0xffff, Home: 0xff50, End: 0xff57,
  PageUp: 0xff55, PageDown: 0xff56,
  ArrowLeft: 0xff51, ArrowUp: 0xff52, ArrowRight: 0xff53, ArrowDown: 0xff54,
  Shift: 0xffe1, Control: 0xffe3, Alt: 0xffe9, Meta: 0xffeb,
  CapsLock: 0xffe5, ContextMenu: 0xff67, PrintScreen: 0xff61, Pause: 0xff13,
  F1: 0xffbe, F2: 0xffbf, F3: 0xffc0, F4: 0xffc1, F5: 0xffc2, F6: 0xffc3,
  F7: 0xffc4, F8: 0xffc5, F9: 0xffc6, F10: 0xffc7, F11: 0xffc8, F12: 0xffc9,
};

// The character a key produces with no modifiers, from its physical position.
function baseCharFromCode(code, shift) {
  let m = /^Key([A-Z])$/.exec(code || '');
  if (m) return shift ? m[1] : m[1].toLowerCase();
  m = /^Digit([0-9])$/.exec(code || '');
  return m ? m[1] : null;
}

function keysymFor(e) {
  // macOS: ⌘ does on the host what Ctrl does. A Mac user reaching for copy,
  // paste or undo presses ⌘, and the host expects Ctrl — forwarding it as Super
  // would turn ⌘C into Win+C.
  if (IS_MAC && e.key === 'Meta') return 0xffe3;
  if (KEYSYMS[e.key] !== undefined) return KEYSYMS[e.key];
  // macOS: ⌥ composes characters (⌥F types "ƒ", ⌥E is a dead key), but on the
  // host Alt+F means "open the File menu". Send the key physically pressed.
  if (IS_MAC && e.altKey) {
    const c = baseCharFromCode(e.code, e.shiftKey);
    if (c) return c.codePointAt(0);
  }
  if (e.key.length === 1) {
    const cp = e.key.codePointAt(0);
    if (cp >= 0x20 && cp <= 0xff) return cp;
    return 0x01000000 + cp;
  }
  return null;
}

// Send Ctrl+Alt+Del to the host as one chord (Ctrl+Alt held, Del tapped).
// A Mac has no Ctrl+Alt+Del: its nearest, Force Quit, is ⌘⌥Esc.
function sendCtrlAltDel() {
  const s = expandedSession();
  if (!s) return;
  const C = 0xffe3, A = 0xffe9, DEL = 0xffff, CMD = 0xffeb, ESC = 0xff1b;
  const seq = hostOs === 'macos'
    ? [[CMD, true], [A, true], [ESC, true], [ESC, false], [A, false], [CMD, false]]
    : [[C, true], [A, true], [DEL, true], [DEL, false], [A, false], [C, false]];
  for (const [keysym, down] of seq) invoke('send_key', { sid: s.sid, down, keysym }).catch(() => {});
}

// Step the Mac host to the desktop (Space) on its left (dir -1) or right (+1),
// with Mission Control's default ⌃← / ⌃→. On a Mac viewer the local OS takes
// those keys and the trackpad swipe for itself, so this needs a control.
function switchDesktop(dir) {
  const s = expandedSession();
  if (!s || hostOs !== 'macos') return;
  const C = 0xffe3, ARROW = dir < 0 ? 0xff51 : 0xff53;
  const seq = [[C, true], [ARROW, true], [ARROW, false], [C, false]];
  for (const [keysym, down] of seq) invoke('send_key', { sid: s.sid, down, keysym }).catch(() => {});
}

// ---------- In-page on-screen keyboard ----------
// A glass keyboard drawn over the content; keys go to the host via send_key.
// Shift/Ctrl/Alt latch (tap = one-shot, hold = stays held) so hotkeys are
// reachable one finger at a time. Useful on touchscreens / 2-in-1s.
const OSK_LAYERS = {
  abc: [
    ['Esc', 'Tab', '←', '↑', '↓', '→'],
    ['1', '2', '3', '4', '5', '6', '7', '8', '9', '0'],
    ['q', 'w', 'e', 'r', 't', 'y', 'u', 'i', 'o', 'p'],
    ['a', 's', 'd', 'f', 'g', 'h', 'j', 'k', 'l'],
    ['Shift', 'z', 'x', 'c', 'v', 'b', 'n', 'm', 'Bksp'],
    ['?123', 'Ctrl', 'Alt', 'Space', 'Enter'],
  ],
  sym: [
    ['Esc', 'Tab', '←', '↑', '↓', '→'],
    ['1', '2', '3', '4', '5', '6', '7', '8', '9', '0'],
    ['!', '@', '#', '$', '%', '^', '&', '*', '(', ')'],
    ['-', '_', '=', '+', '[', ']', '{', '}', ';'],
    [':', "'", '"', ',', '.', '/', '?', '\\', 'Bksp'],
    ['ABC', 'Ctrl', 'Alt', 'Space', 'Enter'],
  ],
};
const OSK_SPECIAL = {
  Esc: 0xff1b, Tab: 0xff09, Bksp: 0xff08, Enter: 0xff0d,
  '←': 0xff51, '↑': 0xff52, '↓': 0xff54, '→': 0xff53,
};
const OSK_GLYPH = { Bksp: '⌫', Enter: '⏎', Shift: '⇧' };
const OSK_UTIL = new Set(['Esc', 'Tab', '←', '↑', '↓', '→']);

// Modifiers latch, so a multi-key hotkey doesn't need three hands. Shift, Ctrl
// and Alt are each in one of three states:
//   off    — not applied
//   armed  — wraps the NEXT keystroke only, then clears itself
//   locked — actually held down on the host until you turn it off, so Ctrl+C
//            then Ctrl+V, Shift+arrow selections and Ctrl+click all work
// Tap cycles off → armed → locked → off; press and hold jumps straight to
// locked. A locked modifier is a real key held on the host, so every path that
// leaves the keyboard or the session has to let go of it (see oskReleaseMods).
const MOD_OFF = 0, MOD_ARMED = 1, MOD_LOCKED = 2;
const MOD_SHIFT = 0xffe1, MOD_CTRL = 0xffe3, MOD_ALT = 0xffe9;
// Press order for wrapped modifiers; they're released in reverse.
const OSK_MOD_ORDER = [MOD_CTRL, MOD_ALT, MOD_SHIFT];
const OSK_MOD_KEY = { Ctrl: MOD_CTRL, Alt: MOD_ALT, Shift: MOD_SHIFT };
const OSK_HOLD_MS = 400;
const OSK_MOD_TITLE = 'Tap = next key only · tap again or press and hold = stays held';

let oskOn = false, oskLayer = 'abc';
let oskMods = {};   // keysym → MOD_OFF | MOD_ARMED | MOD_LOCKED
function oskModState(sym) { return oskMods[sym] || MOD_OFF; }
function oskShiftOn() { return oskModState(MOD_SHIFT) !== MOD_OFF; }

function oskSend(down, keysym) {
  const s = expandedSession(); if (!s) return;
  invoke('send_key', { sid: s.sid, down, keysym }).catch(() => {});
}

// Move one modifier to a new state, pressing or releasing it on the host as it
// enters or leaves the locked (held-down) state.
function oskSetMod(sym, state) {
  const was = oskModState(sym);
  if (was === state) return;
  if (state === MOD_LOCKED) oskSend(true, sym);
  else if (was === MOD_LOCKED) oskSend(false, sym);
  oskMods[sym] = state;
  oskRefreshMods();
}
function oskCycleMod(sym) {
  const st = oskModState(sym);
  oskSetMod(sym, st === MOD_OFF ? MOD_ARMED : st === MOD_ARMED ? MOD_LOCKED : MOD_OFF);
}
// The host released this modifier by some other route (the user tapped the
// physical Ctrl, say). Drop our lock without sending a second release, so the
// keyboard doesn't advertise a hold the host no longer has.
function oskForgetMod(sym) {
  if (oskModState(sym) === MOD_OFF) return;
  oskMods[sym] = MOD_OFF;
  oskRefreshMods();
}

// Let go of anything still held on the host. Closing the keyboard or the
// session must never strand a Ctrl in the down position.
function oskReleaseMods() {
  for (const sym of OSK_MOD_ORDER) {
    if (oskModState(sym) === MOD_LOCKED) oskSend(false, sym);
  }
  oskMods = {};
  oskRefreshMods();
}

// Send one keystroke wrapped in the armed modifiers — locked ones are already
// down, so they're neither re-pressed nor cleared.
function oskType(sym) {
  const armed = OSK_MOD_ORDER.filter((m) => oskModState(m) === MOD_ARMED);
  for (const m of armed) oskSend(true, m);
  oskSend(true, sym); oskSend(false, sym);
  for (let i = armed.length - 1; i >= 0; i--) oskSend(false, armed[i]);
  if (armed.length) {
    for (const m of armed) oskMods[m] = MOD_OFF;
    oskRefreshMods();
  }
}
function oskTypeChar(ch) { const cp = ch.codePointAt(0); oskType(cp <= 0xff ? cp : 0x01000000 + cp); }

// Repaint modifier state and letter case in place. Rebuilding the keyboard here
// would tear out the very button whose press-and-hold is still in progress.
// Cached key nodes, refreshed by buildOsk, so typing never re-walks the DOM.
let oskModEls = [], oskLetterEls = [];
let oskShiftShown = null;  // Shift state currently rendered on the letter keys

// Which key each finger is holding: press feedback has to come from script
// (pointerdown is preventDefault'd, which also stops :active applying on
// touch), and two-thumb typing needs both keys lit independently.
const oskDown = new Map();
function oskFlash(e) {
  e.currentTarget.classList.add('pressed');
  oskDown.set(e.pointerId, e.currentTarget);
}
function oskUnflash(e) {
  const b = oskDown.get(e.pointerId);
  if (!b) return;
  b.classList.remove('pressed');
  oskDown.delete(e.pointerId);
}
window.addEventListener('pointerup', oskUnflash, true);
window.addEventListener('pointercancel', oskUnflash, true);

function oskRefreshMods() {
  for (const b of oskModEls) {
    const st = oskModState(OSK_MOD_KEY[b.dataset.key]);
    b.classList.toggle('active', st === MOD_ARMED);
    b.classList.toggle('locked', st === MOD_LOCKED);
    b.setAttribute('aria-pressed', st === MOD_OFF ? 'false' : 'true');
  }
  // Relabelling 26 keys rewrites text and forces layout — only do it when the
  // Shift state actually changed, not after every keystroke.
  const shifted = oskShiftOn();
  if (shifted !== oskShiftShown) {
    oskShiftShown = shifted;
    for (const b of oskLetterEls) {
      b.textContent = shifted ? b.dataset.key.toUpperCase() : b.dataset.key.toLowerCase();
    }
  }
}

function buildOsk() {
  const osk = $('osk'); if (!osk) return;
  osk.innerHTML = '';
  for (const row of OSK_LAYERS[oskLayer]) {
    const r = document.createElement('div'); r.className = 'osk-row';
    for (const key of row) {
      const b = document.createElement('button');
      b.className = 'osk-key'; b.dataset.key = key;
      let label = key;
      if (key === 'Space') { b.classList.add('space'); label = ''; }
      else if (key === 'Bksp' || key === 'Enter') { b.classList.add('wide'); label = OSK_GLYPH[key]; }
      else if (key === 'Shift') { b.classList.add('wide', 'mod'); label = OSK_GLYPH.Shift; }
      else if (key === '?123' || key === 'ABC') { b.classList.add('wide'); }
      else if (key === 'Ctrl' || key === 'Alt') { b.classList.add('mod'); }
      else if (OSK_UTIL.has(key)) { b.classList.add('util'); }
      b.textContent = label;
      if (OSK_MOD_KEY[key] !== undefined) {
        b.dataset.mod = OSK_MOD_KEY[key];
        b.title = OSK_MOD_TITLE;
        b.addEventListener('pointerdown', oskModPress);
      } else {
        b.addEventListener('pointerdown', oskPress);
      }
      r.appendChild(b);
    }
    osk.appendChild(r);
  }
  const all = [...osk.querySelectorAll('.osk-key')];
  oskModEls = all.filter((b) => OSK_MOD_KEY[b.dataset.key] !== undefined);
  oskLetterEls = all.filter((b) => /^[a-z]$/i.test(b.dataset.key || ''));
  oskShiftShown = null;  // fresh nodes: force one relabel
  oskDown.clear();       // the nodes those fingers were holding are gone
  oskRefreshMods();      // sets modifier highlighting and letter case
}

// Tap cycles the modifier; press and hold locks it immediately. The release
// listener lives on the window so a finger that slides off the key — or a
// relabel that swaps the key's text — can't strand the gesture.
function oskModPress(e) {
  e.preventDefault();
  oskFlash(e);
  const sym = parseInt(e.currentTarget.dataset.mod, 10);
  let locked = false;
  const timer = setTimeout(() => { locked = true; oskSetMod(sym, MOD_LOCKED); }, OSK_HOLD_MS);
  const up = () => {
    clearTimeout(timer);
    window.removeEventListener('pointerup', up);
    window.removeEventListener('pointercancel', up);
    if (!locked) oskCycleMod(sym);
  };
  window.addEventListener('pointerup', up);
  window.addEventListener('pointercancel', up);
}

function oskPress(e) {
  e.preventDefault();
  oskFlash(e); // light the key on this frame, before any other work
  const key = e.currentTarget.dataset.key;
  if (key === '?123') { oskLayer = 'sym'; buildOsk(); return; }
  if (key === 'ABC') { oskLayer = 'abc'; buildOsk(); return; }
  if (key === 'Space') { oskTypeChar(' '); return; }
  if (OSK_SPECIAL[key] !== undefined) { oskType(OSK_SPECIAL[key]); return; }
  // Letters follow the Shift state; everything else types as labelled.
  oskTypeChar(oskShiftOn() && key.length === 1 ? key.toUpperCase() : key);
}

function setOsk(on) {
  oskOn = on;
  document.body.classList.toggle('osk-on', on);
  const btn = $('oskBtn'); if (btn) btn.classList.toggle('active', on);
  if (on) buildOsk();
  else { oskReleaseMods(); oskLayer = 'abc'; }
}

// Every key the host has been told is down and not yet released, by physical
// key (e.code): the keysym sent and the session it went to. A key-up sends the
// same keysym to the same session. Deciding afresh at key-up went wrong: Shift+A
// goes down as "A" but, with Shift let go first, comes up as "a", and the host
// kept "A" held.
const hostDown = new Map();
// macOS: keys pressed while ⌘ is held. WebKit never delivers the keyup of a key
// released under ⌘, so without this ⌘C leaves "c" down on the host — repeating
// until something else happens to release it.
const underCmd = new Set();

function keyId(e, sym) { return e.code || 'sym:' + sym; }

function releaseHostKeys(ids) {
  for (const id of ids) {
    const k = hostDown.get(id);
    if (!k) continue;
    hostDown.delete(id);
    invoke('send_key', { sid: k.sid, down: false, keysym: k.sym }).catch(() => {});
  }
}

// Let go of every key and button held on the host, newest first. For whenever
// their releases can't reach the canvas: the window or the canvas losing focus
// mid-chord (⌘Tab, Alt+Tab, a click on the toolbar), the session closing, the
// tour starting. A Ctrl left held on the host turns every click and keystroke
// after it into a shortcut, so input there seems to stop working.
function releaseHostInput() {
  releaseHostKeys([...hostDown.keys()].reverse());
  underCmd.clear();
  releaseMouseButtons();
}

function handleKey(e) {
  if (!expandedConn || noteMode || drawMode || panMode) return;
  const t = e.target;
  if (t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA')) return;
  if (e.key === 'Escape') return; // reserved: close expand
  const sym = keysymFor(e);
  if (sym === null) return;
  e.preventDefault();
  const s = expandedSession();
  if (!s) return;
  const id = keyId(e, sym);
  // An auto-repeat after a modifier changed (Shift let go while A repeats)
  // sends a different keysym; let go of the old one first.
  const was = hostDown.get(id);
  if (was && (was.sym !== sym || was.sid !== s.sid)) releaseHostKeys([id]);
  if (IS_MAC && e.key !== 'Meta' && e.metaKey) underCmd.add(id);
  hostDown.set(id, { sym, sid: s.sid });
  invoke('send_key', { sid: s.sid, down: true, keysym: sym }).catch(() => {});
}

// Key-ups are taken on the window, before anything else: a key pressed on the
// canvas must come up on the host wherever focus went in between, and whatever
// mode the view is in by then.
function handleKeyUp(e) {
  const sym = keysymFor(e);
  const id = sym === null ? e.code : keyId(e, sym);
  if (!id || !hostDown.has(id)) return;
  e.preventDefault();
  // Releasing a modifier on the physical keyboard releases it on the host too,
  // even if the on-screen keyboard was the one holding it down.
  oskForgetMod(hostDown.get(id).sym);
  if (IS_MAC && e.key === 'Meta') {
    // Release what WebKit will never send a keyup for BEFORE ⌘ (→ Ctrl) comes
    // up, so the host sees c-up then Ctrl-up: a clean chord.
    releaseHostKeys([...underCmd].reverse());
    underCmd.clear();
  } else {
    underCmd.delete(id);
  }
  releaseHostKeys([id]);
}
window.addEventListener('keyup', handleKeyUp, true);

// Leaving the window mid-chord sends the key-ups to whatever app took focus,
// never to us.
window.addEventListener('blur', releaseHostInput);

// ---------- Wheel & trackpad ----------

// A wheel event's delta in pixels, whatever unit it arrived in.
function wheelPx(e, axis) {
  const d = axis === 'x' ? e.deltaX : e.deltaY;
  return e.deltaMode === 1 ? d * 33 : e.deltaMode === 2 ? d * 400 : d;
}
// Multiplicative zoom from a wheel delta: one 100px mouse notch ≈ ×1.25, and a
// trackpad pinch's small deltas compound smoothly.
function wheelZoomFactor(dy) { return Math.exp(-dy * 0.0022); }
// Deltas at least this big come from a wheel notch, not a trackpad glide.
const WHEEL_NOTCH_MIN = 40;
// Trackpad pixels per host scroll step.
const WHEEL_TRACKPAD_STEP = 80;
let wheelAcc = 0;

// ---------- Zoom & pan (client-side view transform) ----------

// Scale at which the canvas is laid out to fit the stage (CSS max-width/height),
// relative to native. offsetWidth is the layout size and is NOT affected by the
// wrap's CSS transform, so this is stable to read at any time. <= 1 normally
// (the canvas is only ever shrunk to fit, never upscaled by CSS).
function fitScale() {
  if (!bigCanvas || !bigCanvas.width) return 1;
  const disp = bigCanvas.offsetWidth;
  return disp > 0 ? disp / bigCanvas.width : 1;
}
// Smallest zoom the buttons and the wheel go to: "fit", or true 100% when that's
// smaller (a small host on a Retina display fits at more than 100%).
function zoomMin() { return Math.min(1, fitScale(), zoomFromPct(100)); }
// The actual CSS transform multiplier applied on top of the fitted layout.
function transformScale() { return zoom / fitScale(); }

// Native-relative scale that makes the framebuffer FILL the available stage
// area — allows upscaling above 100%, so a small remote still uses the whole
// window/display instead of leaving a big empty gutter. Measures the stage's
// CONTENT box (minus its padding) so the fill is exact at any padding.
function fillZoom() {
  const stage = $('canvasWrap') && $('canvasWrap').parentElement;
  const natW = bigCanvas.width || 1, natH = bigCanvas.height || 1;
  let vw = 0, vh = 0;
  if (stage) {
    const cs = getComputedStyle(stage);
    vw = stage.clientWidth - parseFloat(cs.paddingLeft || 0) - parseFloat(cs.paddingRight || 0);
    vh = stage.clientHeight - parseFloat(cs.paddingTop || 0) - parseFloat(cs.paddingBottom || 0);
  }
  if (!(vw > 0)) vw = window.innerWidth || natW;
  if (!(vh > 0)) vh = window.innerHeight || natH;
  return Math.min(vw / natW, vh / natH);
}

let lastCursorClientX = 0, lastCursorClientY = 0;
// Keep the custom cursor a constant on-screen size at any zoom: the wrap is
// scaled by t, so counter-scale the cursor by 1/t (tip anchored via origin 0,0).
function positionCursor() {
  const cursor = $('vncCursor');
  const wrap = $('canvasWrap');
  if (!cursor || !wrap || cursor.hidden) return;
  const wr = wrap.getBoundingClientRect();
  const t = transformScale() || 1;
  const lx = (lastCursorClientX - wr.left - 5) / t;
  const ly = (lastCursorClientY - wr.top - 2) / t;
  cursor.style.transform = 'translate(' + lx + 'px,' + ly + 'px) scale(' + (1 / t) + ')';
}

function applyTransform() {
  const wrap = $('canvasWrap');
  if (!wrap) return;
  const t = transformScale();
  wrap.style.transform = `translate(${panX}px, ${panY}px) scale(${t})`;
  const lvl = $('zoomLevel');
  if (lvl && document.activeElement !== lvl) lvl.value = Math.round(zoomPct()) + '%';
  // At exactly 100% each server pixel lands on one screen pixel: sample it
  // nearest-neighbour, so a half-pixel offset can't soften it.
  bigCanvas.classList.toggle('pixel-exact', Math.abs(zoomPct() - 100) < 0.2);
  // Fit to window is lit while the view is fitted; a manual zoom turns it off.
  updateViewButtons();
  // Pan only matters when the view is larger than the stage (transform > 1).
  const overflow = t > 1.0001;
  const panBtn = $('zoomPanBtn');
  if (panBtn) panBtn.disabled = !overflow;
  if (!overflow && panMode) setPanMode(false);
  // Clamp the pan so a MANUALLY zoomed view can't be dragged off into empty
  // gutters. Skip in fit mode (resetZoom already centers it) — a fill scale can
  // be slightly >1, and clamping that near-zero overflow would shove the view
  // off. Clamp per-axis, and only when that axis genuinely overflows (>1px).
  if (overflow && !fitView) {
    const stage = wrap.parentElement;
    const v = viewBox();
    const overX = v.width - stage.clientWidth;
    const overY = v.height - stage.clientHeight;
    let dpx = 0, dpy = 0;
    if (overX > 1) {
      const scrollLeft = -v.left;
      dpx = scrollLeft - Math.min(Math.max(0, scrollLeft), overX);
    }
    if (overY > 1) {
      const scrollTop = -v.top;
      dpy = scrollTop - Math.min(Math.max(0, scrollTop), overY);
    }
    if (dpx || dpy) {
      panX += dpx; panY += dpy;
      wrap.style.transform = `translate(${panX}px, ${panY}px) scale(${t})`;
    }
  }
  positionCursor();     // keep cursor size correct after a zoom change
  for (const a of agentPtrs.values()) scaleAgentPtr(a.el); // agents' pointers too
  updateScrollbars();   // reflect the zoomed viewport in the themed scrollbars
}

// Where the view is on the stage (the stage's box, px) once the transform just
// set has taken effect. Worked out from that transform, not measured: the wrap
// animates its transform, so a measurement taken now sees the view part-way
// there; after a fit shrinks (opening the session or the chat panel) that was
// the old, larger view, and the scrollbars showed over a view that fits.
function viewBox() {
  const wrap = $('canvasWrap'), t = transformScale();
  return { left: wrap.offsetLeft + panX, top: wrap.offsetTop + panY,
           width: wrap.offsetWidth * t, height: wrap.offsetHeight * t };
}

// Reflect the current zoomed viewport on the themed scrollbars (thumb size +
// position from the view's box vs. the stage).
function updateScrollbars() {
  const wrap = $('canvasWrap'); if (!wrap) return;
  const stage = wrap.parentElement;
  const hEl = $('zoomScrollH'), vEl = $('zoomScrollV');
  const hTh = $('zoomThumbH'), vTh = $('zoomThumbV');
  if (!stage || !hEl || !vEl) return;
  const v = viewBox();
  const viewW = stage.clientWidth, viewH = stage.clientHeight;
  const overX = v.width - viewW, overY = v.height - viewH;
  if (overX > 1) {
    hEl.hidden = false; hEl.classList.add('show');
    const track = hEl.clientWidth || 1;
    const thumb = Math.max(30, track * (viewW / v.width));
    const scrollLeft = Math.min(Math.max(0, -v.left), overX);
    hTh.style.width = thumb + 'px';
    hTh.style.left = (scrollLeft / overX) * (track - thumb) + 'px';
  } else { hEl.classList.remove('show'); hEl.hidden = true; }
  if (overY > 1) {
    vEl.hidden = false; vEl.classList.add('show');
    const track = vEl.clientHeight || 1;
    const thumb = Math.max(30, track * (viewH / v.height));
    const scrollTop = Math.min(Math.max(0, -v.top), overY);
    vTh.style.height = thumb + 'px';
    vTh.style.top = (scrollTop / overY) * (track - thumb) + 'px';
  } else { vEl.classList.remove('show'); vEl.hidden = true; }
}

// Drag a scrollbar thumb to pan (maps thumb travel → panX/panY).
function wireZoomScrollbar(thumbId, scrollId, horizontal) {
  const thumb = document.getElementById(thumbId);
  if (!thumb) return;
  thumb.addEventListener('pointerdown', (e) => {
    e.preventDefault(); e.stopPropagation();
    const wrap = $('canvasWrap'); const stage = wrap.parentElement;
    try { thumb.setPointerCapture(e.pointerId); } catch (_) {}
    // Kill the wrap's transform transition while dragging, so the view
    // tracks the thumb 1:1 instead of lagging behind it.
    wrap.classList.add('no-anim');
    let last = horizontal ? e.clientX : e.clientY;
    const move = (ev) => {
      const cur = horizontal ? ev.clientX : ev.clientY;
      const d = cur - last; last = cur;
      const v = viewBox();
      const track = (horizontal ? $(scrollId).clientWidth : $(scrollId).clientHeight) || 1;
      const over = (horizontal ? v.width - stage.clientWidth : v.height - stage.clientHeight);
      const thumbLen = horizontal ? thumb.clientWidth : thumb.clientHeight;
      if (over <= 0 || track - thumbLen <= 0) return;
      const dScroll = d * over / (track - thumbLen);
      if (horizontal) panX -= dScroll; else panY -= dScroll;
      applyTransform();
    };
    const up = () => {
      thumb.removeEventListener('pointermove', move);
      thumb.removeEventListener('pointerup', up);
      wrap.classList.remove('no-anim');
    };
    thumb.addEventListener('pointermove', move);
    thumb.addEventListener('pointerup', up);
  });
}

/// Set zoom (CSS px per server pixel), keeping the screen point (cx, cy) fixed
/// (focal). `floor` is the lowest it may go: fit or 100% unless given.
function setZoom(next, cx, cy, floor = zoomMin()) {
  fitView = false; // user chose an explicit zoom → stop auto-refilling on resize
  const z = Math.max(floor, Math.min(ZOOM_MAX, next));
  const wrap = $('canvasWrap');
  if (wrap && cx !== undefined) {
    const fit = fitScale();
    const tOld = zoom / fit, tNew = z / fit;
    const r = wrap.getBoundingClientRect();
    const localX = (cx - r.left) / tOld;
    const localY = (cy - r.top) / tOld;
    panX += localX * (tOld - tNew);
    panY += localY * (tOld - tNew);
  }
  zoom = z;
  // A view no bigger than the stage sits in its centre (with the transform's
  // origin at the top-left, a smaller one needs a pan to get there).
  if (transformScale() <= 1.0001) centerView();
  applyTransform();
}

function centerView() {
  const t = transformScale();
  panX = (bigCanvas.offsetWidth || bigCanvas.width) * (1 - t) / 2;
  panY = (bigCanvas.offsetHeight || bigCanvas.height) * (1 - t) / 2;
}

// Zoom to a percentage (per screen pixel) about the view's centre. A typed
// value may go below fit; the buttons and the wheel stop there.
function zoomToPct(pct, typed = false) {
  const z = zoomFromPct(Math.max(ZOOM_PCT_MIN, Math.min(ZOOM_PCT_MAX, pct)));
  const wrap = $('canvasWrap');
  const floor = typed ? Math.min(zoomMin(), z) : zoomMin();
  if (!wrap) { setZoom(z, undefined, undefined, floor); return; }
  const r = wrap.getBoundingClientRect();
  setZoom(z, r.left + r.width / 2, r.top + r.height / 2, floor);
}

// The +/− buttons step to the next multiple of 25%.
function zoomStep(dir) {
  const pct = zoomPct();
  const next = dir > 0 ? (Math.floor(pct / 25 + 1e-6) + 1) * 25
                       : (Math.ceil(pct / 25 - 1e-6) - 1) * 25;
  zoomToPct(next);
}

// "Fit" fills the available area in BOTH windowed and fullscreen modes —
// upscaling a smaller remote so it uses the whole window/display rather than
// sitting native-size in a sea of padding. The result is centered in the stage.
function resetZoom() {
  setPanMode(false);
  fitView = true;
  zoom = fillZoom();
  // Center the (possibly upscaled) view. With transform-origin 0,0 and the
  // wrap flex-centered at its layout size, this pan re-centers after scaling.
  centerView();
  applyTransform();
}

// "Fit to window" (top bar and zoom controls) is the window-fill view: from
// collaboration view it switches straight to filling the window (no need to
// toggle collab off), otherwise it re-fits and keeps fitting on resize.
function fitToWindow() {
  if (layoutScaled) setLayoutScaled(false);
  else resetZoom();
}

// "100%" — one server pixel per screen pixel (may overflow the stage → pannable).
function zoomNative() { zoomToPct(100); }

function setPanMode(on) {
  panMode = on && transformScale() > 1.0001;
  const wrap = $('canvasWrap');
  const btn = $('zoomPanBtn');
  if (btn) btn.classList.toggle('active', panMode);
  if (wrap) wrap.classList.toggle('pan-mode', panMode);
  if (panMode) { $('vncCursor').hidden = true; setNoteMode(false); setDrawMode(false); }
}

function wireZoomControls() {
  const inBtn = $('zoomInBtn'), outBtn = $('zoomOutBtn');
  const panBtn = $('zoomPanBtn'), resetBtn = $('zoomResetBtn'), nativeBtn = $('zoomNativeBtn');
  if (inBtn) inBtn.addEventListener('click', () => zoomStep(1));
  if (outBtn) outBtn.addEventListener('click', () => zoomStep(-1));
  wireZoomEntry();
  if (panBtn) panBtn.addEventListener('click', () => setPanMode(!panMode));
  if (nativeBtn) nativeBtn.addEventListener('click', zoomNative);
  wireZoomScrollbar('zoomThumbH', 'zoomScrollH', true);
  wireZoomScrollbar('zoomThumbV', 'zoomScrollV', false);
  if (resetBtn) resetBtn.addEventListener('click', fitToWindow);
  // Keep the transform correct as the window resizes. In fullscreen, re-fill
  // the display; windowed, just re-clamp the user's current zoom.
  window.addEventListener('resize', () => {
    if (!expandedConn) return;
    // In fit/fill mode the scale depends on the window size, so re-fill on
    // resize instead of keeping the stale scale (which looked "off"). A manual
    // zoom is preserved; just re-clamp its pan to the new bounds.
    if (isFullscreen() || fitView) { resetZoom(); return; }
    zoom = Math.max(zoomFromPct(ZOOM_PCT_MIN), Math.min(ZOOM_MAX, zoom));
    if (transformScale() <= 1.0001) centerView();
    applyTransform();
  });
}

// The zoom readout is also where a zoom is typed: click it, enter a percentage
// ("135" or "135%") and press Return. Up/Down nudge it by 1% (Shift: 10%);
// Escape or clicking away without a number puts the current zoom back.
function wireZoomEntry() {
  const lvl = $('zoomLevel');
  if (!lvl) return;
  const show = () => { lvl.value = Math.round(zoomPct()) + '%'; };
  const apply = () => {
    const pct = parseFloat(String(lvl.value).replace('%', '').replace(',', '.'));
    if (isFinite(pct) && pct > 0) zoomToPct(pct, true);
    show();
  };
  lvl.addEventListener('focus', () => { lvl.value = String(Math.round(zoomPct())); lvl.select(); });
  lvl.addEventListener('keydown', (e) => {
    e.stopPropagation();
    if (e.key === 'Enter') { e.preventDefault(); apply(); lvl.blur(); }
    else if (e.key === 'Escape') { e.preventDefault(); show(); lvl.blur(); }
    else if (e.key === 'ArrowUp' || e.key === 'ArrowDown') {
      e.preventDefault();
      const step = (e.shiftKey ? 10 : 1) * (e.key === 'ArrowUp' ? 1 : -1);
      const cur = parseFloat(lvl.value) || Math.round(zoomPct());
      zoomToPct(Math.round(cur) + step, true);
      lvl.value = String(Math.round(zoomPct()));
      lvl.select();
    }
  });
  lvl.addEventListener('blur', apply);
}

// ---------- The session toolbar: docked to an edge, or floating ----------
// One toolbar holds every session control. It docks along an edge of the
// window (taking that strip from the screen), or floats over the screen, where
// its collapse button shrinks it to a bubble that drags anywhere and opens
// again with a tap. Its grip moves it: drag the grip and the bar comes along,
// floating; drop it on the band along an edge (which lights up) to dock it
// there, or anywhere else to leave it floating. A click on the grip steps to
// the next place (top, right, bottom, left, floating), and the arrow keys dock
// it straight to that side. The bar starts down the left side, where it costs
// the screen the least height; a place the user picks is remembered. (The old 'collabvnc.toolbarEdge' key was saved on every
// start, chosen or not, so it is not read.)
const TOOLBAR_PLACES = ['top', 'right', 'bottom', 'left', 'float'];
const EDGE_KEYS = { ArrowUp: 'top', ArrowRight: 'right', ArrowDown: 'bottom', ArrowLeft: 'left' };
// How near an edge (px) the pointer has to be for a drop to dock there.
const TOOLBAR_SNAP = 34;
const ZC_ICON_COLLAPSE = '<svg viewBox="0 0 24 24"><path d="M13 6l-6 6 6 6M19 6l-6 6 6 6"/></svg>';
const ZC_ICON_EXPAND = '<svg viewBox="0 0 24 24"><path d="M4 7h16M4 12h16M4 17h16"/></svg>';
let toolbarEdge = localStorage.getItem('collabvnc.toolbarDock');
if (!TOOLBAR_PLACES.includes(toolbarEdge)) toolbarEdge = 'left';
// Floating: where its top-left corner was put, in the session view (null =
// top centre); and whether it's collapsed to a bubble.
let floatPos = null;
try { floatPos = JSON.parse(localStorage.getItem('collabvnc.toolbarFloat')); } catch (_) {}
let zcCollapsed = localStorage.getItem('collabvnc.zcCollapsed') === '1';

function sessionBar() { return $('sessionBar'); }

function setToolbarEdge(edge, save = true) {
  toolbarEdge = edge;
  $('expandView').dataset.edge = edge;
  if (save) localStorage.setItem('collabvnc.toolbarDock', edge);
  const bar = sessionBar();
  bar.classList.toggle('collapsed', edge === 'float' && zcCollapsed);
  if (edge === 'float') placeFloatingBar();
  else { bar.style.left = ''; bar.style.top = ''; }
  fitToolbar();
  // The stage just changed shape without a window resize: re-fit a fitted view
  // (once now, once after layout settles), or re-clamp a manual zoom's pan.
  if (!expandedConn) return;
  const refit = () => { if (!expandedConn) return; if (fitView) resetZoom(); else applyTransform(); };
  refit();
  requestAnimationFrame(refit);
}

// Puts the floating bar at floatPos (or top centre), kept over the remote
// screen's area (not the chat panel beside it). floatPos itself isn't clamped,
// so a bar opened from a bubble near an edge goes back to the same spot when
// collapsed again.
function placeFloatingBar() {
  const bar = sessionBar(), view = $('expandView'), stage = $('canvasWrap').parentElement;
  if (toolbarEdge !== 'float' || !view.clientWidth) return;
  const v = view.getBoundingClientRect(), st = stage.getBoundingClientRect();
  const left = st.left - v.left, top = st.top - v.top;
  const w = bar.offsetWidth, h = bar.offsetHeight;
  const x = floatPos ? floatPos.x : left + (st.width - w) / 2;
  const y = floatPos ? floatPos.y : top + 14;
  bar.style.left = Math.round(Math.max(left + 4, Math.min(left + st.width - w - 4, x))) + 'px';
  bar.style.top = Math.round(Math.max(top + 4, Math.min(top + st.height - h - 4, y))) + 'px';
}
function saveFloatPos() {
  localStorage.setItem('collabvnc.toolbarFloat', JSON.stringify(floatPos));
}

// `save` false (the tour's demonstration) leaves the stored state alone.
function setZcCollapsed(c, save = true) {
  const bar = sessionBar(), btn = $('zoomCollapse');
  // Still at the default (centred) spot: pin it, so the bubble appears where
  // the bar started rather than re-centring on its own, smaller width.
  if (c !== zcCollapsed && toolbarEdge === 'float' && !floatPos && bar.offsetWidth) {
    floatPos = { x: bar.offsetLeft, y: bar.offsetTop };
    if (save) saveFloatPos();
  }
  zcCollapsed = c;
  if (save) localStorage.setItem('collabvnc.zcCollapsed', c ? '1' : '0');
  bar.classList.toggle('collapsed', c && toolbarEdge === 'float');
  btn.innerHTML = c ? ZC_ICON_EXPAND : ZC_ICON_COLLAPSE;
  btn.title = c ? 'Show the toolbar' : 'Collapse the toolbar';
  btn.setAttribute('aria-label', btn.title);
  placeFloatingBar();
}

// The edge whose band a point (client coordinates) is on, if any.
function snapEdge(x, y) {
  const r = $('expandView').getBoundingClientRect();
  const d = { top: y - r.top, right: r.right - x, bottom: r.bottom - y, left: x - r.left };
  const edge = TOOLBAR_PLACES.slice(0, 4).reduce((a, b) => (d[b] < d[a] ? b : a));
  return d[edge] <= TOOLBAR_SNAP ? edge : null;
}
function nextToolbarEdge() {
  return TOOLBAR_PLACES[(TOOLBAR_PLACES.indexOf(toolbarEdge) + 1) % TOOLBAR_PLACES.length];
}
function showEdgeHint(show, edge) {
  const hint = $('edgeHint');
  hint.classList.toggle('show', show);
  for (const el of hint.children) el.classList.toggle('on', el.dataset.edge === edge);
}

function wireToolbarEdge() {
  const bar = sessionBar(), grip = $('edgeGripBtn'), collapse = $('zoomCollapse');
  const view = $('expandView');

  // The grip: drag the bar (floating while it moves), drop to dock or float.
  // A drag's pointerup is followed by a click on the same element (when the
  // browser sends one): ignore clicks just after a gesture.
  let drag = null, gestureEnd = 0;
  grip.addEventListener('pointerdown', (e) => {
    const g = grip.getBoundingClientRect();
    // Where in the grip it was taken, so the bar stays under the pointer.
    drag = { x: e.clientX, y: e.clientY, gx: e.clientX - g.left, gy: e.clientY - g.top, moved: false };
    try { grip.setPointerCapture(e.pointerId); } catch (_) {}
    e.preventDefault();
  });
  grip.addEventListener('pointermove', (e) => {
    if (!drag) return;
    if (!drag.moved) {
      if (Math.hypot(e.clientX - drag.x, e.clientY - drag.y) <= 6) return;
      drag.moved = true;
      if (toolbarEdge !== 'float') setToolbarEdge('float', false); // lift it off the edge
    }
    const v = view.getBoundingClientRect();
    floatPos = {
      x: e.clientX - v.left - grip.offsetLeft - drag.gx,
      y: e.clientY - v.top - grip.offsetTop - drag.gy,
    };
    placeFloatingBar();
    showEdgeHint(true, snapEdge(e.clientX, e.clientY));
    e.preventDefault();
  });
  const up = (e) => {
    if (!drag) return;
    const moved = drag.moved;
    drag = null;
    try { grip.releasePointerCapture(e.pointerId); } catch (_) {}
    showEdgeHint(false);
    gestureEnd = performance.now();
    if (!moved) { setToolbarEdge(nextToolbarEdge()); return; }
    const edge = e.type === 'pointercancel' ? null : snapEdge(e.clientX, e.clientY);
    if (!edge) saveFloatPos();
    setToolbarEdge(edge || 'float');
  };
  grip.addEventListener('pointerup', up);
  grip.addEventListener('pointercancel', up);
  // Enter / Space on the focused grip arrive as a click with no pointer.
  grip.addEventListener('click', () => {
    if (performance.now() - gestureEnd < 300) return; // this same gesture
    setToolbarEdge(nextToolbarEdge());
  });
  grip.addEventListener('keydown', (e) => {
    const edge = EDGE_KEYS[e.key];
    if (!edge) return;
    setToolbarEdge(edge);
    e.preventDefault();
    e.stopPropagation(); // not a key for the remote
  });

  // The bubble: drags anywhere; a tap (no drag) opens the bar again.
  let bub = null, bubbleEnd = 0;
  bar.addEventListener('pointerdown', (e) => {
    if (!bar.classList.contains('collapsed')) return; // open: buttons behave normally
    bub = { x: e.clientX, y: e.clientY, ox: bar.offsetLeft, oy: bar.offsetTop, moved: false };
    try { bar.setPointerCapture(e.pointerId); } catch (_) {}
    e.preventDefault();
  });
  bar.addEventListener('pointermove', (e) => {
    if (!bub) return;
    const dx = e.clientX - bub.x, dy = e.clientY - bub.y;
    if (Math.abs(dx) > 5 || Math.abs(dy) > 5) bub.moved = true;
    floatPos = { x: bub.ox + dx, y: bub.oy + dy };
    placeFloatingBar();
    e.preventDefault();
  });
  const bubUp = (e) => {
    if (!bub) return;
    const moved = bub.moved;
    bub = null;
    try { bar.releasePointerCapture(e.pointerId); } catch (_) {}
    bubbleEnd = performance.now();
    if (moved) saveFloatPos();
    else setZcCollapsed(false);
    e.preventDefault();
  };
  bar.addEventListener('pointerup', bubUp);
  bar.addEventListener('pointercancel', bubUp);
  collapse.addEventListener('click', () => {
    if (performance.now() - bubbleEnd < 300) return; // the bubble's own tap
    if (!zcCollapsed) setZcCollapsed(true);
  });

  setZcCollapsed(zcCollapsed);        // the saved state and its icon
  setToolbarEdge(toolbarEdge, false); // the saved place, or the default

  // Re-fit when the window resizes or a button appears, hides or relabels.
  const ro = new ResizeObserver(() => { fitToolbar(); placeFloatingBar(); });
  ro.observe(bar);
  ro.observe(view);
  ro.observe($('canvasWrap').parentElement); // the chat panel opening or closing
  for (const el of bar.children) ro.observe(el);
}

// Along the top or bottom, the buttons drop their labels (icons only, names in
// the tooltips) when the bar is too narrow for them; the session title
// shortens first, down to a readable length.
const TOOLBAR_TITLE_MIN = 150;
function fitToolbar() {
  const bar = sessionBar();
  if (!bar) return;
  bar.classList.remove('compact');
  if (toolbarEdge !== 'top' && toolbarEdge !== 'bottom' || !bar.clientWidth) return;
  const title = $('expandTitle');
  const cramped = title && title.clientWidth < Math.min(title.scrollWidth, TOOLBAR_TITLE_MIN);
  if (cramped || bar.scrollWidth > bar.clientWidth + 1) bar.classList.add('compact');
}

// ---------- Layout: fill the window vs. a contained "scaled area" ----------

function applyLayout() {
  document.body.classList.toggle('layout-scaled', layoutScaled);
  updateViewButtons();
}

// Highlight whichever view mode is currently active: fit-to-window or
// fullscreen.
function updateViewButtons() {
  const fs = isFullscreen();
  const fitBtn = $('zoomResetBtn'), fsBtn = $('fullscreenBtn');
  // Fit is lit while the view is fitted: a manual zoom turns it off.
  if (fitBtn) fitBtn.classList.toggle('active', !fs && !layoutScaled && fitView);
  if (fsBtn) fsBtn.classList.toggle('active', fs);
}

// The chat / notes / files panel. It takes room from the screen, so `refit`
// re-fits a fitted view to the space it leaves (callers that re-fit anyway
// pass false). setLayoutScaled opens and closes it with the docked layout.
function setSidebarOpen(open, refit = true) {
  document.body.classList.toggle('sidebar-closed', !open);
  $('collabBtn').classList.toggle('active', open);
  syncPanelButtons();
  if (refit && expandedConn && fitView) resetZoom(); // measures the new layout
}
function sidebarOpen() { return !document.body.classList.contains('sidebar-closed'); }

// The Collaborate button: the panel opens docked beside the screen (the
// screen scales to the room left), and closing it gives the window back.
function setLayoutScaled(on) {
  layoutScaled = on;
  applyLayout();
  setSidebarOpen(on, false);
  renderExpandDock();
  // The available area changed → re-fit, and again once layout settles.
  if (expandedConn) { resetZoom(); setTimeout(() => { if (expandedConn) resetZoom(); }, 60); }
}

// The workspace-connections drawer is toggled by the #connDrawerBtn top-bar
// button (open/closed), persisted across sessions.
let dockOpen = localStorage.getItem('collabvnc.dockOpen') === '1';
function dockAvailable() {
  const ws = activeWs();
  return !!expandedConn && !!ws && ws.connections.length >= 2;
}
function setDockOpen(on) {
  dockOpen = on && dockAvailable();
  localStorage.setItem('collabvnc.dockOpen', dockOpen ? '1' : '0');
  const dock = $('expandDock'), btn = $('connDrawerBtn');
  if (dock) dock.classList.toggle('open', dockOpen);
  document.body.classList.toggle('dock-open', dockOpen); // reserve room / shift view
  if (btn) btn.classList.toggle('active', dockOpen);
  if (expandedConn) { resetZoom(); requestAnimationFrame(resetZoom); }
}

// Build the strip of the workspace's connections so you can switch between them.
// Live previews are drawn each frame from each session's tile canvas.
function renderExpandDock() {
  const dock = $('expandDock'), btn = $('connDrawerBtn');
  if (!dock) return;
  dockThumbs.clear();
  dock.innerHTML = '';
  const avail = dockAvailable();
  dock.classList.toggle('show', avail);
  if (btn) btn.hidden = !avail;          // only offer the toggle with 2+ connections
  if (!avail) {
    dock.classList.remove('open');
    document.body.classList.remove('dock-open');
    return;
  }
  dock.classList.toggle('open', dockOpen);
  document.body.classList.toggle('dock-open', dockOpen);
  if (btn) btn.classList.toggle('active', dockOpen);
  const conns = activeWs().connections;
  // Render ALL connections in a STABLE order (the active one highlighted and
  // non-clickable) so switching never reshuffles the strip under the cursor.
  for (const conn of conns) {
    const s = live.get(conn.id);
    const isActive = conn.id === expandedConn;
    const item = document.createElement('div');
    item.className = 'dock-item' + (isActive ? ' active' : '');
    const cv = document.createElement('canvas');
    cv.width = 168; cv.height = 96;
    const ctx = cv.getContext('2d');
    ctx.fillStyle = themeRgba('text', 0.04);
    ctx.fillRect(0, 0, cv.width, cv.height);
    if (!s || s.status !== 'connected') {
      ctx.fillStyle = themeRgba('text-dim', 0.6);
      ctx.font = '11px system-ui, sans-serif';
      ctx.textAlign = 'center';
      ctx.fillText(s && s.status === 'connecting' ? 'connecting…' : 'offline', cv.width / 2, cv.height / 2);
    }
    item.appendChild(cv);
    const label = document.createElement('span');
    label.className = 'dock-label';
    label.textContent = conn.label || conn.host;
    item.appendChild(label);
    if (!isActive) {
      item.addEventListener('click', () => {
        const cur = live.get(conn.id);
        if (cur && cur.status === 'connected') openExpand(conn.id);
        else connectConn(conn.id);
      });
    }
    dock.appendChild(item);
    if (s && s.status === 'connected') dockThumbs.set(conn.id, ctx);
  }
}

// Copy each connected session's latest frame into its dock thumbnail.
function renderDockThumbs() {
  for (const [connId, ctx] of dockThumbs) {
    const s = live.get(connId);
    if (!s || !s.tileCanvas || !s.tileCanvas.width) continue;
    try { ctx.drawImage(s.tileCanvas, 0, 0, ctx.canvas.width, ctx.canvas.height); } catch (_) {}
  }
}

// ---------- Window title bar ----------
// On Windows and macOS the desktop app draws its own title bar, in the theme's
// colours: tauri.windows.conf.json turns the system one off, and
// tauri.macos.conf.json lays it over the page, keeping the traffic lights. On
// Linux, or with this page open in a browser, the system's stays.
const IS_WIN = /Win/i.test(navigator.platform || '');
const IN_APP = !!window.__TAURI__ || !!window.__TAURI_INTERNALS__ || location.protocol === 'tauri:' ||
               location.hostname === 'tauri.localhost';
const HAS_TITLEBAR = IN_APP && (IS_WIN || IS_MAC);

const TB_MAXIMIZE = '<svg viewBox="0 0 10 10"><rect x="0.5" y="0.5" width="9" height="9" rx="1.5"/></svg>';
const TB_RESTORE = '<svg viewBox="0 0 10 10"><path d="M2.5 2.5v-1a1 1 0 0 1 1-1h5a1 1 0 0 1 1 1v5a1 1 0 0 1-1 1h-1"/>' +
                   '<rect x="0.5" y="2.5" width="7" height="7" rx="1"/></svg>';

function initTitlebar() {
  if (!HAS_TITLEBAR) return;
  const body = document.body;
  body.classList.add('has-titlebar', IS_MAC ? 'titlebar-mac' : 'titlebar-win', 'window-focused');
  // The wordmark, the workspace tabs and the Settings button all move up here, and the
  // tab bar they came from is hidden (CSS), leaving room for content. Three
  // groups: the two ends share the spare width evenly, so the tabs sit in the
  // middle of the window. Each group's bare background drags the window too.
  const bar = $('titlebar'), tabbar = document.querySelector('.tabbar');
  const group = (cls, ...kids) => {
    const g = document.createElement('div');
    g.className = cls;
    g.setAttribute('data-tauri-drag-region', '');
    g.append(...kids);
    return g;
  };
  bar.append(
    group('titlebar-start', tabbar.querySelector('.brand')),
    group('titlebar-center', $('wsTabs'), $('wsAddBtn')),
    group('titlebar-end', tabbar.querySelector('.tabbar-right'), bar.querySelector('.titlebar-controls')));
  bar.hidden = false;
  $('tbMaxBtn').innerHTML = TB_MAXIMIZE;

  const win = tauriAppWindow;
  $('tbMinBtn').addEventListener('click', () => win() && win().minimize());
  $('tbMaxBtn').addEventListener('click', () => win() && win().toggleMaximize());
  $('tbCloseBtn').addEventListener('click', () => win() && win().close());
  window.addEventListener('focus', () => body.classList.add('window-focused'));
  window.addEventListener('blur', () => body.classList.remove('window-focused'));

  // The maximize button turns into "restore" while maximized, and the bar
  // steps aside in OS fullscreen (macOS's green button, say) as it does in
  // the app's own. Checked once per burst of resize events.
  let pending = false;
  const sync = () => {
    const w = win();
    if (!w || pending) return;
    pending = true;
    requestAnimationFrame(async () => {
      pending = false;
      try {
        const [max, full] = await Promise.all([w.isMaximized(), w.isFullscreen()]);
        $('tbMaxBtn').innerHTML = max ? TB_RESTORE : TB_MAXIMIZE;
        $('tbMaxBtn').title = max ? 'Restore' : 'Maximize';
        body.classList.toggle('os-fullscreen', full);
        body.classList.toggle('maximized', max);
      } catch (_) { /* the window API isn't up yet; the next resize retries */ }
    });
  };
  const w = win();
  if (w && typeof w.onResized === 'function') w.onResized(sync);
  sync();
}

// Windows 11 draws a thin border round the window; colour it like the bar's
// edge. A theme colour may be translucent, so it's laid over the background.
function syncWindowFrame() {
  if (!HAS_TITLEBAR || !IS_WIN || !_invoke) return;
  themeRgba('border-strong');
  themeRgba('bg-deep');
  const [r, g, b, a] = themeRgb.get('border-strong'), under = themeRgb.get('bg-deep');
  const hex = '#' + [r, g, b].map((v, i) =>
    Math.round(v * a + under[i] * (1 - a)).toString(16).padStart(2, '0')).join('');
  invoke('set_window_frame', { color: hex }).catch((e) => log('set_window_frame failed: ' + e));
}

// ---------- True fullscreen (the monitor becomes a remote portal) ----------
//
// Prefer the Tauri WINDOW fullscreen (covers the whole physical display,
// hides the title bar + taskbar). The HTML Fullscreen API only filled the
// app window on some setups, so it's just a fallback for the browser client.

let controlsIdleTimer = null;
let fsActive = false;

function tauriAppWindow() {
  try {
    const t = window.__TAURI__;
    if (t && t.window) {
      if (typeof t.window.getCurrentWindow === 'function') return t.window.getCurrentWindow(); // Tauri 2
      if (t.window.appWindow) return t.window.appWindow;
      if (typeof t.window.getCurrent === 'function') return t.window.getCurrent();
    }
  } catch (_) {}
  return null;
}

function isFullscreen() { return fsActive || !!document.fullscreenElement; }

async function setOsFullscreen(on) {
  // Android: Tauri's window can't go full screen there, so the app's own
  // activity hides the system bars.
  const android = window.CollabVNCAndroid;
  if (android && typeof android.fullscreen === 'function') { android.fullscreen(on); return true; }
  const win = tauriAppWindow();
  if (win && typeof win.setFullscreen === 'function') {
    await win.setFullscreen(on);          // true OS-window fullscreen
    return true;
  }
  // Browser / no global Tauri: fall back to the element Fullscreen API.
  const view = $('expandView');
  if (on && view && view.requestFullscreen) { await view.requestFullscreen(); return true; }
  if (!on && document.fullscreenElement && document.exitFullscreen) { await document.exitFullscreen(); return true; }
  return false;
}

async function toggleFullscreen() {
  const next = !isFullscreen();
  try {
    await setOsFullscreen(next);
  } catch (e) {
    log('fullscreen toggle failed: ' + e);
    toast('Fullscreen not available', 'error');
    return;
  }
  applyFullscreenUI(next);
}

function applyFullscreenUI(on) {
  fsActive = on;
  document.body.classList.toggle('is-fullscreen', on);
  updateViewButtons();
  if (on) {
    showFsControls();
  } else {
    if (controlsIdleTimer) { clearTimeout(controlsIdleTimer); controlsIdleTimer = null; }
    document.body.classList.remove('controls-hidden');
  }
  // The viewport changes when the window enters/leaves OS fullscreen; re-fit
  // now and again shortly after, since the OS resize can land a beat later.
  // resetZoom() fills the display in fullscreen, or fits the window otherwise.
  const refit = () => { if (expandedConn) resetZoom(); };
  refit();
  setTimeout(refit, 160);
}

function showFsControls() {
  document.body.classList.remove('controls-hidden');
  if (controlsIdleTimer) clearTimeout(controlsIdleTimer);
  if (isFullscreen()) {
    controlsIdleTimer = setTimeout(() => document.body.classList.add('controls-hidden'), 2800);
  }
}

// Only fires for the HTML-API fallback path (browser); keeps state in sync
// when the user exits that via Esc.
function onFullscreenChange() {
  if (tauriAppWindow()) return; // Tauri path manages state itself
  applyFullscreenUI(!!document.fullscreenElement);
}

function wireExpandedInput() {
  const wrap = $('canvasWrap');
  const cursor = $('vncCursor');

  bigCanvas.addEventListener('mousedown', (e) => {
    wrap.focus();
    if (panMode) {
      panning = { startX: e.clientX, startY: e.clientY, baseX: panX, baseY: panY };
      e.preventDefault();
      return;
    }
    if (noteMode) { placeNoteAt(e); return; }
    // Left, middle and right only: RFB's next bits are the wheel, so the back
    // and forward buttons would otherwise read as a held scroll.
    if (e.button > 2) return;
    mouseButtons |= (1 << e.button);
    const p = fbCoords(e);
    sendPointer(mouseButtons, p.x, p.y);
    e.preventDefault();
  });

  // On the window, not the canvas: a button let go outside the view must still
  // reach the host, or it stays held down there and the next click is lost.
  window.addEventListener('mouseup', (e) => {
    if (panning) { panning = null; return; }
    if (e.button > 2 || !(mouseButtons & (1 << e.button))) return;
    mouseButtons &= ~(1 << e.button);
    const p = fbCoords(e);
    sendPointer(mouseButtons, p.x, p.y);
  });

  bigCanvas.addEventListener('mousemove', (e) => {
    if (panning) {
      panX = panning.baseX + (e.clientX - panning.startX);
      panY = panning.baseY + (e.clientY - panning.startY);
      applyTransform();
      return;
    }
    // Custom cursor follows everywhere over the canvas. positionCursor()
    // counter-scales it so it stays a constant on-screen size at any zoom.
    lastCursorClientX = e.clientX; lastCursorClientY = e.clientY;
    positionCursor();
    if (noteMode) return;
    const now = performance.now();
    if (now - lastMoveSent < 12) return;
    lastMoveSent = now;
    const p = fbCoords(e);
    sendPointer(mouseButtons, p.x, p.y);
  });

  bigCanvas.addEventListener('mouseenter', () => { if (!noteMode && !panMode) cursor.hidden = false; });
  bigCanvas.addEventListener('mouseleave', () => { cursor.hidden = true; if (panning) panning = null; });

  bigCanvas.addEventListener('wheel', (e) => {
    e.preventDefault();
    const dy = wheelPx(e);
    // Ctrl + wheel zooms the local view about the cursor — and a trackpad pinch
    // arrives as exactly that (browsers report pinch as a ctrlKey wheel). So the
    // step scales with the delta: a mouse notch is still ×1.25, while a pinch's
    // stream of tiny deltas zooms smoothly instead of in 25% jumps.
    if (e.ctrlKey) {
      setZoom(zoom * wheelZoomFactor(dy), e.clientX, e.clientY);
      return;
    }
    const p = fbCoords(e);
    const step = (btn) => {
      sendPointer(mouseButtons | btn, p.x, p.y);
      sendPointer(mouseButtons, p.x, p.y);
    };
    // A mouse wheel notch is one host scroll step, exactly as before.
    if (Math.abs(dy) >= WHEEL_NOTCH_MIN) {
      wheelAcc = 0;
      step(dy < 0 ? 8 : 16);
      return;
    }
    // A trackpad sends dozens of small deltas per swipe, and forwarding each
    // one as a whole scroll step made remote scrolling race off the page.
    // Accumulate them into steps instead.
    wheelAcc += dy;
    while (Math.abs(wheelAcc) >= WHEEL_TRACKPAD_STEP) {
      step(wheelAcc < 0 ? 8 : 16);
      wheelAcc -= Math.sign(wheelAcc) * WHEEL_TRACKPAD_STEP;
    }
  }, { passive: false });

  bigCanvas.addEventListener('contextmenu', (e) => e.preventDefault());

  wrap.addEventListener('keydown', handleKey);
  // Focus leaving the view (a click on the toolbar or chat mid-chord) takes
  // the key-ups with it.
  wrap.addEventListener('focusout', (e) => { if (!wrap.contains(e.relatedTarget)) releaseHostInput(); });
}

// ============================================================
// Chat (scoped to the expanded session)
// ============================================================

let chatTimer = null;

function startChatPolling() {
  stopChatPolling();
  chatTimer = setInterval(() => {
    if (!collabOff) {
      refreshChat();
      refreshNotes();
      refreshStrokes();
    }
    refreshPresence();
    refreshMonitors();
    renderAnno(); // keep the overlay sized to the (possibly resized) canvas
  }, 2000);
}

/// True while the user is typing in or dragging a note — don't re-render.
function notesLayerBusy() {
  const ae = document.activeElement;
  return (ae && $('notesLayer').contains(ae)) ||
    document.querySelector('.sticky-note.dragging') !== null ||
    document.querySelector('.sticky-note.resizing') !== null;
}

async function refreshNotes() {
  const s = expandedSession();
  if (!s) return;
  try {
    const fresh = await invoke('list_notes', { sid: s.sid });
    if (!notesLayerBusy() && JSON.stringify(fresh) !== JSON.stringify(notes)) {
      notes = fresh;
      renderNotesOverlay();
      renderNotesList();
    }
  } catch (_) {}
}

const MON_ALL = 65535; // matches the server's UNIFIED sentinel

// The host's desktop geometry, from the collab hub: every display's rectangle
// on the virtual desktop, and the rectangle the framebuffer covers. Both are in
// desktop coordinates (the primary display sits at 0,0; others may be negative).
// Empty when the host can't report geometry — the desktop map falls back to
// treating the framebuffer as the whole desktop.
let monCount = 0, monCur = 0;
let deskLayout = [];
let deskCap = null;
let hostOs = '';   // the host's OS ("macos", "windows", "linux"), if it said
// The Ctrl+Alt+Del button is Force Quit (⌘⌥Esc) on a Mac host.
function syncCadButton() {
  const mac = hostOs === 'macos';
  $('cadLabel').textContent = mac ? 'Force Quit' : 'Ctrl+Alt+Del';
  $('cadBtn').title = mac ? 'Open Force Quit on the host (⌘⌥Esc)' : 'Send Ctrl+Alt+Del to the host';
}

async function refreshMonitors() {
  const s = expandedSession();
  const wrap = $('monitorWrap'), sel = $('monitorSelect');
  if (!s || !wrap || !sel) return;
  try {
    const info = await invoke('list_monitors', { sid: s.sid });
    const count = info.count | 0, current = info.current | 0;
    monCount = count; monCur = current;
    deskLayout = info.layout || [];
    deskCap = info.captured || null;
    hostOs = info.host_os || '';
    $('deskSwitch').hidden = hostOs !== 'macos';
    syncCadButton();
    if (dmOpen) drawDeskmap();
    // Only offer the picker when the host has multiple displays to switch between.
    if (!count || count < 2) { wrap.hidden = true; return; }
    wrap.hidden = false;
    // Rebuild options only if the count changed (avoids clobbering the open list).
    if (sel.options.length !== count + 1) {
      sel.innerHTML = '';
      const all = document.createElement('option');
      all.value = String(MON_ALL); all.textContent = 'Entire desktop';
      sel.appendChild(all);
      for (let i = 0; i < count; i++) {
        const o = document.createElement('option');
        o.value = String(i); o.textContent = 'Display ' + (i + 1);
        sel.appendChild(o);
      }
    }
    if (document.activeElement !== sel) sel.value = String(current);
  } catch (_) { wrap.hidden = true; $('deskSwitch').hidden = true; }
}

async function refreshPresence() {
  const s = expandedSession();
  if (!s) return;
  try {
    const st = await invoke('collab_status', { sid: s.sid });
    // No collabvnc-server hub (any more) → remove all collab UI
    // (chat/notes/draw/files).
    if (s.collab !== !!st.remote) { s.collab = !!st.remote; updateStatusUI(); }
    setCollabAvailable(!!st.remote);
    const bar = $('presenceBar');
    const agents = st.agents || [];
    showViewers(st.remote ? st.users : [], st.remote ? agents : []);
    if (st.remote) {
      s.people = st.users; s.agents = agents;
      updatePeoplePill(expandedConn);
      const inUse = s.inUse || [];
      bar.innerHTML = '● shared session · ' +
        escapeHtml(st.users.length ? st.users.length + ' online: ' + st.users.join(', ') : 'online') +
        agents.map(agentChip).join('') +
        escapeHtml(inUse.length ? ' · in use by ' + inUse.map(inUseWho).join(', ') : '');
      bar.title = peopleTitle(st.users, agents);
      bar.classList.add('live');
    }
  } catch (_) { showViewers([], []); }
}

// ---- Where AI agents are working ----
// The server says where an agent's pointer is as it moves, presses or
// scrolls, and which control it works by name. Each agent gets a pointer in
// the agent colour with its name; it glides to each spot, ripples on a press,
// outlines a control it works without the mouse, and fades when it goes quiet.
const AGENT_PTR_SVG = '<svg viewBox="0 0 24 24"><path d="M5 2 L19 12.5 L12.7 13.6 L16 20.5 L13.1 21.9 L9.9 14.9 L5.5 19.4 Z"/></svg>';
const agentPtrs = new Map(); // agent name -> { el, fade, drop }

function agentPointer(p, fbW, fbH, layer) {
  if (!layer || !(fbW > 0) || !(fbH > 0)) return;
  let a = agentPtrs.get(p.agent);
  if (!a || !layer.contains(a.el)) {
    const el = document.createElement('div');
    el.className = 'agent-ptr';
    el.innerHTML = AGENT_PTR_SVG + '<span class="agent-ptr-name">' + escapeHtml(agentName(p.agent)) + '</span>';
    layer.appendChild(el);
    a = { el };
    agentPtrs.set(p.agent, a);
    // First sight: appear in place rather than glide in from the corner.
    el.style.transition = 'none';
    el.style.left = (p.x / fbW * 100) + '%';
    el.style.top = (p.y / fbH * 100) + '%';
    void el.offsetWidth;
    el.style.transition = '';
  }
  a.el.style.left = (p.x / fbW * 100) + '%';
  a.el.style.top = (p.y / fbH * 100) + '%';
  a.el.classList.add('show');
  scaleAgentPtr(a.el);
  if (p.action === 'press' || p.action === 'element') {
    const r = document.createElement('span');
    r.className = 'agent-ripple';
    a.el.appendChild(r);
    setTimeout(() => r.remove(), 700);
  }
  if (p.action === 'element' && p.rect) {
    const [x, y, w, h] = p.rect;
    const box = document.createElement('div');
    box.className = 'agent-target';
    box.style.left = (x / fbW * 100) + '%';
    box.style.top = (y / fbH * 100) + '%';
    box.style.width = (w / fbW * 100) + '%';
    box.style.height = (h / fbH * 100) + '%';
    layer.appendChild(box);
    setTimeout(() => box.remove(), 1700);
  }
  clearTimeout(a.fade);
  clearTimeout(a.drop);
  a.fade = setTimeout(() => a.el.classList.remove('show'), 4000);
  a.drop = setTimeout(() => { a.el.remove(); agentPtrs.delete(p.agent); }, 60000);
}

function clearAgentPointers() {
  for (const a of agentPtrs.values()) { clearTimeout(a.fade); clearTimeout(a.drop); a.el.remove(); }
  agentPtrs.clear();
  document.querySelectorAll('.agent-target').forEach((b) => b.remove());
}

// The view is zoomed by a transform: keep the agent pointer one size on screen.
function scaleAgentPtr(el) {
  el.style.transform = 'scale(' + (1 / (transformScale() || 1)) + ')';
}

// ---- Who's connected: people, and AI agents while they're working ----
const PEOPLE_SVG = '<svg viewBox="0 0 24 24"><circle cx="9" cy="8" r="3.2"/><path d="M3 20c0-3.3 2.7-6 6-6s6 2.7 6 6"/><path d="M16 4.7a3.2 3.2 0 0 1 0 6.2M18 14.4c1.8.8 3 2.6 3 4.6"/></svg>';
const AGENT_SVG = '<svg viewBox="0 0 24 24"><rect x="4" y="8" width="16" height="12" rx="3.5"/><path d="M12 8V5"/><circle cx="12" cy="3.6" r="1.3"/><path d="M9 13.5h.01M15 13.5h.01M9.5 17h5M2 13v3M22 13v3"/></svg>';

// An agent's name without the " (AI)" the server adds: the icon says it.
function agentName(n) { return String(n).replace(/ \(AI\)$/, ''); }

function agentChip(name) {
  return '<span class="agent-chip" title="AI agent working through MCP">' + AGENT_SVG +
    escapeHtml(agentName(name)) + '<i class="agent-pulse"></i></span>';
}

function peopleTitle(users, agents) {
  const parts = [];
  if (users.length) parts.push(users.length + (users.length === 1 ? ' person' : ' people') + ': ' + users.join(', '));
  if (agents.length) parts.push((agents.length === 1 ? 'AI agent working: ' : 'AI agents working: ') + agents.map(agentName).join(', '));
  return parts.join('\n');
}

// The pill on a grid tile: the people connected to that server, and a
// pulsing agent mark while an AI agent works on it.
function updatePeoplePill(connId) {
  const ref = els.get(connId);
  if (!ref || !ref.peoplePill) return;
  const s = live.get(connId);
  const pill = ref.peoplePill;
  const people = (s && s.status === 'connected' && s.collab && s.people) || null;
  const agents = (people && s.agents) || [];
  // Who besides you has used its mouse or keyboard lately (the server's
  // --in-use-minutes), agents aside: just having it open doesn't count.
  const using = people ? (s.inUse || []).filter((u) => u.kind !== 'agent') : [];
  // The tile's border: the in-use warning glow while someone else is using
  // it, the agent pulse while an AI agent works on it.
  if (ref.tile) {
    ref.tile.classList.toggle('in-use', using.length > 0 && !agents.length);
    ref.tile.classList.toggle('agent-active', agents.length > 0);
  }
  if (!people) { pill.hidden = true; pill.dataset.key = ''; return; }
  const key = people.join('\u0001') + '|' + agents.join('\u0001') + '|' + using.map(inUseWho).join('\u0001');
  pill.hidden = false;
  if (pill.dataset.key === key) return; // unchanged: leave the animation alone
  pill.dataset.key = key;
  pill.innerHTML = '<span class="tp-people">' + PEOPLE_SVG + '<b>' + people.length + '</b></span>' +
    (agents.length ? '<span class="tp-agents">' + AGENT_SVG + (agents.length > 1 ? '<b>' + agents.length + '</b>' : '') +
      '<i class="agent-pulse"></i></span>' : '');
  pill.title = (peopleTitle(people, agents) || 'Connected') +
    (using.length ? '\nUsing it now: ' + using.map(inUseWho).join(', ') : '');
  pill.classList.toggle('with-agent', agents.length > 0);
}

// The count on the Collaborate button: how many are connected to this server
// (people and working agents), shown while there's more than one.
function showViewers(users, agents) {
  agents = agents || [];
  const badge = $('viewersCount'), btn = $('collabBtn');
  const total = users.length + agents.length;
  const many = total >= 2;
  badge.hidden = !many;
  badge.classList.toggle('with-agent', agents.length > 0);
  if (many) badge.textContent = total > 99 ? '99+' : String(total);
  btn.title = 'Collaborate — chat, sticky notes and files' + (many ? '\n' + peopleTitle(users, agents) : '');
}

// Show/hide the collaboration controls based on whether a collabvnc-server hub
// is present. Against a plain VNC server there's no hub, so we hide chat, notes,
// draw and files entirely (and exit any of those modes). The Collaboration
// module, switched off in Settings, does the same with a hub there, except that
// the side panel stays for the terminal.
let collabOff = false;
let collabHub = false; // the open session's server has a collab hub
function setCollabAvailable(available) {
  collabHub = !!available;
  document.body.classList.toggle('collab-off', !collabHub);
  const wasOff = collabOff;
  collabOff = !collabHub || !CollabModules.enabled('collab');
  updateTermUI();
  if (!collabOff) {
    // Switched back on during a session: catch up on what it missed.
    if (wasOff && expandedConn) { refreshStrokes(); loadCollab(); refreshChat(); }
    return;
  }
  // Leave any collab mode and close the panel, unless it's showing the
  // terminal. The collaboration view goes too, but stays the connection's
  // saved layout for when it has a hub again.
  if (noteMode) setNoteMode(false);
  if (drawMode) setDrawMode(false);
  // The terminal and the files aren't Collaboration: their tabs stay.
  if (collabHub && sidebarOpen() && ownTab(activeSidebarTab()) && tabAvailable(activeSidebarTab())) return;
  closeSidePanel();
}
function closeSidePanel() {
  setSidebarOpen(false, false);
  if (layoutScaled) {
    layoutScaled = false;
    applyLayout();
    if (expandedConn) resetZoom();
  }
}
let sidebarTab = 'chat'; // the side panel's open tab
function activeSidebarTab() { return sidebarTab; }

// The Terminal: for servers that allow commands, while the Terminal module is
// on. Its tab is in the side panel; with Collaboration off (and so no
// Collaborate button), a Terminal button in the session bar opens the panel.
function terminalAvailable() {
  const s = expandedSession();
  return !!(s && s.commands) && CollabModules.enabled('terminal');
}
// The Advanced clipboard module's tab, the same way.
function clipAvailable() { return collabHub && CollabModules.enabled('clipboard'); }
// Tabs that aren't Collaboration's, and so stay without it.
function ownTab(name) { return name === 'term' || name === 'clip'; }
function tabAvailable(name) {
  return name === 'term' ? terminalAvailable() : name === 'clip' ? clipAvailable() : !collabOff;
}
function updateTermUI() {
  const noCollab = collabHub && !CollabModules.enabled('collab');
  $('termTab').hidden = !terminalAvailable();
  $('termBtn').hidden = !(terminalAvailable() && noCollab);
  $('clipTab').hidden = !clipAvailable();
  $('clipBtn').hidden = !(clipAvailable() && noCollab);
  if (ownTab(activeSidebarTab()) && !tabAvailable(activeSidebarTab())) {
    if (collabOff) closeSidePanel();
    else activateSidebarTab('chat');
  }
  // Files: a module of its own, with its own button whenever there's a hub.
  const files = collabHub && CollabModules.enabled('files');
  $('filesBtn').hidden = !files;
  if (!files) closeFtWindow();
  syncPanelButtons();
}
// Which session-bar buttons show their panel as open.
function syncPanelButtons() {
  const open = sidebarOpen(), tab = activeSidebarTab();
  $('termBtn').classList.toggle('active', open && tab === 'term');
  $('filesBtn').classList.toggle('active', !$('ftWindowModal').hidden);
  $('clipBtn').classList.toggle('active', open && tab === 'clip');
  $('collabBtn').classList.toggle('active', open && !ownTab(tab));
}
// ---------- Settings: turn modules on or off (see modules.js) ----------
let settingsPane = 'appearance';
// Settings → Modules: this app's modules, then the open session's host's
// (the MCP switch), which the backend asks the server about.
async function renderModules() {
  const s = expandedSession();
  const conn = expandedConn ? findConn(expandedConn) : null;
  let host = null;
  if (s && conn && s.collab) {
    let st = { mcp: null, can_switch: false };
    try { st = await invoke('mcp_state', { sid: s.sid }); } catch (_) {}
    host = {
      label: conn.label || conn.host,
      modules: { mcp: { available: st.mcp != null, on: !!st.mcp, canSwitch: !!st.can_switch } },
      set: (id, on) => {
        if (id !== 'mcp') return;
        invoke('set_mcp', { sid: s.sid, on }).catch((e) => { toast(String(e), 'error'); renderModules(); });
      },
    };
  }
  CollabModules.renderList($('moduleList'), 'app', host);
}

function openSettings(pane) {
  renderThemeGrid();
  renderModules();
  $('settingsWindow').style.translate = ''; // back to the middle
  $('settingsModal').hidden = false;
  showSettingsPane(typeof pane === 'string' ? pane : settingsPane);
  if (findTauriBridge()) loadThemes(); // picks up themes added to the folder since
}
function showSettingsPane(name) {
  settingsPane = name;
  for (const t of document.querySelectorAll('.settings-nav [data-pane]')) {
    const on = t.dataset.pane === name;
    t.setAttribute('aria-selected', String(on));
    t.tabIndex = on ? 0 : -1;
  }
  for (const p of document.querySelectorAll('.settings-pane')) p.hidden = p.dataset.pane !== name;
  $('settingsWindow').querySelector('.settings-panes').scrollTop = 0;
  const cur = document.querySelector('.settings-nav [aria-selected="true"]');
  if (cur && $('settingsWindow').contains(document.activeElement) === false) cur.focus();
}
function closeSettings() { $('settingsModal').hidden = true; }
function wireSettings() {
  $('settingsBtn').addEventListener('click', openSettings);
  $('exportWsBtn').addEventListener('click', exportWorkspaces);
  $('importWsBtn').addEventListener('click', () => $('importFile').click());
  $('themesFolderBtn').addEventListener('click', async () => {
    try {
      await invoke('open_themes_dir');
      toast('Add a .toml theme there, then reopen Settings.', 'success');
    } catch (e) { toast('Could not open the themes folder: ' + e, 'error'); }
  });
  $('settingsCloseBtn').addEventListener('click', closeSettings);
  $('settingsModal').addEventListener('click', (e) => { if (e.target === $('settingsModal')) closeSettings(); });
  $('settingsModal').addEventListener('keydown', (e) => {
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); closeSettings(); }
  });
  // Sections: click, or Up/Down in the list.
  const nav = document.querySelector('.settings-nav');
  nav.addEventListener('click', (e) => {
    const b = e.target.closest('[data-pane]');
    if (b) showSettingsPane(b.dataset.pane);
  });
  nav.addEventListener('keydown', (e) => {
    if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
    const tabs = [...nav.querySelectorAll('[data-pane]')];
    const i = tabs.findIndex((t) => t.dataset.pane === settingsPane);
    const next = tabs[(i + (e.key === 'ArrowDown' ? 1 : tabs.length - 1)) % tabs.length];
    showSettingsPane(next.dataset.pane);
    next.focus();
    e.preventDefault();
  });
  dragByTitlebar($('settingsWindow'), $('settingsTitlebar'));
  // Help
  $('tourBtn').addEventListener('click', () => {
    closeSettings();
    if (expandedConn) runTour(sessionTourSteps().filter((s) => !collabOff || !s.collab));
    else runTour(appTourSteps());
  });
  $('debugLogBtn').addEventListener('click', () => {
    closeSettings();
    $('debugDrawer').hidden = false;
  });
  // What switching a module does to the open session, straight away.
  CollabModules.onChange((id, on) => {
    if (id === 'clipboard') { invoke('clip_media', { on }).catch(() => {}); updateTermUI(); }
    const conn = expandedConn ? findConn(expandedConn) : null;
    const s = expandedSession();
    if (id === 'video') {
      if (!on) stopVideo();
      else if (conn && s) startVideo(conn, s);
    } else if (id === 'audio') {
      if (!on) stopAudio();
      else if (conn && s && s.audioPort && audioOn.has(conn.id)) startAudio(conn, s);
      updateAudioUI();
    } else if (id === 'collab') {
      if (expandedConn) setCollabAvailable(collabHub);
    } else if (id === 'terminal' || id === 'files') {
      updateTermUI();
    }
  });
}

// The Files button opens and closes the two-pane file window.
function toggleFilesPanel() {
  if (!$('ftWindowModal').hidden) closeFtWindow();
  else openFtWindow();
}

function toggleTermPanel() { toggleOwnTab('term'); }
function toggleOwnTab(name) {
  if (sidebarOpen() && activeSidebarTab() === name) { setLayoutScaled(false); updateTermUI(); return; }
  activateSidebarTab(name);
  if (!sidebarOpen()) setLayoutScaled(true);
  updateTermUI();
}
function stopChatPolling() {
  if (chatTimer) { clearInterval(chatTimer); chatTimer = null; }
}

async function refreshChat() {
  const s = expandedSession();
  if (!s) return;
  try {
    const msgs = await invoke('list_chat', { sid: s.sid });
    if (msgs.length !== chat.length ||
        (msgs.length && chat.length && msgs[msgs.length - 1].id !== chat[chat.length - 1].id)) {
      chat = msgs;
      renderChat();
    }
  } catch (_) {}
}

function renderChat() {
  const list = $('chatList');
  if (!chat.length) {
    list.innerHTML = '<div class="chat-empty">No messages yet.<br>Say hello to your collaborators!</div>';
    return;
  }
  list.innerHTML = chat.map((m) => {
    const mine = m.author === userName;
    const time = new Date(m.ts * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
    return '<div class="chat-msg' + (mine ? ' mine' : '') + '">' +
      '<div class="meta"><span' + (/ \(AI\)$/.test(m.author) ? ' class="agent-author">' + AGENT_SVG + escapeHtml(agentName(m.author)) : '>' + escapeHtml(m.author)) + '</span><span>' + time + '</span></div>' +
      '<div class="bubble">' + escapeHtml(m.text) + '</div></div>';
  }).join('');
  list.scrollTop = list.scrollHeight;
}

async function submitChat(e) {
  e.preventDefault();
  const s = expandedSession();
  const input = $('chatText');
  const text = input.value.trim();
  if (!text || !s) return;
  input.value = '';
  try {
    const msg = await invoke('send_chat', { sid: s.sid, author: userName || 'Guest', text });
    chat.push(msg);
    renderChat();
  } catch (_) {
    toast('Could not send message', 'error');
  }
}

// ============================================================
// Sticky notes (scoped to the expanded session)
// ============================================================

const NOTE_COLORS = ['note-yellow', 'note-mint', 'note-sky', 'note-rose', 'note-violet'];
const saveTimers = {};

async function loadCollab() {
  const s = expandedSession();
  if (!s) return;
  try {
    notes = await invoke('list_notes', { sid: s.sid });
    renderNotesOverlay();
    renderNotesList();
  } catch (_) {}
  refreshChat();
}

// ============================================================
// File transfer (Files tab — client ⇄ host filesystem via the hub)
// ============================================================

function ftParent(p) {
  if (!p) return '';
  const s = p.replace(/[\/\\]+$/, '');
  const i = Math.max(s.lastIndexOf('/'), s.lastIndexOf('\\'));
  if (i < 0) return '';
  if (i === 0) return s.slice(0, 1);            // unix root "/"
  if (s[i - 1] === ':') return s.slice(0, i + 1); // windows drive root "C:\"
  return s.slice(0, i);
}

function fmtSize(n) {
  if (!n) return '';
  const u = ['B', 'KB', 'MB', 'GB', 'TB'];
  let i = 0, v = n;
  while (v >= 1024 && i < u.length - 1) { v /= 1024; i++; }
  return (i === 0 ? v : v.toFixed(1)) + ' ' + u[i];
}

async function ftDownload(path, name, localDir) {
  const s = expandedSession();
  if (!s) return;
  try {
    const id = await invoke('ft_download', { sid: s.sid, path, localDir: localDir || null });
    ftTransfers.set(id, { kind: 'download', name: name || path, total: 0, received: 0, done: false, ok: false });
    renderTransfers();
    startFtPoll();
  } catch (e) { toast('Download failed: ' + e, 'error'); }
}

function renderTransfers() { renderTransfersInto($('ftwTransfers')); }
function renderTransfersInto(wrap) {
  if (!ftTransfers.size) { wrap.innerHTML = ''; return; }
  wrap.innerHTML = '';
  for (const [, st] of [...ftTransfers].reverse()) {
    const pct = st.total ? Math.min(100, Math.round(st.received * 100 / st.total)) : (st.done ? 100 : 0);
    const div = document.createElement('div');
    div.className = 'ft-xfer' + (st.done ? (st.ok ? ' done' : ' fail') : '');
    const dir = st.kind === 'upload' ? '↑' : '↓';
    const status = st.done
      ? (st.ok ? (st.kind === 'download' ? 'Saved' : 'Sent') : ('Failed' + (st.error ? ': ' + st.error : '')))
      : pct + '%';
    div.innerHTML =
      '<div class="ft-xfer-top"><span class="ft-xfer-name">' + dir + ' ' + escapeHtml(st.name || '') +
      '</span><span class="ft-xfer-status">' + escapeHtml(status) + '</span></div>' +
      '<div class="ft-bar"><div class="ft-bar-fill" style="width:' + pct + '%"></div></div>';
    wrap.appendChild(div);
  }
}

function startFtPoll() {
  if (ftPollTimer) return;
  ftPollTimer = setInterval(ftPoll, 350);
}

function stopFtPoll() {
  if (ftPollTimer) { clearInterval(ftPollTimer); ftPollTimer = null; }
}

async function ftPoll() {
  const s = expandedSession();
  if (!s) { stopFtPoll(); return; }
  let active = false;
  for (const [id, prev] of ftTransfers) {
    if (prev.done) continue;
    try {
      const st = await invoke('ft_status', { sid: s.sid, transferId: id });
      ftTransfers.set(id, st);
      if (!st.done) { active = true; continue; }
      if (st.ok && st.kind === 'download') {
        if (!$('ftWindowModal').hidden) ftwList('local', ftw.local.path); // it landed in that folder
        else toast('Saved ' + st.name, 'success');
      } else if (st.ok && st.kind === 'upload') {
        if (!$('ftWindowModal').hidden) ftwList('remote', ftw.remote.path);
        else toast('Sent ' + st.name, 'success');
      }
      else if (!st.ok) toast('Transfer failed' + (st.error ? ': ' + st.error : ''), 'error');
    } catch (_) {}
  }
  renderTransfers();
  if (!active) stopFtPoll();
}

// ---------- Files: a two-pane window ----------
// This computer on the left, the host on the right, FTP-style. Double-click a
// folder to open it or a file to send/fetch it; select several (Shift, ⌘/Ctrl)
// and use the arrows, or drag them across. The Files button opens it.
const ftw = {
  local: { path: '', parent: '', entries: [], sel: new Set(), anchor: -1 },
  remote: { path: '', parent: '', entries: [], sel: new Set(), anchor: -1 },
};
const FT_ICON_DIR = '<svg viewBox="0 0 24 24"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/></svg>';
const FT_ICON_FILE = '<svg viewBox="0 0 24 24"><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><path d="M14 2v6h6"/></svg>';

function ftwPane(side) { return $(side === 'local' ? 'ftwLocal' : 'ftwRemote'); }

function openFtWindow() {
  const s = expandedSession();
  const conn = expandedConn ? findConn(expandedConn) : null;
  if (!s || !s.collab) return;
  if (!s.fileTransfer) { toast('File transfer is turned off on this computer.', 'error'); return; }
  const host = conn ? (conn.label || conn.host) : 'the host';
  $('ftwTitle').textContent = 'Files — ' + host;
  $('ftwRemoteTitle').textContent = host;
  $('ftWindow').style.translate = '';
  $('ftWindowModal').hidden = false;
  renderTransfers();
  if (!ftw.local.entries.length) ftwList('local', ftw.local.path);
  ftwList('remote', ftw.remote.path);
  ftwPane('remote').querySelector('.ftw-list').focus();
  syncPanelButtons();
}
function closeFtWindow() {
  if ($('ftWindowModal').hidden) return;
  $('ftWindowModal').hidden = true;
  syncPanelButtons();
}

async function ftwList(side, path) {
  const st = ftw[side], pane = ftwPane(side), list = pane.querySelector('.ftw-list');
  list.innerHTML = '<div class="ft-msg">Loading…</div>';
  try {
    let res;
    if (side === 'local') {
      res = await invoke('ft_list_local', { path: path || '' });
    } else {
      const s = expandedSession();
      if (!s) return;
      res = await invoke('ft_list_remote', { sid: s.sid, path: path || '' });
      res.parent = res.path ? ftParent(res.path) : '';
    }
    st.path = res.path || '';
    st.parent = res.parent || '';
    st.entries = res.entries || [];
    st.sel.clear();
    st.anchor = -1;
    pane.querySelector('[data-act="path"]').value = st.path || (side === 'local' ? '' : 'Home');
    if (res.error) {
      list.innerHTML = '<div class="ft-msg ft-err">' + escapeHtml(res.error) + '</div>';
      ftwSync();
      return;
    }
    ftwRender(side);
  } catch (e) {
    list.innerHTML = '<div class="ft-msg ft-err">' + escapeHtml(String(e)) + '</div>';
  }
}

// Short: "Dec 21, 14:05" this year, "Dec 21, 2025" before.
function ftwDate(sec) {
  if (!sec) return '';
  const d = new Date(sec * 1000);
  const day = d.toLocaleDateString([], { month: 'short', day: 'numeric' });
  return d.getFullYear() === new Date().getFullYear()
    ? day + ', ' + d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })
    : day + ', ' + d.getFullYear();
}

function ftwRender(side) {
  const st = ftw[side], list = ftwPane(side).querySelector('.ftw-list');
  list.innerHTML = '';
  if (!st.entries.length) list.innerHTML = '<div class="ft-msg">Empty folder</div>';
  st.entries.forEach((ent, i) => {
    const row = document.createElement('div');
    row.className = 'ftw-row' + (ent.is_dir ? ' is-dir' : '') + (st.sel.has(ent.path) ? ' selected' : '');
    row.setAttribute('role', 'option');
    row.setAttribute('aria-selected', String(st.sel.has(ent.path)));
    row.dataset.i = i;
    row.innerHTML = '<span class="ft-icon">' + (ent.is_dir ? FT_ICON_DIR : FT_ICON_FILE) + '</span>' +
      '<span class="c-name" title="' + escapeHtml(ent.name) + '">' + escapeHtml(ent.name) + '</span>' +
      '<span class="c-size">' + (ent.is_dir ? '' : fmtSize(ent.size) || '0 B') + '</span>' +
      '<span class="c-date">' + ftwDate(ent.modified) + '</span>';
    list.appendChild(row);
  });
  ftwSync();
}

// Show the selection on the rows already there (rebuilding them would lose
// a double-click's second click).
function ftwPaint(side) {
  const st = ftw[side];
  for (const row of ftwPane(side).querySelectorAll('.ftw-row')) {
    const on = st.sel.has(st.entries[+row.dataset.i].path);
    row.classList.toggle('selected', on);
    row.setAttribute('aria-selected', String(on));
  }
  ftwSync();
}

// Counts and the arrow buttons follow the selections.
function ftwSync() {
  for (const side of ['local', 'remote']) {
    const st = ftw[side];
    const files = st.entries.filter((e) => !e.is_dir).length, dirs = st.entries.length - files;
    const sel = st.sel.size;
    $(side === 'local' ? 'ftwLocalCount' : 'ftwRemoteCount').textContent =
      sel ? sel + ' selected' : (dirs ? dirs + (dirs === 1 ? ' folder, ' : ' folders, ') : '') + files + (files === 1 ? ' file' : ' files');
  }
  $('ftwSendBtn').disabled = !ftwSelectedFiles('local').length;
  $('ftwFetchBtn').disabled = !ftwSelectedFiles('remote').length;
}
function ftwSelectedFiles(side) {
  const st = ftw[side];
  return st.entries.filter((e) => st.sel.has(e.path) && !e.is_dir);
}

// Send local files to the host's folder, or fetch host files into the local one.
async function ftwTransfer(fromSide, entries) {
  const s = expandedSession();
  if (!s) return;
  const files = entries.filter((e) => !e.is_dir);
  if (entries.length > files.length) toast('Folders aren’t copied yet; only the files are.', 'error');
  for (const ent of files) {
    if (fromSide === 'local') {
      try {
        const id = await invoke('ft_upload_local', { sid: s.sid, localPath: ent.path, destPath: ftw.remote.path || '' });
        ftTransfers.set(id, { kind: 'upload', name: ent.name, total: ent.size, received: 0, done: false, ok: false });
      } catch (e) { toast('Could not send ' + ent.name + ': ' + e, 'error'); }
    } else {
      await ftDownload(ent.path, ent.name, ftw.local.path);
    }
  }
  renderTransfers();
  startFtPoll();
}

function wireFtWindow() {
  $('ftwCloseBtn').addEventListener('click', closeFtWindow);
  $('ftWindowModal').addEventListener('click', (e) => { if (e.target === $('ftWindowModal')) closeFtWindow(); });
  $('ftWindowModal').addEventListener('keydown', (e) => {
    e.stopPropagation(); // never a key for the host
    if (e.key === 'Escape') { e.preventDefault(); closeFtWindow(); }
  });
  $('ftwSendBtn').addEventListener('click', () => ftwTransfer('local', ftwSelectedFiles('local')));
  $('ftwFetchBtn').addEventListener('click', () => ftwTransfer('remote', ftwSelectedFiles('remote')));
  dragByTitlebar($('ftWindow'), $('ftwTitlebar'));

  for (const side of ['local', 'remote']) {
    const pane = ftwPane(side), list = pane.querySelector('.ftw-list'), st = ftw[side];
    const other = side === 'local' ? 'remote' : 'local';
    pane.querySelector('[data-act="up"]').addEventListener('click', () => {
      if (st.parent && st.parent !== st.path) ftwList(side, st.parent);
    });
    pane.querySelector('[data-act="refresh"]').addEventListener('click', () => ftwList(side, st.path));
    pane.querySelector('[data-act="path"]').addEventListener('keydown', (e) => {
      if (e.key === 'Enter') { e.preventDefault(); ftwList(side, e.target.value.trim()); }
    });
    // Select: click, ⌘/Ctrl-click to add, Shift-click for a run.
    list.addEventListener('mousedown', (e) => {
      const row = e.target.closest('.ftw-row');
      if (!row) { if (!e.metaKey && !e.ctrlKey) { st.sel.clear(); ftwPaint(side); } return; }
      const i = +row.dataset.i, ent = st.entries[i];
      if (e.shiftKey && st.anchor >= 0) {
        st.sel.clear();
        const [a, b] = [Math.min(st.anchor, i), Math.max(st.anchor, i)];
        for (let k = a; k <= b; k++) st.sel.add(st.entries[k].path);
      } else if (e.metaKey || e.ctrlKey) {
        if (st.sel.has(ent.path)) st.sel.delete(ent.path); else st.sel.add(ent.path);
        st.anchor = i;
      } else if (!st.sel.has(ent.path)) {
        st.sel.clear();
        st.sel.add(ent.path);
        st.anchor = i;
      }
      ftwPaint(side);
    });
    list.addEventListener('dblclick', (e) => {
      const row = e.target.closest('.ftw-row');
      if (!row) return;
      const ent = st.entries[+row.dataset.i];
      if (ent.is_dir) ftwList(side, ent.path);
      else ftwTransfer(side, [ent]);
    });
    // Keyboard: arrows move, Enter opens or transfers, Backspace goes up.
    list.addEventListener('keydown', (e) => {
      if (!st.entries.length) return;
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        const i = Math.max(0, Math.min(st.entries.length - 1, st.anchor + (e.key === 'ArrowDown' ? 1 : -1)));
        if (!e.shiftKey) st.sel.clear();
        st.sel.add(st.entries[i].path);
        st.anchor = i;
        ftwPaint(side);
        list.children[i] && list.children[i].scrollIntoView({ block: 'nearest' });
        e.preventDefault();
      } else if (e.key === 'Enter' && st.anchor >= 0) {
        const ent = st.entries[st.anchor];
        if (ent.is_dir && st.sel.size === 1) ftwList(side, ent.path);
        else ftwTransfer(side, st.entries.filter((x) => st.sel.has(x.path)));
        e.preventDefault();
      } else if (e.key === 'Backspace') {
        pane.querySelector('[data-act="up"]').click();
        e.preventDefault();
      } else if ((e.metaKey || e.ctrlKey) && (e.key === 'a' || e.key === 'A')) {
        st.entries.forEach((x) => st.sel.add(x.path));
        ftwPaint(side);
        e.preventDefault();
      }
    });
    // Drag across to the other pane (pointer events, which work in every
    // webview, unlike HTML5 drag and drop).
    list.addEventListener('pointerdown', (e) => {
      const row = e.target.closest('.ftw-row');
      if (!row || e.button !== 0 || e.shiftKey || e.metaKey || e.ctrlKey) return;
      const x0 = e.clientX, y0 = e.clientY;
      let ghost = null, target = null;
      const otherList = ftwPane(other).querySelector('.ftw-list');
      const move = (ev) => {
        if (!ghost) {
          if (Math.hypot(ev.clientX - x0, ev.clientY - y0) < 6) return;
          const n = st.sel.size || 1;
          ghost = document.createElement('div');
          ghost.className = 'ftw-ghost';
          ghost.textContent = n === 1 ? (st.entries[+row.dataset.i] || {}).name : n + ' items';
          document.body.appendChild(ghost);
        }
        ghost.style.left = ev.clientX + 12 + 'px';
        ghost.style.top = ev.clientY + 10 + 'px';
        const r = otherList.getBoundingClientRect();
        target = ev.clientX >= r.left && ev.clientX <= r.right && ev.clientY >= r.top && ev.clientY <= r.bottom;
        otherList.classList.toggle('drop-ok', target);
      };
      const up = () => {
        document.removeEventListener('pointermove', move);
        document.removeEventListener('pointerup', up);
        otherList.classList.remove('drop-ok');
        if (ghost) {
          ghost.remove();
          if (target) ftwTransfer(side, st.entries.filter((x) => st.sel.has(x.path)));
        }
      };
      document.addEventListener('pointermove', move);
      document.addEventListener('pointerup', up);
    });
  }
}

// Drag a window by its title bar, kept on screen (Settings and Files).
function dragByTitlebar(win, bar) {
  bar.addEventListener('pointerdown', (e) => {
    if (e.button !== 0 || e.target.closest('button, label, input')) return;
    const [tx, ty] = (win.style.translate || '0px 0px').split(' ').map((v) => parseFloat(v) || 0);
    const r = win.getBoundingClientRect();
    const x0 = e.clientX, y0 = e.clientY;
    bar.setPointerCapture(e.pointerId);
    win.classList.add('dragging');
    const move = (ev) => {
      const dx = Math.max(-r.left, Math.min(window.innerWidth - r.right, ev.clientX - x0));
      const dy = Math.max(-r.top, Math.min(window.innerHeight - r.bottom, ev.clientY - y0));
      win.style.translate = (tx + dx) + 'px ' + (ty + dy) + 'px';
    };
    const up = () => {
      win.classList.remove('dragging');
      bar.removeEventListener('pointermove', move);
      bar.removeEventListener('pointerup', up);
      bar.removeEventListener('pointercancel', up);
    };
    bar.addEventListener('pointermove', move);
    bar.addEventListener('pointerup', up);
    bar.addEventListener('pointercancel', up);
  });
}

function setNoteMode(on) {
  if (on && collabOff) return; // no collab hub → notes are disabled
  noteMode = on;
  $('addNoteBtn').classList.toggle('active', on);
  $('canvasWrap').classList.toggle('note-mode', on);
  $('noteModeHint').hidden = !on;
  if (on) $('vncCursor').hidden = true;
}

function placeNoteAt(e) {
  const s = expandedSession();
  if (!s) return;
  const p = fbCoords(e);
  setNoteMode(false);
  const note = {
    id: '',
    x: p.x, y: p.y,
    color: NOTE_COLORS[Math.floor(Math.random() * NOTE_COLORS.length)],
    text: '',
    author: userName || 'Guest',
    created_at: 0, updated_at: 0,
  };
  invoke('save_note', { sid: s.sid, note }).then((saved) => {
    notes.push(saved);
    renderNotesOverlay();
    renderNotesList();
    const el = document.querySelector('.sticky-note[data-id="' + saved.id + '"] textarea');
    if (el) el.focus();
  }).catch(() => toast('Could not create note', 'error'));
}

function scheduleNoteSave(note) {
  const s = expandedSession();
  if (!s) return;
  const sid = s.sid;
  clearTimeout(saveTimers[note.id]);
  saveTimers[note.id] = setTimeout(() => {
    invoke('save_note', { sid, note }).catch(() => {});
  }, 500);
}

function renderNotesOverlay() {
  const layer = $('notesLayer');
  layer.innerHTML = '';
  const s = expandedSession();
  if (!s || !s.fbW || !s.fbH) {
    $('noteCount').hidden = true;
    return;
  }

  for (const note of notes) {
    const el = document.createElement('div');
    el.className = 'sticky-note ' + (NOTE_COLORS.includes(note.color) ? note.color : 'note-yellow');
    el.dataset.id = note.id;
    el.style.left = (note.x / s.fbW * 100) + '%';
    el.style.top = (note.y / s.fbH * 100) + '%';
    if (note.w > 0) el.style.width = note.w + 'px';
    if (note.h > 0) el.style.height = note.h + 'px';

    const head = document.createElement('div');
    head.className = 'note-head';
    const author = document.createElement('span');
    author.className = 'note-author';
    author.textContent = note.author || 'note';
    const del = document.createElement('button');
    del.className = 'note-del';
    del.title = 'Delete note';
    del.textContent = '✕';
    del.addEventListener('click', (ev) => { ev.stopPropagation(); deleteNote(note.id); });
    head.appendChild(author);
    head.appendChild(del);

    const ta = document.createElement('textarea');
    ta.placeholder = 'Write something…';
    ta.value = note.text;
    ta.rows = 3;
    ta.addEventListener('input', () => { note.text = ta.value; scheduleNoteSave(note); });
    ta.addEventListener('blur', () => renderNotesList());

    const colors = document.createElement('div');
    colors.className = 'note-colors';
    for (const c of NOTE_COLORS) {
      const b = document.createElement('button');
      b.className = c;
      b.title = c.replace('note-', '');
      b.addEventListener('click', () => {
        note.color = c;
        el.className = 'sticky-note ' + c;
        scheduleNoteSave(note);
        renderNotesList();
      });
      colors.appendChild(b);
    }

    const grip = document.createElement('div');
    grip.className = 'note-resize';
    grip.title = 'Drag to resize';

    el.appendChild(head);
    el.appendChild(ta);
    el.appendChild(colors);
    el.appendChild(grip);
    layer.appendChild(el);
    wireNoteDrag(el, head, note);
    wireNoteResize(el, grip, note);
  }

  const badge = $('noteCount');
  badge.hidden = notes.length === 0;
  badge.textContent = notes.length;
}

function wireNoteDrag(el, handle, note) {
  handle.addEventListener('pointerdown', (e) => {
    if (e.target.classList.contains('note-del')) return;
    const s = expandedSession();
    if (!s) return;
    e.preventDefault();
    handle.setPointerCapture(e.pointerId);
    el.classList.add('dragging');

    const move = (ev) => {
      const rect = bigCanvas.getBoundingClientRect();
      note.x = Math.max(0, Math.min(s.fbW - 1, (ev.clientX - rect.left) * s.fbW / rect.width));
      note.y = Math.max(0, Math.min(s.fbH - 1, (ev.clientY - rect.top) * s.fbH / rect.height));
      el.style.left = (note.x / s.fbW * 100) + '%';
      el.style.top = (note.y / s.fbH * 100) + '%';
    };
    const up = () => {
      handle.removeEventListener('pointermove', move);
      handle.removeEventListener('pointerup', up);
      el.classList.remove('dragging');
      scheduleNoteSave(note);
    };
    handle.addEventListener('pointermove', move);
    handle.addEventListener('pointerup', up);
  });
}

// Activate a sidebar tab (chat / notes / files) and reveal its panel.
function activateSidebarTab(name) {
  sidebarTab = name;
  document.querySelectorAll('.sidebar-tabs .tab').forEach((t) => {
    t.classList.toggle('active', t.dataset.tab === name);
  });
  $('panelChat').hidden = name !== 'chat';
  $('panelNotes').hidden = name !== 'notes';
  $('panelTerm').hidden = name !== 'term';
  $('panelClip').hidden = name !== 'clip';
  $('sidebar').classList.toggle('wide', name === 'term');
  document.body.classList.toggle('sidebar-wide', name === 'term');
  if (name === 'term') termOpenPanel();
  if (name === 'clip') clipRender();
  syncPanelButtons();
}

// ============================================================
// Terminal on the host (servers that allow commands)
// ============================================================
// One terminal per session, kept while the session lasts; the Terminal tab
// shows the expanded session's. Its output arrives as Tauri events.

const terms = new Map(); // connId -> { term, fit, el, sid, id, alive }
let termEventsOn = false;

function b64Bytes(b64) {
  const s = atob(b64);
  const u = new Uint8Array(s.length);
  for (let i = 0; i < s.length; i++) u[i] = s.charCodeAt(i);
  return u;
}

function connIdForSid(sid) {
  for (const [cid, s] of live) if (s.sid === sid) return cid;
  return null;
}

function termListen() {
  if (termEventsOn) return;
  const ev = window.__TAURI__ && window.__TAURI__.event;
  if (!ev) return;
  termEventsOn = true;
  ev.listen('term-output', (e) => {
    const p = e.payload;
    const t = terms.get(connIdForSid(p.sid));
    if (t && t.id === p.term_id) t.term.write(b64Bytes(p.data));
  });
  ev.listen('term-exit', (e) => {
    const p = e.payload;
    const t = terms.get(connIdForSid(p.sid));
    if (!t || t.id !== p.term_id) return;
    t.alive = false;
    invoke('term_close', { sid: t.sid, termId: t.id }).catch(() => {});
    t.term.write('\r\n\x1b[2m[' + (p.error ? 'the terminal closed: ' + p.error : 'the shell ended') +
      '. Press Enter for a new one.]\x1b[0m\r\n');
  });
  // Someone ran a command or opened a terminal on a host: everyone hears.
  // Someone changed a host's picture setting: the open slider follows.
  ev.listen('video-settings', (e) => {
    const s = expandedSession();
    if (s && s.sid === e.payload.sid) pictureApply(e.payload, true);
  });
  // A host's MCP switch changed (or the host refused our change).
  ev.listen('mcp-state', (e) => {
    const s = expandedSession();
    if (s && s.sid === e.payload.sid && !$('settingsModal').hidden) renderModules();
  });
  ev.listen('command-notice', (e) => {
    const p = e.payload;
    const conn = findConn(connIdForSid(p.sid));
    toast((conn ? (conn.label || conn.host) + ': ' : '') + p.user + ' ' + p.what);
  });
  ev.listen('clipboard-copy', (e) => clipCopy(e.payload));
  ev.listen('clipboard-history', clipRender);
  // An AI agent's pointer, or the control it works, on a host.
  ev.listen('agent-pointer', (e) => {
    const s = expandedSession();
    if (s && s.sid === e.payload.sid) agentPointer(e.payload, s.fbW, s.fbH, $('canvasWrap'));
  });
  // Who's using a host changed (or the server told us as we joined).
  ev.listen('in-use', (e) => {
    const connId = connIdForSid(e.payload.sid);
    if (connId != null) inUseUpdate(connId, e.payload);
  });
}

// ---- Pictures and files on the clipboard ----
// The app copies them by itself, to and from the host whose session is open
// while this window is in front; the page says which that is, and shows how a
// copy is getting on.

const clipToasts = new Map(); // copy id -> { timer, el }
let clipSid;

function clipHere() {
  const s = expandedSession();
  const sid = s && s.status === 'connected' && document.hasFocus() ? s.sid : null;
  if (sid === clipSid) return;
  clipSid = sid;
  invoke('clip_here', { sid }).catch(() => {});
}

function clipCopy(p) {
  const conn = findConn(connIdForSid(p.sid));
  const host = conn ? (conn.label || conn.host) : 'the host';
  const what = p.kind === 'picture' ? 'the picture'
    : p.count > 1 ? p.count + ' items' : '“' + p.name + '”';
  const What = what[0].toUpperCase() + what.slice(1);
  const c = clipToasts.get(p.id);

  if (p.phase === 'copying') {
    if (!c) {
      // Most copies are done before there's anything worth showing.
      const n = { el: null, moved: p.moved };
      n.timer = setTimeout(() => { n.el = clipToast(p, what, host); n.show(); }, 600);
      n.show = () => {
        if (n.el) n.el.querySelector('.toast-bar i').style.width = Math.round(100 * n.moved / (p.size || 1)) + '%';
      };
      clipToasts.set(p.id, n);
    } else {
      c.moved = p.moved;
      c.show();
    }
    return;
  }

  const shown = c && c.el;
  if (c) { clearTimeout(c.timer); if (c.el) c.el.remove(); clipToasts.delete(p.id); }
  if (p.phase === 'ready') {
    // A picture that went at once needs no more said about it than text does.
    if (shown || p.kind === 'files') {
      toast(What + (p.count > 1 ? ' are' : ' is') + ' ready to paste ' + (p.incoming ? 'here' : 'on ' + host), 'success');
    }
  } else if (p.phase === 'too_big') {
    toastAction(What + (p.count > 1 ? ' are' : ' is') + ' too big to copy and paste (100 MB at most). ' +
      'Use the Files window instead.', 'OK', () => {}, null, false, 'clip-' + p.sid);
  } else if (p.phase === 'failed') {
    toast("Couldn't copy " + what + (p.error ? ': ' + p.error : ''), 'error', 6000);
  }
}

function clipToast(p, what, host) {
  const t = document.createElement('div');
  t.className = 'toast has-action';
  const text = document.createElement('span');
  text.textContent = 'Copying ' + what + (p.incoming ? ' from ' : ' to ') + host + ' (' + fmtSize(p.size) + ')';
  const bar = document.createElement('span');
  bar.className = 'toast-bar';
  bar.appendChild(document.createElement('i'));
  const stop = document.createElement('button');
  stop.className = 'toast-action';
  stop.textContent = 'Stop';
  stop.addEventListener('click', () => invoke('clip_stop', { sid: p.sid }).catch(() => {}));
  t.append(text, bar, stop);
  $('toastRegion').appendChild(t);
  return t;
}

// The Clipboard tab: what was copied, to copy again, and what was done with
// the clipboard here and on the host (the host tells us; never the contents).
let clipView = 'history';
let clipDrawn = ''; // what's on show, so that nothing is redrawn for nothing

function clipAgo(ms) {
  const s = Math.round(ms / 1000);
  if (s < 5) return 'just now';
  if (s < 60) return s + ' s ago';
  const m = Math.round(s / 60);
  return m < 60 ? m + ' min ago' : Math.round(m / 60) + ' h ago';
}

function clipCount(n, one) { return n.toLocaleString() + ' ' + one + (n === 1 ? '' : 's'); }

async function clipRender() {
  const s = expandedSession();
  if (!s || $('panelClip').hidden || !clipAvailable()) return;
  let r;
  try { r = await invoke('clip_history', { sid: s.sid }); } catch (_) { return; }
  if (!r || expandedSession() !== s) return;
  const conn = findConn(expandedConn);
  const host = conn ? (conn.label || conn.host) : 'the host';
  const list = $('clipList');
  const rows = clipView === 'history'
    ? r.items.map(clipHistoryRow)
    : r.here.map((a) => clipActivityRow(a, 'This computer'))
      .concat(r.host.map((a) => clipActivityRow(a, host)))
      .sort((a, b) => a.ago - b.ago);
  $('clipHint').textContent = clipView === 'history'
    ? 'Copy puts it on the clipboard here and on the host. Kept until the app closes; passwords copied from a password manager are left out.'
    : 'What was copied, sent and received, here and on ' + host + '. Only names and sizes, never the contents.';
  const drawn = clipView + rows.map((x) => x.el.outerHTML).join('');
  if (drawn === clipDrawn) return;
  clipDrawn = drawn;
  const top = list.scrollTop;
  list.replaceChildren(...rows.map((x) => x.el));
  if (!rows.length) {
    const p = document.createElement('div');
    p.className = 'chat-empty';
    p.textContent = clipView === 'history' ? 'Nothing copied yet' : 'Nothing has happened yet';
    list.append(p);
  }
  list.scrollTop = top;
}

function clipHistoryRow(i) {
  const el = document.createElement('div');
  el.className = 'clip-item' + (i.gone ? ' gone' : '');
  const what = document.createElement('div');
  what.className = 'clip-what ' + i.kind;
  const about = [];
  if (i.kind === 'text') {
    what.textContent = i.text;
    if (i.chars > i.text.length) about.push(clipCount(i.chars, 'character'));
  } else if (i.kind === 'picture') {
    if (i.thumb) {
      const img = document.createElement('img');
      img.src = i.thumb;
      img.alt = 'The copied picture';
      what.append(img);
    } else {
      what.textContent = 'Picture';
    }
    if (i.width) about.push(i.width + ' × ' + i.height);
  } else {
    what.textContent = i.names.slice(0, 3).join(', ') + (i.count > 3 ? ' and ' + (i.count - 3) + ' more' : '');
    what.title = i.names.join('\n');
    if (i.size) about.push(fmtSize(i.size));
  }
  about.unshift(i.from ? 'from ' + i.from : 'copied here');
  about.push(i.gone ? 'no longer there' : clipAgo(i.ago_ms));
  const meta = document.createElement('div');
  meta.className = 'clip-meta';
  const said = document.createElement('span');
  said.textContent = about.join(' · ');
  const copy = document.createElement('button');
  copy.textContent = 'Copy';
  copy.disabled = i.gone;
  copy.addEventListener('click', () => {
    invoke('clip_again', { id: i.id }).then(() => toast('Copied'), (e) => toast("Couldn't copy it: " + e, 'error'));
  });
  const x = document.createElement('button');
  x.textContent = '×';
  x.title = 'Take it out of the history';
  x.setAttribute('aria-label', x.title);
  x.addEventListener('click', () => invoke('clip_forget', { id: i.id }).catch(() => {}));
  meta.append(said, copy, x);
  el.append(what, meta);
  return { el, ago: i.ago_ms };
}

function clipActivityRow(a, where) {
  const what = a.kind === 'text' ? 'text (' + clipCount(a.size, 'character') + ')'
    : a.kind === 'picture' ? 'a picture'
      : a.count > 1 ? '“' + a.name + '” and ' + (a.count - 1) + ' more' : '“' + a.name + '”';
  const way = a.who ? (a.incoming ? ' from ' : ' to ') + a.who : '';
  const size = a.kind !== 'text' && a.size ? ', ' + fmtSize(a.size) : '';
  const said = {
    copied: 'Copied ' + what + size,
    received: 'Received ' + what + way + size,
    sent: 'Sent ' + what + way + size,
    stopped: 'Stopped copying ' + what + way,
    too_big: 'Too big to copy: ' + what + way,
    failed: "Couldn't copy " + what + way + (a.error ? ': ' + a.error : ''),
  }[a.what];
  const el = document.createElement('div');
  el.className = 'clip-act' + (a.what === 'failed' ? ' bad' : '');
  el.textContent = said || a.what;
  const small = document.createElement('small');
  small.textContent = where + ' · ' + clipAgo(a.ago_ms);
  el.append(small);
  return { el, ago: a.ago_ms };
}

function clipPanelInit() {
  for (const b of document.querySelectorAll('.clip-views button')) {
    b.addEventListener('click', () => {
      clipView = b.dataset.view;
      for (const o of document.querySelectorAll('.clip-views button')) {
        o.classList.toggle('active', o === b);
        o.setAttribute('aria-selected', o === b);
      }
      clipRender();
    });
  }
  $('clipClearBtn').addEventListener('click', () => invoke('clip_forget', { id: null }).catch(() => {}));
  // The "min ago"s, while they're on show.
  setInterval(() => { if (!document.hidden) clipRender(); }, 30000);
}

window.addEventListener('focus', clipHere);
window.addEventListener('blur', clipHere);

// ---- Who's using a host ----
// The server says who has used the host's mouse or keyboard in the last few
// minutes (this app left out). Joining a host in use, or someone else starting
// to use it, shows who.

function inUseWho(u) {
  if (u.kind === 'local') return u.name + ' (at the computer)';
  if (u.kind === 'vnc') return 'someone in a VNC viewer';
  return u.name; // agents' names already end in "(AI)"
}

function inUseAgo(secs) {
  if (secs < 5) return 'just now';
  if (secs < 60) return secs + ' s ago';
  return Math.round(secs / 60) + ' min ago';
}

function inUseKey(u) { return u.kind + '|' + u.name + '|' + (u.client_id == null ? '' : u.client_id); }

function isLoopback(host) {
  return /^(localhost|127\.|::1$|\[::1\])/i.test(String(host || ''));
}

function inUseUpdate(connId, info) {
  const s = live.get(connId);
  if (!s || !info) return;
  const conn = findConn(connId);
  // Viewing this computer itself: whoever is at it is you.
  const users = (info.users || []).filter((u) => !(u.kind === 'local' && conn && isLoopback(conn.host)));
  const before = s.inUse; // undefined: first word since connecting
  s.inUse = users;
  updatePeoplePill(connId);
  if (expandedConn === connId) refreshPresence();
  const fresh = before === undefined
    ? users
    : users.filter((u) => !before.some((b) => inUseKey(b) === inUseKey(u)));
  if (!fresh.length) return;
  const where = conn ? (conn.label || conn.host) : 'The host';
  if (before === undefined) {
    toast(where + ' is in use: ' + fresh.map((u) => inUseWho(u) + ', ' + inUseAgo(u.idle_secs)).join('; '), 'in-use', 9000);
  } else {
    toast(where + ': ' + fresh.map(inUseWho).join(', ') + ' started using it', 'in-use', 7000);
  }
}

function termOpenPanel() {
  const s = expandedSession();
  if (!s || !s.commands) return;
  termListen();
  let t = terms.get(expandedConn);
  if (t && t.sid !== s.sid) { termDispose(expandedConn); t = null; }
  if (!t) t = termCreate(expandedConn, s);
  for (const [cid, x] of terms) x.el.hidden = cid !== expandedConn;
  if (!t) return;
  requestAnimationFrame(() => { try { t.fit.fit(); } catch (_) {} t.term.focus(); });
}

function termCreate(connId, s) {
  if (typeof Terminal === 'undefined' || typeof FitAddon === 'undefined') {
    toast('The terminal could not load', 'error');
    return null;
  }
  const el = document.createElement('div');
  el.className = 'term-host';
  $('termBox').appendChild(el);
  const term = new Terminal({
    fontFamily: '"Cascadia Mono", Consolas, Menlo, "DejaVu Sans Mono", monospace',
    fontSize: 13,
    cursorBlink: true,
    scrollback: 5000,
    theme: { background: '#0b0d10', foreground: '#e6e6e6', cursor: '#e6e6e6' },
  });
  const fit = new FitAddon.FitAddon();
  term.loadAddon(fit);
  term.open(el);
  try { fit.fit(); } catch (_) {}
  const t = { term, fit, el, sid: s.sid, id: '', alive: false };
  term.onData((d) => {
    if (!t.alive) { if (d === '\r') termStart(t); return; }
    invoke('term_input', { sid: t.sid, termId: t.id, data: d }).catch(() => {});
  });
  term.onResize(({ cols, rows }) => {
    if (t.alive) invoke('term_resize', { sid: t.sid, termId: t.id, cols, rows }).catch(() => {});
  });
  terms.set(connId, t);
  termStart(t);
  return t;
}

function termStart(t) {
  t.id = 'term-' + Date.now().toString(36) + Math.random().toString(36).slice(2, 7);
  t.alive = true;
  t.term.reset();
  invoke('term_open', { sid: t.sid, termId: t.id, cols: t.term.cols, rows: t.term.rows }).catch((err) => {
    t.alive = false;
    t.term.write('\x1b[31m' + (err.message || err) + '\x1b[0m\r\n');
  });
}

function termDispose(connId) {
  const t = terms.get(connId);
  if (!t) return;
  if (t.alive) invoke('term_close', { sid: t.sid, termId: t.id }).catch(() => {});
  try { t.term.dispose(); } catch (_) {}
  t.el.remove();
  terms.delete(connId);
}

function wireNoteResize(el, grip, note) {
  grip.addEventListener('pointerdown', (e) => {
    e.preventDefault();
    e.stopPropagation();
    grip.setPointerCapture(e.pointerId);
    el.classList.add('resizing');
    const startX = e.clientX, startY = e.clientY;
    const rect = el.getBoundingClientRect();
    const startW = rect.width, startH = rect.height;

    const move = (ev) => {
      const w = Math.max(132, startW + (ev.clientX - startX));
      const h = Math.max(92, startH + (ev.clientY - startY));
      note.w = Math.round(w);
      note.h = Math.round(h);
      el.style.width = note.w + 'px';
      el.style.height = note.h + 'px';
    };
    const up = () => {
      grip.removeEventListener('pointermove', move);
      grip.removeEventListener('pointerup', up);
      el.classList.remove('resizing');
      scheduleNoteSave(note);
    };
    grip.addEventListener('pointermove', move);
    grip.addEventListener('pointerup', up);
  });
}

function renderNotesList() {
  const list = $('notesList');
  if (!notes.length) {
    list.innerHTML = '<div class="chat-empty">No notes on this screen yet.<br>Press <b>N</b> and click to add one.</div>';
    return;
  }
  list.innerHTML = '';
  for (const note of notes) {
    const item = document.createElement('div');
    item.className = 'note-item ' + (NOTE_COLORS.includes(note.color) ? note.color : 'note-yellow');
    item.innerHTML = '<div class="who">' + escapeHtml(note.author || 'note') + '</div>' +
      escapeHtml(note.text || '(empty note)');
    item.addEventListener('click', () => {
      const el = document.querySelector('.sticky-note[data-id="' + note.id + '"] textarea');
      if (el) el.focus();
    });
    list.appendChild(item);
  }
}

function deleteNote(id) {
  const s = expandedSession();
  if (!s) return;
  invoke('delete_note', { sid: s.sid, id }).then(() => {
    notes = notes.filter((n) => n.id !== id);
    renderNotesOverlay();
    renderNotesList();
  }).catch(() => toast('Could not delete note', 'error'));
}

// ============================================================
// Connection modal (add / edit)
// ============================================================

let editingConnId = null;

function openConnModal(connId) {
  editingConnId = connId || null;
  const conn = connId ? findConn(connId) : null;
  $('connModalTitle').textContent = conn ? 'Edit connection' : 'Add connection';
  $('cLabel').value = conn ? conn.label : '';
  $('cHost').value = conn ? conn.host : '';
  $('cPort').value = conn ? conn.port : 5900;
  $('cPassword').value = conn && conn.password ? conn.password : '';
  $('cCollabPort').value = conn && conn.collab_port ? conn.collab_port : '';
  $('connModal').hidden = false;
  $('cLabel').focus();
  findServers();
}

// Servers on the local network (they announce themselves), listed above the
// Add form: picking one fills it in. Not when editing, nor ones already here.
let findGen = 0;
async function findServers() {
  const box = $('cFound'), list = $('cFoundList'), gen = ++findGen;
  box.hidden = true;
  list.innerHTML = '';
  if (editingConnId) return;
  let found = [];
  try { found = (await invoke('discover_servers')) || []; } catch (_) { return; }
  if (gen !== findGen || $('connModal').hidden || editingConnId) return;
  const ws = activeWs();
  const have = new Set((ws ? ws.connections : []).map((c) => c.host + ':' + c.port));
  found = found.filter((f) => !have.has(f.host + ':' + f.port));
  for (const f of found) {
    const row = document.createElement('button');
    row.type = 'button';
    row.className = 'found-row';
    row.innerHTML = '<svg viewBox="0 0 24 24"><rect x="3" y="4" width="18" height="12" rx="2"/><path d="M8 20h8M12 16v4"/></svg><span class="found-name"></span><span class="found-addr"></span>';
    row.querySelector('.found-name').textContent = f.name;
    row.querySelector('.found-addr').textContent = f.host + ':' + f.port;
    row.title = f.password ? 'Has a password' : 'No password';
    row.addEventListener('click', () => {
      for (const r of list.children) r.classList.toggle('picked', r === row);
      $('cLabel').value = f.name;
      $('cHost').value = f.host;
      $('cPort').value = f.port;
      $('cCollabPort').value = f.collab_port === f.port + 1 ? '' : f.collab_port;
      // The identity it announced, unless one is already trusted for it
      // (an announcement could be faked; that's no weaker than first use).
      if (f.fingerprint) {
        invoke('pin_server_identity', { host: f.host, port: f.collab_port, fingerprint: f.fingerprint, onlyIfNew: true }).catch(() => {});
      }
      (f.password ? $('cPassword') : $('connSaveBtn')).focus();
    });
    list.appendChild(row);
  }
  box.hidden = !found.length;
}

function saveConnModal() {
  const host = $('cHost').value.trim();
  if (!host) { toast('Enter a host', 'error'); return; }
  const port = parseInt($('cPort').value, 10) || 5900;
  const label = $('cLabel').value.trim() || host;
  const password = $('cPassword').value || null;
  const collab_port = parseInt($('cCollabPort').value, 10) || null;

  // Never fail silently: if there's no active workspace yet (e.g. the backend
  // hadn't loaded when the app started), create one so adding a connection works.
  let ws = activeWs();
  if (!ws) {
    ws = { id: uid(), name: 'Main', connections: [] };
    workspaces.push(ws);
    activeWsId = ws.id;
    localStorage.setItem('collabvnc.activeWs', ws.id);
  }

  if (editingConnId) {
    const conn = findConn(editingConnId);
    if (conn) Object.assign(conn, { label, host, port, password, collab_port });
  } else {
    ws.connections.push({ id: uid(), label, host, port, display: ':0', password, collab_port });
  }
  $('connModal').hidden = true;
  persistWorkspaces();
  renderAll();
}

// ============================================================
// Boot
// ============================================================

// ============================================================
// Desktop map — the host's whole screen arrangement, with this view outlined
// inside it. Hold Ctrl+Alt+Shift to peek, or pin it from the zoom controls.
// Once you're zoomed into a wide, stacked or mismatched multi-monitor desktop
// there's no way to tell which corner you're looking at; this shows you, and
// dragging on the map moves the view there.
// ============================================================

let dmOpen = false;      // overlay visible
// Map gesture state: pointers down, pinch spread, tap-vs-drag tracking.
const dmPts = new Map();
let dmPinch = 0, dmDownX = 0, dmDownY = 0, dmDragged = false;
let dmTouch = null;      // 'pinch' while a two-finger touch owns the gesture
let dmPinned = false;    // opened by the button (stays open) vs. held with the chord
let dmRaf = 0;           // live-redraw handle
let dmScale = 1;         // desktop px → map px
let dmBounds = null;     // desktop bounding box currently drawn

// The framebuffer's rectangle on the desktop. Hosts that can't report geometry
// (or plain VNC servers with no collab hub) send none — then the framebuffer
// simply IS the whole desktop, which still gives a useful "where am I" map.
function capRect() {
  if (deskCap && deskCap.w > 0 && deskCap.h > 0) return deskCap;
  return { x: 0, y: 0, w: bigCanvas.width, h: bigCanvas.height };
}
function deskRects() { return deskLayout.length ? deskLayout : [capRect()]; }

// Bounding box of the whole virtual desktop (all displays ∪ captured region).
function deskBounds() {
  const rs = deskRects().concat([capRect()]);
  let x0 = Infinity, y0 = Infinity, x1 = -Infinity, y1 = -Infinity;
  for (const r of rs) {
    x0 = Math.min(x0, r.x); y0 = Math.min(y0, r.y);
    x1 = Math.max(x1, r.x + r.w); y1 = Math.max(y1, r.y + r.h);
  }
  return { x: x0, y: y0, w: Math.max(1, x1 - x0), h: Math.max(1, y1 - y0) };
}

// The part of the framebuffer currently on screen, in framebuffer pixels.
function dmViewFb() {
  const wrap = $('canvasWrap');
  const c = bigCanvas.getBoundingClientRect();
  const st = wrap ? wrap.parentElement.getBoundingClientRect() : c;
  if (!c.width || !c.height) return { x: 0, y: 0, w: bigCanvas.width, h: bigCanvas.height };
  const sx = bigCanvas.width / c.width, sy = bigCanvas.height / c.height;
  const x0 = Math.max(0, (st.left - c.left) * sx);
  const y0 = Math.max(0, (st.top - c.top) * sy);
  const x1 = Math.min(bigCanvas.width, (st.right - c.left) * sx);
  const y1 = Math.min(bigCanvas.height, (st.bottom - c.top) * sy);
  return { x: x0, y: y0, w: Math.max(1, x1 - x0), h: Math.max(1, y1 - y0) };
}

// Framebuffer point → desktop point, via the captured rectangle.
function dmFbToDesk(fx, fy) {
  const cap = capRect();
  return {
    x: cap.x + (bigCanvas.width ? fx / bigCanvas.width : 0) * cap.w,
    y: cap.y + (bigCanvas.height ? fy / bigCanvas.height : 0) * cap.h,
  };
}

function dmRoundRect(c, x, y, w, h, r) {
  const rr = Math.min(r, w / 2, h / 2);
  c.beginPath();
  c.moveTo(x + rr, y);
  c.arcTo(x + w, y, x + w, y + h, rr);
  c.arcTo(x + w, y + h, x, y + h, rr);
  c.arcTo(x, y + h, x, y, rr);
  c.arcTo(x, y, x + w, y, rr);
  c.closePath();
}

function drawDeskmap() {
  const mapCanvas = $('deskmapCanvas');
  if (!mapCanvas || !bigCanvas) return;
  const c = mapCanvas.getContext('2d');
  const b = deskBounds();
  dmBounds = b;
  // Fit the desktop's aspect into the available space; never so small that the
  // labels stop being readable.
  // Keep the card below a floating toolbar, which draws above this overlay so
  // it stays usable while it's open — measured, since it can be collapsed or
  // moved. A docked one is beside the overlay, not over it.
  const overlay = $('deskmap'), zc = toolbarEdge === 'float' ? sessionBar() : null;
  let topPad = 20;
  if (overlay && zc && zc.offsetParent) {
    const below = zc.getBoundingClientRect().bottom - overlay.getBoundingClientRect().top;
    if (below > 0) topPad = below + 12;
  }
  if (overlay) overlay.style.paddingTop = topPad + 'px';
  const availW = Math.min(window.innerWidth - 90, 900);
  const availH = Math.min(window.innerHeight - topPad - 180, 620);
  dmScale = Math.max(0.02, Math.min(availW / b.w, availH / b.h));
  const cw = Math.max(160, Math.round(b.w * dmScale));
  const ch = Math.max(100, Math.round(b.h * dmScale));
  const dpr = window.devicePixelRatio || 1;
  if (mapCanvas.width !== Math.round(cw * dpr) || mapCanvas.height !== Math.round(ch * dpr)) {
    mapCanvas.width = Math.round(cw * dpr);
    mapCanvas.height = Math.round(ch * dpr);
  }
  mapCanvas.style.width = cw + 'px';
  mapCanvas.style.height = ch + 'px';
  c.setTransform(dpr, 0, 0, dpr, 0, 0);
  c.clearRect(0, 0, cw, ch);
  const mx = (x) => (x - b.x) * dmScale;
  const my = (y) => (y - b.y) * dmScale;

  const cap = capRect();
  // Which displays fall inside the shared region (fully or partly)?
  const shared = (r) =>
    r.x < cap.x + cap.w && r.x + r.w > cap.x && r.y < cap.y + cap.h && r.y + r.h > cap.y;

  // 1. Every display as a slab. Anything outside them stays empty, so an
  //    L-shaped or staggered desktop shows its true silhouette.
  for (const r of deskRects()) {
    c.fillStyle = shared(r) ? themeRgba('menu', 0.95) : themeRgba('bg', 0.9);
    dmRoundRect(c, mx(r.x), my(r.y), r.w * dmScale, r.h * dmScale, 5);
    c.fill();
  }

  // 2. The shared region, as a live thumbnail of what's actually on screen —
  //    clipped to the displays, so a unified capture's dead corners don't paint
  //    black over space that isn't part of the desktop.
  const capX = mx(cap.x), capY = my(cap.y);
  const capW = cap.w * dmScale, capH = cap.h * dmScale;
  c.save();
  c.beginPath();
  for (const r of deskRects()) {
    const x0 = Math.max(r.x, cap.x), y0 = Math.max(r.y, cap.y);
    const x1 = Math.min(r.x + r.w, cap.x + cap.w), y1 = Math.min(r.y + r.h, cap.y + cap.h);
    if (x1 > x0 && y1 > y0) c.rect(mx(x0), my(y0), (x1 - x0) * dmScale, (y1 - y0) * dmScale);
  }
  c.clip();
  if (bigCanvas.width && bigCanvas.height) {
    try {
      c.drawImage(bigCanvas, 0, 0, bigCanvas.width, bigCanvas.height, capX, capY, capW, capH);
    } catch (_) { /* canvas not painted yet */ }
  }
  c.restore();

  // 3. Veil everything that isn't in view, so the viewport reads at a glance.
  const v = dmViewFb();
  const vTL = dmFbToDesk(v.x, v.y), vBR = dmFbToDesk(v.x + v.w, v.y + v.h);
  const vx = mx(vTL.x), vy = my(vTL.y);
  const vw = Math.max(2, mx(vBR.x) - vx), vh = Math.max(2, my(vBR.y) - vy);
  c.save();
  c.fillStyle = themeRgba('bg-deep', 0.6);
  c.beginPath();
  c.rect(0, 0, cw, ch);
  c.rect(vx, vy, vw, vh);
  c.fill('evenodd');
  c.restore();

  // 4. Display outlines, over the thumbnail so the seam between two monitors is
  //    always visible; unshared displays keep a dashed border.
  for (const r of deskRects()) {
    c.save();
    c.lineWidth = 1.5;
    c.strokeStyle = shared(r) ? themeRgba('text', 0.55) : themeRgba('text-dim', 0.34);
    if (!shared(r)) c.setLineDash([5, 4]);
    dmRoundRect(c, mx(r.x), my(r.y), r.w * dmScale, r.h * dmScale, 5);
    c.stroke();
    c.restore();
  }

  // 5. Per-display labels (resolution, and whether it's shared at all).
  for (const r of deskRects()) {
    const x = mx(r.x), y = my(r.y), w = r.w * dmScale, h = r.h * dmScale;
    if (w < 46 || h < 26) continue;
    const isShared = shared(r);
    c.save();
    c.textAlign = 'center';
    c.textBaseline = 'middle';
    c.shadowColor = 'rgba(0,0,0,0.85)';
    c.shadowBlur = 4;
    c.font = '600 11px "Inter", "Segoe UI", system-ui, sans-serif';
    c.fillStyle = isShared ? themeRgba('text', 0.92) : themeRgba('text-dim', 0.75);
    c.fillText(r.w + ' × ' + r.h, x + w / 2, y + h / 2 - (h > 52 ? 8 : 0));
    if (h > 52) {
      c.font = '11px "Inter", "Segoe UI", system-ui, sans-serif';
      c.fillStyle = isShared ? themeRgba('text-dim', 0.9) : themeRgba('text-dim', 0.6);
      c.fillText(
        isShared ? (r.x === 0 && r.y === 0 ? 'primary · shared' : 'shared') : 'not shared',
        x + w / 2, y + h / 2 + 8);
    }
    c.restore();
  }

  // 6. The viewport itself.
  c.save();
  c.strokeStyle = themeRgba('accent');
  c.lineWidth = 2;
  c.shadowColor = themeRgba('accent', 0.9);
  c.shadowBlur = 10;
  dmRoundRect(c, vx + 1, vy + 1, Math.max(2, vw - 2), Math.max(2, vh - 2), 3);
  c.stroke();
  c.restore();

  // Header: the desktop's true size, and what's being shared right now.
  $('deskmapTitle').textContent = 'Host desktop ' + b.w + ' × ' + b.h;
  const pct = Math.round((v.w * v.h) / Math.max(1, bigCanvas.width * bigCanvas.height) * 100);
  const sharing = monCur === MON_ALL
    ? 'entire desktop'
    : (monCount > 1 ? 'display ' + (monCur + 1) + ' only' : 'the screen');
  $('deskmapSub').textContent = 'sharing ' + sharing + ' · you see ' + Math.min(100, pct) + '% of it';
}

// Pan so (fx, fy) in framebuffer pixels sits in the middle of the stage. A view
// that already fits has nothing to pan, so leave it alone.
function dmCenterOnFb(fx, fy) {
  const wrap = $('canvasWrap');
  if (!wrap) return;
  // Kill the wrap's transform transition first: a rect read mid-animation would
  // make both this delta and applyTransform's clamp chase a moving target.
  wrap.classList.add('no-anim');
  const st = wrap.parentElement.getBoundingClientRect();
  const c = bigCanvas.getBoundingClientRect();
  // While the map is open the wrap stays un-animated (see showDeskmap); only
  // restore the transition for a seek made with the map closed.
  const done = () => requestAnimationFrame(() => { if (!dmOpen) wrap.classList.remove('no-anim'); });
  if (!c.width || (c.width - st.width <= 1 && c.height - st.height <= 1)) { done(); return; }
  const sc = c.width / bigCanvas.width;
  fitView = false; // an explicit navigation — let applyTransform clamp the pan
  panX += (st.left + st.width / 2) - (c.left + fx * sc);
  panY += (st.top + st.height / 2) - (c.top + fy * sc);
  applyTransform();
  done();
}

// Map point → desktop coordinates.
function dmDeskAt(ev) {
  const r = $('deskmapCanvas').getBoundingClientRect();
  return {
    x: dmBounds.x + (ev.clientX - r.left) / dmScale,
    y: dmBounds.y + (ev.clientY - r.top) / dmScale,
  };
}

// The stage's content box — the area the remote view is laid out in.
function stageContentSize() {
  const stage = $('canvasWrap') && $('canvasWrap').parentElement;
  if (!stage) return { w: window.innerWidth, h: window.innerHeight };
  const cs = getComputedStyle(stage);
  return {
    w: stage.clientWidth - parseFloat(cs.paddingLeft || 0) - parseFloat(cs.paddingRight || 0),
    h: stage.clientHeight - parseFloat(cs.paddingTop || 0) - parseFloat(cs.paddingBottom || 0),
  };
}

// Drag anywhere on the map to bring that part of the desktop into view.
function dmSeek(ev) {
  if (!dmBounds) return;
  const d = dmDeskAt(ev);
  const cap = capRect();
  const fx = ((d.x - cap.x) / cap.w) * bigCanvas.width;
  const fy = ((d.y - cap.y) / cap.h) * bigCanvas.height;
  dmCenterOnFb(Math.max(0, Math.min(bigCanvas.width, fx)),
               Math.max(0, Math.min(bigCanvas.height, fy)));
  drawDeskmap();
}

// A tap is "take me there": zoom to the display you tapped and centre it, or
// back out to the whole desktop when you tap the empty space around them. This
// is the gesture that matters on a multi-monitor host — the fitted view already
// shows the entire desktop, so there's nothing for a drag to pan until you've
// gone somewhere.
function dmGoTo(ev) {
  if (!dmBounds) return;
  const d = dmDeskAt(ev);
  const hit = deskRects().find((m) => d.x >= m.x && d.x < m.x + m.w && d.y >= m.y && d.y < m.y + m.h);
  if (!hit) { resetZoom(); drawDeskmap(); return; }
  const cap = capRect();
  const sx = bigCanvas.width / cap.w, sy = bigCanvas.height / cap.h;
  const fx = (hit.x - cap.x) * sx, fy = (hit.y - cap.y) * sy;
  const fw = Math.max(1, hit.w * sx), fh = Math.max(1, hit.h * sy);
  // Fill the stage rather than fit inside it: a portrait display fitted into a
  // landscape window lands on exactly the whole-desktop scale, so "go to
  // display 2" would change nothing. Filling shows one axis end to end and
  // leaves the other to pan.
  const st = stageContentSize();
  const fill = Math.max(st.w / fw, st.h / fh);
  if (isFinite(fill) && fill > 0) setZoom(fill);
  dmCenterOnFb(fx + fw / 2, fy + fh / 2);
  drawDeskmap();
}

// Resize the viewable area from inside the map, so you never have to close it,
// change the zoom and come back. `factor` > 1 tightens the view; the desktop
// point under the cursor keeps its place inside the rectangle, so scrolling
// over a spot closes in on it.
function dmZoomBy(ev, factor) {
  if (!dmBounds) return;
  const d = dmDeskAt(ev);
  const cap = capRect();
  const fx = ((d.x - cap.x) / cap.w) * bigCanvas.width;
  const fy = ((d.y - cap.y) / cap.h) * bigCanvas.height;
  const before = dmViewFb();
  // Where that point sits inside the current viewport, 0..1. A point outside
  // clamps to the nearest edge, so scrolling over a display you can't see yet
  // pulls the view towards it instead of leaping.
  const rx = Math.max(0, Math.min(1, (fx - before.x) / Math.max(1, before.w)));
  const ry = Math.max(0, Math.min(1, (fy - before.y) / Math.max(1, before.h)));
  const next = zoom * factor;
  // All the way out lands back on the whole desktop, not some sub-fit scale.
  if (next <= fillZoom() * 1.001) { resetZoom(); drawDeskmap(); return; }
  setZoom(next);
  // `zoom` is CSS px per framebuffer px, so the new viewport size follows
  // directly — no need to read a rect back from the DOM.
  const st = stageContentSize();
  const vw = st.w / zoom, vh = st.h / zoom;
  dmCenterOnFb(fx + (0.5 - rx) * vw, fy + (0.5 - ry) * vh);
  drawDeskmap();
}

function dmFingerDist(e) {
  const [a, b] = e.touches;
  return Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY);
}
function dmTouchMid(e) {
  const [a, b] = e.touches;
  return { clientX: (a.clientX + b.clientX) / 2, clientY: (a.clientY + b.clientY) / 2 };
}

function dmTick() {
  if (!dmOpen) return;
  drawDeskmap();
  dmRaf = requestAnimationFrame(dmTick);
}

function showDeskmap(pinned) {
  if (!expandedConn) return; // only meaningful for the expanded session
  dmPinned = dmPinned || !!pinned;
  if (!dmOpen) {
    dmOpen = true;
    $('deskmap').hidden = false;
    $('deskmap').setAttribute('aria-hidden', 'false');
    const wrap = $('canvasWrap');
    if (wrap) wrap.classList.add('no-anim');
    dmRaf = requestAnimationFrame(dmTick);
  }
  $('deskmapHint').innerHTML = dmPinned
    ? 'Tap a display to go there · scroll or pinch to resize · drag to pan · <b>Esc</b> to close'
    : 'Tap a display to go there · scroll or pinch to resize · drag to pan';
  $('deskmapBtn').classList.toggle('active', dmPinned);
  drawDeskmap();
}

function hideDeskmap() {
  if (!dmOpen) return;
  dmOpen = false;
  dmPinned = false;
  // Drop any gesture still in flight. A finger that never got its pointerup —
  // the overlay can close underneath one — would otherwise linger and make the
  // next single touch look like the second finger of a pinch.
  dmPts.clear();
  dmPinch = 0;
  dmDragged = false;
  dmTouch = null;
  const wrap = $('canvasWrap');
  if (wrap) wrap.classList.remove('no-anim');
  cancelAnimationFrame(dmRaf);
  $('deskmap').hidden = true;
  $('deskmap').setAttribute('aria-hidden', 'true');
  $('deskmapBtn').classList.remove('active');
}

// The peek chord is modifiers only: Ctrl+Alt+Shift held together. Any chord
// with a letter in it belongs to the host — a viewer that swallows Ctrl+P
// breaks printing in the remote app — and modifiers alone are free because the
// host already receives them normally. The third modifier is what makes this
// one safe: Ctrl+Alt on its own is AltGr on international layouts, and
// Ctrl+Shift / Alt+Shift are Windows' keyboard-layout switchers. Press any key
// while peeking and the map gets out of the way, so Ctrl+Alt+Shift+<key> still
// reaches the host intact.
function dmIsPeekMod(e) { return e.key === 'Control' || e.key === 'Alt' || e.key === 'Shift'; }
function dmIsPeekChord(e) { return e.ctrlKey && e.altKey && e.shiftKey && dmIsPeekMod(e); }

// Wire the overlay's own controls and the peek chord. Called from init.
function wireDeskmap() {
  const el = $('deskmap'), mapCanvas = $('deskmapCanvas');
  if (!el || !mapCanvas) return;
  // Wheel — or a trackpad pinch, which arrives as a ctrlKey wheel — resizes the
  // view in place. The step scales with the delta so a pinch is smooth.
  mapCanvas.addEventListener('wheel', (e) => {
    e.preventDefault(); // never scroll anything underneath
    dmZoomBy(e, wheelZoomFactor(wheelPx(e) * (e.ctrlKey ? 1 : 0.6)));
  }, { passive: false });

  // One pointer taps (travel) or drags (pan); two pinch.
  mapCanvas.addEventListener('pointerdown', (e) => {
    if (dmTouch) return; // a touch pinch owns this gesture
    e.preventDefault();
    try { mapCanvas.setPointerCapture(e.pointerId); } catch (_) {}
    dmPts.set(e.pointerId, { x: e.clientX, y: e.clientY });
    if (dmPts.size === 2) {
      const [a, b] = [...dmPts.values()];
      dmPinch = Math.hypot(a.x - b.x, a.y - b.y);
      dmDragged = true; // a pinch must never be mistaken for a tap
    } else {
      dmDownX = e.clientX; dmDownY = e.clientY; dmDragged = false;
    }
  });
  mapCanvas.addEventListener('pointermove', (e) => {
    if (dmTouch) return;
    if (dmPts.has(e.pointerId)) dmPts.set(e.pointerId, { x: e.clientX, y: e.clientY });
    if (dmPts.size >= 2) {
      const [a, b] = [...dmPts.values()];
      const d = Math.hypot(a.x - b.x, a.y - b.y);
      if (dmPinch > 0 && d > 0 && Math.abs(d / dmPinch - 1) > 0.01) {
        dmZoomBy({ clientX: (a.x + b.x) / 2, clientY: (a.y + b.y) / 2 }, d / dmPinch);
        dmPinch = d;
      }
      return;
    }
    if (!e.buttons) return;
    // A few pixels of slop so a tap with a shaky finger isn't read as a drag.
    if (!dmDragged && Math.abs(e.clientX - dmDownX) + Math.abs(e.clientY - dmDownY) < 6) return;
    dmDragged = true;
    dmSeek(e);
  });
  const pointerEnd = (e) => {
    if (dmTouch) return;
    const wasPinching = dmPts.size >= 2;
    dmPts.delete(e.pointerId);
    if (dmPts.size < 2) dmPinch = 0;
    if (e.type === 'pointerup' && !wasPinching && !dmDragged) dmGoTo(e);
  };
  mapCanvas.addEventListener('pointerup', pointerEnd);
  mapCanvas.addEventListener('pointercancel', pointerEnd);

  // Touchscreen pinch runs on touch events: a two-finger pointer sequence
  // doesn't arrive intact on real touch hardware, so a pointer-only pinch
  // silently never fires there. The pointer path above covers mice and pens.
  mapCanvas.addEventListener('touchstart', (e) => {
    if (e.touches.length < 2) return; // one finger stays on the pointer path
    e.preventDefault();
    dmTouch = 'pinch';
    dmPinch = dmFingerDist(e);
    dmPts.clear();
    dmDragged = true;
  }, { passive: false });
  mapCanvas.addEventListener('touchmove', (e) => {
    if (dmTouch !== 'pinch' || e.touches.length < 2) return;
    e.preventDefault();
    const d = dmFingerDist(e);
    if (dmPinch > 0 && d > 0 && Math.abs(d - dmPinch) > 6) {
      dmZoomBy(dmTouchMid(e), d / dmPinch);
      dmPinch = d;
    }
  }, { passive: false });
  const touchEnd = (e) => {
    if (dmTouch === 'pinch' && e.touches.length < 2) { dmTouch = null; dmPinch = 0; }
  };
  mapCanvas.addEventListener('touchend', touchEnd);
  mapCanvas.addEventListener('touchcancel', touchEnd);
  // Clicking the backdrop closes a pinned map.
  el.addEventListener('pointerdown', (e) => { if (e.target === el) hideDeskmap(); });
  $('deskmapBtn').title = "Desktop map — where your view sits on the host's screens (hold " + PEEK_CHORD + ')';
  $('deskmapBtn').addEventListener('click', () => {
    if (dmPinned) hideDeskmap(); else showDeskmap(true);
  });

  // Capture-phase so the chord works wherever focus is. Nothing is
  // preventDefault'd — modifier keys have no default to suppress, and handleKey
  // should still forward them. Escape is handled by the global shortcut handler.
  document.addEventListener('keydown', (e) => {
    const t = e.target;
    if (t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA')) return; // typing, not navigating
    if (dmIsPeekChord(e)) { showDeskmap(false); return; }
    // Anything else is a real chord meant for the host, not a peek.
    if (dmOpen && !dmPinned && e.key !== 'Escape') hideDeskmap();
  }, true);
  document.addEventListener('keyup', (e) => {
    if (!dmPinned && dmIsPeekMod(e)) hideDeskmap();
  }, true);
  window.addEventListener('blur', () => { if (!dmPinned) hideDeskmap(); });
}

// ============================================================
// Guided tour (first launch, and the first session opened)
// ============================================================
// Each step lights up part of the window, dims the rest, and says what it's
// for in a card beside it. A step can also ask for something: its `field`
// puts a text box in the card, saved when the tour moves on from it. A step's target is a selector; every visible match
// is lit (so one step can cover a group of buttons), and a step whose target
// isn't on screen (no connections yet, no collab hub) is left out. A step with
// no target is a card in the middle of the window.

const TOUR_SEEN = {
  app: 'collabvnc.tour.app',         // the main window
  session: 'collabvnc.tour.session', // a session's view
  collab: 'collabvnc.tour.collab',   // a session's collaboration tools
};

function appTourSteps() {
  if (document.body.classList.contains('phone')) return phoneAppTourSteps();
  return [
    { title: 'Welcome to CollabVNC',
      body: 'Watch and control many remote screens at once, and work on them together with other people. Here’s a one-minute look around.' },
    { title: 'Your CollabNAME',
      body: 'What should others call you? On CollabVNC servers it’s shown in chat, on your notes and in who’s online. Keep this computer’s name or type your own; you can change it later in the bottom bar.',
      field: { placeholder: 'Your name', value: () => userName || accountName, save: setUserName } },
    { target: '#wsTabs', title: 'Workspaces',
      body: 'Each tab is a workspace: a set of VNC connections that all run live, side by side. Opening a tab connects its screens. Double-click a tab to rename it.' },
    { target: '#wsAddBtn', title: 'New workspace',
      body: 'Add a workspace for another project, team or group of machines.' },
    { target: '#emptyAddBtn, .tile-add', title: 'Add a server',
      body: 'Add any VNC server by its address and port. A CollabVNC server also gives everyone connected to it chat, sticky notes, drawing and file transfer.' },
    { target: '#grid > .tile:first-child', title: 'Your screens',
      body: 'Every connection gets a live tile. Double-click one to open it full size and take control. Drag tiles to put them in order.' },
    { target: '.tile-size-ctl', title: 'Tile size',
      body: 'Make the tiles bigger or smaller.' },
    { target: '#railToggleBtn', title: 'Connection list',
      body: 'Show this workspace’s connections as a list down the side.' },
    { target: '#settingsBtn', title: 'Settings',
      body: 'Choose a theme, turn modules on or off, export and import workspaces, and take this tour again.' },
  ];
}

// On a phone (phone.js): the same tour for what's on its screen.
function phoneAppTourSteps() {
  return [
    { title: 'Welcome to CollabVNC',
      body: 'Watch and control remote screens, and work on them together with other people. Here’s a one-minute look around.' },
    { title: 'Your CollabNAME',
      body: 'What should others call you? On CollabVNC servers it’s shown in chat, on your notes and in who’s online. You can change it later in the bottom bar.',
      field: { placeholder: 'Your name', value: () => userName || accountName, save: setUserName } },
    { target: '#wsTabs', title: 'Workspaces',
      body: 'Each tab is a workspace: a set of connections that all run live. Opening a tab connects its screens. Double-tap a tab to rename it.' },
    { target: '.phone-add', title: 'Add a server',
      body: 'Add any VNC server by its address and port. A CollabVNC server also gives everyone connected chat, sticky notes, drawing and file transfer.' },
    { target: '#grid > .tile:first-child', title: 'Your screens',
      body: 'Every connection gets a live tile. Tap ⤢ on one to open it and take control.' },
    { target: '#settingsBtn', title: 'Settings',
      body: 'Choose a theme, turn modules on or off, export and import workspaces, and take this tour again.' },
  ];
}
function phoneSessionTourSteps() {
  return [
    { target: '#sessionBar', title: 'The session bar',
      body: 'Back to your screens, the keyboard, people and chat, files and drawing. ⋯ More has the rest: the desktop map, sound, picture, fit, full screen, Ctrl+Alt+Del and the pointer mode.' },
    { title: 'Touch',
      body: 'Tap to click; drag to drag. Two fingers pinch to zoom and move the view, or scroll when it isn’t zoomed in. A two-finger tap right-clicks, and a three-finger tap opens the keyboard. More switches to a trackpad pointer.' },
    { collab: true, target: '#collabBtn, #drawModeBtn', title: 'Work together',
      body: 'This is a CollabVNC server. People opens chat and sticky notes in a sheet: drag its handle up for more room, or down to close it. Draw marks up the screen for everyone.' },
    { target: '.win-controls', title: 'Back to your screens',
      body: 'Return to all your screens, or use the back gesture. The session stays connected.' },
  ];
}

// `collab` steps are about a CollabVNC server's tools.
function sessionTourSteps() {
  if (document.body.classList.contains('phone')) return phoneSessionTourSteps();
  return [
    { target: '#sessionBar', title: 'Move the toolbar', demo: toolbarTourDemo,
      body: 'The toolbar docks to any edge of the window, or floats over the screen and collapses to a small bubble. To move it, drag the grip at its start (⠿) to an edge, or drop it anywhere else to float it. A click on the grip steps to the next place.' },
    { target: '#zoomOutBtn, #oskBtn', title: 'View controls',
      body: 'Zoom, 1:1 pixels, pan, fit to window, fullscreen (F), a map of the host’s displays and the on-screen keyboard.' },
    { collab: true, target: '#collabBtn, #drawModeBtn', title: 'Work together',
      body: 'This is a CollabVNC server. Collaborate opens chat, sticky notes and file transfer with the host in a panel beside the screen (» in its header hides it again). Draw (D) marks up the screen. Everyone connected sees the same chat, notes and drawings.' },
    { target: '#expandCloseBtn', title: 'Back to the grid',
      body: 'Return to all your screens (Esc), or click the workspace’s tab at the top. The session stays connected.' },
  ];
}

let tour = null; // { steps, i, keys, el, hole, card, stopDemo }

// The toolbar step shows rather than tells: the bar steps through every place
// it can go, docked to each edge, floating, then collapsed to a bubble, while
// the step is up. Nothing is saved; leaving the step puts it back as it was.
const TOOLBAR_DEMO = [
  ['left', false, 'Docked on the left'],
  ['top', false, 'Docked along the top'],
  ['right', false, 'Docked on the right'],
  ['bottom', false, 'Docked along the bottom'],
  ['float', false, 'Floating over the screen'],
  ['float', true, 'Floating, collapsed to a bubble'],
];
function toolbarTourDemo(setCaption) {
  const was = { edge: toolbarEdge, collapsed: zcCollapsed, floatPos };
  let k = Math.max(0, TOOLBAR_DEMO.findIndex(([e, c]) => e === toolbarEdge && c === (e === 'float' && zcCollapsed)));
  const show = () => {
    const [edge, collapsed, caption] = TOOLBAR_DEMO[k];
    if (collapsed !== zcCollapsed) setZcCollapsed(collapsed, false);
    setToolbarEdge(edge, false);
    setCaption(caption);
    placeTour();
    requestAnimationFrame(placeTour); // once the stage has re-laid out
  };
  show();
  const timer = setInterval(() => { k = (k + 1) % TOOLBAR_DEMO.length; show(); }, 1800);
  return () => {
    clearInterval(timer);
    // The place first, then the collapse (which pins a floating bar's spot),
    // then the spot itself, so nothing the demo pinned is left behind.
    setToolbarEdge(was.edge, false);
    if (was.collapsed !== zcCollapsed) setZcCollapsed(was.collapsed, false);
    floatPos = was.floatPos;
    placeFloatingBar();
  };
}

function tourSeen(key) { try { return localStorage.getItem(key) === '1'; } catch (_) { return true; } }

// The lit area: every visible match of the step's target, as one rectangle.
function tourRect(step) {
  if (!step.target) return null;
  let r = null;
  for (const el of document.querySelectorAll(step.target)) {
    const b = el.getBoundingClientRect();
    if (!b.width || !b.height || el.closest('[hidden]')) continue;
    r = r ? { left: Math.min(r.left, b.left), top: Math.min(r.top, b.top),
              right: Math.max(r.right, b.right), bottom: Math.max(r.bottom, b.bottom) }
          : { left: b.left, top: b.top, right: b.right, bottom: b.bottom };
  }
  return r;
}

// Whether a step has something to show right now. Asked as each step comes
// up, since what's on screen changes while the tour runs (servers connect).
function tourStepShown(step) { return !step.target || !!tourRect(step); }

/// Runs a tour; marks `keys` seen once it's finished or skipped.
function runTour(steps, keys = []) {
  if (tour) endTour();
  if (!steps.some(tourStepShown)) return;
  releaseHostInput(); // the tour swallows keys, and its card takes the clicks
  closeTileMenu();

  const el = document.createElement('div');
  el.className = 'tour';
  el.setAttribute('role', 'dialog');
  el.setAttribute('aria-modal', 'true');
  el.innerHTML =
    '<div class="tour-hole"></div>' +
    '<div class="tour-card glass-strong" aria-live="polite">' +
      '<div class="tour-count"></div><h3 class="tour-title"></h3><p class="tour-body"></p>' +
      '<div class="tour-demo" hidden></div>' +
      '<input type="text" class="tour-field" maxlength="24" spellcheck="false" hidden>' +
      '<div class="tour-actions">' +
        '<button class="btn tour-skip"></button><div class="toolbar-spacer"></div>' +
        '<button class="btn btn-ghost tour-back">Back</button>' +
        '<button class="btn btn-primary tour-next"></button>' +
      '</div>' +
    '</div>';
  document.body.appendChild(el);
  tour = { steps, i: 0, keys, el, hole: el.querySelector('.tour-hole'), card: el.querySelector('.tour-card') };
  el.querySelector('.tour-skip').addEventListener('click', endTour);
  el.querySelector('.tour-back').addEventListener('click', () => tourGo(-1));
  el.querySelector('.tour-next').addEventListener('click', () => tourGo(1));
  tour.i = -1;
  tourGo(1, false);
}

// The next step in direction `dir` that has something to show; past the last
// one, the tour ends.
function tourGo(dir, animate = true) {
  if (!tour) return;
  saveTourField();
  let i = tour.i + dir;
  while (i >= 0 && i < tour.steps.length && !tourStepShown(tour.steps[i])) i += dir;
  if (i >= tour.steps.length) { endTour(); return; }
  if (i >= 0) showTourStep(i, animate);
}

function showTourStep(i, animate = true) {
  stopTourDemo();
  tour.i = i;
  const shown = tour.steps.filter(tourStepShown);
  const step = tour.steps[i], k = shown.indexOf(step), n = shown.length;
  const first = k === 0, last = k === n - 1;
  const q = (c) => tour.el.querySelector(c);
  q('.tour-count').textContent = n > 1 ? (k + 1) + ' of ' + n : '';
  q('.tour-title').textContent = step.title;
  q('.tour-body').textContent = step.body;
  q('.tour-back').hidden = first;
  q('.tour-next').textContent = last ? 'Done' : first && !step.target ? 'Show me' : 'Next';
  q('.tour-skip').textContent = first && !step.target ? 'Not now' : 'Skip tour';
  q('.tour-skip').hidden = last;
  const field = q('.tour-field');
  field.hidden = !step.field;
  if (step.field) {
    field.value = step.field.value();
    field.placeholder = step.field.placeholder || '';
    field.setAttribute('aria-label', step.title);
  }
  const demo = q('.tour-demo');
  demo.hidden = !step.demo;
  tour.el.classList.toggle('no-anim', !animate);
  placeTour();
  if (step.demo) tour.stopDemo = step.demo((text) => { demo.textContent = text; });
  if (!animate) requestAnimationFrame(() => tour && tour.el.classList.remove('no-anim'));
  if (step.field) { field.focus({ preventScroll: true }); field.select(); }
  else q('.tour-next').focus({ preventScroll: true });
}

function stopTourDemo() {
  if (tour && tour.stopDemo) { tour.stopDemo(); tour.stopDemo = null; }
}

// Keeps what was typed in the current step's field, whichever way the tour
// leaves it (Next, Back, Skip or Esc).
function saveTourField() {
  const step = tour.steps[tour.i];
  if (step && step.field) step.field.save(tour.el.querySelector('.tour-field').value);
}

// Puts the hole over the step's target and the card beside it: below if it
// fits, else above, else to the side, else over it.
function placeTour() {
  if (!tour) return;
  const step = tour.steps[tour.i];
  const W = window.innerWidth, H = window.innerHeight, M = 12, PAD = 5;
  const r = tourRect(step);
  const hole = tour.hole.style, card = tour.card;
  tour.el.classList.toggle('centred', !r);
  const cw = card.offsetWidth, ch = card.offsetHeight;
  // A demonstration moves its target around: the card stays put in the middle
  // of the window instead of chasing it.
  if (r && step.demo) {
    card.style.left = Math.round((W - cw) / 2) + 'px';
    card.style.top = Math.round((H - ch) / 2) + 'px';
  }
  if (!r) {
    // Nothing lit: a hole of no size dims the whole window.
    Object.assign(hole, { left: W / 2 + 'px', top: H / 2 + 'px', width: '0px', height: '0px' });
    card.style.left = Math.round((W - cw) / 2) + 'px';
    card.style.top = Math.round((H - ch) / 2) + 'px';
    return;
  }
  const h = { left: Math.max(2, r.left - PAD), top: Math.max(2, r.top - PAD),
              right: Math.min(W - 2, r.right + PAD), bottom: Math.min(H - 2, r.bottom + PAD) };
  Object.assign(hole, { left: h.left + 'px', top: h.top + 'px',
                        width: (h.right - h.left) + 'px', height: (h.bottom - h.top) + 'px' });
  if (step.demo) return;
  const clampX = (x) => Math.round(Math.min(Math.max(M, x), W - cw - M));
  const clampY = (y) => Math.round(Math.min(Math.max(M, y), H - ch - M));
  const midX = (h.left + h.right) / 2 - cw / 2, midY = (h.top + h.bottom) / 2 - ch / 2;
  let x, y;
  if (h.bottom + M + ch <= H - M) { x = clampX(midX); y = h.bottom + M; }
  else if (h.top - M - ch >= M) { x = clampX(midX); y = h.top - M - ch; }
  else if (h.right + M + cw <= W - M) { x = h.right + M; y = clampY(midY); }
  else if (h.left - M - cw >= M) { x = h.left - M - cw; y = clampY(midY); }
  else { x = clampX(midX); y = clampY(midY); }
  card.style.left = x + 'px';
  card.style.top = y + 'px';
}

function endTour() {
  if (!tour) return;
  stopTourDemo();
  saveTourField();
  for (const k of tour.keys) { try { localStorage.setItem(k, '1'); } catch (_) {} }
  tour.el.remove();
  tour = null;
  if (expandedConn) $('canvasWrap').focus({ preventScroll: true });
}

// First launch: once the workspaces are on screen.
function maybeAppTour() {
  if (tourSeen(TOUR_SEEN.app) || tour || expandedConn || !$('connModal').hidden) return;
  runTour(appTourSteps(), [TOUR_SEEN.app]);
}

// The first session opened; and the first with a collab hub, for its tools.
function maybeSessionTour() {
  if (tour || !expandedConn || !tourSeen(TOUR_SEEN.app)) return;
  const collab = !collabOff;
  if (!tourSeen(TOUR_SEEN.session)) {
    runTour(sessionTourSteps().filter((s) => collab || !s.collab),
      collab ? [TOUR_SEEN.session, TOUR_SEEN.collab] : [TOUR_SEEN.session]);
  } else if (collab && !tourSeen(TOUR_SEEN.collab)) {
    runTour(sessionTourSteps().filter((s) => s.collab), [TOUR_SEEN.collab]);
  }
}

// The tour's own keys; none reach the app (or the remote host) meanwhile.
window.addEventListener('keydown', (e) => {
  if (!tour) return;
  e.stopPropagation();
  const inField = e.target && e.target.classList && e.target.classList.contains('tour-field');
  if (e.key === 'Escape') { e.preventDefault(); endTour(); }
  else if (inField) { if (e.key === 'Enter') { e.preventDefault(); tourGo(1); } } // arrows move the caret
  else if (e.key === 'ArrowRight') { e.preventDefault(); tourGo(1); }
  else if (e.key === 'ArrowLeft') { e.preventDefault(); tourGo(-1); }
}, true);
window.addEventListener('keyup', (e) => { if (tour) e.stopPropagation(); }, true);
window.addEventListener('resize', () => { if (tour) { tour.el.classList.add('no-anim'); placeTour(); requestAnimationFrame(() => tour && tour.el.classList.remove('no-anim')); } });

document.addEventListener('DOMContentLoaded', () => {
  bigCanvas = $('bigCanvas');
  // Opaque: a remote framebuffer has no transparency, and telling the canvas so
  // lets the compositor treat it as an opaque layer — no per-pixel blending
  // against what's behind it on every composite (Core Animation / Metal on macOS,
  // DirectComposition on Windows).
  bigCtx = bigCanvas.getContext('2d', { alpha: false });


  // Tab bar
  $('wsAddBtn').addEventListener('click', () => {
    const ws = { id: uid(), name: 'Workspace ' + (workspaces.length + 1), connections: [] };
    workspaces.push(ws);
    activeWsId = ws.id;
    localStorage.setItem('collabvnc.activeWs', ws.id);
    persistWorkspaces();
    renderAll();
  });

  initNameInput();

  // Toolbar
  $('emptyAddBtn').addEventListener('click', () => openConnModal(null));
  // Export / import workspace files (from Settings → Workspaces).
  $('importFile').addEventListener('change', (e) => {
    const f = e.target.files && e.target.files[0];
    if (f) importWorkspacesFile(f);
    e.target.value = ''; // allow re-importing the same file
  });

  // Connection rail is hidden by default; remember the user's choice.
  if (localStorage.getItem('collabvnc.railClosed') === '0') {
    document.body.classList.remove('rail-closed');
  }
  $('railToggleBtn').addEventListener('click', () => {
    const closed = document.body.classList.toggle('rail-closed');
    localStorage.setItem('collabvnc.railClosed', closed ? '1' : '0');
  });
  $('tileSize').addEventListener('input', (e) => {
    document.documentElement.style.setProperty('--tile-size', e.target.value + 'px');
  });

  // Connection modal
  $('connCancelBtn').addEventListener('click', () => { $('connModal').hidden = true; });
  $('connSaveBtn').addEventListener('click', saveConnModal);
  $('connModal').addEventListener('keydown', (e) => {
    if (e.key === 'Enter') saveConnModal();
    if (e.key === 'Escape') $('connModal').hidden = true;
    e.stopPropagation();
  });

  // Expanded view
  $('expandCloseBtn').addEventListener('click', closeExpand);
  $('addNoteBtn').addEventListener('click', () => setNoteMode(!noteMode));
  $('drawModeBtn').addEventListener('click', () => setDrawMode(!drawMode));
  $('collabBtn').addEventListener('click', () => setLayoutScaled(!sidebarOpen()));
  $('termBtn').addEventListener('click', toggleTermPanel);
  $('clipBtn').addEventListener('click', () => toggleOwnTab('clip'));
  clipPanelInit();
  $('filesBtn').addEventListener('click', toggleFilesPanel);
  wireFtWindow();
  wireSettings();
  $('sidebarHideBtn').addEventListener('click', () => setLayoutScaled(false));
  $('cadBtn').addEventListener('click', sendCtrlAltDel);
  $('deskPrevBtn').addEventListener('click', () => switchDesktop(-1));
  $('deskNextBtn').addEventListener('click', () => switchDesktop(1));
  $('oskBtn').addEventListener('click', () => setOsk(!oskOn));
  $('audioBtn').addEventListener('click', toggleAudio);
  pictureInit();
  $('audioVol').addEventListener('input', (e) => setAudioVolume(e.target.value / 100));
  $('monitorSelect').addEventListener('change', (e) => {
    const s = expandedSession();
    if (s) invoke('select_monitor', { sid: s.sid, index: parseInt(e.target.value, 10) || 0 }).catch(() => {});
  });
  $('chatForm').addEventListener('submit', submitChat);

  // Fullscreen ("remote portal") controls
  $('fullscreenBtn').addEventListener('click', toggleFullscreen);
  document.addEventListener('fullscreenchange', onFullscreenChange);
  document.addEventListener('mousemove', () => { if (isFullscreen()) showFsControls(); }, { passive: true });

  // Zoom & pan controls
  wireZoomControls();
  wireToolbarEdge();
  $('connDrawerBtn').addEventListener('click', () => setDockOpen(!dockOpen));
  applyLayout(); // reflect the persisted choice on the button

  // Whiteboard tools
  wireAnnotation();
  for (const sw of document.querySelectorAll('.draw-tools .swatch')) {
    sw.addEventListener('click', () => {
      drawColor = sw.dataset.color;
      document.querySelectorAll('.draw-tools .swatch').forEach((x) => x.classList.remove('active'));
      sw.classList.add('active');
    });
  }
  $('drawTools').querySelector('.swatch').classList.add('active');
  $('drawWidth').addEventListener('input', (e) => { drawWidthPx = parseInt(e.target.value, 10) || 4; });
  $('drawClearBtn').addEventListener('click', clearStrokes);

  $('termRestartBtn').addEventListener('click', () => {
    const t = terms.get(expandedConn);
    if (!t) { termOpenPanel(); return; }
    if (t.alive) invoke('term_close', { sid: t.sid, termId: t.id }).catch(() => {});
    termStart(t);
    t.term.focus();
  });
  // Keep the terminal sized to its box as the window or panel changes.
  if (typeof ResizeObserver === 'function') {
    new ResizeObserver(() => {
      const t = terms.get(expandedConn);
      if (t && !$('panelTerm').hidden) { try { t.fit.fit(); } catch (_) {} }
    }).observe($('termBox'));
  }
  for (const tab of document.querySelectorAll('.sidebar-tabs .tab')) {
    tab.addEventListener('click', () => activateSidebarTab(tab.dataset.tab));
  }

  wireExpandedInput();
  wireDeskmap();

  // Pointer-based grid drag-reorder (works reliably in the WebView).
  document.addEventListener('pointermove', onGridPointerMove);
  document.addEventListener('pointerup', onGridPointerUp);
  document.addEventListener('pointercancel', onGridPointerUp);

  // Global shortcuts
  document.addEventListener('keydown', (e) => {
    // Every key typed in the terminal is the host shell's, Escape included.
    if (e.target && e.target.closest && e.target.closest('#panelTerm')) return;
    const inField = e.target && (e.target.tagName === 'INPUT' || e.target.tagName === 'TEXTAREA');
    if (e.key === 'Escape') {
      if (dmOpen) { hideDeskmap(); return; }
      if (noteMode) { setNoteMode(false); return; }
      if (drawMode) { setDrawMode(false); return; }
      if (menuEl) { closeTileMenu(); return; }
      if (!$('connModal').hidden) { $('connModal').hidden = true; return; }
      if (isFullscreen()) { setOsFullscreen(false).catch(() => {}); applyFullscreenUI(false); return; }
      if (expandedConn) { closeExpand(); return; }
    }
    if (!inField && expandedConn && (e.key === 'n' || e.key === 'N') &&
        document.activeElement !== $('canvasWrap')) {
      setNoteMode(true);
      e.preventDefault();
    }
    if (!inField && expandedConn && !e.ctrlKey && !e.shiftKey && (e.key === 'd' || e.key === 'D') &&
        document.activeElement !== $('canvasWrap')) {
      setDrawMode(!drawMode);
      e.preventDefault();
    }
    if (!inField && expandedConn && !e.ctrlKey && !e.shiftKey && (e.key === 'f' || e.key === 'F') &&
        document.activeElement !== $('canvasWrap')) {
      toggleFullscreen();
      e.preventDefault();
    }
    if (e.ctrlKey && e.shiftKey && (e.key === 'D' || e.key === 'd')) {
      $('debugDrawer').hidden = !$('debugDrawer').hidden;
      e.preventDefault();
    }
  });
  $('debugCloseBtn').addEventListener('click', () => { $('debugDrawer').hidden = true; });

  initTitlebar();
  initTabSelector();

  // Start the global frame loop
  requestAnimationFrame(frameLoop);

  // Bridge detection with retry (WebView2 can inject late)
  let retries = 0;
  (function tryBridge() {
    if (findTauriBridge()) {
      log('Tauri bridge ready');
      invoke('clip_media', { on: CollabModules.enabled('clipboard') }).catch(() => {});
      showVersion();
      loadAccountName();
      loadThemes();
      loadWorkspaces();
    } else if (++retries < 20) {
      setTimeout(tryBridge, 400);
    } else {
      // Give up waiting, but still bring up the UI with a default workspace so
      // the app is usable (loadWorkspaces tolerates the missing backend).
      log('no Tauri bridge found — starting in local-only mode');
      toast('Backend unavailable — UI only', 'error');
      loadWorkspaces();
    }
  })();
});
