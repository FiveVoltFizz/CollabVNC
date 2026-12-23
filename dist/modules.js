// ============================================================
// CollabVNC modules: optional features a viewer turns on or off in Settings
// ============================================================
// Shared by both clients: the desktop app loads it from dist/, and
// collabvnc-server embeds this same file for the browser client (/modules.js).
//
// A module is described by a manifest (id, name, description, who made it, and
// which clients it runs in). The client that implements it binds a function to
// it with CollabModules.bind(id, fn): fn(on) runs once at start-up and again
// whenever the module is switched, and does whatever turning the feature on or
// off means there (stopping a stream, closing a panel). While a module is off,
// <body> carries the class `module-off-<id>`, so a client's stylesheet can hide
// its controls without any script.
//
// Today only CollabVNC's own (built-in) modules are accepted. Third-party
// modules will register through the same manifest, once there is a way to
// install them and a permission model for what they may touch; register()
// turns them away until then.
(function (global) {
  'use strict';

  const API_VERSION = 1;
  const STORE_KEY = 'collabvnc.modules';

  const BUILT_IN = [
    {
      id: 'collab',
      name: 'Collaboration',
      description: 'Chat, sticky notes, drawing on the screen and file transfer, with the people ' +
        'viewing the same computer.',
      clients: ['app', 'web'],
    },
    {
      id: 'video',
      name: 'HD video (H.264)',
      description: 'A hardware-decoded video stream for the open session: smoother motion and less ' +
        'network use. Off, the screen arrives as image tiles instead, which can help on a PC ' +
        "whose video decoder misbehaves.",
      clients: ['app'],
    },
    {
      id: 'audio',
      name: 'Sound',
      description: "Hear the host's sound, with the speaker button in the session bar. Only for " +
        'hosts that offer it.',
      clients: ['app', 'web'],
    },
    {
      id: 'terminal',
      name: 'Terminal and commands',
      description: 'A terminal on the host, in the side panel. Only for hosts that allow commands.',
      clients: ['app', 'web'],
    },
  ].map((m) => Object.assign({ version: '1.0', author: 'CollabVNC', builtin: true, defaultEnabled: true }, m));

  const registry = new Map();
  const bindings = new Map(); // id -> [fn]
  const listeners = new Set();
  let saved = {};
  try { saved = JSON.parse(localStorage.getItem(STORE_KEY)) || {}; } catch (_) { saved = {}; }

  function persist() {
    try { localStorage.setItem(STORE_KEY, JSON.stringify(saved)); } catch (_) {}
  }

  function register(manifest) {
    const m = Object.assign({}, manifest);
    if (!m || typeof m.id !== 'string' || !/^[a-z][a-z0-9-]{1,31}$/.test(m.id) || !m.name) {
      console.warn('CollabModules: a module needs an id (lowercase) and a name', manifest);
      return false;
    }
    if (!m.builtin) {
      console.warn('CollabModules: third-party modules are not supported yet; skipped ' + m.id);
      return false;
    }
    if (registry.has(m.id)) return false;
    registry.set(m.id, m);
    markBody(m.id);
    return true;
  }

  // On unless the viewer switched it off (or the module starts off).
  function enabled(id) {
    const m = registry.get(id);
    if (!m) return false;
    return Object.prototype.hasOwnProperty.call(saved, id) ? !!saved[id] : m.defaultEnabled !== false;
  }

  function markBody(id) {
    const apply = () => document.body.classList.toggle('module-off-' + id, !enabled(id));
    if (document.body) apply();
    else document.addEventListener('DOMContentLoaded', apply, { once: true });
  }

  function setEnabled(id, on) {
    if (!registry.has(id) || enabled(id) === !!on) return;
    saved[id] = !!on;
    persist();
    markBody(id);
    for (const fn of bindings.get(id) || []) {
      try { fn(!!on); } catch (e) { console.error('CollabModules: ' + id, e); }
    }
    for (const fn of listeners) {
      try { fn(id, !!on); } catch (e) { console.error('CollabModules listener', e); }
    }
  }

  // What switching the module means in this client. Runs now with the current
  // state, then on every change.
  function bind(id, fn) {
    if (!registry.has(id)) return;
    if (!bindings.has(id)) bindings.set(id, []);
    bindings.get(id).push(fn);
    try { fn(enabled(id)); } catch (e) { console.error('CollabModules: ' + id, e); }
  }

  function onChange(fn) { listeners.add(fn); return () => listeners.delete(fn); }

  function list(client) {
    return [...registry.values()].filter((m) => !client || !m.clients || m.clients.includes(client));
  }

  // The Settings window's list of modules: one row each, with a switch. Rows
  // for modules this client doesn't run are shown greyed, so a viewer knows
  // where to find them.
  function renderList(container, client) {
    container.textContent = '';
    for (const m of registry.values()) {
      const here = !m.clients || m.clients.includes(client);
      const row = document.createElement('div');
      row.className = 'mod-row' + (here ? '' : ' mod-unavailable');
      const text = document.createElement('div');
      text.className = 'mod-text';
      const head = document.createElement('div');
      head.className = 'mod-head';
      const name = document.createElement('span');
      name.className = 'mod-name';
      name.textContent = m.name;
      head.appendChild(name);
      const chip = document.createElement('span');
      chip.className = 'mod-chip';
      chip.textContent = m.builtin ? 'Built-in' : (m.author || 'Add-on');
      head.appendChild(chip);
      const desc = document.createElement('div');
      desc.className = 'mod-desc';
      desc.textContent = here ? m.description
        : m.description + ' Not available in ' + (client === 'web' ? 'the browser; it runs in the desktop app.' : 'this client.');
      text.append(head, desc);
      const sw = document.createElement('label');
      sw.className = 'mod-switch';
      const input = document.createElement('input');
      input.type = 'checkbox';
      input.setAttribute('role', 'switch');
      input.checked = here && enabled(m.id);
      input.disabled = !here;
      input.setAttribute('aria-label', m.name);
      input.addEventListener('change', () => setEnabled(m.id, input.checked));
      const track = document.createElement('span');
      track.className = 'mod-track';
      sw.append(input, track);
      row.append(text, sw);
      container.appendChild(row);
    }
  }

  for (const m of BUILT_IN) register(m);

  global.CollabModules = { API_VERSION, register, enabled, setEnabled, bind, onChange, list, renderList };
})(window);
