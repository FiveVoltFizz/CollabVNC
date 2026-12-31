// CollabVNC browser client — connects over WebSocket, decodes tile batches with
// createImageBitmap / DecompressionStream, composites to a canvas, and forwards
// mouse/keyboard input. No install required.
'use strict';

const canvas = document.getElementById('screen');
// Opaque: a remote framebuffer has no transparency, and telling the canvas so
// lets the compositor treat it as an opaque layer — no per-pixel blending
// against what's behind it on every composite (Core Animation / Metal on macOS,
// DirectComposition on Windows).
const ctx = canvas.getContext('2d', { alpha: false });
const statusEl = document.getElementById('status');
const statusText = document.getElementById('statusText');
const dot = document.getElementById('dot');

// Tile kinds — must match the server (vnc_protocol::TILE_*).
const FILL = 0, JPEG = 1, ZLIB_RGB = 2, RAW_RGBA = 3, DESKTOP = 4, RGB24 = 5, COPYRECT = 6;

let ws = null;
let connected = false;
let hideTimer = null;

function setStatus(text, on) {
  statusText.textContent = text;
  dot.classList.toggle('on', !!on);
  statusEl.classList.remove('hide');
  clearTimeout(hideTimer);
  if (on) hideTimer = setTimeout(() => statusEl.classList.add('hide'), 1500);
}

// ---------- Login (only when the host has a password) ----------
// The host never sees the password: it sends a challenge, and the page
// answers with HMAC-SHA256(key, challenge), the key being PBKDF2-HMAC-SHA256
// of the password (collabvnc_core::auth). Pages served over plain http:// may
// not use crypto.subtle, so SHA-256 is here too; crypto.subtle is used where
// it's allowed (localhost), being faster.

const SHA_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);
const SHA_IV = new Uint32Array([
  0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
]);

function shaBlock(H, W, b, o) {
  for (let i = 0; i < 16; i++) {
    const j = o + 4 * i;
    W[i] = (b[j] << 24) | (b[j + 1] << 16) | (b[j + 2] << 8) | b[j + 3];
  }
  for (let i = 16; i < 64; i++) {
    const x = W[i - 15], y = W[i - 2];
    const s0 = ((x >>> 7) | (x << 25)) ^ ((x >>> 18) | (x << 14)) ^ (x >>> 3);
    const s1 = ((y >>> 17) | (y << 15)) ^ ((y >>> 19) | (y << 13)) ^ (y >>> 10);
    W[i] = (W[i - 16] + s0 + W[i - 7] + s1) | 0;
  }
  let a = H[0], bb = H[1], c = H[2], d = H[3], e = H[4], f = H[5], g = H[6], h = H[7];
  for (let i = 0; i < 64; i++) {
    const S1 = ((e >>> 6) | (e << 26)) ^ ((e >>> 11) | (e << 21)) ^ ((e >>> 25) | (e << 7));
    const t1 = (h + S1 + ((e & f) ^ (~e & g)) + SHA_K[i] + W[i]) | 0;
    const S0 = ((a >>> 2) | (a << 30)) ^ ((a >>> 13) | (a << 19)) ^ ((a >>> 22) | (a << 10));
    const t2 = (S0 + ((a & bb) ^ (a & c) ^ (bb & c))) | 0;
    h = g; g = f; f = e; e = (d + t1) | 0; d = c; c = bb; bb = a; a = (t1 + t2) | 0;
  }
  H[0] = (H[0] + a) | 0; H[1] = (H[1] + bb) | 0; H[2] = (H[2] + c) | 0; H[3] = (H[3] + d) | 0;
  H[4] = (H[4] + e) | 0; H[5] = (H[5] + f) | 0; H[6] = (H[6] + g) | 0; H[7] = (H[7] + h) | 0;
}

// SHA-256 of `msg`, carrying on from state `H0` after `done` bytes (whole
// blocks) were already hashed.
function shaFrom(H0, done, msg, W) {
  const H = H0.slice();
  const len = msg.length;
  const total = ((len + 9 + 63) >> 6) << 6;
  const buf = new Uint8Array(total);
  buf.set(msg);
  buf[len] = 0x80;
  const bits = (done + len) * 8;
  const dv = new DataView(buf.buffer);
  dv.setUint32(total - 8, Math.floor(bits / 4294967296));
  dv.setUint32(total - 4, bits >>> 0);
  for (let o = 0; o < total; o += 64) shaBlock(H, W, buf, o);
  const out = new Uint8Array(32);
  const ov = new DataView(out.buffer);
  for (let i = 0; i < 8; i++) ov.setUint32(i * 4, H[i]);
  return out;
}

function sha256(msg) { return shaFrom(SHA_IV, 0, msg, new Uint32Array(64)); }

// An HMAC-SHA256 key with its padded first blocks already hashed, so each
// HMAC costs two blocks, not four (PBKDF2 does 200 000 of them).
function hmacKey(key) {
  const k = new Uint8Array(64);
  k.set(key.length > 64 ? sha256(key) : key);
  const W = new Uint32Array(64);
  const hi = SHA_IV.slice(), ho = SHA_IV.slice();
  shaBlock(hi, W, k.map((x) => x ^ 0x36), 0);
  shaBlock(ho, W, k.map((x) => x ^ 0x5c), 0);
  return { hi, ho, W };
}
function hmac(st, msg) { return shaFrom(st.ho, 64, shaFrom(st.hi, 64, msg, st.W), st.W); }

async function pbkdf2(password, salt, iterations) {
  const pw = new TextEncoder().encode(password);
  if (window.isSecureContext && window.crypto && crypto.subtle) {
    try {
      const k = await crypto.subtle.importKey('raw', pw, 'PBKDF2', false, ['deriveBits']);
      return new Uint8Array(await crypto.subtle.deriveBits({ name: 'PBKDF2', hash: 'SHA-256', salt, iterations }, k, 256));
    } catch (_) { /* fall through to the script version */ }
  }
  const st = hmacKey(pw);
  const first = new Uint8Array(salt.length + 4);
  first.set(salt);
  first[salt.length + 3] = 1; // block 1, big-endian
  let u = hmac(st, first);
  const t = u.slice();
  for (let i = 1; i < iterations; i++) {
    u = hmac(st, u);
    for (let j = 0; j < 32; j++) t[j] ^= u[j];
  }
  return t;
}

function hexBytes(h) {
  const out = new Uint8Array(h.length >> 1);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(h.substr(i * 2, 2), 16);
  return out;
}
function bytesHex(b) { return Array.from(b, (x) => x.toString(16).padStart(2, '0')).join(''); }

// The answer to a challenge (hex) for someone holding `key`.
function loginProof(key, challengeHex) {
  const ctx = new TextEncoder().encode('collabvnc-login-v1:');
  const ch = hexBytes(challengeHex);
  const msg = new Uint8Array(ctx.length + ch.length);
  msg.set(ctx);
  msg.set(ch, ctx.length);
  return bytesHex(hmac(hmacKey(key), msg));
}

// The key, once the person has typed the password: kept for this tab (both
// sockets use it, and reconnecting shouldn't ask again). Per salt, so a new
// password on the host asks afresh.
let loginKey = null, loginSalt = '';
let keyWaiters = [];
function keyStoreName(salt) { return 'collabvnc.key:' + location.host + ':' + salt; }
function forgetLoginKey() {
  if (loginSalt) { try { sessionStorage.removeItem(keyStoreName(loginSalt)); } catch (_) {} }
  loginKey = null;
}
// The key for this host's password: remembered, or asked for.
function loginKeyFor(salt, iterations) {
  if (loginKey && loginSalt === salt) return Promise.resolve(loginKey);
  try {
    const kept = sessionStorage.getItem(keyStoreName(salt));
    if (kept) { loginKey = hexBytes(kept); loginSalt = salt; return Promise.resolve(loginKey); }
  } catch (_) {}
  return new Promise((resolve) => {
    keyWaiters.push(resolve);
    showLogin(null, salt, iterations); // keeps a "wrong password" from the last try
  });
}
let loginAsk = null;
function showLogin(error, salt, iterations) {
  if (salt) loginAsk = { salt, iterations };
  if (error !== null) $('loginErr').textContent = error || '';
  $('loginOverlay').hidden = false;
  $('loginPw').disabled = false;
  $('loginGo').disabled = false;
  setTimeout(() => $('loginPw').focus(), 0);
}
function loginAccepted() { $('loginOverlay').hidden = true; $('loginErr').textContent = ''; }
function loginRefused(reason) {
  forgetLoginKey();
  showLogin(reason === 'wrong password' ? 'Wrong password. Try again.' : (reason || 'Not accepted.'));
}

function connect() {
  const url = 'ws://' + location.hostname + ':' + window.WS_PORT;
  setStatus('Connecting…', false);
  ws = new WebSocket(url);
  ws.binaryType = 'arraybuffer';

  ws.onopen = () => {
    connected = true;
    setStatus('Connected', true);
    canvas.focus();
    // Fresh socket, clean slate: releases any modifier a dropped connection
    // left held down on the host.
    releaseMods();
  };
  ws.onclose = () => {
    connected = false;
    setStatus('Disconnected — retrying…', false);
    setTimeout(connect, 1500);
  };
  ws.onerror = () => setStatus('Connection error', false);

  ws.onmessage = (ev) => {
    if (typeof ev.data === 'string') {
      let m; try { m = JSON.parse(ev.data); } catch (_) { return; }
      // The host has a password: prove we know it, once per connection.
      if (m.t === 'auth') {
        const sock = ws;
        setStatus('Password needed', false);
        loginKeyFor(m.salt, m.iter).then((key) => {
          if (sock.readyState === 1) sock.send(JSON.stringify({ t: 'auth', proof: loginProof(key, m.challenge) }));
        });
        return;
      }
      if (m.t === 'auth_ok') { webTicket = m.ticket || ''; loginAccepted(); setStatus('Connected', true); return; }
      if (m.t === 'auth_fail') { loginRefused(m.reason); return; }
      if (m.t === 'hello') {
        if (m.v) {
          $('appVersion').textContent = 'CollabVNC ' + m.v;
          $('settingsVersion').textContent = 'CollabVNC ' + m.v;
          $('status').title = 'Host running CollabVNC ' + m.v;
        }
        canvas.width = m.w; canvas.height = m.h;
        applyMonitors(m);
        applyScale();
        renderNotes(); renderStrokes(); // placed in framebuffer pixels
      }
      else if (m.t === 'mons') applyMonitors(m); // capture target moved/resized
      else if (m.t === 'clip' && m.text != null && navigator.clipboard) {
        // Remote clipboard → local (best-effort; may need focus/permission).
        navigator.clipboard.writeText(m.text).catch(() => {});
      }
      return;
    }
    handleTileBatch(ev.data);
  };
}

// ---------- Pixel decode ----------

async function inflateDeflate(u8) {
  const stream = new Blob([u8]).stream().pipeThrough(new DecompressionStream('deflate'));
  return new Uint8Array(await new Response(stream).arrayBuffer());
}

function rgb24ToImageData(rgb, w, h) {
  const out = new Uint8ClampedArray(w * h * 4);
  for (let i = 0, j = 0; i < w * h; i++, j += 4) {
    out[j] = rgb[i * 3]; out[j + 1] = rgb[i * 3 + 1]; out[j + 2] = rgb[i * 3 + 2]; out[j + 3] = 255;
  }
  return new ImageData(out, w, h);
}

async function handleTileBatch(buf) {
  if (buf.byteLength < 4) return;
  const dv = new DataView(buf);
  let off = 0;
  const count = dv.getUint32(off, true); off += 4;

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
    ops.push({ kind, x, y, w, h, data: new Uint8Array(buf, off, len) });
    off += len;
  }

  await Promise.all(ops.map(async (op) => {
    try {
      if (op.kind === JPEG) op.bmp = await createImageBitmap(new Blob([op.data], { type: 'image/jpeg' }));
      else if (op.kind === ZLIB_RGB) op.img = rgb24ToImageData(await inflateDeflate(op.data), op.w, op.h);
      else if (op.kind === RGB24) op.img = rgb24ToImageData(op.data, op.w, op.h);
      else if (op.kind === RAW_RGBA) op.img = new ImageData(new Uint8ClampedArray(op.data.slice().buffer), op.w, op.h);
    } catch (e) { op.err = true; }
  }));

  for (const op of ops) {
    if (op.err) continue;
    switch (op.kind) {
      case FILL:
        ctx.fillStyle = 'rgb(' + op.data[0] + ',' + op.data[1] + ',' + op.data[2] + ')';
        ctx.fillRect(op.x, op.y, op.w, op.h);
        break;
      case JPEG: if (op.bmp) ctx.drawImage(op.bmp, op.x, op.y); break;
      case ZLIB_RGB: case RGB24: case RAW_RGBA: if (op.img) ctx.putImageData(op.img, op.x, op.y); break;
      case COPYRECT: {
        const sx = (op.data[0] << 8) | op.data[1], sy = (op.data[2] << 8) | op.data[3];
        ctx.drawImage(canvas, sx, sy, op.w, op.h, op.x, op.y, op.w, op.h);
        break;
      }
      case DESKTOP:
        if (canvas.width !== op.w || canvas.height !== op.h) {
          canvas.width = op.w; canvas.height = op.h;
          applyScale(); // re-apply zoom/fit to the new resolution (e.g. monitor switch)
          renderNotes(); renderStrokes();
        }
        break;
    }
  }
}

// ---------- Input ----------

// The last pointer position sent, so a button can be let go of where it is.
let lastPtr = { x: 0, y: 0 };
function send(obj) {
  if (obj.t === 'ptr') lastPtr = { x: obj.x, y: obj.y };
  if (connected && ws) {
    ws.send(JSON.stringify(obj));
    if (obj.t === 'ptr' || obj.t === 'key') noteActivity();
  }
}

const cursorEl = document.getElementById('cursor');

function coords(clientX, clientY) {
  const r = canvas.getBoundingClientRect();
  const x = Math.max(0, Math.min(canvas.width - 1, Math.round((clientX - r.left) / r.width * canvas.width)));
  const y = Math.max(0, Math.min(canvas.height - 1, Math.round((clientY - r.top) / r.height * canvas.height)));
  return { x, y };
}
function fbCoords(e) { return coords(e.clientX, e.clientY); }

function moveCursor(clientX, clientY) {
  if (noteMode || drawMode || panView) { cursorEl.classList.add('hidden'); return; }
  cursorEl.classList.remove('hidden');
  cursorEl.style.transform = 'translate(' + (clientX - 4) + 'px,' + (clientY - 2) + 'px)';
}

let buttons = 0;
let lastMove = 0;
let panView = false;       // Pan mode: drag moves the view instead of the remote
let mousePanning = false;

canvas.addEventListener('mousedown', (e) => {
  canvas.focus();
  if (panView) { mousePanning = true; beginPan(e.clientX, e.clientY); e.preventDefault(); return; }
  if (noteMode) { placeNote(e); return; }   // collab: drop a sticky note
  if (drawMode) return;                      // collab: drawing handled on the overlay
  // Left, middle and right only: RFB's next bits are the wheel, so the back
  // and forward buttons would otherwise read as a held scroll.
  if (e.button > 2) return;
  buttons |= (1 << e.button);
  const p = fbCoords(e); send({ t: 'ptr', buttons, x: p.x, y: p.y });
  e.preventDefault();
});
// On the window, not the canvas: a button let go outside the view must still
// reach the host, or it stays held down there and the next click is lost.
window.addEventListener('mouseup', (e) => {
  if (panView) { mousePanning = false; return; }
  if (e.button > 2 || !(buttons & (1 << e.button))) return;
  buttons &= ~(1 << e.button);
  const p = fbCoords(e); send({ t: 'ptr', buttons, x: p.x, y: p.y });
});
canvas.addEventListener('mousemove', (e) => {
  if (panView) { if (mousePanning) movePan(e.clientX, e.clientY); return; }
  moveCursor(e.clientX, e.clientY);
  if (noteMode || drawMode) return;
  const now = performance.now();
  if (now - lastMove < 12) return;
  lastMove = now;
  const p = fbCoords(e); send({ t: 'ptr', buttons, x: p.x, y: p.y });
});
canvas.addEventListener('mouseenter', () => { if (!noteMode && !drawMode) cursorEl.classList.remove('hidden'); });
canvas.addEventListener('mouseleave', () => cursorEl.classList.add('hidden'));
// A wheel event's delta in pixels, whatever unit it arrived in.
function wheelPx(e) {
  return e.deltaMode === 1 ? e.deltaY * 33 : e.deltaMode === 2 ? e.deltaY * 400 : e.deltaY;
}
// Multiplicative zoom from a wheel delta: one 100px mouse notch ≈ ×1.25, and a
// trackpad pinch's small deltas compound smoothly.
function wheelZoomFactor(dy) { return Math.exp(-dy * 0.0022); }
const WHEEL_NOTCH_MIN = 40;      // deltas this big are a wheel notch, not a glide
const WHEEL_TRACKPAD_STEP = 80;  // trackpad pixels per host scroll step
let wheelAcc = 0;

