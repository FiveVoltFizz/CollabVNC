// CollabVNC website. Scroll position drives everything: each .scene is taller than
// the window, its .stick stays put, and progress 0..1 through it sets the picture.
{
const $ = (q, el = document) => el.querySelector(q), $$ = (q, el = document) => [...el.querySelectorAll(q)];
const clamp = (v, a = 0, b = 1) => Math.min(b, Math.max(a, v)), mix = (a, b, t) => a + (b - a) * t;
const ease = (t) => t * t * (3 - 2 * t), part = (v, a, b) => ease(clamp((v - a) / (b - a)));
const wide = matchMedia('(min-width: 901px) and (min-height: 560px)'), calm = matchMedia('(prefers-reduced-motion: reduce)');
const flowing = () => document.documentElement.classList.contains('flow');
const bar = 60, scenes = $$('.scene').map((el) => ({ el, n: +el.dataset.steps, p: 0 }));
scenes.forEach((s) => s.el.style.setProperty('--n', s.n));
const progress = (el) => { const r = el.getBoundingClientRect(); return clamp((bar - r.top) / (r.height - innerHeight + bar)); };
const goTo = (el, t) => { const r = el.getBoundingClientRect(); scrollTo({ top: scrollY + r.top - bar + (r.height - innerHeight + bar) * t, behavior: 'smooth' }); };

// ---- The first screenshot grows to the full width ----
const grow = $('.grow');
function hero() {
  const t = flowing() ? ease(clamp((innerHeight - grow.offsetTop + scrollY) / (innerHeight * .95) )) : 1;
  const k = flowing() ? mix(1 - 2 * grow.parentNode.firstElementChild.offsetLeft / innerWidth, 1, t) : 1;
  grow.style.transform = k < 1 ? `scale(${k})` : '';
  grow.style.setProperty('--r', (1 - t) * 14 + 'px');
}

// ---- One machine, everyone on it ----
const net = $('.net'), wires = $('svg', net), host = $('.host img'), clients = $$('.cl'), says = $$('.say p');
let lines = [];
function wire() {
  const o = net.getBoundingClientRect(), box = (el) => { let x = 0, y = 0, e = el; while (e !== net) { x += e.offsetLeft; y += e.offsetTop; e = e.offsetParent; } return { x, y, w: el.offsetWidth, h: el.offsetHeight }; };
  const h = box(host);
  wires.setAttribute('viewBox', `0 0 ${o.width} ${net.offsetHeight}`);
  wires.innerHTML = clients.map((c, i) => {
    const b = box($('img', c)); let d;
    if (flowing()) {
      const left = b.x < h.x, x1 = left ? b.x + b.w : b.x, x2 = left ? h.x : h.x + h.w, y1 = b.y + b.h / 2, y2 = h.y + h.h * (i % 2 ? .68 : .32), m = (x1 + x2) / 2;
      d = `M${x1} ${y1}C${m} ${y1} ${m} ${y2} ${x2} ${y2}`;
    } else { // Stacked: both rows are fed from the machine above, the lower one down the middle.
      const x1 = b.x + b.w / 2, y0 = host.parentNode.offsetTop + host.parentNode.offsetHeight + 4, mid = o.width / 2;
      const top = i < 2 ? y0 : b.y - 44; // the lower pair runs down the gap between the cards
      d = `M${x1} ${b.y}C${x1} ${(b.y + top) / 2} ${mid} ${(b.y + top) / 2} ${mid} ${top}V${y0}`;
    }
    return `<path class="line" pathLength="1" d="${d}"/><path class="run" d="${d}"/>`;
  }).join('');
  lines = clients.map((c, i) => $$('path', wires).slice(i * 2, i * 2 + 2));
}
function share(p) {
  const v = p * 5.6;
  clients.forEach((c, i) => {
    const a = part(v, i + .55, i + 1), b = part(v, i + .75, i + 1.25), left = i < 2;
    c.style.opacity = a; c.style.transform = `translateX(${(1 - a) * (left ? -60 : 60)}px)`;
    lines[i][0].style.strokeDasharray = `${b} 1`; lines[i][1].style.opacity = part(v, i + 1.15, i + 1.35);
  });
  host.parentNode.style.transform = `scale(${mix(1.16, 1, part(v, 0, 1))})`;
  const at = clamp(Math.floor(v + .25), 0, 5); says.forEach((s, i) => s.classList.toggle('on', i === at));
}

// ---- Features: one window, and a camera that moves over it ----
const items = $$('.reel article').map((el) => ({ el, txt: $('.txt', el), pic: $('.pic', el), img: $('img', el), cam: el.dataset.cam.split(',').map(Number), src: $('img', el).getAttribute('src') }));
const names = $$('.names button'), featureScene = scenes.find((s) => s.el.id === 'features');
function aim(img, box, [z, x, y]) {
  const W = box.clientWidth, H = box.clientHeight, k = Math.max(W / 2880, H / 1460) * z, w = 2880 * k, h = 1460 * k;
  img.style.width = '2880px'; img.style.height = '1460px';
  img.style.transform = `translate(${clamp(W / 2 - x * w, W - w, 0)}px,${clamp(H / 2 - y * h, H - h, 0)}px) scale(${k})`;
}
function features(p) {
  const n = items.length, v = Math.min(p * n, n - .001), i = Math.floor(v), f = i < n - 1 ? part(v - i, .62, 1) : 0;
  const a = items[i], b = items[i + 1], cam = b ? a.cam.map((c, j) => mix(c, b.cam[j], f)) : a.cam;
  items.forEach((it, j) => it.el.classList.toggle('near', j === i || (j === i + 1 && f > 0)));
  aim(a.img, a.pic, cam); a.pic.style.opacity = 1;
  if (b) { aim(b.img, b.pic, cam); b.pic.style.opacity = a.src === b.src ? 1 : part(f, .25, .75); }
  const text = (it, o, y) => { it.txt.style.opacity = o; it.txt.style.transform = `translateY(calc(-50% + ${y}px))`; };
  text(a, 1 - part(f, 0, .45), -f * 70); if (b) text(b, part(f, .55, 1), (1 - f) * 70);
  names.forEach((m, j) => { m.style.setProperty('--f', clamp(v - j)); m.classList.toggle('on', j === (f > .5 ? i + 1 : i)); });
}
names.forEach((b, i) => b.addEventListener('click', () => goTo(featureScene.el, (i + .3) / items.length)));

// ---- How data moves ----
const ends = $$('.client'), svg = $('#paths'), dataScene = scenes.find((s) => s.el.id === 'data');
const picks = ends.map((c, i) => { const b = document.createElement('button'); b.textContent = c.getAttribute('aria-label'); b.addEventListener('click', () => pick(i)); $('.picks').append(b); return b; });
let chosen = -1;
function pick(i) {
  if (i === chosen) return; chosen = i;
  const c = ends[i], ports = c.dataset.ports.split(' ');
  [ends, picks].forEach((l) => l.forEach((x, j) => x.setAttribute('aria-pressed', j === i)));
  $$('[data-p]', svg).forEach((x) => x.classList.toggle('on', ports.includes(x.dataset.p)));
  $$('.lines [data-c]', svg).forEach((x) => x.classList.toggle('on', x.dataset.c === c.dataset.c));
  $('#pathText').textContent = c.dataset.text;
}
ends.forEach((c, i) => {
  const go = () => flowing() ? goTo(dataScene.el, (i + .5) / ends.length) : pick(i);
  c.addEventListener('click', go);
  c.addEventListener('keydown', (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); go(); } });
});

