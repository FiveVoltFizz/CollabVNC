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
// A module with `scope: 'host'` belongs to the computer being viewed, not to
// this viewer: its switch is the host's, shared by everyone, and the client
// passes renderList() the open session's state for it (see renderList). The
// MCP endpoint for AI agents is one.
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
      description: 'Chat, sticky notes and drawing on the screen, with the people viewing the ' +
        'same computer.',
      clients: ['app', 'web'],
    },
    {
      id: 'files',
      name: 'File transfer',
      description: 'Send files to the host and fetch them from it, with the Files button: in the ' +
        'app, a two-pane window with this computer on the left and the host on the right. ' +
        'Only for hosts that allow it.',
      clients: ['app', 'web'],
    },
    {
      id: 'clipboard',
      name: 'Advanced clipboard',
      description: 'Copy pictures, files and folders here and paste them on the host, or the other way ' +
        'round, up to 100 MB at a time (files only where the host allows file transfer). A Clipboard tab ' +
        'in the side panel shows what you copied, to copy again, and what was done with the clipboard here ' +
        'and on the host. The history is forgotten when the app closes. Off, only text is copied.',
      clients: ['app'],
    },
    {
      id: 'video',      name: 'HD video (H.264)',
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
    {
      id: 'mcp',
      scope: 'host',
      name: 'AI agents (MCP)',
      description: 'Let AI agents such as Claude use this computer through its MCP endpoint ' +
        '(http://host:8080/mcp, with the server\'s password if it has one): run commands, read and write ' +
        'files, chat, and see and control the screen. For everyone connected, and remembered by the host.',
      clients: ['app', 'web'],
      defaultEnabled: false,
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
    if (m.scope !== 'host') markBody(m.id);
    return true;
  }

  // On unless the viewer switched it off (or the module starts off). A host
  // module's state is the host's, not here: this answers false for it.
  function enabled(id) {
    const m = registry.get(id);
    if (!m || m.scope === 'host') return false;
    return Object.prototype.hasOwnProperty.call(saved, id) ? !!saved[id] : m.defaultEnabled !== false;
  }

  function markBody(id) {
    const apply = () => document.body.classList.toggle('module-off-' + id, !enabled(id));
    if (document.body) apply();
    else document.addEventListener('DOMContentLoaded', apply, { once: true });
  }

  function setEnabled(id, on) {
    const m = registry.get(id);
    if (!m || m.scope === 'host' || enabled(id) === !!on) return;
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

  // One row: name, chip, description and a switch.
  function row(m, { on, disabled, note, dim, onToggle }) {
    const r = document.createElement('div');
    r.className = 'mod-row' + (dim ? ' mod-unavailable' : '');
    r.dataset.module = m.id;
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
    desc.textContent = m.description;
    text.append(head, desc);
    if (note) {
      const n = document.createElement('div');
      n.className = 'mod-note';
      n.textContent = note;
      text.appendChild(n);
    }
    const sw = document.createElement('label');
    sw.className = 'mod-switch';
    const input = document.createElement('input');
    input.type = 'checkbox';
    input.setAttribute('role', 'switch');
    input.checked = !!on;
    input.disabled = !!disabled;
    input.setAttribute('aria-label', m.name);
    if (onToggle) input.addEventListener('change', () => onToggle(input.checked, input));
    const track = document.createElement('span');
    track.className = 'mod-track';
    sw.append(input, track);
    r.append(text, sw);
    return r;
  }

  function group(container, title, rows, empty) {
    const h = document.createElement('div');
    h.className = 'mod-group';
    h.textContent = title;
    container.appendChild(h);
    if (!rows.length && empty) {
      const p = document.createElement('p');
      p.className = 'mod-empty';
      p.textContent = empty;
      container.appendChild(p);
      return;
    }
    const list = document.createElement('div');
    list.className = 'mod-list';
    list.append(...rows);
    container.appendChild(list);
  }

  // The Settings window's list of modules, in two groups: this viewer's, then
  // the open session's host's. Viewer modules this client doesn't run are
  // shown greyed, so a viewer knows where to find them.
  //
  // `host` is null with no session open, else { label, modules: { <id>:
  // { on, available, canSwitch } }, set(id, on) } from the client.
  function renderList(container, client, host) {
    container.textContent = '';
    const mine = [], theirs = [];
    for (const m of registry.values()) {
      const here = !m.clients || m.clients.includes(client);
      if (m.scope === 'host') {
        if (!host || !here) continue;
        const st = (host.modules && host.modules[m.id]) || {};
        let note = '';
        if (!st.available) note = "This server can't offer it: it has no web port, or it's an older version.";
        else if (!st.canSwitch) note = "This server's version lets only someone who logged in with its password " +
          'change this. Update the server, or set a password on it with collabvnc-server --set-password.';
        theirs.push(row(m, {
          on: !!st.on,
          disabled: !st.available || !st.canSwitch,
          dim: !st.available,
          note,
          onToggle: (on, input) => {
            input.disabled = true; // until the host answers
            host.set(m.id, on);
          },
        }));
      } else {
        mine.push(row(m, {
          on: here && enabled(m.id),
          disabled: !here,
          dim: !here,
          note: here ? '' : 'Not available in ' +
            (client === 'web' ? 'the browser; it runs in the desktop app.' : 'this client.'),
          onToggle: (on) => setEnabled(m.id, on),
        }));
      }
    }
    group(container, client === 'web' ? 'In this browser' : 'In this app', mine);
    group(container, host ? 'On ' + host.label : 'On the computer you view', theirs,
      host ? 'This computer has no modules to switch.' :
        'Open a session with a CollabVNC server to see the modules on that computer, such as AI agents (MCP).');
  }

  // The phone app copies text only.
  const phone = /Android/i.test(navigator.userAgent);
  for (const m of BUILT_IN) if (!(phone && m.id === 'clipboard')) register(m);

  global.CollabModules = { API_VERSION, register, enabled, setEnabled, bind, onChange, list, renderList };
})(window);
