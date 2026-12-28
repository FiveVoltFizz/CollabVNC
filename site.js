// CollabVNC website. Scroll position drives everything: each .scene is taller than
// the window, its .stick stays put, and progress 0..1 through it sets the picture.
{
const $ = (q, el = document) => el.querySelector(q), $$ = (q, el = document) => [...el.querySelectorAll(q)];
const clamp = (v, a = 0, b = 1) => Math.min(b, Math.max(a, v)), mix = (a, b, t) => a + (b - a) * t;
const ease = (t) => t * t * (3 - 2 * t), part = (v, a, b) => ease(clamp((v - a) / (b - a)));
const wide = matchMedia('(min-width: 901px) and (min-height: 560px)'), calm = matchMedia('(prefers-reduced-motion: reduce)');
const upright = matchMedia('(max-width: 900px) and (orientation: portrait)'), roomy = matchMedia('(min-height: 480px)');
const root = document.documentElement, flowing = () => root.classList.contains('flow'), pinned = () => root.classList.contains('pin');
const bar = 60, scenes = $$('.scene').map((el) => ({ el, n: +el.dataset.steps, p: 0 }));
scenes.forEach((s) => s.el.style.setProperty('--n', s.n));
// How far a scene scrolls while pinned. Phones measure the pinned part itself, since their toolbars change the window height.
const travel = (el, r) => r.height - (pinned() ? el.firstElementChild.offsetHeight : innerHeight - bar);
const progress = (el) => { const r = el.getBoundingClientRect(); return clamp((bar - r.top) / travel(el, r)); };
const goTo = (el, t) => { const r = el.getBoundingClientRect(); scrollTo({ top: scrollY + r.top - bar + travel(el, r) * t, behavior: 'smooth' }); };

// ---- The first screenshot grows to the full width ----
const grow = $('.grow');
function hero() {
  if (upright.matches) {
    root.classList.toggle('scrolled', scrollY > 8);
    const r = grow.getBoundingClientRect(), t = calm.matches ? 0 : part((innerHeight - r.top) / innerHeight, .5, 1.05);
    grow.style.transform = ''; return fit($('img', grow), grow, mixAll([.17, .1, .7, .86], [.5, 0, .97, 1], t));
  }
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

// Phones: the machine on top, a row of names wired to it, and what the newest person sees.
const chips = document.createElement('div'), cards = document.createElement('div');
chips.className = 'chips'; chips.innerHTML = clients.map((c) => `<span>${$('b', c).textContent}</span>`).join(''); chips.setAttribute('aria-hidden', 'true');
cards.className = 'cards';
function wireUpright() {
  const o = net.getBoundingClientRect(), W = o.width, y0 = host.offsetHeight, y1 = chips.offsetTop, y2 = y1 + chips.offsetHeight, y3 = cards.offsetTop;
  wires.setAttribute('viewBox', `0 0 ${W} ${net.offsetHeight}`);
  wires.innerHTML = [...chips.children].map((c) => {
    const x = c.offsetLeft - net.offsetLeft * (c.offsetParent !== net) + c.offsetWidth / 2, h = mix(W / 2, x, .5), m = (y0 + y1) / 2;
    return ['line', 'run'].map((k) => `<path class="${k}" ${k === 'line' ? 'pathLength="1" ' : ''}d="M${h} ${y0}C${h} ${m} ${x} ${m} ${x} ${y1}"/>`).join('') + `<path class="run" d="M${x} ${y2}V${y3}"/>`;
  }).join('');
  lines = clients.map((c, i) => $$('path', wires).slice(i * 3, i * 3 + 3));
}
function shareUpright(p) {
  const v = p * 5.7, all = part(v, 4.55, 5), at = clamp(Math.floor(v + .25), 0, 5), gap = 8;
  const W = cards.clientWidth, H = cards.clientHeight, sx = (W - gap) / 2 / W, sy = (H - gap) / 2 / H, s = Math.min(sx, sy);
  clients.forEach((c, i) => {
    const t = part(v, i + .55, i + .95), next = i < 3 ? part(v, i + 1.55, i + 1.95) : 0;
    c.style.opacity = all > 0 ? Math.max(all, i === 3 ? 1 : 0) : t * (1 - next);
    c.style.transform = `translate(${all * (i % 2) * (W + gap) / 2}px,${all * (i > 1) * (H + gap) / 2 + (1 - t) * 26}px) scale(${mix(1, s, all)})`;
    lines[i][0].style.strokeDasharray = `${part(v, i + .3, i + .75)} 1`; lines[i][1].style.opacity = part(v, i + .75, i + .85);
    lines[i][2].style.opacity = i + 1 === at ? part(v, i + .75, i + .9) : 0;
    chips.children[i].className = (v > i + .7 ? 'on' : '') + (i + 1 === at ? ' now' : '');
  });
  const start = part(v, 0, .55); // the machine opens in the middle, then moves up to make room
  host.parentNode.style.transform = `translateY(${(1 - start) * (net.offsetHeight - host.offsetHeight) * .42}px)`; chips.style.opacity = start;
  says.forEach((q, i) => q.classList.toggle('on', i === at));
}

// ---- Features: one window, and a camera that moves over it ----
const items = $$('.reel article').map((el) => ({ el, txt: $('.txt', el), pic: $('.pic', el), img: $('img', el), cam: el.dataset.cam.split(',').map(Number), src: $('img', el).getAttribute('src') }));
const near = $$('.reel article').map((el) => el.dataset.near.split('/').map((b) => b.split(',').map(Number)));
const names = $$('.names button'), featureScene = scenes.find((s) => s.el.id === 'features');
function aim(img, box, [z, x, y]) {
  const W = box.clientWidth, H = box.clientHeight, k = Math.max(W / 2880, H / 1460) * z, w = 2880 * k, h = 1460 * k;
  img.style.width = '2880px'; img.style.height = '1460px';
  img.style.transform = `translate(${clamp(W / 2 - x * w, W - w, 0)}px,${clamp(H / 2 - y * h, H - h, 0)}px) scale(${k})`;
}
// Phones: frame a region of the screenshot, given as fractions left, top, right, bottom.
function mixAll(a, b, t) { return a.map((v, i) => mix(v, b[i], t)); }
function fit(img, box, [x0, y0, x1, y1]) {
  const W = box.clientWidth, H = box.clientHeight, k = Math.max(W / 2880, H / 1460, Math.min(W / (2880 * (x1 - x0)), H / (1460 * (y1 - y0))));
  img.style.width = '2880px'; img.style.height = '1460px';
  img.style.transform = `translate(${clamp(W / 2 - (x0 + x1) * 1440 * k, W - 2880 * k, 0)}px,${clamp(H / 2 - (y0 + y1) * 730 * k, H - 1460 * k, 0)}px) scale(${k})`;
}
function featuresUpright(p) {
  const n = items.length, v = Math.min(p * n, n - .001), i = Math.floor(v), f = i < n - 1 ? part(v - i, .74, 1) : 0;
  const a = items[i], b = items[i + 1], same = b && a.src === b.src;
  let cam = mixAll(...near[i], part(v - i, .12, .6)); if (same) cam = mixAll(cam, near[i + 1][0], f);
  items.forEach((it, j) => it.el.classList.toggle('near', j === i || (j === i + 1 && f > 0)));
  fit(a.img, a.pic, cam); a.pic.style.opacity = 1;
  if (b) { fit(b.img, b.pic, same ? cam : near[i + 1][0]); b.pic.style.opacity = same ? 1 : f; }
  const text = (it, o, y) => { it.txt.style.opacity = o; it.txt.style.transform = `translateY(${y}px)`; };
  text(a, 1 - part(f, 0, .45), -f * 24); if (b) text(b, part(f, .55, 1), (1 - f) * 24);
  names.forEach((m, j) => m.style.setProperty('--f', clamp(v - j)));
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
const picks = ends.map((c, i) => { const b = document.createElement('button'); b.textContent = c.getAttribute('aria-label'); b.addEventListener('click', () => pinned() ? goTo(dataScene.el, (i + .5) / ends.length) : pick(i)); $('.picks').append(b); return b; });
// Phones: the same data drawn downwards. Services and ports in a column, the client underneath.
$('#paths').insertAdjacentHTML('afterend', '<svg id="down" viewBox="0 0 350 382" role="img"></svg>');
const down = $('#down'), words = (g) => $$('text', g).map((t) => t.textContent), stages = $$('.stage').map(words);
function drawDown(c, ports) {
  const on = stages.map((_, i) => i).filter((i) => ports.includes(String(i))), [name, about] = words(c);
  const run = on.map((i, j) => { const x = 341 - j * 12, y = i * 50 + 22; return `<path class="run" d="M214 ${y}H236"/><path class="run" d="M294 ${y}H${x - 8}Q${x} ${y} ${x} ${y + 8}V326"/>`; }).join('');
  down.innerHTML = stages.map(([title, d, port], i) => `<g class="${on.includes(i) ? 'on' : ''}"><path d="M214 ${i * 50 + 22}H236"/><rect x="1" y="${i * 50 + 1}" width="213" height="42" rx="6"/><text x="13" y="${i * 50 + 19}">${title}</text><text class="d" x="13" y="${i * 50 + 35}">${d}</text><rect class="port" x="236" y="${i * 50 + 7}" width="58" height="30" rx="5"/><text class="m" x="265" y="${i * 50 + 27}" text-anchor="middle">${port}</text></g>`).join('')
    + run + `<g class="on end"><rect x="1" y="326" width="348" height="54" rx="7"/><text x="16" y="349">${name}</text><text class="d" x="16" y="367">${about}</text></g>`;
  down.setAttribute('aria-label', `${name} uses ports ${on.map((i) => stages[i][2]).join(', ')}`);
}
let chosen = -1;
function pick(i) {
  if (i === chosen) return; chosen = i;
  const c = ends[i], ports = c.dataset.ports.split(' ');
  [ends, picks].forEach((l) => l.forEach((x, j) => x.setAttribute('aria-pressed', j === i)));
  $$('[data-p]', svg).forEach((x) => x.classList.toggle('on', ports.includes(x.dataset.p)));
  $$('.lines [data-c]', svg).forEach((x) => x.classList.toggle('on', x.dataset.c === c.dataset.c));
  $('#pathText').textContent = c.dataset.text; drawDown(c, ports);
}
ends.forEach((c, i) => {
  const go = () => flowing() ? goTo(dataScene.el, (i + .5) / ends.length) : pick(i);
  c.addEventListener('click', go);
  c.addEventListener('keydown', (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); go(); } });
});

// ---- Loop: follow the scroll position with a little weight ----
const draw = { share, features, data: (p) => pick(Math.min(ends.length - 1, Math.floor(p * ends.length))) };
const drawUpright = { share: shareUpright, features: featuresUpright, data: (p) => { draw.data(p); picks.forEach((b, i) => b.style.setProperty('--f', clamp(p * ends.length - i))); } };
let raf = 0;
function frame() {
  raf = 0; hero();
  if (!flowing() && !pinned()) { if (!calm.matches) stacked(); return; }
  let moving = false;
  for (const s of scenes) {
    const to = progress(s.el), gap = to - s.p;
    s.p = Math.abs(gap) < .0004 || Math.abs(gap) > .5 ? to : s.p + gap * (pinned() ? .28 : .16);
    if (s.p !== to) moving = true;
    (pinned() ? drawUpright : draw)[s.el.id](s.p);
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
  if (!upright.matches) items.forEach((it) => aim(it.img, it.pic, [mix(1, it.cam[0], seen(it.pic, .15, .8)), it.cam[1], it.cam[2]]));
}
const ask = () => { raf ||= requestAnimationFrame(frame); };
let sized = '';
function layout(e) {
  // A phone's toolbars sliding away also fire resize; only a new width is a new layout.
  const size = `${innerWidth} ${upright.matches} ${calm.matches}`; if (e?.type === 'resize' && upright.matches && size === sized) return ask();
  sized = size;
  document.documentElement.classList.toggle('flow', wide.matches && !calm.matches);
  root.classList.toggle('pin', upright.matches && roomy.matches && !calm.matches);
  if (pinned() !== chips.isConnected) {
    if (pinned()) { net.append(chips, cards); cards.append(...clients); } else { net.append(...clients); chips.remove(); cards.remove(); }
  }
  if (!upright.matches) { $('img', grow).removeAttribute('style'); root.classList.remove('scrolled'); }
  svg.setAttribute('viewBox', matchMedia('(max-width: 900px)').matches ? '0 0 502 464' : '0 0 1100 464');
  $$('[style]', $('.reel')).concat(clients, host.parentNode).forEach((e) => { e.style.opacity = ''; e.style.transform = ''; });
  pinned() ? wireUpright() : wire();
  if (!flowing()) { items.forEach((it, i) => upright.matches ? fit(it.img, it.pic, near[i][1]) : aim(it.img, it.pic, it.cam)); if (chosen < 0) pick(0); }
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