canvas.addEventListener('wheel', (e) => {
  e.preventDefault();
  if (noteMode || drawMode) return;
  const dy = wheelPx(e);
  // Ctrl + wheel zooms the view about the cursor — and a trackpad pinch arrives
  // as exactly that, since browsers report pinch as a ctrlKey wheel. Without
  // this, pinching on a Mac trackpad sent scroll clicks to the host.
  if (e.ctrlKey) {
    const next = (fitMode ? currentScale() : zoom) * wheelZoomFactor(dy);
    // Zooming out past the fitted view lands back on it, not below it.
    if (next <= fitScaleOf() * 1.001) { fitMode = true; applyScale(); return; }
    zoomAtPoint(next, e.clientX, e.clientY);
    return;
  }
  const p = fbCoords(e);
  const step = (bit) => {
    send({ t: 'ptr', buttons: buttons | bit, x: p.x, y: p.y });
    send({ t: 'ptr', buttons, x: p.x, y: p.y });
  };
  // A mouse wheel notch is one host scroll step, exactly as before.
  if (Math.abs(dy) >= WHEEL_NOTCH_MIN) { wheelAcc = 0; step(dy < 0 ? 8 : 16); return; }
  // A trackpad sends dozens of small deltas per swipe; forwarding each as a
  // whole scroll step made remote scrolling race off the page. Accumulate.
  wheelAcc += dy;
  while (Math.abs(wheelAcc) >= WHEEL_TRACKPAD_STEP) {
    step(wheelAcc < 0 ? 8 : 16);
    wheelAcc -= Math.sign(wheelAcc) * WHEEL_TRACKPAD_STEP;
  }
}, { passive: false });
canvas.addEventListener('contextmenu', (e) => e.preventDefault());

// ---------- Touch input (tablets / phones): one finger = left-drag ----------
// Touch:
//   • three-finger swipe   → switch the Mac host's desktop, like its trackpad
//   • two fingers          → pan the (zoomed) view, always
//   • one finger, pan mode → pan the view
//   • one finger, normal   → move/drag the remote (left button held)
const stage = document.getElementById('stage');
let touchMode = null;       // 'drag' | 'pan' | 'gesture' | 'swipe' | 'swiped'
let panSX = 0, panSY = 0, panScrollX = 0, panScrollY = 0;
// Three-finger swipe: where the fingers' centre started and last was.
let swipeSX = 0, swipeSY = 0, swipeX = 0, swipeY = 0;
const SWIPE_MIN_PX = 60;
let prevMidX = 0, prevMidY = 0, pinchDist = 0;

function touchPoint(e) {
  const t = (e.touches && e.touches[0]) || (e.changedTouches && e.changedTouches[0]);
  return t ? { p: coords(t.clientX, t.clientY), clientX: t.clientX, clientY: t.clientY } : null;
}
function touchMid(e) {
  if (e.touches.length >= 2) {
    return { x: (e.touches[0].clientX + e.touches[1].clientX) / 2,
             y: (e.touches[0].clientY + e.touches[1].clientY) / 2 };
  }
  const t = e.touches[0] || e.changedTouches[0];
  return { x: t.clientX, y: t.clientY };
}
function fingersCentre(e) {
  let x = 0, y = 0;
  for (const t of e.touches) { x += t.clientX; y += t.clientY; }
  return { x: x / e.touches.length, y: y / e.touches.length };
}
function fingerDist(e) {
  if (e.touches.length < 2) return 0;
  return Math.hypot(e.touches[0].clientX - e.touches[1].clientX,
                    e.touches[0].clientY - e.touches[1].clientY);
}
function beginPan(x, y) { panSX = x; panSY = y; panScrollX = stage.scrollLeft; panScrollY = stage.scrollTop; }
function movePan(x, y) { stage.scrollLeft = panScrollX - (x - panSX); stage.scrollTop = panScrollY - (y - panSY); }

// ---------- Trackpad (mouse) mode ----------
// Touch acts like a laptop trackpad: a one-finger drag moves a visible cursor
// (relative), a tap = left click, press-and-hold = right click. It's the
// default; "touch" mode is direct manipulation (one finger = left-drag at the
// point). The choice is remembered in this browser.
const POINTER_KEY = 'collabvnc.web.pointerMode';
let trackpadMode = false;
let tpPlaced = false;                         // the cursor has a position yet
let tpX = 0, tpY = 0;                         // virtual cursor, framebuffer coords
let tpLastX = 0, tpLastY = 0, tpStartX = 0, tpStartY = 0;
let tpMoved = false, tpHoldFired = false, tpHoldTimer = null;
let tpLastTapUp = 0, tpLastTapX = 0, tpLastTapY = 0; // for tap-then-hold drag
const TP_TAP_SLOP = 7, TP_HOLD_MS = 500, TP_EDGE = 46, TP_DBL_MS = 330;
function tpSendPtr() { send({ t: 'ptr', buttons, x: Math.round(tpX), y: Math.round(tpY) }); }

function fbToClient(fx, fy) {
  const r = canvas.getBoundingClientRect();
  return { x: r.left + (fx / (canvas.width || 1)) * r.width,
           y: r.top + (fy / (canvas.height || 1)) * r.height };
}
function tpClampCursor() {
  tpX = Math.max(0, Math.min(canvas.width - 1, tpX));
  tpY = Math.max(0, Math.min(canvas.height - 1, tpY));
}
// Place the on-screen cursor; if it nears a stage edge (while zoomed in),
// scroll the view so it follows the cursor.
function tpUpdateCursor() {
  let c = fbToClient(tpX, tpY);
  const r = stage.getBoundingClientRect();
  let dx = 0, dy = 0;
  if (c.x > r.right - TP_EDGE) dx = c.x - (r.right - TP_EDGE);
  else if (c.x < r.left + TP_EDGE) dx = c.x - (r.left + TP_EDGE);
  if (c.y > r.bottom - TP_EDGE) dy = c.y - (r.bottom - TP_EDGE);
  else if (c.y < r.top + TP_EDGE) dy = c.y - (r.top + TP_EDGE);
  if (dx || dy) { stage.scrollLeft += dx; stage.scrollTop += dy; c = fbToClient(tpX, tpY); }
  cursorEl.classList.remove('hidden');
  cursorEl.style.transform = 'translate(' + (c.x - 4) + 'px,' + (c.y - 2) + 'px)';
}
function tpClickButtons(mask) {
  const x = Math.round(tpX), y = Math.round(tpY);
  send({ t: 'ptr', buttons: mask, x, y });
  send({ t: 'ptr', buttons: 0, x, y });
}
function tpCenterCursor() {
  const r = stage.getBoundingClientRect();
  const c = coords(r.left + r.width / 2, r.top + r.height / 2);
  tpX = c.x; tpY = c.y; tpPlaced = true; tpUpdateCursor();
}

// Touch works on the screen and on the empty stage round it (in trackpad mode
// one finger anywhere moves the cursor), not on what sits over it: notes and
// the drawing layer handle their own touches.
const onStage = (t) => t === canvas || t === screenWrap || t === stage;

stage.addEventListener('touchstart', (e) => {
  if (!touchMode && !onStage(e.target)) return;
  if (!trackpadMode) cursorEl.classList.add('hidden'); // trackpad keeps its cursor
  if (touchMode === 'swiped') { e.preventDefault(); return; } // until every finger lifts
  if (e.touches.length === 3 && hostOs === 'macos') { // three-finger desktop swipe
    if (buttons & 1) { buttons &= ~1; tpSendPtr(); }
    touchMode = 'swipe';
    const c = fingersCentre(e);
    swipeSX = swipeX = c.x; swipeSY = swipeY = c.y;
    e.preventDefault();
    return;
  }
  if (e.touches.length >= 2) {       // two-finger pan + pinch-zoom
    if (buttons & 1) { buttons &= ~1; tpSendPtr(); } // end any in-progress trackpad drag
    touchMode = 'gesture';
    const m = touchMid(e);
    prevMidX = m.x; prevMidY = m.y;
    pinchDist = fingerDist(e);
    e.preventDefault();
    return;
  }
  if (panView) {                     // one-finger pan (Pan mode)
    touchMode = 'pan';
    const m = touchMid(e);
    beginPan(m.x, m.y);
    e.preventDefault();
    return;
  }
  const tp = touchPoint(e);
  if (!tp) return;
  // Off the screen, one finger only drives the trackpad cursor: in touch mode
  // there's nothing there to click or pin a note to.
  if (!trackpadMode && e.target !== canvas) return;
  if (noteMode) { placeNote({ clientX: tp.clientX, clientY: tp.clientY }); e.preventDefault(); return; }
  if (drawMode) return; // the anno overlay handles drawing via pointer events
  if (trackpadMode) {   // trackpad: relative cursor; tap = click, hold = right-click
    if (!tpPlaced) tpCenterCursor();
    tpLastX = tpStartX = tp.clientX; tpLastY = tpStartY = tp.clientY;
    tpMoved = false; tpHoldFired = false;
    // Second touch shortly after a tap, near the same spot → click-drag: hold the
    // left button down now; subsequent movement drags, lift releases.
    const now = performance.now();
    if (now - tpLastTapUp < TP_DBL_MS &&
        Math.hypot(tp.clientX - tpLastTapX, tp.clientY - tpLastTapY) < 40) {
      touchMode = 'tpdrag';
      buttons |= 1;
      tpSendPtr();          // press left at the cursor
      e.preventDefault();
      return;
    }
    touchMode = 'tp';
    clearTimeout(tpHoldTimer);
    tpHoldTimer = setTimeout(() => { if (!tpMoved) { tpHoldFired = true; tpClickButtons(4); } }, TP_HOLD_MS);
    e.preventDefault();
    return;
  }
  touchMode = 'drag';
  buttons |= 1;
  send({ t: 'ptr', buttons, x: tp.p.x, y: tp.p.y });
  e.preventDefault();
}, { passive: false });

stage.addEventListener('touchmove', (e) => {
  if (!touchMode) return; // not a gesture of ours (a note, the drawing layer)
  if (touchMode === 'swipe' || touchMode === 'swiped') {
    e.preventDefault();
    if (touchMode === 'swipe' && e.touches.length === 3) {
      const c = fingersCentre(e);
      swipeX = c.x; swipeY = c.y;
    }
    return;
  }
  if (touchMode === 'gesture') {
    e.preventDefault();
    const m = touchMid(e);
    // pan by the midpoint movement
    stage.scrollLeft -= (m.x - prevMidX);
    stage.scrollTop -= (m.y - prevMidY);
    prevMidX = m.x; prevMidY = m.y;
    // pinch zoom, anchored at the midpoint — only when the finger spread
    // changes meaningfully, so panning (stable spread) doesn't jitter the zoom.
    const d = fingerDist(e);
    if (pinchDist > 0 && d > 0 && Math.abs(d - pinchDist) > 6) {
      const ratio = d / pinchDist;
      zoomAtPoint((fitMode ? currentScale() : zoom) * ratio, m.x, m.y);
      pinchDist = d;
    }
    return;
  }
  if (touchMode === 'pan') {
    e.preventDefault();
    const m = touchMid(e);
    movePan(m.x, m.y);
    return;
  }
  if (touchMode === 'tp' || touchMode === 'tpdrag') {
    e.preventDefault();
    const t = e.touches[0]; if (!t) return;
    const dx = t.clientX - tpLastX, dy = t.clientY - tpLastY;
    tpLastX = t.clientX; tpLastY = t.clientY;
    if (Math.abs(t.clientX - tpStartX) > TP_TAP_SLOP || Math.abs(t.clientY - tpStartY) > TP_TAP_SLOP) {
      tpMoved = true; clearTimeout(tpHoldTimer);
    }
    const sc = currentScale() || 1;       // 1:1 with the displayed pixels
    tpX += dx / sc; tpY += dy / sc; tpClampCursor();
    tpUpdateCursor();
    const now = performance.now();
    if (now - lastMove >= 12) { lastMove = now; tpSendPtr(); } // buttons held during tpdrag
    return;
  }
  if (touchMode !== 'drag') return;
  e.preventDefault();
  const now = performance.now();
  if (now - lastMove < 12) return;
  lastMove = now;
  const tp = touchPoint(e);
  if (tp) send({ t: 'ptr', buttons, x: tp.p.x, y: tp.p.y });
}, { passive: false });

function endTouch(e) {
  if (!touchMode) return; // not a gesture of ours: leave its tap alone
  if (touchMode === 'swipe') {
    // Decide on the first finger up. Fingers follow the content, as on a Mac
    // trackpad: swiping right reveals the desktop to the left.
    const dx = swipeX - swipeSX, dy = swipeY - swipeSY;
    if (Math.abs(dx) >= SWIPE_MIN_PX && Math.abs(dx) > 1.5 * Math.abs(dy)) {
      switchDesktop(dx > 0 ? -1 : 1);
    }
    touchMode = 'swiped';
  } else if (touchMode === 'tp') {
    clearTimeout(tpHoldTimer);
    if (!tpMoved && !tpHoldFired) {
      tpClickButtons(1); // quick tap = left click
      // Remember this tap so an immediate follow-up touch starts a click-drag.
      tpLastTapUp = performance.now(); tpLastTapX = tpStartX; tpLastTapY = tpStartY;
    }
  } else if (touchMode === 'tpdrag') {
    buttons &= ~1;        // release the held left button at the cursor
    tpSendPtr();
    tpLastTapUp = 0;      // consume; don't chain into another drag
  } else if (touchMode === 'drag') {
    buttons &= ~1;
    const tp = touchPoint(e);
    if (tp) send({ t: 'ptr', buttons, x: tp.p.x, y: tp.p.y });
  }
  if (!e.touches || e.touches.length === 0) touchMode = null; // all fingers up
  e.preventDefault();
}
stage.addEventListener('touchend', endTouch, { passive: false });
stage.addEventListener('touchcancel', endTouch, { passive: false });

// ---------- Platform ----------
// macOS needs its own keyboard translation (keysymFor / onKey) and its own
// shortcut glyphs. navigator.platform is deprecated but still the dependable
// signal in Safari and WebKit views, where userAgentData isn't available.
const IS_MAC = /Mac|iPhone|iPad|iPod/i.test(navigator.platform || '') ||
               /Mac OS X/.test(navigator.userAgent || '');
// The peek chord as it's pressed on THIS keyboard. Keys that are sent to the
// host (Ctrl+Alt+Del, the on-screen Ctrl / Alt) keep their host names.
const PEEK_CHORD = IS_MAC ? '⌃⌥⇧' : 'Ctrl+Alt+Shift';

const KEYSYMS = {
  Backspace: 0xff08, Tab: 0xff09, Enter: 0xff0d, Escape: 0xff1b,
  Insert: 0xff63, Delete: 0xffff, Home: 0xff50, End: 0xff57,
  PageUp: 0xff55, PageDown: 0xff56,
  ArrowLeft: 0xff51, ArrowUp: 0xff52, ArrowRight: 0xff53, ArrowDown: 0xff54,
  Shift: 0xffe1, Control: 0xffe3, Alt: 0xffe9, Meta: 0xffeb,
  CapsLock: 0xffe5, ContextMenu: 0xff67,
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
    return cp <= 0xff ? cp : 0x01000000 + cp;
  }
  return null;
}

// Every key the host has been told is down and not yet released, by physical
// key (e.code) → the keysym sent for it. A key-up sends that same keysym.
// Deciding afresh at key-up went wrong: Shift+A goes down as "A" but, with
// Shift let go first, comes up as "a", and the host kept "A" held.
const hostDown = new Map();
// macOS: keys pressed while ⌘ is held. WebKit never delivers the keyup of a key
// released under ⌘, so without this ⌘C leaves "c" down on the host — repeating
// until something else happens to release it.
const underCmd = new Set();
function keyId(e, sym) { return e.code || 'sym:' + sym; }
function releaseHostKeys(ids) {
  for (const id of ids) {
    if (!hostDown.has(id)) continue;
    send({ t: 'key', down: false, keysym: hostDown.get(id) });
    hostDown.delete(id);
  }
}