// ---- Loop: follow the scroll position with a little weight ----
const draw = { share, features, data: (p) => pick(Math.min(ends.length - 1, Math.floor(p * ends.length))) };
let raf = 0;
function frame() {
  raf = 0; hero();
  if (!flowing()) { if (!calm.matches) stacked(); return; }
  let moving = false;
  for (const s of scenes) {
    const to = progress(s.el), gap = to - s.p;
    s.p = Math.abs(gap) < .0004 || Math.abs(gap) > .5 ? to : s.p + gap * .16;
    if (s.p !== to) moving = true;
    draw[s.el.id](s.p);
  }
  if (moving) ask();
}
// Small screens: nothing pins, but lines draw and each picture zooms in as it arrives.
function stacked() {
  const seen = (el, a, b) => part((innerHeight - el.getBoundingClientRect().top) / innerHeight, a, b);
  clients.forEach((c, i) => {
    const t = seen(c, .1, .45);
    c.style.opacity = t; lines[i][0].style.strokeDasharray = `${t} 1`; lines[i][1].style.opacity = seen(c, .4, .5);
  });
  items.forEach((it) => aim(it.img, it.pic, [mix(1, it.cam[0], seen(it.pic, .15, .8)), it.cam[1], it.cam[2]]));
}
const ask = () => { raf ||= requestAnimationFrame(frame); };
function layout() {
  document.documentElement.classList.toggle('flow', wide.matches && !calm.matches);
  svg.setAttribute('viewBox', matchMedia('(max-width: 900px)').matches ? '0 0 502 464' : '0 0 1100 464');
  $$('[style]', $('.reel')).concat(clients, host.parentNode).forEach((e) => { e.style.opacity = ''; e.style.transform = ''; });
  wire();
  if (!flowing()) { items.forEach((it) => aim(it.img, it.pic, it.cam)); if (chosen < 0) pick(0); }
  frame();
}
addEventListener('scroll', ask, { passive: true });
addEventListener('resize', layout);
addEventListener('load', layout);
calm.addEventListener('change', layout);
layout();

document.addEventListener('click', async (e) => {
  if (!e.target.matches('.copy')) return;
  const code = $('code', e.target.parentNode);
  try { await navigator.clipboard.writeText(code.textContent); e.target.textContent = 'Copied'; }
  catch { getSelection().selectAllChildren(code); e.target.textContent = 'Selected'; }
  setTimeout(() => { e.target.textContent = 'Copy'; }, 1600);
});
const os = $('#osText');
if (/Windows/.test(navigator.userAgent)) os.textContent = 'Get the Setup .exe and choose the server.';
else if (/Macintosh/.test(navigator.userAgent) && navigator.maxTouchPoints < 2) os.textContent = 'Get the .pkg and choose the server.';
}