// Let go of every key and button held on the host, newest first. For whenever
// their releases can't reach the canvas: the window or the canvas losing focus
// mid-chord (⌘Tab, Alt+Tab, a click on the toolbar), the tab going to the
// background. A Ctrl left held on the host turns every click and keystroke
// after it into a shortcut, so input there seems to stop working.
function releaseHostInput() {
  releaseHostKeys([...hostDown.keys()].reverse());
  underCmd.clear();
  if (buttons) { buttons = 0; send({ t: 'ptr', buttons: 0, x: lastPtr.x, y: lastPtr.y }); }
}

function onKeyDown(e) {
  if (e.key === 'Escape' && (noteMode || drawMode)) {
    setNoteMode(false); setDrawMode(false);
    e.preventDefault();
    return;
  }
  const sym = keysymFor(e);
  if (sym === null) return;
  e.preventDefault();
  const id = keyId(e, sym);
  // An auto-repeat after a modifier changed (Shift let go while A repeats)
  // sends a different keysym; let go of the old one first.
  if (hostDown.has(id) && hostDown.get(id) !== sym) releaseHostKeys([id]);
  if (IS_MAC && e.key !== 'Meta' && e.metaKey) underCmd.add(id);
  hostDown.set(id, sym);
  send({ t: 'key', down: true, keysym: sym });
}

// Key-ups are taken on the window, before anything else: a key pressed on the
// canvas must come up on the host wherever focus went in between.
function onKeyUp(e) {
  if (e.key === 'Escape' && (noteMode || drawMode)) { e.preventDefault(); return; }
  const sym = keysymFor(e);
  const id = sym === null ? e.code : keyId(e, sym);
  if (!id || !hostDown.has(id)) return;
  e.preventDefault();
  // Releasing a modifier on the physical keyboard releases it on the host too,
  // even if a latched on-screen modifier was the one holding it down.
  forgetMod(hostDown.get(id));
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

// Leaving the window mid-chord sends the key-ups to whatever took focus, never
// to us; a phone switching apps mid-drag may never send the touchend.
window.addEventListener('blur', releaseHostInput);
document.addEventListener('visibilitychange', () => { if (document.hidden) releaseHostInput(); });
canvas.addEventListener('keydown', onKeyDown);
window.addEventListener('keyup', onKeyUp, true);
// Focus leaving the canvas (a click on the toolbar or chat mid-chord) takes
// the key-ups with it.
canvas.addEventListener('focusout', releaseHostInput);

// Local clipboard → remote: a paste (Ctrl+V) hands us the text without a
// permission prompt; sync it so the forwarded Ctrl+V pastes it on the host.
window.addEventListener('paste', (e) => {
  const t = e.clipboardData && e.clipboardData.getData('text');
  if (t) send({ t: 'clip', text: t });
});

connect();

// =====================================================================
// Collaboration: chat, notes, whiteboard strokes, file transfer, presence.
// A second WebSocket at /collab is bridged by the server to the same Hub
// the desktop clients use, so everyone shares one live session.
// =====================================================================

const $ = (id) => document.getElementById(id);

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

// The themes come from the host (built-in plus its --data-dir/themes); a
// viewer who hasn't picked one gets the host's default, already in the page.
async function loadThemes() {
  try {
    const r = await (await fetch('/themes.json', { cache: 'no-store' })).json();
    themes = r.themes || [];
    if (themeId && !themes.some((t) => t.id === themeId)) {
      localStorage.removeItem(THEME_KEY);
      localStorage.removeItem(THEME_VARS_KEY);
      themeId = null;
    }
    $('appearanceTab').hidden = themes.length < 2;
    setTheme(themeId || r.default, !!themeId);
  } catch (e) {
    console.warn('themes unavailable', e);
  }
}

function onThemeChanged() {
  if (!$('settingsOverlay').hidden) renderThemeGrid();
  if (!$('deskmap').classList.contains('hidden')) drawDeskmap();
}

// Settings → Appearance: one card per theme, previewed in its own colours.
function renderThemeGrid() {
  $('themeGrid').replaceChildren(...themes.map((t) => {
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
loadThemes();
const screenWrap = $('screenWrap');
const annoCanvas = $('anno');
const annoCtx = annoCanvas.getContext('2d');
const notesLayer = $('notes');

let cws = null, cReady = false;
let userName = localStorage.getItem('collabvnc.name') || '';
let chat = [], notesData = [], strokesData = [];
let curStroke = null, drawing = false;
let noteMode = false, drawMode = false;
let drawColor = '#ff5a5a', drawWidthPx = 4;
let unread = 0;

// File transfer
const xfers = new Map();        // transfer_id → {kind,name,total,received,done,ok,error}
const dlBuffers = new Map();    // transfer_id → {name, chunks:[Uint8Array], received}
let ftReqId = '';
let ftPath = '';

function uuid() {
  if (window.crypto && crypto.randomUUID) { try { return crypto.randomUUID(); } catch (_) {} }
  return 'xxxxxxxxxxxx4xxx'.replace(/x/g, () => ((Math.random() * 16) | 0).toString(16)) + Date.now().toString(16);
}
function esc(s) { return String(s == null ? '' : s).replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c])); }
function bytesToB64(bytes) {
  let bin = ''; const step = 0x8000;
  for (let i = 0; i < bytes.length; i += step) bin += String.fromCharCode.apply(null, bytes.subarray(i, i + step));
  return btoa(bin);
}
function b64ToBytes(b64) {
  const bin = atob(b64); const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}
function fmtSize(n) {
  if (!n) return ''; const u = ['B', 'KB', 'MB', 'GB', 'TB']; let i = 0, v = n;
  while (v >= 1024 && i < u.length - 1) { v /= 1024; i++; }
  return (i === 0 ? v : v.toFixed(1)) + ' ' + u[i];
}
function toast(msg, kind, ms) {
  const t = document.createElement('div');
  t.className = 'toast' + (kind ? ' ' + kind : '');
  t.textContent = msg;
  $('toasts').appendChild(t);
  setTimeout(() => t.remove(), ms || 4000);
}

// ---------- Connection ----------

function connectCollab() {
  const url = 'ws://' + location.hostname + ':' + window.WS_PORT + '/collab';
  cws = new WebSocket(url);
  // Ready at the first Sync: a host with a password asks for it first, and
  // takes nothing else until it has it.
  cws.onopen = () => {};
  cws.onclose = () => {
    cReady = false;
    inUseList = undefined;
    $('viewersCount').hidden = true;
    setCommandsAllowed(false);
    setTimeout(connectCollab, 1500);
  };
  cws.onerror = () => {};
  cws.onmessage = (ev) => { if (typeof ev.data === 'string') handleCollab(ev.data); };
}
function sendC(obj) { if (cReady && cws) cws.send(JSON.stringify(obj)); }

function handleCollab(line) {
  let m; try { m = JSON.parse(line); } catch (_) { return; }
  switch (m.type) {
    case 'auth_required': {
      const sock = cws;
      loginKeyFor(m.salt, m.iterations).then((key) => {
        if (sock.readyState === 1) sock.send(JSON.stringify({ type: 'auth', proof: loginProof(key, m.challenge) }));
      });
      return;
    }
    case 'auth_ok': loginAccepted(); return;
    case 'auth_failed': loginRefused(m.reason); return;
    case 'features':
      setCommandsAllowed(!!m.commands);
      myClientId = m.client_id == null ? null : m.client_id;
      setAudioPort(m.audio_port || 0);
      hostMcp = { available: m.mcp != null, on: !!m.mcp, canSwitch: !!m.mcp_switch };
      return;
    case 'mcp_state':
      hostMcp.on = !!m.on;
      if (!$('settingsOverlay').hidden) renderModules();
      return;
    case 'video_settings': pictureApply(m, true); return;
    case 'in_use': inUseUpdate(m.users || []); return;
    case 'term_output': if (term && m.term_id === termId) term.write(b64ToBytes(m.data)); return;
    case 'term_exit':
      if (term && m.term_id === termId) {
        termAlive = false;
        sendC({ type: 'term_close', term_id: termId });
        term.write('\r\n\x1b[2m[' + (m.error ? 'the terminal closed: ' + m.error : 'the shell ended') +
          '. Press Enter for a new one.]\x1b[0m\r\n');
      }
      return;
    case 'command_notice': toast(m.user + ' ' + m.what); return;
    case 'agent_pointer': agentPointer(m, canvas.width, canvas.height, $('screenWrap')); return;
    case 'sync':
      if (!cReady) {
        cReady = true;
        sendC({ type: 'hello', name: userName || 'Guest' });
        if (ftPending !== null) { const p = ftPending; ftPending = null; ftList(p); }
      }
      chat = m.chat || []; notesData = m.notes || []; strokesData = m.strokes || [];
      renderChat(); renderNotes(); renderStrokes(); renderPresence(m.users || [], m.agents || []);
      break;
    case 'chat': {
      const i = chat.findIndex((c) => c.id === m.msg.id);
      if (i >= 0) { chat[i] = m.msg; renderChat(); break; }
      chat.push(m.msg); renderChat();
      if ($('panel').classList.contains('hidden') && m.msg.author !== myName() &&
          CollabModules.enabled('collab')) bumpUnread();
      break;
    }
    case 'note': {
      const i = notesData.findIndex((n) => n.id === m.note.id);
      if (i >= 0) notesData[i] = m.note; else notesData.push(m.note);
      renderNotes();
      break;
    }
    case 'note_deleted':
      notesData = notesData.filter((n) => n.id !== m.id); renderNotes(); break;
    case 'stroke':
      if (!strokesData.some((s) => s.id === m.stroke.id)) { strokesData.push(m.stroke); renderStrokes(); }
      break;
    case 'strokes_cleared':
      strokesData = []; renderStrokes(); break;
    case 'presence':
      renderPresence(m.users || [], m.agents || []); break;
    case 'file_list_resp':
      if (m.req_id === ftReqId) renderFtList(m.path, m.entries || [], m.error);
      break;
    case 'file_info':
      dlBuffers.set(m.transfer_id, { name: m.name, chunks: [], received: 0 });
      setXfer(m.transfer_id, { kind: 'download', name: m.name, total: m.size, received: 0, done: false, ok: false });
      break;
    case 'file_chunk': {
      const b = dlBuffers.get(m.transfer_id); if (!b) break;
      const bytes = b64ToBytes(m.data); b.chunks.push(bytes); b.received += bytes.length;
      setXfer(m.transfer_id, { received: b.received });
      break;
    }
    case 'file_complete':
      finishTransfer(m.transfer_id, m.ok, m.error);
      break;
  }
}

// ---------- Presence ----------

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
    el.innerHTML = AGENT_PTR_SVG + '<span class="agent-ptr-name">' + esc(agentName(p.agent)) + '</span>';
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

let presenceUsers = [], presenceAgents = [];
const AGENT_SVG = '<svg viewBox="0 0 24 24"><rect x="4" y="8" width="16" height="12" rx="3.5"/><path d="M12 8V5"/><circle cx="12" cy="3.6" r="1.3"/><path d="M9 13.5h.01M15 13.5h.01M9.5 17h5M2 13v3M22 13v3"/></svg>';
// An agent's name without the " (AI)" the server adds: the icon says it.
function agentName(n) { return String(n).replace(/ \(AI\)$/, ''); }
function peopleTitle(users, agents) {
  const parts = [];
  if (users.length) parts.push(users.length + (users.length === 1 ? ' person' : ' people') + ': ' + users.join(', '));
  if (agents.length) parts.push((agents.length === 1 ? 'AI agent working: ' : 'AI agents working: ') + agents.map(agentName).join(', '));
  return parts.join('\n');
}
// Who's connected: people, and AI agents while they work (an MCP tool call in
// the last minute), each agent with its own mark.
function renderPresence(users, agents) {
  presenceUsers = users;
  presenceAgents = agents = agents || [];
  const el = $('presenceList');
  const inUse = inUseList || [];
  el.innerHTML = '● shared session · ' + esc(users.length ? users.length + ' online: ' + users.join(', ') : 'online') +
    agents.map((a) => '<span class="agent-chip" title="AI agent working through MCP">' + AGENT_SVG + esc(agentName(a)) +
      '<i class="agent-pulse"></i></span>').join('') +
    esc(inUse.length ? ' · in use by ' + inUse.map(inUseWho).join(', ') : '');
  el.title = peopleTitle(users, agents);
  el.classList.add('live');
  // The count on the Chat button: how many are connected (people and working
  // agents), while more than one is.
  const total = users.length + agents.length;
  const many = total >= 2, badge = $('viewersCount');
  badge.hidden = !many;
  badge.classList.toggle('with-agent', agents.length > 0);
  if (many) badge.textContent = total > 99 ? '99+' : String(total);
  $('vbCollab').title = 'Chat and notes, docked beside the screen' + (many ? '\n' + peopleTitle(users, agents) : '');
}

// ---------- Who's using the computer ----------
// While this viewer's person uses the screen, the server hears so every few
// seconds; it tells everyone who has used it in the last few minutes. Joining
// while someone is, or someone else starting, shows who.

let myClientId = null;
let inUseList; // undefined: not heard since (re)joining
let lastActivity = 0;

function noteActivity() {
  const now = Date.now();
  if (!cReady || now - lastActivity < 5000) return;
  lastActivity = now;
  sendC({ type: 'activity' });
}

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

function inUseUpdate(all) {
  // Leave this viewer out; and when the page comes from this computer itself,
  // whoever is at it is the person reading this.
  const here = /^(localhost|127\.|\[?::1\]?$)/i.test(location.hostname);
  const users = all.filter((u) => !(u.client_id != null && u.client_id === myClientId) && !(here && u.kind === 'local'));
  const before = inUseList;
  inUseList = users;
  renderPresence(presenceUsers, presenceAgents);
  const fresh = before === undefined ? users : users.filter((u) => !before.some((b) => inUseKey(b) === inUseKey(u)));
  if (!fresh.length) return;
  if (before === undefined) {
    toast('In use: ' + fresh.map((u) => inUseWho(u) + ', ' + inUseAgo(u.idle_secs)).join('; '), 'in-use', 9000);
  } else {
    toast(fresh.map(inUseWho).join(', ') + ' started using this computer', 'in-use', 7000);
  }
}
function myName() { return userName || 'Guest'; }

// ---------- Chat ----------

function renderChat() {
  const el = $('chatList');
  if (!chat.length) {
    el.innerHTML = '<div class="chat-empty">No messages yet.<br>Say hello to your collaborators!</div>';
    return;
  }
  el.innerHTML = chat.map((c) => {
    // Our own message shows no time until the hub's copy (which has one) is back.
    const time = c.ts ? new Date(c.ts * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }) : '';
    return '<div class="chat-msg' + (c.author === myName() ? ' mine' : '') + '">' +
      '<div class="meta"><span' + (/ \(AI\)$/.test(c.author) ? ' class="agent-author">' + AGENT_SVG + esc(agentName(c.author)) : '>' + esc(c.author)) + '</span><span>' + time + '</span></div>' +
      '<div class="bubble">' + esc(c.text) + '</div></div>';
  }).join('');
  el.scrollTop = el.scrollHeight;
}
function submitChat(e) {
  e.preventDefault();
  const text = $('chatText').value.trim();
  if (!text) return;
  const msg = { id: uuid(), author: myName(), text, ts: 0 };
  chat.push(msg); renderChat();
  sendC({ type: 'chat', msg });
  $('chatText').value = '';
}

// ---------- Notes ----------

// The desktop app's note colours (its stylesheet's class names, which is what
// goes over the wire). Notes this page made before it used them carry a hex
// colour instead; those map to the nearest.
const NOTE_COLORS = ['note-yellow', 'note-mint', 'note-sky', 'note-rose', 'note-violet'];
const OLD_NOTE_COLORS = { '#ffd23f': 'note-yellow', '#3ddc97': 'note-mint', '#6d8bff': 'note-sky',
  '#ff5a5a': 'note-rose', '#f0a6ff': 'note-violet' };
function noteClass(n) {
  if (NOTE_COLORS.includes(n.color)) return n.color;
  return OLD_NOTE_COLORS[String(n.color || '').toLowerCase()] || 'note-yellow';
}

function placeNote(e) {
  const p = fbCoords(e);
  setNoteMode(false);
  const note = {
    id: uuid(), x: p.x, y: p.y,
    color: NOTE_COLORS[Math.floor(Math.random() * NOTE_COLORS.length)],
    text: '', author: myName(), created_at: 0, updated_at: 0,
  };
  notesData.push(note); renderNotes();
  sendC({ type: 'note_save', note });
  const rec = noteEls.get(note.id);
  if (rec) setTimeout(() => rec.ta.focus(), 0);
}

// Saves are debounced while typing, dragging or resizing. The timer sends the
// note as it is when it fires, which is the current copy in notesData.
const noteSaveTimers = {};
function scheduleNoteSave(id) {
  clearTimeout(noteSaveTimers[id]);
  noteSaveTimers[id] = setTimeout(() => {
    delete noteSaveTimers[id];
    const n = notesData.find((x) => x.id === id);
    if (n) { n.updated_at = 0; sendC({ type: 'note_save', note: n }); }
  }, 400);
}
function deleteNote(id) {
  clearTimeout(noteSaveTimers[id]);
  notesData = notesData.filter((x) => x.id !== id);
  renderNotes();
  sendC({ type: 'note_delete', id });
}

// The notes on the screen, kept by id and updated in place, so a note from
// the hub (anyone's save, our own echoed back) never takes away the text box
// you're typing in or the note you're dragging.
const noteEls = new Map();   // id → { el, ta, author, busy }

function renderNotes() {
  const fbW = canvas.width || 1, fbH = canvas.height || 1;
  const seen = new Set();
  for (const n of notesData) {
    seen.add(n.id);
    let rec = noteEls.get(n.id);
    if (!rec) { rec = buildNote(n.id); noteEls.set(n.id, rec); notesLayer.appendChild(rec.el); }
    // What you're in the middle of wins over the copy that just arrived.
    if (document.activeElement === rec.ta) n.text = rec.ta.value;
    else if (rec.ta.value !== (n.text || '')) rec.ta.value = n.text || '';
    if (rec.busy) { n.x = rec.local.x; n.y = rec.local.y; n.w = rec.local.w; n.h = rec.local.h; }
    rec.el.className = 'sticky-note ' + noteClass(n) + (rec.busy ? ' ' + rec.busy : '');
    rec.el.style.left = (n.x / fbW * 100) + '%';
    rec.el.style.top = (n.y / fbH * 100) + '%';
    rec.el.style.width = n.w > 0 ? n.w + 'px' : '';
    rec.el.style.height = n.h > 0 ? n.h + 'px' : '';
    rec.author.textContent = n.author || 'note';
  }
  for (const [id, rec] of noteEls) {
    if (!seen.has(id)) { rec.el.remove(); noteEls.delete(id); }
  }
  for (const b of document.querySelectorAll('.note-count')) {
    b.textContent = notesData.length;
    b.hidden = !notesData.length;
  }
  renderNotesList();
}

function buildNote(id) {
  const note = () => notesData.find((x) => x.id === id);
  const el = document.createElement('div');
  el.dataset.id = id;
  const head = document.createElement('div');
  head.className = 'note-head';
  head.title = 'Drag to move';
  const author = document.createElement('span');
  author.className = 'note-author';
  const del = document.createElement('button');
  del.className = 'note-del';
  del.title = 'Delete note';
  del.textContent = '✕';
  del.addEventListener('click', (e) => { e.stopPropagation(); deleteNote(id); });
  head.append(author, del);
  const ta = document.createElement('textarea');
  ta.placeholder = 'Write something…';
  ta.rows = 3;
  ta.addEventListener('input', () => { const n = note(); if (n) { n.text = ta.value; scheduleNoteSave(id); } });
  ta.addEventListener('blur', () => renderNotesList());
  const colors = document.createElement('div');
  colors.className = 'note-colors';
  for (const c of NOTE_COLORS) {
    const b = document.createElement('button');
    b.className = c;
    b.title = c.replace('note-', '');
    b.addEventListener('click', () => {
      const n = note(); if (!n) return;
      n.color = c; scheduleNoteSave(id); renderNotes();
    });
    colors.appendChild(b);
  }
  const grip = document.createElement('div');
  grip.className = 'note-resize';
  grip.title = 'Drag to resize';
  el.append(head, ta, colors, grip);
  const rec = { el, ta, author, busy: '', local: null };
  wireNoteGesture(rec, id, head, 'dragging');
  wireNoteGesture(rec, id, grip, 'resizing');
  return rec;
}

// Drag a note by its header, or resize it from the corner. Positions are in
// framebuffer pixels (so they land in the same place for everyone), sizes in
// CSS pixels; both are saved for everyone when you let go.
function wireNoteGesture(rec, id, handle, kind) {
  handle.addEventListener('pointerdown', (e) => {
    if (e.target.closest('.note-del')) return;
    const n = notesData.find((x) => x.id === id);
    if (!n) return;
    e.preventDefault();
    e.stopPropagation();
    try { handle.setPointerCapture(e.pointerId); } catch (_) {}
    const r = rec.el.getBoundingClientRect();
    const sx = e.clientX, sy = e.clientY, sw = r.width, sh = r.height;
    rec.busy = kind;
    rec.local = { x: n.x, y: n.y, w: n.w, h: n.h };
    rec.el.classList.add(kind);
    const move = (ev) => {
      const l = rec.local;
      if (kind === 'dragging') {
        const c = canvas.getBoundingClientRect();
        const W = canvas.width || 1, H = canvas.height || 1;
        l.x = Math.round(Math.max(0, Math.min(W - 1, (ev.clientX - c.left) * W / c.width)));
        l.y = Math.round(Math.max(0, Math.min(H - 1, (ev.clientY - c.top) * H / c.height)));
        rec.el.style.left = (l.x / W * 100) + '%';
        rec.el.style.top = (l.y / H * 100) + '%';
      } else {
        l.w = Math.round(Math.max(132, sw + (ev.clientX - sx)));
        l.h = Math.round(Math.max(92, sh + (ev.clientY - sy)));
        rec.el.style.width = l.w + 'px';
        rec.el.style.height = l.h + 'px';
      }
    };
    const up = () => {
      handle.removeEventListener('pointermove', move);
      handle.removeEventListener('pointerup', up);
      handle.removeEventListener('pointercancel', up);
      const cur = notesData.find((x) => x.id === id);
      if (cur) Object.assign(cur, rec.local);
      rec.busy = '';
      rec.el.classList.remove(kind);
      scheduleNoteSave(id);
    };
    handle.addEventListener('pointermove', move);
    handle.addEventListener('pointerup', up);
    handle.addEventListener('pointercancel', up);
  });
}

function renderNotesList() {
  const list = $('notesList');
  if (!notesData.length) {
    list.innerHTML = '<div class="chat-empty">No notes on this screen yet.<br>Press <b>N</b> and click to add one.</div>';
    return;
  }
  list.innerHTML = '';
  for (const n of notesData) {
    const item = document.createElement('div');
    item.className = 'note-item ' + noteClass(n);
    item.innerHTML = '<div class="who">' + esc(n.author || 'note') + '</div>' + esc(n.text || '(empty note)');
    item.addEventListener('click', () => { const rec = noteEls.get(n.id); if (rec) rec.ta.focus(); });
    list.appendChild(item);
  }
}

function setNoteMode(on) {
  if (on && !CollabModules.enabled('collab')) on = false; // the Collaboration module is off
  noteMode = on;
  if (on) setDrawMode(false);
  $('vbNote').classList.toggle('active', on);
  $('noteModeHint').hidden = !on;
  screenWrap.classList.toggle('note', on);
}

// ---------- Whiteboard strokes ----------

function normPt(e) {
  const r = annoCanvas.getBoundingClientRect();
  return [
    Math.max(0, Math.min(1, (e.clientX - r.left) / r.width)),
    Math.max(0, Math.min(1, (e.clientY - r.top) / r.height)),
  ];
}
function renderStrokes() {
  if (annoCanvas.width !== canvas.width || annoCanvas.height !== canvas.height) {
    annoCanvas.width = canvas.width; annoCanvas.height = canvas.height;
  }
  const W = annoCanvas.width, H = annoCanvas.height;
  annoCtx.clearRect(0, 0, W, H);
  annoCtx.lineJoin = annoCtx.lineCap = 'round';
  const draw = (s) => {
    if (!s || !s.points || !s.points.length) return;
    annoCtx.strokeStyle = s.color || '#ff5a5a';
    annoCtx.lineWidth = Math.max(1, (s.width || 0.004) * W);
    annoCtx.beginPath();
    annoCtx.moveTo(s.points[0][0] * W, s.points[0][1] * H);
    for (let i = 1; i < s.points.length; i++) annoCtx.lineTo(s.points[i][0] * W, s.points[i][1] * H);
    if (s.points.length === 1) annoCtx.lineTo(s.points[0][0] * W + 0.01, s.points[0][1] * H);
    annoCtx.stroke();
  };
  for (const s of strokesData) draw(s);
  draw(curStroke);
}
function setDrawMode(on) {
  if (on && !CollabModules.enabled('collab')) on = false; // the Collaboration module is off
  drawMode = on;
  if (on) setNoteMode(false);
  $('vbDraw').classList.toggle('active', on);
  $('drawTools').hidden = !on;
  screenWrap.classList.toggle('draw', on);
}
annoCanvas.addEventListener('pointerdown', (e) => {
  if (!drawMode) return;
  drawing = true;
  try { annoCanvas.setPointerCapture(e.pointerId); } catch (_) {}
  const r = annoCanvas.getBoundingClientRect();
  curStroke = { color: drawColor, width: drawWidthPx / Math.max(1, r.width), points: [normPt(e)] };
  renderStrokes(); e.preventDefault();
});
annoCanvas.addEventListener('pointermove', (e) => {
  if (!drawing || !curStroke) return;
  curStroke.points.push(normPt(e)); renderStrokes();
});
function finishStroke() {
  if (!drawing) return;
  drawing = false;
  if (curStroke && curStroke.points.length) {
    const stroke = { id: uuid(), color: curStroke.color, width: curStroke.width, points: curStroke.points, author: myName(), created_at: 0 };
    strokesData.push(stroke);
    sendC({ type: 'stroke_add', stroke });
  }
  curStroke = null; renderStrokes();
}
annoCanvas.addEventListener('pointerup', finishStroke);
annoCanvas.addEventListener('pointercancel', finishStroke);

// ---------- File transfer ----------

function setXfer(id, patch) {
  const cur = xfers.get(id) || { kind: '', name: '', total: 0, received: 0, done: false, ok: false, error: '' };
  xfers.set(id, Object.assign(cur, patch));
  renderXfers();
}
function finishTransfer(id, ok, error) {
  const x = xfers.get(id) || {};
  x.done = true; x.ok = ok; x.error = error || '';
  xfers.set(id, x);
  if (x.kind === 'download' && ok) {
    const b = dlBuffers.get(id);
    if (b) {
      const blob = new Blob(b.chunks);
      const a = document.createElement('a');
      a.href = URL.createObjectURL(blob); a.download = b.name || 'download';
      document.body.appendChild(a); a.click();
      setTimeout(() => { URL.revokeObjectURL(a.href); a.remove(); }, 1000);
      toast('Downloaded ' + (b.name || ''), 'success');
    }
  } else if (x.kind === 'upload' && ok) {
    toast('Uploaded ' + (x.name || ''), 'success');
  } else if (!ok) {
    toast('Transfer failed' + (error ? ': ' + error : ''), 'error');
  }
  dlBuffers.delete(id);
  renderXfers();
}
function renderXfers() {
  const wrap = $('ftXfers');
  if (!xfers.size) { wrap.innerHTML = ''; return; }
  wrap.innerHTML = '';
  for (const [, x] of [...xfers].reverse()) {
    const pct = x.total ? Math.min(100, Math.round(x.received * 100 / x.total)) : (x.done ? 100 : 0);
    const dir = x.kind === 'upload' ? '↑' : '↓';
    const st = x.done
      ? (x.ok ? (x.kind === 'download' ? 'Saved' : 'Sent') : 'Failed' + (x.error ? ': ' + x.error : ''))
      : pct + '%';
    const div = document.createElement('div');
    div.className = 'ft-xfer' + (x.done ? (x.ok ? ' done' : ' fail') : '');
    div.innerHTML = '<div class="ft-xfer-top"><span class="ft-xfer-name">' + dir + ' ' + esc(x.name) +
      '</span><span class="ft-xfer-status">' + esc(st) + '</span></div>' +
      '<div class="ft-bar"><div class="ft-bar-fill" style="width:' + pct + '%"></div></div>';
    wrap.appendChild(div);
  }
}
let ftPending = null; // a listing asked for before the collab channel was up
function ftList(path) {
  ftReqId = uuid();
  $('ftList').innerHTML = '<div class="ft-msg">Loading…</div>';
  if (!cReady) { ftPending = path || ''; return; } // sent once it's up
  sendC({ type: 'file_list_req', req_id: ftReqId, path: path || '' });
}
const FT_ICON_DIR = '<svg viewBox="0 0 24 24"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/></svg>';
const FT_ICON_FILE = '<svg viewBox="0 0 24 24"><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><path d="M14 2v6h6"/></svg>';
function renderFtList(path, entries, error) {
  ftPath = path; $('ftPath').value = path;
  const el = $('ftList');
  if (error) { el.innerHTML = '<div class="ft-msg ft-err">' + esc(error) + '</div>'; return; }
  if (!entries.length) { el.innerHTML = '<div class="ft-msg">Empty folder</div>'; return; }
  el.innerHTML = '';
  for (const ent of entries) {
    const row = document.createElement('div');
    row.className = 'ft-row' + (ent.is_dir ? ' is-dir' : '');
    row.innerHTML = '<span class="ft-icon">' + (ent.is_dir ? FT_ICON_DIR : FT_ICON_FILE) + '</span>' +
      '<span class="ft-name">' + esc(ent.name) + '</span>' +
      '<span class="ft-size">' + (ent.is_dir ? '' : fmtSize(ent.size)) + '</span>';
    if (ent.is_dir) row.addEventListener('click', () => ftList(ent.path));
    else row.addEventListener('click', () => ftDownload(ent.path, ent.name));
    el.appendChild(row);
  }
}
function ftParent(p) {
  if (!p) return '';
  const s = p.replace(/[\/\\]+$/, '');
  const i = Math.max(s.lastIndexOf('/'), s.lastIndexOf('\\'));
  if (i < 0) return '';
  if (i === 0) return s.slice(0, 1);
  if (s[i - 1] === ':') return s.slice(0, i + 1);
  return s.slice(0, i);
}
function ftDownload(path, name) {
  const id = uuid();
  setXfer(id, { kind: 'download', name: name || path, total: 0, received: 0, done: false, ok: false });
  sendC({ type: 'file_get', transfer_id: id, path });
}
async function ftUpload(file) {
  const id = uuid();
  const buf = new Uint8Array(await file.arrayBuffer());
  setXfer(id, { kind: 'upload', name: file.name, total: buf.length, received: 0, done: false, ok: false });
  sendC({ type: 'file_send_begin', transfer_id: id, dest_path: ftPath || '', name: file.name, size: buf.length });
  const CH = 64 * 1024;
  for (let i = 0; i < buf.length; i += CH) {
    const chunk = buf.subarray(i, i + CH);
    sendC({ type: 'file_send_chunk', transfer_id: id, data: bytesToB64(chunk) });
    setXfer(id, { received: Math.min(buf.length, i + CH) });
  }
  sendC({ type: 'file_send_end', transfer_id: id });
}

// ---------- Panel wiring ----------

function bumpUnread() {
  unread++;
  for (const id of ['collabBadge', 'chatBubbleBadge']) {
    const b = $(id); if (b) { b.textContent = unread; b.classList.add('show'); }
  }
}
function clearUnread() {
  unread = 0;
  for (const id of ['collabBadge', 'chatBubbleBadge']) {
    const b = $(id); if (b) b.classList.remove('show');
  }
}
let panelTab = 'chat';
function togglePanel(show) {
  const p = $('panel');
  const open = show === undefined ? p.classList.contains('hidden') : show;
  p.classList.toggle('hidden', !open);
  document.body.classList.toggle('panel-open', open);
  const cb = $('chatBubble'); if (cb) cb.classList.toggle('active', open);
  if (open) clearUnread();
  syncPanelButtons();
}
// Lit: Chat while the panel shows chat or notes, Files while it shows files.
function syncPanelButtons() {
  const open = !$('panel').classList.contains('hidden');
  $('vbCollab').classList.toggle('active', open && panelTab !== 'files' && panelTab !== 'term');
  $('vbFiles').classList.toggle('active', open && panelTab === 'files');
  $('vbTerm').classList.toggle('active', open && panelTab === 'term');
}
function activateTab(name) {
  panelTab = name;
  for (const t of document.querySelectorAll('.panel-head .tab')) t.classList.toggle('active', t.dataset.tab === name);
  $('paneChat').classList.toggle('hidden', name !== 'chat');
  $('paneNotes').classList.toggle('hidden', name !== 'notes');
  $('paneFiles').classList.toggle('hidden', name !== 'files');
  $('paneTerm').classList.toggle('hidden', name !== 'term');
  $('panel').classList.toggle('wide', name === 'term');
  // Files isn't one of the collab tabs: it has the panel to itself.
  $('panel').classList.toggle('files-mode', name === 'files');
  if (name === 'files' && !$('ftList').childElementCount) ftList('');
  if (name === 'term') termShow();
  syncPanelButtons();
  applyScale();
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

// This page's audio, while the host's sound is on. The port comes from the
// server's `features` message; the ticket from the login, when there is one.
let audioStream = null, audioPort = 0, webTicket = '';
let audioVolume = parseFloat(localStorage.getItem('collabvnc.audioVol') || '1');
if (!(audioVolume >= 0 && audioVolume <= 1)) audioVolume = 1;

function setAudioPort(port) {
  audioPort = port || 0;
  if (!audioPort) stopAudio();
  updateAudioUI();
}

function updateAudioUI() {
  const btn = $('vbAudio'), vol = $('vbAudioVol');
  btn.hidden = !audioPort;
  btn.classList.toggle('active', !!audioStream);
  btn.title = audioStream ? "Mute the host's sound" : "Hear the host's sound";
  vol.hidden = !audioStream;
  vol.value = String(Math.round(audioVolume * 100));
}

function startAudio() {
  stopAudio();
  if (!audioPort || !CollabModules.enabled('audio')) return;
  if (/^(localhost|127\.|\[?::1\]?$)/i.test(location.hostname)) {
    toast("This is the host itself: its sound would loop back into itself, so it isn't played here");
    return;
  }
  const a = new AudioStream('ws://' + location.hostname + ':' + audioPort, webTicket, {
    volume: audioVolume,
    log: (m) => console.log(m),
    onState: (st, why) => {
      if (a !== audioStream) return;
      if (st === 'error') {
        audioStream = null;
        toast("Couldn't play the host's sound: " + why, 'error');
      }
      updateAudioUI();
    },
  });
  audioStream = a;
  a.start();
  updateAudioUI();
}

function stopAudio() {
  const a = audioStream;
  audioStream = null;
  if (a) a.stop();
  updateAudioUI();
}

$('vbAudio').addEventListener('click', () => { if (audioStream) stopAudio(); else startAudio(); });
$('vbAudioVol').addEventListener('input', (e) => {
  audioVolume = Math.max(0, Math.min(1, e.target.value / 100));
  localStorage.setItem('collabvnc.audioVol', String(audioVolume));
  if (audioStream) audioStream.setVolume(audioVolume);
});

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

const PICTURE_IDS = { btn: 'vbPicture', pop: 'picturePop', range: 'pictureRange', label: 'pictureLabel', hint: 'pictureHint' };
picture.me = () => myName();
picture.send = (index) => sendC({ type: 'set_video_preset', index });
pictureInit();

// ---------- Terminal on the host (when the host allows commands) ----------
let term = null, termFit = null, termId = '', termAlive = false;
function setCommandsAllowed(on) {
  $('termTab').hidden = !on;
  $('vbTerm').hidden = !on;
  if (!on && panelTab === 'term') activateTab('chat');
}
function termShow() {
  if (!term) {
    if (typeof Terminal === 'undefined' || typeof FitAddon === 'undefined') { toast('The terminal could not load', 'error'); return; }
    term = new Terminal({
      fontFamily: '"Cascadia Mono", Consolas, Menlo, "DejaVu Sans Mono", monospace',
      fontSize: 13, cursorBlink: true, scrollback: 5000,
      theme: { background: '#0b0d10', foreground: '#e6e6e6', cursor: '#e6e6e6' },
    });
    termFit = new FitAddon.FitAddon();
    term.loadAddon(termFit);
    term.open($('termBox'));
    term.onData((d) => {
      if (!termAlive) { if (d === '\r') termStart(); return; }
      sendC({ type: 'term_input', term_id: termId, data: d });
    });
    term.onResize(({ cols, rows }) => { if (termAlive) sendC({ type: 'term_resize', term_id: termId, cols, rows }); });
    new ResizeObserver(() => { if (panelTab === 'term') { try { termFit.fit(); } catch (_) {} } }).observe($('termBox'));
    requestAnimationFrame(() => { try { termFit.fit(); } catch (_) {} termStart(); });
  } else {
    requestAnimationFrame(() => { try { termFit.fit(); } catch (_) {} });
  }
  setTimeout(() => term && term.focus(), 0);
}
function termStart() {
  if (termAlive) sendC({ type: 'term_close', term_id: termId });
  termId = 'term-' + Date.now().toString(36) + Math.random().toString(36).slice(2, 7);
  termAlive = true;
  term.reset();
  sendC({ type: 'term_open', term_id: termId, cols: term.cols, rows: term.rows });
}
$('termRestart').addEventListener('click', () => { if (term) { termStart(); term.focus(); } });
$('vbTerm').addEventListener('click', () => panelButton(() => panelTab === 'term', 'term'));
// Open the panel on a tab, or close it if it's already showing that one.
function panelButton(isMine, tab) {
  if (!$('panel').classList.contains('hidden') && isMine()) { togglePanel(false); return; }
  if (!isMine()) activateTab(tab);
  togglePanel(true);
}

$('vbCollab').addEventListener('click', () => panelButton(() => panelTab !== 'files', 'chat'));
$('vbFiles').addEventListener('click', () => panelButton(() => panelTab === 'files', 'files'));
$('panelClose').addEventListener('click', () => togglePanel(false));

// ---------- Settings: turn modules on or off (see /modules.js) ----------
let settingsPane = 'appearance';
// The host's MCP switch, from its Features (null until they arrive).
let hostMcp = { available: false, on: false, canSwitch: false };
function renderModules() {
  const host = cReady ? {
    label: 'this computer',
    modules: { mcp: hostMcp },
    set: (id, on) => { if (id === 'mcp') sendC({ type: 'set_mcp', on }); },
  } : null;
  CollabModules.renderList($('moduleList'), 'web', host);
}
function openSettings() {
  renderThemeGrid();
  renderModules();
  $('settingsWindow').style.translate = ''; // back to the middle
  $('settingsOverlay').hidden = false;
  if (settingsPane === 'appearance' && $('appearanceTab').hidden) settingsPane = 'modules';
  showSettingsPane(settingsPane);
  document.querySelector('.settings-nav [aria-selected="true"]').focus();
}
function showSettingsPane(name) {
  settingsPane = name;
  for (const t of document.querySelectorAll('.settings-nav [data-pane]')) {
    const on = t.dataset.pane === name;
    t.setAttribute('aria-selected', String(on));
    t.tabIndex = on ? 0 : -1;
  }
  for (const p of document.querySelectorAll('.settings-pane')) p.hidden = p.dataset.pane !== name;
}
function closeSettings() { $('settingsOverlay').hidden = true; }
$('vbSettings').addEventListener('click', openSettings);
$('settingsClose').addEventListener('click', closeSettings);
$('settingsOverlay').addEventListener('click', (e) => { if (e.target === $('settingsOverlay')) closeSettings(); });
$('settingsOverlay').addEventListener('keydown', (e) => {
  e.stopPropagation(); // never a key for the host
  if (e.key === 'Escape') { e.preventDefault(); closeSettings(); }
});
document.querySelector('.settings-nav').addEventListener('click', (e) => {
  const b = e.target.closest('[data-pane]');
  if (b) showSettingsPane(b.dataset.pane);
});
document.querySelector('.settings-nav').addEventListener('keydown', (e) => {
  if (!['ArrowDown', 'ArrowUp', 'ArrowLeft', 'ArrowRight'].includes(e.key)) return;
  const tabs = [...document.querySelectorAll('.settings-nav [data-pane]')].filter((t) => !t.hidden);
  const i = tabs.findIndex((t) => t.dataset.pane === settingsPane);
  const fwd = e.key === 'ArrowDown' || e.key === 'ArrowRight';
  const next = tabs[(i + (fwd ? 1 : tabs.length - 1)) % tabs.length];
  showSettingsPane(next.dataset.pane);
  next.focus();
  e.preventDefault();
});
// Drag the window by its title bar, kept on screen.
$('settingsTitlebar').addEventListener('pointerdown', (e) => {
  if (e.button !== 0 || e.target.closest('button')) return;
  const win = $('settingsWindow'), bar = $('settingsTitlebar');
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
// What switching a module does here, straight away. With Collaboration off the
// panel stays for the terminal; with the Terminal off it goes back to chat.
function panelOpen() { return !$('panel').classList.contains('hidden'); }
CollabModules.onChange((id, on) => {
  if (id === 'collab' && !on) {
    setNoteMode(false);
    setDrawMode(false);
    // The terminal and the files aren't Collaboration: their tabs stay.
    if (panelOpen() && panelTab !== 'term' && panelTab !== 'files') togglePanel(false);
  } else if (id === 'files' && !on && panelTab === 'files') {
    if (CollabModules.enabled('collab')) activateTab('chat');
    else togglePanel(false);
  } else if (id === 'audio') {
    if (!on) stopAudio();
    updateAudioUI();
  } else if (id === 'terminal' && !on && panelTab === 'term') {
    if (CollabModules.enabled('collab')) activateTab('chat');
    else togglePanel(false);
  }
});

// Mobile chat bubble: draggable launcher (tap toggles the collab panel).
(function () {
  const cb = document.getElementById('chatBubble');
  if (!cb) return;
  const SZ = 50;
  let x = parseFloat(localStorage.getItem('collabvnc.chatBubbleX'));
  let y = parseFloat(localStorage.getItem('collabvnc.chatBubbleY'));
  function clamp() {
    if (!isFinite(x)) x = window.innerWidth - SZ - 14;
    if (!isFinite(y)) y = window.innerHeight - SZ - 14;
    x = Math.max(4, Math.min(window.innerWidth - SZ, x));
    y = Math.max(4, Math.min(window.innerHeight - SZ, y));
  }
  function apply() { cb.style.left = x + 'px'; cb.style.top = y + 'px'; }
  clamp(); apply();
  let drag = false, moved = false, sx = 0, sy = 0, ox = 0, oy = 0, suppress = false;
  cb.addEventListener('pointerdown', (e) => {
    drag = true; moved = false; sx = e.clientX; sy = e.clientY; ox = x; oy = y;
    try { cb.setPointerCapture(e.pointerId); } catch (_) {}
    e.preventDefault();
  });
  cb.addEventListener('pointermove', (e) => {
    if (!drag) return;
    const dx = e.clientX - sx, dy = e.clientY - sy;
    if (Math.abs(dx) > 5 || Math.abs(dy) > 5) moved = true;
    x = ox + dx; y = oy + dy; clamp(); apply(); e.preventDefault();
  });
  function up(e) {
    if (!drag) return; drag = false;
    try { cb.releasePointerCapture(e.pointerId); } catch (_) {}
    suppress = true;
    if (moved) {
      localStorage.setItem('collabvnc.chatBubbleX', String(Math.round(x)));
      localStorage.setItem('collabvnc.chatBubbleY', String(Math.round(y)));
    } else { togglePanel(); }
    e.preventDefault();
  }
  cb.addEventListener('pointerup', up);
  cb.addEventListener('pointercancel', up);
  cb.addEventListener('click', (e) => { if (suppress) { suppress = false; e.preventDefault(); } });
  window.addEventListener('resize', () => { clamp(); apply(); });
})();
for (const tab of document.querySelectorAll('.panel-head .tab')) {
  tab.addEventListener('click', () => activateTab(tab.dataset.tab));
}

// The panel tabs' sliding pill (the same as the desktop app's workspace tabs).
// It rests on the open tab and glides to the hovered one. It's a copy of the
// tabs in --on-accent on an accent background, clipped to the pill's shape,
// so the text flips colour exactly at its edge.
(() => {
  const track = document.querySelector('.panel-head .tabs');
  const tabs = [...track.querySelectorAll('.tab')];
  const ink = document.createElement('div');
  ink.className = 'tabs-ink';
  ink.setAttribute('aria-hidden', 'true');
  ink.append(...tabs.map((t) => {
    const copy = document.createElement('span');
    copy.className = 'tab-copy';
    copy.innerHTML = t.innerHTML;
    for (const el of copy.querySelectorAll('[id]')) el.removeAttribute('id');
    return copy;
  }));
  track.appendChild(ink);

  const active = () => track.querySelector('.tab.active');
  function move(tab, animate = true) {
    if (!tab || !track.offsetWidth) return;   // the panel is closed
    // Edges snapped to device pixels: the track's background snaps to whole
    // pixels but a clip-path does not, so at a fractional position the pill's
    // flat top and bottom would be half-covered grey lines.
    const d = window.devicePixelRatio || 1;
    const snap = (v) => Math.round(v * d) / d;
    const r = ink.getBoundingClientRect(), t = tab.getBoundingClientRect();
    const top = snap(t.top) - r.top, left = snap(t.left) - r.left;
    const right = r.right - snap(t.right), bottom = r.bottom - snap(t.bottom);
    ink.classList.toggle('no-anim', !animate);
    if (!animate) void ink.offsetWidth;
    ink.style.clipPath = 'inset(' + top + 'px ' + right + 'px ' + bottom + 'px ' + left + 'px round 999px)';
    ink.style.opacity = '1';
    if (!animate) requestAnimationFrame(() => ink.classList.remove('no-anim'));
  }
  track.addEventListener('mouseover', (e) => {
    const tab = e.target.closest('.tab');
    if (tab) move(tab);
  });
  track.addEventListener('mouseleave', () => move(active()));
  for (const t of tabs) t.addEventListener('click', () => move(t));
  // Opening the panel (or fonts loading) sizes the track.
  new ResizeObserver(() => move(active(), false)).observe(track);
})();
$('chatForm').addEventListener('submit', submitChat);
$('nameInput').value = userName;
$('nameInput').addEventListener('change', () => {
  userName = $('nameInput').value.trim() || 'Guest';
  localStorage.setItem('collabvnc.name', userName);
  sendC({ type: 'hello', name: userName });
  renderChat();
});
$('vbNote').addEventListener('click', () => setNoteMode(!noteMode));
$('vbDraw').addEventListener('click', () => setDrawMode(!drawMode));
$('drawDoneBtn').addEventListener('click', () => setDrawMode(false));
// N and D, as in the desktop app, while the keyboard isn't going to the host
// (the screen doesn't have focus) or into a text box.
window.addEventListener('keydown', (e) => {
  const t = e.target;
  if (t === canvas || (t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.tagName === 'SELECT'))) return;
  if (e.ctrlKey || e.altKey || e.metaKey || e.shiftKey) return;
  if (e.key === 'Escape' && (noteMode || drawMode)) { setNoteMode(false); setDrawMode(false); }
  else if (e.key === 'n' || e.key === 'N') setNoteMode(!noteMode);
  else if (e.key === 'd' || e.key === 'D') setDrawMode(!drawMode);
  else return;
  e.preventDefault();
});
$('clearDrawBtn').addEventListener('click', () => { strokesData = []; renderStrokes(); sendC({ type: 'stroke_clear' }); });
for (const sw of document.querySelectorAll('.swatch')) {
  sw.addEventListener('click', () => {
    drawColor = sw.dataset.c;
    document.querySelectorAll('.swatch').forEach((x) => x.classList.remove('active'));
    sw.classList.add('active');
  });
}
$('drawWidth').addEventListener('input', (e) => { drawWidthPx = parseInt(e.target.value, 10) || 4; });
$('ftUp').addEventListener('click', () => ftList(ftParent(ftPath)));
$('ftGo').addEventListener('click', () => ftList($('ftPath').value.trim()));
$('ftPath').addEventListener('keydown', (e) => { if (e.key === 'Enter') ftList(e.target.value.trim()); });
$('ftFile').addEventListener('change', (e) => { const f = e.target.files && e.target.files[0]; e.target.value = ''; if (f) ftUpload(f); });

// ---------- View scaling (Fit / native / zoom) ----------

// `zoom` is CSS px per framebuffer pixel. The percentage shown and typed is per
// DEVICE pixel: 100% = one host pixel on one real screen pixel, so on a Retina
// display 100% is zoom 0.5. Counting CSS px drew a 1080p host twice its true
// size, stretched and blurry, at "100%".
let zoom = 1, fitMode = true;
const ZOOM_PCT_MIN = 10, ZOOM_PCT_MAX = 800;
function pxRatio() { return window.devicePixelRatio || 1; }
function zoomFromPct(pct) { return pct / 100 / pxRatio(); }
function viewPct() { return (fitMode ? currentScale() : zoom) * pxRatio() * 100; }

function applyScale() {
  if (fitMode) {
    document.body.classList.add('fit');
    // Scale to fill the stage (up OR down), preserving aspect ratio. CSS max-*
    // only shrinks, so a remote smaller than the display would never grow to
    // fill — compute the fit scale and size the canvas explicitly instead.
    const availW = stage.clientWidth, availH = stage.clientHeight;
    if (canvas.width && canvas.height && availW && availH) {
      const s = Math.min(availW / canvas.width, availH / canvas.height);
      canvas.style.width = Math.max(1, Math.floor(canvas.width * s)) + 'px';
      canvas.style.height = Math.max(1, Math.floor(canvas.height * s)) + 'px';
    } else {
      canvas.style.width = ''; canvas.style.height = '';
    }
  } else {
    document.body.classList.remove('fit');
    canvas.style.width = (canvas.width * zoom) + 'px';
    canvas.style.height = (canvas.height * zoom) + 'px';
  }
  // Lit while the view is fitted to the window; a manual zoom turns it off.
  document.getElementById('vbFit').classList.toggle('active', fitMode);
  // At exactly 100% each host pixel lands on one screen pixel: sample it
  // nearest-neighbour, so a half-pixel offset can't soften it.
  canvas.classList.toggle('pixel-exact', Math.abs(viewPct() - 100) < 0.2);
  updateLevel();
}
function currentScale() { return canvas.width ? canvas.clientWidth / canvas.width : 1; }
function updateLevel() {
  const pct = Math.round(viewPct());
  const el = document.getElementById('vbLevel');
  if (el && document.activeElement !== el) el.value = (isFinite(pct) ? pct : 100) + '%';
}
function setZoom(z) {
  fitMode = false;
  zoom = Math.max(zoomFromPct(ZOOM_PCT_MIN), Math.min(zoomFromPct(ZOOM_PCT_MAX), z));
  applyScale();
}
// Zoom to a percentage, keeping the middle of the view where it is.
function zoomToPct(pct) {
  const r = stage.getBoundingClientRect();
  zoomAtPoint(zoomFromPct(pct), r.left + r.width / 2, r.top + r.height / 2);
}
// The +/− buttons step to the next multiple of 25%.
function zoomStep(dir) {
  const pct = viewPct();
  zoomToPct(dir > 0 ? (Math.floor(pct / 25 + 1e-6) + 1) * 25
                    : Math.max(25, (Math.ceil(pct / 25 - 1e-6) - 1) * 25));
}
// Zoom to `z`, keeping the screen point (cx, cy) anchored under the fingers.
function zoomAtPoint(z, cx, cy) {
  const before = canvas.getBoundingClientRect();
  const fx = before.width ? (cx - before.left) / before.width : 0.5;
  const fy = before.height ? (cy - before.top) / before.height : 0.5;
  setZoom(z);
  const after = canvas.getBoundingClientRect();
  stage.scrollLeft += (after.left + fx * after.width) - cx;
  stage.scrollTop += (after.top + fy * after.height) - cy;
}

function setPanView(on) {
  panView = on;
  document.getElementById('vbPan').classList.toggle('active', on);
  canvas.style.cursor = on ? 'grab' : 'none';
  if (on) cursorEl.classList.add('hidden');
}
document.getElementById('vbPan').addEventListener('click', () => setPanView(!panView));

// Mouse mode toggle: the icon shows the CURRENT mode — a one-finger hand for
// native touch, a trackpad for trackpad mode.
const TP_ICON_TOUCH = '<svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" style="vertical-align:-3px"><path d="M10 9.5V5.5a1.5 1.5 0 0 1 3 0v5"/><path d="M13 10.5v-1a1.5 1.5 0 0 1 3 0v1"/><path d="M16 10.5a1.5 1.5 0 0 1 3 0V16a4 4 0 0 1-4 4h-2.2a4 4 0 0 1-2.9-1.2l-3.3-3.4a1.5 1.5 0 0 1 2.1-2.1l1.3 1.2"/></svg>';
const TP_ICON_TRACKPAD = '<svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" style="vertical-align:-3px"><rect x="3" y="4.5" width="18" height="15" rx="2"/><path d="M3 15.5h18M12 15.5v4"/></svg>';
function setMouseMode(tp, atStart = false) {
  trackpadMode = tp;
  const btn = document.getElementById('vbMouse');
  btn.classList.toggle('active', tp);
  btn.innerHTML = tp ? TP_ICON_TRACKPAD : TP_ICON_TOUCH;
  btn.title = tp
    ? 'Trackpad mode: drag = move cursor, tap = click, hold = right-click (tap to switch to touch)'
    : 'Touch mode: direct touch (tap to switch to trackpad)';
  if (atStart) return; // the trackpad cursor appears on the first touch
  try { localStorage.setItem(POINTER_KEY, tp ? 'trackpad' : 'touch'); } catch (_) {}
  if (tp) tpCenterCursor(); else cursorEl.classList.add('hidden');
}
document.getElementById('vbMouse').addEventListener('click', () => setMouseMode(!trackpadMode));
// Trackpad unless this browser chose touch (sets the icon too).
setMouseMode((() => { try { return localStorage.getItem(POINTER_KEY) !== 'touch'; } catch (_) { return true; } })(), true);

// Collapse / expand the control bar. Collapsed = a small round bubble that can
// be dragged anywhere; tapping it re-opens the full bar at the top.
const BAR_ICON_COLLAPSE = '<svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" style="vertical-align:-3px"><path d="M13 6l-6 6 6 6M19 6l-6 6 6 6"/></svg>';
const BAR_ICON_EXPAND = '<svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" style="vertical-align:-3px"><path d="M4 7h16M4 12h16M4 17h16"/></svg>';
const BUBBLE = 46;
const vbEl = document.getElementById('viewbar');
const vbCollapseBtn = document.getElementById('vbCollapse');
let barCollapsed = localStorage.getItem('collabvnc.barCollapsed') === '1';
let bubbleX = parseFloat(localStorage.getItem('collabvnc.bubbleX'));
let bubbleY = parseFloat(localStorage.getItem('collabvnc.bubbleY'));

function clampBubble() {
  if (!isFinite(bubbleX)) bubbleX = 12;   // collapse to the LEFT edge by default (matches the Tauri client)
  if (!isFinite(bubbleY)) bubbleY = 14;
  bubbleX = Math.max(4, Math.min(window.innerWidth - BUBBLE, bubbleX));
  bubbleY = Math.max(4, Math.min(window.innerHeight - BUBBLE, bubbleY));
}
function applyBubblePos() { vbEl.style.left = bubbleX + 'px'; vbEl.style.top = bubbleY + 'px'; }

function setBarCollapsed(c) {
  barCollapsed = c;
  localStorage.setItem('collabvnc.barCollapsed', c ? '1' : '0');
  vbEl.classList.toggle('collapsed', c);
  vbCollapseBtn.innerHTML = c ? BAR_ICON_EXPAND : BAR_ICON_COLLAPSE;
  vbCollapseBtn.title = c ? 'Drag to move · tap to open' : 'Collapse the bar';
  if (c) { clampBubble(); applyBubblePos(); }
  else { vbEl.style.left = ''; vbEl.style.top = ''; } // restore top-bar CSS
}

// Drag the bubble (only meaningful when collapsed); a no-move release = tap.
let bubDragging = false, bubMoved = false, bubSX = 0, bubSY = 0, bubOX = 0, bubOY = 0, bubSuppressClick = false;
vbEl.addEventListener('pointerdown', (e) => {
  if (!barCollapsed) return;            // expanded: let the buttons work normally
  bubDragging = true; bubMoved = false;
  bubSX = e.clientX; bubSY = e.clientY; bubOX = bubbleX; bubOY = bubbleY;
  try { vbEl.setPointerCapture(e.pointerId); } catch (_) {}
  e.preventDefault();
});
vbEl.addEventListener('pointermove', (e) => {
  if (!bubDragging) return;
  const dx = e.clientX - bubSX, dy = e.clientY - bubSY;
  if (Math.abs(dx) > 5 || Math.abs(dy) > 5) bubMoved = true;
  bubbleX = bubOX + dx; bubbleY = bubOY + dy;
  clampBubble(); applyBubblePos();
  e.preventDefault();
});
function bubbleUp(e) {
  if (!bubDragging) return;
  bubDragging = false;
  try { vbEl.releasePointerCapture(e.pointerId); } catch (_) {}
  bubSuppressClick = true; // the synthesized click must not re-toggle
  if (bubMoved) {
    localStorage.setItem('collabvnc.bubbleX', String(Math.round(bubbleX)));
    localStorage.setItem('collabvnc.bubbleY', String(Math.round(bubbleY)));
  } else {
    setBarCollapsed(false); // tap → expand
  }
  e.preventDefault();
}
vbEl.addEventListener('pointerup', bubbleUp);
vbEl.addEventListener('pointercancel', bubbleUp);

vbCollapseBtn.addEventListener('click', () => {
  if (bubSuppressClick) { bubSuppressClick = false; return; }
  if (!barCollapsed) setBarCollapsed(true); // expanded → collapse to a bubble
});
window.addEventListener('resize', () => { if (barCollapsed) { clampBubble(); applyBubblePos(); } });
setBarCollapsed(barCollapsed); // apply persisted state + set icon

// ---------- Docking the bar to any edge ----------
// Drag the grip and drop near an edge; the nearest edge lights up while you
// drag. A click without dragging steps to the next edge clockwise, and the
// arrow keys dock straight to that side. The choice is remembered.
const DOCK_EDGES = ['top', 'right', 'bottom', 'left'];
const DOCK_KEYS = { ArrowUp: 'top', ArrowRight: 'right', ArrowDown: 'bottom', ArrowLeft: 'left' };
const vbGrip = document.getElementById('vbGrip');
const dockHint = document.getElementById('dockHint');
let barDock = localStorage.getItem('collabvnc.barDock');
if (!DOCK_EDGES.includes(barDock)) barDock = 'top';

function setBarDock(edge) {
  barDock = edge;
  document.body.dataset.dock = edge;
  localStorage.setItem('collabvnc.barDock', edge);
  if (dmOpen) drawDeskmap(); // the map keeps clear of a bar along the top
}
// The edge closest to a point, relative to the window's size so a wide
// window doesn't favour top and bottom.
function nearestEdge(x, y) {
  const w = window.innerWidth || 1, h = window.innerHeight || 1;
  const d = { top: y / h, right: (w - x) / w, bottom: (h - y) / h, left: x / w };
  return DOCK_EDGES.reduce((a, b) => (d[b] < d[a] ? b : a));
}
function showDockHint(edge) {
  dockHint.classList.toggle('show', !!edge);
  for (const el of dockHint.children) el.classList.toggle('on', el.dataset.edge === edge);
}

let gripDrag = null, gripSuppressClick = false;
vbGrip.addEventListener('pointerdown', (e) => {
  gripDrag = { x: e.clientX, y: e.clientY, moved: false };
  try { vbGrip.setPointerCapture(e.pointerId); } catch (_) {}
  e.preventDefault();
});
vbGrip.addEventListener('pointermove', (e) => {
  if (!gripDrag) return;
  if (!gripDrag.moved && Math.hypot(e.clientX - gripDrag.x, e.clientY - gripDrag.y) > 6) gripDrag.moved = true;
  if (gripDrag.moved) showDockHint(nearestEdge(e.clientX, e.clientY));
  e.preventDefault();
});
function gripUp(e) {
  if (!gripDrag) return;
  const moved = gripDrag.moved;
  gripDrag = null;
  try { vbGrip.releasePointerCapture(e.pointerId); } catch (_) {}
  showDockHint(null);
  gripSuppressClick = true; // the click that follows is this same gesture
  if (e.type === 'pointercancel') return;
  if (moved) setBarDock(nearestEdge(e.clientX, e.clientY));
  else setBarDock(DOCK_EDGES[(DOCK_EDGES.indexOf(barDock) + 1) % DOCK_EDGES.length]);
}
vbGrip.addEventListener('pointerup', gripUp);
vbGrip.addEventListener('pointercancel', gripUp);
// Enter / Space on the focused grip arrive as a click with no pointer.
vbGrip.addEventListener('click', () => {
  if (gripSuppressClick) { gripSuppressClick = false; return; }
  setBarDock(DOCK_EDGES[(DOCK_EDGES.indexOf(barDock) + 1) % DOCK_EDGES.length]);
});
vbGrip.addEventListener('keydown', (e) => {
  const edge = DOCK_KEYS[e.key];
  if (!edge) return;
  setBarDock(edge);
  e.preventDefault();
  e.stopPropagation(); // not a key for the remote
});
document.body.dataset.dock = barDock; // the saved edge (setBarDock needs the map, declared below)
document.getElementById('vbFit').addEventListener('click', () => { fitMode = true; applyScale(); });
document.getElementById('vbNative').addEventListener('click', () => zoomToPct(100));
document.getElementById('vbIn').addEventListener('click', () => zoomStep(1));
document.getElementById('vbOut').addEventListener('click', () => zoomStep(-1));
// The zoom readout is also where a zoom is typed: click it, enter a percentage
// ("135" or "135%") and press Return. Up/Down nudge it by 1% (Shift: 10%);
// Escape or clicking away without a number puts the current zoom back.
(() => {
  const lvl = document.getElementById('vbLevel');
  const apply = () => {
    const pct = parseFloat(String(lvl.value).replace('%', '').replace(',', '.'));
    if (isFinite(pct) && pct > 0) zoomToPct(pct);
    lvl.value = Math.round(viewPct()) + '%';
  };
  lvl.addEventListener('focus', () => { lvl.value = String(Math.round(viewPct())); lvl.select(); });
  lvl.addEventListener('keydown', (e) => {
    e.stopPropagation();
    if (e.key === 'Enter') { e.preventDefault(); apply(); lvl.blur(); }
    else if (e.key === 'Escape') { e.preventDefault(); lvl.value = Math.round(viewPct()) + '%'; lvl.blur(); }
    else if (e.key === 'ArrowUp' || e.key === 'ArrowDown') {
      e.preventDefault();
      const step = (e.shiftKey ? 10 : 1) * (e.key === 'ArrowUp' ? 1 : -1);
      zoomToPct(Math.round(parseFloat(lvl.value) || viewPct()) + step);
      lvl.value = String(Math.round(viewPct()));
      lvl.select();
    }
  });
  lvl.addEventListener('blur', apply);
})();
window.addEventListener('resize', () => { if (fitMode) applyScale(); });

// ---------- Monitor selector ----------

const MON_ALL = 65535; // matches the server's UNIFIED sentinel

// The host's desktop geometry, from `hello` / `mons`: every display's rectangle
// on the virtual desktop, and the rectangle the framebuffer currently covers.
// Both are in desktop coordinates (the primary display sits at 0,0; others can
// be negative). Empty/null when the host can't report geometry.
let deskLayout = [];
let deskCap = null;
let monCount = 0, monCur = 0;

function applyMonitors(m) {
  monCount = m.mons | 0;
  monCur = m.mon | 0;
  deskLayout = (m.layout || []).map((a) => ({ x: a[0], y: a[1], w: a[2], h: a[3] }));
  deskCap = m.cap ? { x: m.cap[0], y: m.cap[1], w: m.cap[2], h: m.cap[3] } : null;
  setHostOs(m.os);
  setupMonitors(monCount, monCur);
  if (dmOpen) drawDeskmap();
}

function setupMonitors(count, current) {
  const sel = document.getElementById('vbMon');
  const wrap = document.getElementById('vbMonWrap');
  const sep = document.getElementById('vbMonSep');
  if (!sel || !wrap) return;
  // With only one display there are no options to show — hide the selector AND
  // its leading separator so the bar doesn't show two adjacent dividers.
  if (!count || count < 2) {
    wrap.classList.add('hidden');
    if (sep) sep.classList.add('hidden');
    return;
  }
  wrap.classList.remove('hidden');
  if (sep) sep.classList.remove('hidden');
  // Entire desktop first, then each individual display.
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
  sel.value = String(current);
}
document.getElementById('vbMon').addEventListener('change', (e) => {
  send({ t: 'mon', i: parseInt(e.target.value, 10) || 0 });
});

// ---------- On-screen keyboard (touch devices) ----------
// Focusing a hidden field summons the device's native keyboard; keystrokes are
// captured via `beforeinput` and forwarded to the remote as RFB key events.
const kbdInput = document.getElementById('kbdInput');
const kbdBtn = document.getElementById('vbKbd');
const KBD_SEED = ' ';

let kbdOn = false;

// Modifiers latch, so a multi-key hotkey doesn't need three hands. Shift, Ctrl
// and Alt are each in one of three states:
//   off    — not applied
//   armed  — wraps the NEXT keystroke only, then clears itself
//   locked — actually held down on the host until you turn it off, so Ctrl+C
//            then Ctrl+V, Shift+arrow selections and Ctrl+click all work
// Tap cycles off → armed → locked → off; press and hold jumps straight to
// locked. One state drives both the viewbar buttons and the on-screen keyboard.
const MOD_OFF = 0, MOD_ARMED = 1, MOD_LOCKED = 2;
const MOD_SHIFT = 0xffe1, MOD_CTRL = 0xffe3, MOD_ALT = 0xffe9;
// Pressed in this order and released in reverse.
const MOD_ORDER = [MOD_CTRL, MOD_ALT, MOD_SHIFT];
const MOD_HOLD_MS = 400;
const MOD_TITLE = 'Tap = next key only · tap again or press and hold = stays held';

let modState = {};  // keysym → MOD_OFF | MOD_ARMED | MOD_LOCKED
function modOf(sym) { return modState[sym] || MOD_OFF; }
function shiftOn() { return modOf(MOD_SHIFT) !== MOD_OFF; }

// Move one modifier to a new state, pressing or releasing it on the host as it
// enters or leaves the locked (held-down) state.
function setMod(sym, state) {
  const was = modOf(sym);
  if (was === state) return;
  if (state === MOD_LOCKED) send({ t: 'key', down: true, keysym: sym });
  else if (was === MOD_LOCKED) send({ t: 'key', down: false, keysym: sym });
  modState[sym] = state;
  updateModBtns();
}
function cycleMod(sym) {
  const st = modOf(sym);
  setMod(sym, st === MOD_OFF ? MOD_ARMED : st === MOD_ARMED ? MOD_LOCKED : MOD_OFF);
}
// The host released this modifier by some other route (the user tapped their
// physical Ctrl, say). Drop the latch without sending a second release, so the
// UI doesn't advertise a hold the host no longer has.
function forgetMod(sym) {
  if (modOf(sym) === MOD_OFF) return;
  modState[sym] = MOD_OFF;
  updateModBtns();
}
// Let go of everything still held. A locked modifier is a real key down on the
// host, so leaving the page — or coming back on a fresh socket after a drop —
// has to release it or the host is left with a stuck Ctrl.
function releaseMods() {
  for (const sym of MOD_ORDER) {
    if (modOf(sym) === MOD_LOCKED) send({ t: 'key', down: false, keysym: sym });
  }
  modState = {};
  updateModBtns();
}

// Send one keystroke wrapped in the armed modifiers — locked ones are already
// down, so they're neither re-pressed nor cleared.
function typeKeysym(sym) {
  const armed = MOD_ORDER.filter((m) => modOf(m) === MOD_ARMED);
  for (const m of armed) send({ t: 'key', down: true, keysym: m });
  send({ t: 'key', down: true, keysym: sym });
  send({ t: 'key', down: false, keysym: sym });
  for (let i = armed.length - 1; i >= 0; i--) send({ t: 'key', down: false, keysym: armed[i] });
  if (armed.length) {
    for (const m of armed) modState[m] = MOD_OFF;
    updateModBtns();
  }
}
function typeChar(ch) { const cp = ch.codePointAt(0); typeKeysym(cp <= 0xff ? cp : 0x01000000 + cp); }

// Reflect modifier state on every control that shows one (viewbar + on-screen
// keyboard), and follow the Shift state on the keyboard's letter keys.
function updateModBtns() {
  for (const b of document.querySelectorAll('[data-mod]')) {
    const st = modOf(parseInt(b.dataset.mod, 10));
    b.classList.toggle('active', st === MOD_ARMED);
    b.classList.toggle('locked', st === MOD_LOCKED);
    b.setAttribute('aria-pressed', st === MOD_OFF ? 'false' : 'true');
  }
  // Relabelling 26 keys rewrites text and forces a layout pass, so only do it
  // when the Shift state actually changed — not after every keystroke that
  // happened to consume an armed modifier.
  const shifted = shiftOn();
  if (shifted !== oskShiftShown) {
    oskShiftShown = shifted;
    for (const b of oskLetterEls) {
      b.textContent = shifted ? b.dataset.key.toUpperCase() : b.dataset.key.toLowerCase();
    }
  }
  // Keep the viewbar modifiers on screen while any of them is latched, even
  // with the keyboard closed — otherwise a held Ctrl has nowhere to be undone.
  document.body.classList.toggle('mods-on', MOD_ORDER.some((m) => modOf(m) !== MOD_OFF));
}

// Tap cycles the modifier; press and hold locks it immediately. pointerdown is
// preventDefault'd so arming one never steals focus or scrolls, and the release
// listener lives on the window so a finger that slides off the key — or a
// relabel that swaps the key's text — can't strand the gesture.
function modPress(e) {
  e.preventDefault();
  oskFlash(e);
  const sym = parseInt(e.currentTarget.dataset.mod, 10);
  let locked = false;
  const timer = setTimeout(() => { locked = true; setMod(sym, MOD_LOCKED); }, MOD_HOLD_MS);
  const up = () => {
    clearTimeout(timer);
    window.removeEventListener('pointerup', up);
    window.removeEventListener('pointercancel', up);
    if (!locked) cycleMod(sym);
  };
  window.addEventListener('pointerup', up);
  window.addEventListener('pointercancel', up);
}
for (const b of document.querySelectorAll('.mod-btn')) {
  b.title = MOD_TITLE;
  b.addEventListener('pointerdown', modPress);
}
// Closing the tab with a modifier locked would strand it down on the host.
// Best effort — a crashed tab can't send anything.
window.addEventListener('pagehide', releaseMods);

// beforeinput carries the exact typed text (incl. symbols/braces) and edit type
// — more reliable across mobile keyboards than diffing the field value.
kbdInput.addEventListener('beforeinput', (e) => {
  const t = e.inputType || '';
  if ((t === 'insertText' || t === 'insertReplacementText') && e.data) {
    for (const ch of e.data) { if (ch === '\n') typeKeysym(0xff0d); else typeChar(ch); }
  } else if (t === 'insertLineBreak' || t === 'insertParagraph') {
    typeKeysym(0xff0d);
  } else if (t.indexOf('delete') === 0) {
    typeKeysym(0xff08);
  }
  e.preventDefault();
  kbdInput.value = '';
});

// Hardware/special keys arrive as keydown (soft keyboards mostly don't fire it).
const KBD_SPECIAL = {
  Enter: 0xff0d, Backspace: 0xff08, Tab: 0xff09, Escape: 0xff1b, Delete: 0xffff,
  ArrowLeft: 0xff51, ArrowUp: 0xff52, ArrowRight: 0xff53, ArrowDown: 0xff54,
  Home: 0xff50, End: 0xff57, PageUp: 0xff55, PageDown: 0xff56,
};
kbdInput.addEventListener('keydown', (e) => {
  const sym = KBD_SPECIAL[e.key];
  if (sym) { typeKeysym(sym); e.preventDefault(); } // preventDefault avoids a duplicate input event
});
kbdInput.addEventListener('blur', () => {
  kbdOn = false;
  kbdBtn.classList.remove('active');
  document.body.classList.remove('kbd-on');
});

// Fullscreen toggle for the whole viewer (Fullscreen API; webkit-prefixed on
// older Safari). Note: iOS Safari on iPhone doesn't allow element fullscreen.
const fullBtn = document.getElementById('vbFull');
function fsElement() {
  return document.fullscreenElement || document.webkitFullscreenElement || null;
}
function toggleFullscreen() {
  if (fsElement()) {
    (document.exitFullscreen || document.webkitExitFullscreen || (() => {})).call(document);
  } else {
    const el = document.documentElement;
    (el.requestFullscreen || el.webkitRequestFullscreen || (() => {})).call(el);
  }
}
fullBtn.addEventListener('click', toggleFullscreen);
for (const ev of ['fullscreenchange', 'webkitfullscreenchange']) {
  document.addEventListener(ev, () => {
    const on = !!fsElement();
    fullBtn.classList.toggle('active', on);
    // Entering fullscreen: switch to fit so the remote screen scales up to fill
    // the whole display instead of staying at its previous zoom.
    // Entering fullscreen: fit so the screen fills the display. The stage hasn't
    // resized yet at this point, so re-apply on the next frame too.
    if (on) { fitMode = true; applyScale(); requestAnimationFrame(applyScale); }
  });
}

// Send Ctrl+Alt+Del to the host as a single chord (Ctrl+Alt held, Del tapped).
// A Mac has no Ctrl+Alt+Del: its nearest, Force Quit, is ⌘⌥Esc.
function sendCtrlAltDel() {
  const C = 0xffe3, A = 0xffe9, DEL = 0xffff, CMD = 0xffeb, ESC = 0xff1b;
  const seq = hostOs === 'macos'
    ? [[CMD, true], [A, true], [ESC, true], [ESC, false], [A, false], [CMD, false]]
    : [[C, true], [A, true], [DEL, true], [DEL, false], [A, false], [C, false]];
  for (const [keysym, down] of seq) send({ t: 'key', down, keysym });
}
document.getElementById('vbCad').addEventListener('click', sendCtrlAltDel);

// ---------- Mac host desktops (Spaces) ----------
// A Mac host steps between its desktops on ⌃← / ⌃→, Mission Control's default
// shortcuts. Viewers need a control for it: on a Mac viewer the local OS takes
// those keys (and the trackpad swipe) for its own desktops.
let hostOs = '';
function setHostOs(os) {
  hostOs = os || '';
  document.getElementById('vbDesk').classList.toggle('hidden', hostOs !== 'macos');
  const mac = hostOs === 'macos';
  document.getElementById('vbCadLabel').textContent = mac ? 'Force Quit' : 'Ctrl+Alt+Del';
  document.getElementById('vbCad').title = mac ? 'Open Force Quit on the host (⌘⌥Esc)' : 'Send Ctrl+Alt+Del to the host';
}
// dir: -1 = the desktop to the left, +1 = the one to the right.
function switchDesktop(dir) {
  if (hostOs !== 'macos') return;
  const C = 0xffe3, ARROW = dir < 0 ? 0xff51 : 0xff53;
  const seq = [[C, true], [ARROW, true], [ARROW, false], [C, false]];
  for (const [keysym, down] of seq) send({ t: 'key', down, keysym });
}
document.getElementById('vbDeskPrev').addEventListener('click', () => switchDesktop(-1));
document.getElementById('vbDeskNext').addEventListener('click', () => switchDesktop(1));

// ---------- In-page on-screen keyboard ----------
// A semi-transparent keyboard drawn OVER the content. Unlike the native
// keyboard it never resizes/scrolls the viewport. Keys go straight to the
// remote via the same typeKeysym/typeChar path (so armed Ctrl/Alt still work).
const oskEl = document.getElementById('osk');
let oskOn = false;
let oskLayer = 'abc';
// A bar docked to the bottom sits above the keyboard: tell the CSS how much
// of the window the keyboard covers, from the bottom edge up.
new ResizeObserver(() => {
  const covers = oskEl.offsetHeight ? window.innerHeight - oskEl.getBoundingClientRect().top : 0;
  document.body.style.setProperty('--osk-h', Math.max(0, covers) + 'px');
}).observe(oskEl);

// Cached key nodes, refreshed by buildOsk. Typing must not re-query the DOM.
let oskLetterEls = [];
let oskShiftShown = null;   // Shift state currently rendered on the letter keys

// Which key each finger is holding, so two-thumb typing highlights both and a
// finger lifting only clears its own key.
const oskDown = new Map();
function oskFlash(e) {
  const b = e.currentTarget;
  b.classList.add('pressed');
  oskDown.set(e.pointerId, b);
}
function oskUnflash(e) {
  const b = oskDown.get(e.pointerId);
  if (!b) return;
  b.classList.remove('pressed');
  oskDown.delete(e.pointerId);
}
window.addEventListener('pointerup', oskUnflash, true);
window.addEventListener('pointercancel', oskUnflash, true);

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

// Non-character keys → labels and X11 keysyms.
const OSK_SPECIAL = {
  Esc: 0xff1b, Tab: 0xff09, Bksp: 0xff08, Enter: 0xff0d,
  '←': 0xff51, '↑': 0xff52, '↓': 0xff54, '→': 0xff53,
};
const OSK_GLYPH = { Bksp: '⌫', Enter: '⏎', Shift: '⇧', Space: ' ' };
const UTIL_KEYS = new Set(['Esc', 'Tab', '←', '↑', '↓', '→']);

function buildOsk() {
  oskEl.innerHTML = '';
  for (const row of OSK_LAYERS[oskLayer]) {
    const r = document.createElement('div');
    r.className = 'osk-row';
    for (const key of row) {
      const b = document.createElement('button');
      b.className = 'osk-key';
      b.dataset.key = key;
      let label = key;
      if (key === 'Space') { b.classList.add('space'); label = ''; }
      else if (key === 'Bksp' || key === 'Enter') { b.classList.add('wide'); label = OSK_GLYPH[key]; }
      else if (key === 'Shift') { b.classList.add('wide', 'mod'); label = OSK_GLYPH.Shift; b.dataset.mod = MOD_SHIFT; }
      else if (key === '?123' || key === 'ABC') { b.classList.add('wide'); }
      else if (key === 'Ctrl') { b.classList.add('mod'); b.dataset.mod = MOD_CTRL; }
      else if (key === 'Alt') { b.classList.add('mod'); b.dataset.mod = MOD_ALT; }
      else if (UTIL_KEYS.has(key)) { b.classList.add('util'); }
      b.textContent = label;
      if (b.dataset.mod !== undefined) {
        b.title = MOD_TITLE;
        b.addEventListener('pointerdown', modPress);
      } else {
        b.addEventListener('pointerdown', oskPress);
      }
      r.appendChild(b);
    }
    oskEl.appendChild(r);
  }
  oskLetterEls = [...oskEl.querySelectorAll('.osk-key')]
    .filter((b) => /^[a-z]$/i.test(b.dataset.key || ''));
  oskShiftShown = null;   // fresh nodes: force one relabel
  oskDown.clear();        // the nodes those fingers were holding are gone
  updateModBtns(); // modifier highlighting + letter case on the fresh keys
}

function oskPress(e) {
  e.preventDefault(); // no focus steal, no scroll/zoom
  oskFlash(e);        // light the key on this frame, before any other work
  const key = e.currentTarget.dataset.key;
  if (key === '?123') { oskLayer = 'sym'; buildOsk(); return; }
  if (key === 'ABC') { oskLayer = 'abc'; buildOsk(); return; }
  if (key === 'Space') { typeChar(' '); return; }
  if (OSK_SPECIAL[key] !== undefined) { typeKeysym(OSK_SPECIAL[key]); return; }
  // Printable character; letters follow the Shift state.
  typeChar(shiftOn() && key.length === 1 ? key.toUpperCase() : key);
}

// The ⌨ button now toggles the in-page keyboard (no native keyboard).
kbdBtn.addEventListener('pointerdown', (e) => {
  e.preventDefault();
  oskOn = !oskOn;
  document.body.classList.toggle('osk-on', oskOn);
  kbdBtn.classList.toggle('active', oskOn);
  if (oskOn) { buildOsk(); }
  // Closing the keyboard drops every modifier, latched ones included, so you
  // can never walk away from it leaving Ctrl held down on the host.
  else { oskLayer = 'abc'; releaseMods(); }
});

// =====================================================================
// Desktop map — the host's whole screen arrangement, with your current view
// outlined inside it. Hold Ctrl+Alt+Shift to peek, or pin it with the Map button.
// Once you're zoomed into a wide, stacked or mismatched multi-monitor desktop
// there's no way to tell which corner you're looking at; this shows you, and
// dragging on the map moves the view there.
// =====================================================================

const dmEl = $('deskmap');
const dmCanvas = $('deskmapCanvas');
const dmCtx = dmCanvas.getContext('2d');
const dmSub = $('deskmapSub');
const dmTitle = $('deskmapTitle');
const dmHint = $('deskmapHint');
const dmBtn = $('vbMap');

let dmOpen = false;      // overlay visible
let dmPinned = false;    // opened by the button (stays until closed) vs. held
let dmRaf = 0;           // live-redraw handle
let dmScale = 1;         // desktop px → map px
let dmBounds = null;     // desktop bounding box currently drawn

// The framebuffer's rectangle on the desktop. Hosts that can't report geometry
// send none — then the framebuffer simply IS the whole desktop, which still
// gives a useful "where am I on this screen" map.
function capRect() {
  if (deskCap && deskCap.w > 0 && deskCap.h > 0) return deskCap;
  return { x: 0, y: 0, w: canvas.width, h: canvas.height };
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
function viewFb() {
  const c = canvas.getBoundingClientRect();
  const st = stage.getBoundingClientRect();
  if (!c.width || !c.height) return { x: 0, y: 0, w: canvas.width, h: canvas.height };
  const sx = canvas.width / c.width, sy = canvas.height / c.height;
  const x0 = Math.max(0, (st.left - c.left) * sx);
  const y0 = Math.max(0, (st.top - c.top) * sy);
  const x1 = Math.min(canvas.width, (st.right - c.left) * sx);
  const y1 = Math.min(canvas.height, (st.bottom - c.top) * sy);
  return { x: x0, y: y0, w: Math.max(1, x1 - x0), h: Math.max(1, y1 - y0) };
}

// Framebuffer point → desktop point, via the captured rectangle.
function fbToDesk(fx, fy) {
  const cap = capRect();
  return {
    x: cap.x + (canvas.width ? fx / canvas.width : 0) * cap.w,
    y: cap.y + (canvas.height ? fy / canvas.height : 0) * cap.h,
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
  const b = deskBounds();
  dmBounds = b;
  // Fit the desktop's aspect into the available space; never so small that the
  // labels stop being readable.
  // Keep the card below the view bar, which now draws over this overlay and
  // wraps to two rows on a phone — measure it rather than guessing a constant.
  const vb = vbEl.getBoundingClientRect();
  const barOnTop = !vbEl.classList.contains('collapsed') && barDock === 'top';
  const topPad = Math.max(20, (barOnTop ? vb.bottom : 20) + 12);
  dmEl.style.paddingTop = topPad + 'px';
  const availW = Math.min(window.innerWidth - 80, 900);
  const availH = Math.min(window.innerHeight - topPad - 130, 620);
  dmScale = Math.max(0.02, Math.min(availW / b.w, availH / b.h));
  const cw = Math.max(160, Math.round(b.w * dmScale));
  const ch = Math.max(100, Math.round(b.h * dmScale));
  const dpr = window.devicePixelRatio || 1;
  if (dmCanvas.width !== Math.round(cw * dpr) || dmCanvas.height !== Math.round(ch * dpr)) {
    dmCanvas.width = Math.round(cw * dpr);
    dmCanvas.height = Math.round(ch * dpr);
  }
  dmCanvas.style.width = cw + 'px';
  dmCanvas.style.height = ch + 'px';
  const c = dmCtx;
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
  if (canvas.width && canvas.height) {
    try {
      c.drawImage(canvas, 0, 0, canvas.width, canvas.height, capX, capY, capW, capH);
    } catch (_) { /* canvas not painted yet */ }
  }
  c.restore();

  // 3. Veil everything that isn't in view, so the viewport reads at a glance.
  const v = viewFb();
  const vTL = fbToDesk(v.x, v.y), vBR = fbToDesk(v.x + v.w, v.y + v.h);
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
    c.font = '600 11px "Segoe UI", system-ui, sans-serif';
    c.fillStyle = isShared ? themeRgba('text', 0.92) : themeRgba('text-dim', 0.75);
    c.fillText(r.w + ' × ' + r.h, x + w / 2, y + h / 2 - (h > 52 ? 8 : 0));
    if (h > 52) {
      c.font = '11px "Segoe UI", system-ui, sans-serif';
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
  dmTitle.textContent = 'Host desktop ' + b.w + ' × ' + b.h;
  const pct = Math.round((v.w * v.h) / Math.max(1, canvas.width * canvas.height) * 100);
  const sharing = monCur === MON_ALL
    ? 'entire desktop'
    : (monCount > 1 ? 'display ' + (monCur + 1) + ' only' : 'the screen');
  dmSub.textContent = 'sharing ' + sharing + ' · you see ' + Math.min(100, pct) + '% of it';
}

// Scroll the stage so (fx, fy) in framebuffer pixels sits in the middle.
function centerOnFb(fx, fy) {
  const c = canvas.getBoundingClientRect();
  const st = stage.getBoundingClientRect();
  if (!c.width) return;
  const sc = c.width / canvas.width;
  stage.scrollLeft += (c.left - st.left) + fx * sc - stage.clientWidth / 2;
  stage.scrollTop += (c.top - st.top) + fy * sc - stage.clientHeight / 2;
}

// Drag anywhere on the map to bring that part of the desktop into view.
function dmSeek(ev) {
  if (!dmBounds) return;
  const d = dmDeskAt(ev);
  const cap = capRect();
  const fx = ((d.x - cap.x) / cap.w) * canvas.width;
  const fy = ((d.y - cap.y) / cap.h) * canvas.height;
  centerOnFb(Math.max(0, Math.min(canvas.width, fx)), Math.max(0, Math.min(canvas.height, fy)));
  drawDeskmap();
}
// Map point → desktop coordinates.
function dmDeskAt(ev) {
  const r = dmCanvas.getBoundingClientRect();
  return {
    x: dmBounds.x + (ev.clientX - r.left) / dmScale,
    y: dmBounds.y + (ev.clientY - r.top) / dmScale,
  };
}

// A tap is "take me there": zoom to the display you tapped and centre it, or
// back out to the whole desktop when you tap the empty space around them. This
// is the gesture that matters on a multi-monitor host — the default view fits
// the entire desktop on screen, so there is nothing for a drag to pan until
// you're actually zoomed into something.
function dmGoTo(ev) {
  if (!dmBounds) return;
  const d = dmDeskAt(ev);
  const hit = deskRects().find((m) => d.x >= m.x && d.x < m.x + m.w && d.y >= m.y && d.y < m.y + m.h);
  if (!hit) { fitMode = true; applyScale(); drawDeskmap(); return; }
  // Display rectangle → framebuffer pixels, then zoom so it fills the stage.
  const cap = capRect();
  const sx = canvas.width / cap.w, sy = canvas.height / cap.h;
  const fx = (hit.x - cap.x) * sx, fy = (hit.y - cap.y) * sy;
  const fw = Math.max(1, hit.w * sx), fh = Math.max(1, hit.h * sy);
  // Fill the stage rather than fit inside it: a portrait display fitted into a
  // landscape window lands on exactly the whole-desktop scale, so "go to
  // display 2" would change nothing. Filling shows one axis end to end at the
  // largest readable scale and leaves the other to pan.
  const fill = Math.max(stage.clientWidth / fw, stage.clientHeight / fh);
  if (isFinite(fill) && fill > 0) setZoom(fill);
  centerOnFb(fx + fw / 2, fy + fh / 2);
  drawDeskmap();
}

// Scale at which the whole framebuffer fits the stage — the floor the view
// snaps back to, and the same number applyScale() uses in fit mode.
function fitScaleOf() {
  const availW = stage.clientWidth, availH = stage.clientHeight;
  if (!canvas.width || !canvas.height || !availW || !availH) return 1;
  return Math.min(availW / canvas.width, availH / canvas.height);
}

// Viewport size in framebuffer pixels at the current scale. Unlike viewFb this
// isn't clipped to the canvas edges, so it stays stable for zoom arithmetic.
function viewSizeFb() {
  const sc = canvas.width ? canvas.clientWidth / canvas.width : 1;
  return { w: stage.clientWidth / sc, h: stage.clientHeight / sc };
}

// Resize the viewable area from inside the map, so you never have to close it,
// reach for the zoom buttons and come back. `factor` > 1 makes the view tighter
// (the rectangle on the map shrinks); the desktop point under the cursor keeps
// its place inside the rectangle, so scrolling over a spot closes in on it.
function dmZoomBy(ev, factor) {
  if (!dmBounds) return;
  const d = dmDeskAt(ev);
  const cap = capRect();
  const fx = ((d.x - cap.x) / cap.w) * canvas.width;
  const fy = ((d.y - cap.y) / cap.h) * canvas.height;
  const before = viewFb();
  // Where that point sits inside the current viewport, 0..1. A point outside
  // clamps to the nearest edge, so scrolling over a display you can't see yet
  // pulls the view towards it instead of leaping.
  const rx = Math.max(0, Math.min(1, (fx - before.x) / Math.max(1, before.w)));
  const ry = Math.max(0, Math.min(1, (fy - before.y) / Math.max(1, before.h)));
  const cur = fitMode ? currentScale() : zoom;
  const next = cur * factor;
  // Zooming all the way out lands back on the whole desktop rather than
  // stranding the view at some arbitrary sub-fit scale.
  if (next <= fitScaleOf() * 1.001) {
    fitMode = true;
    applyScale();
    drawDeskmap();
    return;
  }
  setZoom(next);
  const after = viewSizeFb();
  centerOnFb(fx + (0.5 - rx) * after.w, fy + (0.5 - ry) * after.h);
  drawDeskmap();
}

dmCanvas.addEventListener('wheel', (e) => {
  e.preventDefault(); // never let it scroll the stage underneath
  // The step scales with the delta, so a trackpad pinch or glide resizes
  // smoothly while a mouse notch still takes a clear step.
  dmZoomBy(e, wheelZoomFactor(wheelPx(e) * (e.ctrlKey ? 1 : 0.6)));
}, { passive: false });

// Pointer bookkeeping: one finger drags, two pinch to resize.
const dmPts = new Map();
let dmPinch = 0;
let dmDownX = 0, dmDownY = 0, dmDragged = false;
var dmTouch = null; // set below; `var` so the handlers above can read it early
const dmSpread = () => {
  const [a, b] = [...dmPts.values()];
  return Math.hypot(a.x - b.x, a.y - b.y);
};
const dmMid = () => {
  const [a, b] = [...dmPts.values()];
  return { clientX: (a.x + b.x) / 2, clientY: (a.y + b.y) / 2 };
};

dmCanvas.addEventListener('pointerdown', (e) => {
  if (dmTouch) return; // a touch pinch owns this gesture
  e.preventDefault();
  try { dmCanvas.setPointerCapture(e.pointerId); } catch (_) {}
  dmPts.set(e.pointerId, { x: e.clientX, y: e.clientY });
  if (dmPts.size === 2) {
    dmPinch = dmSpread();
    dmDragged = true; // a pinch must never be mistaken for a tap
  } else {
    dmDownX = e.clientX; dmDownY = e.clientY; dmDragged = false;
  }
});
dmCanvas.addEventListener('pointermove', (e) => {
  if (dmTouch) return; // a touch pinch owns this gesture
  if (dmPts.has(e.pointerId)) dmPts.set(e.pointerId, { x: e.clientX, y: e.clientY });
  if (dmPts.size >= 2) {
    const d = dmSpread();
    if (dmPinch > 0 && d > 0 && Math.abs(d / dmPinch - 1) > 0.01) {
      dmZoomBy(dmMid(), d / dmPinch);
      dmPinch = d;
    }
    return; // pinching, not panning
  }
  if (!e.buttons) return;
  // A few pixels of slop so a tap with a shaky finger isn't read as a drag.
  if (!dmDragged && Math.abs(e.clientX - dmDownX) + Math.abs(e.clientY - dmDownY) < 6) return;
  dmDragged = true;
  dmSeek(e);
});
function dmPointerEnd(e) {
  if (dmTouch) return; // a touch pinch owns this gesture
  const wasPinching = dmPts.size >= 2;
  dmPts.delete(e.pointerId);
  if (dmPts.size < 2) dmPinch = 0;
  if (e.type === 'pointerup' && !wasPinching && !dmDragged) dmGoTo(e);
}
dmCanvas.addEventListener('pointerup', dmPointerEnd);
dmCanvas.addEventListener('pointercancel', dmPointerEnd);

// Pinch runs on TOUCH events, not pointer events. The canvas pinch further up
// this file is built the same way for the same reason: on a phone a two-finger
// pointer sequence doesn't arrive intact — the pointer path only ever sees one
// finger, so a pointer-based pinch silently never fires. Touch events carry the
// whole gesture in `e.touches`, and `fingerDist`/`touchMid` above already do
// the arithmetic. The pointer handlers stay for mouse and stylus.
// dmTouch ('pinch' while two fingers are on the map) is declared with the
// other gesture state above.
const DM_PINCH_SLOP = 6;            // px of spread change before we act, so a
                                    // two-finger hold doesn't jitter the zoom
dmCanvas.addEventListener('touchstart', (e) => {
  if (e.touches.length < 2) return; // one finger stays on the pointer path
  e.preventDefault();
  dmTouch = 'pinch';
  dmPinch = fingerDist(e);
  // Take the pointer path out of play for the rest of this gesture, and make
  // sure lifting the fingers can't be mistaken for a tap.
  dmPts.clear();
  dmDragged = true;
}, { passive: false });

dmCanvas.addEventListener('touchmove', (e) => {
  if (dmTouch !== 'pinch') return;
  e.preventDefault();
  if (e.touches.length < 2) return;
  const d = fingerDist(e);
  if (dmPinch > 0 && d > 0 && Math.abs(d - dmPinch) > DM_PINCH_SLOP) {
    const m = touchMid(e);
    dmZoomBy({ clientX: m.x, clientY: m.y }, d / dmPinch);
    dmPinch = d;
  }
}, { passive: false });

function dmTouchEnd(e) {
  if (dmTouch === 'pinch' && e.touches.length < 2) { dmTouch = null; dmPinch = 0; }
}
dmCanvas.addEventListener('touchend', dmTouchEnd);
dmCanvas.addEventListener('touchcancel', dmTouchEnd);
// Clicking the backdrop closes a pinned map.
dmEl.addEventListener('pointerdown', (e) => { if (e.target === dmEl) hideDeskmap(); });

function dmTick() {
  if (!dmOpen) return;
  drawDeskmap();
  dmRaf = requestAnimationFrame(dmTick);
}
function showDeskmap(pinned) {
  dmPinned = dmPinned || !!pinned;
  if (!dmOpen) {
    dmOpen = true;
    dmEl.classList.remove('hidden');
    dmEl.setAttribute('aria-hidden', 'false');
    dmRaf = requestAnimationFrame(dmTick);
  }
  dmHint.innerHTML = dmPinned
    ? 'Tap a display to go there · scroll or pinch to resize · drag to pan · <b>Esc</b> to close'
    : 'Tap a display to go there · scroll or pinch to resize · drag to pan';
  dmBtn.classList.toggle('active', dmPinned);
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
  cancelAnimationFrame(dmRaf);
  dmEl.classList.add('hidden');
  dmEl.setAttribute('aria-hidden', 'true');
  dmBtn.classList.remove('active');
}
dmBtn.title = "Desktop map — where your view sits on the host's screens (hold " + PEEK_CHORD + ')';
dmBtn.addEventListener('click', () => { if (dmPinned) hideDeskmap(); else showDeskmap(true); });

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
// These listeners sit on the window, not the canvas, so the chord works
// wherever focus is, and nothing is preventDefault'd — modifier keys have no
// browser default to suppress, and the host should still see them.
window.addEventListener('keydown', (e) => {
  const t = e.target;
  if (t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA')) return; // typing, not navigating
  if (dmIsPeekChord(e)) { showDeskmap(false); return; }
  if (!dmOpen) return;
  if (e.key === 'Escape') hideDeskmap();
  else if (!dmPinned) hideDeskmap(); // a real chord for the host, not a peek
}, true);
window.addEventListener('keyup', (e) => {
  if (!dmPinned && dmIsPeekMod(e)) hideDeskmap();
}, true);
window.addEventListener('blur', () => { if (!dmPinned) hideDeskmap(); });

document.body.classList.add('fit');
applyScale();

// The password form (wired at the end: `$` is declared further down).
function wireLogin() {
  $('loginForm').addEventListener('submit', async (e) => {
    e.preventDefault();
    const pw = $('loginPw').value;
    if (!pw || !loginAsk) return;
    $('loginPw').disabled = true;
    $('loginGo').disabled = true;
    $('loginErr').textContent = 'Checking…';
    const key = await pbkdf2(pw, hexBytes(loginAsk.salt), loginAsk.iterations);
    loginKey = key; loginSalt = loginAsk.salt;
    try { sessionStorage.setItem(keyStoreName(loginSalt), bytesHex(key)); } catch (_) {}
    $('loginPw').value = '';
    const waiting = keyWaiters; keyWaiters = [];
    for (const w of waiting) w(key);
  });
}
wireLogin();
connectCollab();
