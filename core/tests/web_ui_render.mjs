import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';

const htmlPath = path.resolve(path.dirname(new URL(import.meta.url).pathname), '../src/web_ui.html');
const html = fs.readFileSync(htmlPath, 'utf8');
const match = html.match(/<script>([\s\S]*?)<\/script>/);
assert.ok(match, 'inline <script> block not found in web_ui.html');
const scriptCode = match[1];

class FakeElement {
  constructor(tag) {
    this.tagName = String(tag || 'div').toUpperCase();
    this.className = '';
    this.id = '';
    this.textContent = '';
    this.innerHTML = '';
    this.value = '';
    this.disabled = false;
    this.style = {};
    this.dataset = {};
    this.children = [];
    this.listeners = new Map();
    this.attrs = new Map();
    const classes = new Set();
    this.classList = {
      add: (c) => classes.add(c),
      remove: (c) => classes.delete(c),
      contains: (c) => classes.has(c),
      toggle: (c, force) => {
        if (force === undefined) {
          if (classes.has(c)) classes.delete(c);
          else classes.add(c);
        } else if (force) classes.add(c);
        else classes.delete(c);
      },
    };
  }
  appendChild(child) {
    this.children.push(child);
    if (child && child.id) registry.set(child.id, child);
    return child;
  }
  setAttribute(k, v) {
    this.attrs.set(k, String(v));
    if (k === 'id') {
      this.id = String(v);
      registry.set(this.id, this);
    }
  }
  getAttribute(k) {
    return this.attrs.get(k) ?? null;
  }
  addEventListener(ev, fn) {
    if (!this.listeners.has(ev)) this.listeners.set(ev, []);
    this.listeners.get(ev).push(fn);
  }
  async click() {
    for (const fn of this.listeners.get('click') || []) {
      await fn({ target: this });
    }
  }
  querySelector(sel) {
    if (sel.startsWith('[data-a2ui-id="') && sel.endsWith('"]')) {
      const targetId = sel.slice('[data-a2ui-id="'.length, -2);
      return this.find((n) => n.dataset && n.dataset.a2uiId === targetId);
    }
    return null;
  }
  querySelectorAll() {
    return [];
  }
  find(pred) {
    if (pred(this)) return this;
    for (const c of this.children) {
      if (c && typeof c.find === 'function') {
        const hit = c.find(pred);
        if (hit) return hit;
      }
    }
    return null;
  }
  collectText() {
    const parts = [];
    if (this.textContent) parts.push(this.textContent);
    for (const c of this.children) {
      if (c && typeof c.collectText === 'function') parts.push(c.collectText());
    }
    return parts.join(' ').replace(/\s+/g, ' ').trim();
  }
}

const registry = new Map();
for (const id of ['panel-title', 'tabs', 'panel-body', 'panel-msg', 'auth-overlay', 'auth-token', 'auth-submit', 'auth-msg']) {
  const el = new FakeElement('div');
  el.id = id;
  registry.set(id, el);
}

const createdEventSources = [];
class FakeEventSource {
  constructor(url) {
    this.url = url;
    this.readyState = 1;
    this.closed = false;
    this.onmessage = null;
    this.onerror = null;
    createdEventSources.push(this);
  }
  close() {
    this.closed = true;
    this.readyState = 2;
  }
}

const fetchCalls = [];
const storage = new Map();
const scheduledTimers = [];

const sandbox = {
  console,
  Date,
  Math,
  Number,
  String,
  Boolean,
  Array,
  Object,
  JSON,
  encodeURIComponent,
  URLSearchParams,
  document: {
    createElement: (tag) => new FakeElement(tag),
    getElementById: (id) => registry.get(id) || null,
    querySelectorAll: () => [],
  },
  localStorage: {
    getItem: (k) => storage.get(k) ?? null,
    setItem: (k, v) => storage.set(k, String(v)),
    removeItem: (k) => storage.delete(k),
  },
  EventSource: FakeEventSource,
  setInterval: () => 1,
  clearInterval: () => {},
  setTimeout: (fn, ms) => {
    const entry = { fn, ms, cleared: false };
    scheduledTimers.push(entry);
    return entry;
  },
  clearTimeout: (entry) => {
    if (entry) entry.cleared = true;
  },
  fetch: async (url, opts = {}) => {
    fetchCalls.push({ url, opts });
    if (url === '/api/config') {
      return {
        ok: true,
        status: 200,
        json: async () => ({ ok: true, nodeId: 'pb62', needsSetup: false }),
      };
    }
    if (url === '/api/a2ui/action') {
      return {
        ok: true,
        status: 200,
        json: async () => ({ ok: true, reply: 'Desk lamp turned off.' }),
      };
    }
    return { ok: true, status: 200, json: async () => ({ ok: true }) };
  },
};

vm.runInNewContext(scriptCode, sandbox, { filename: 'web_ui.html' });

// Let async boot() finish and open the Live EventSource.
await new Promise((r) => setImmediate(r));
await new Promise((r) => setImmediate(r));

assert.equal(createdEventSources.length, 1, 'expected EventSource connection on Live tab');
const es1 = createdEventSources[0];
assert.equal(es1.url, '/api/display/events');

// 1. Feed weather card over SSE.
es1.onmessage({
  data: JSON.stringify({
    type: 'show_card',
    kind: 'weather',
    a2ui: {
      version: '0.8',
      surfaceId: 'wx-1',
      root: 'root',
      components: [
        { id: 'root', component: { Column: { children: ['temp', 'sub', 'rain'] } } },
        { id: 'temp', component: { Text: { usageHint: 'hero', text: '18°' } } },
        { id: 'sub', component: { Text: { usageHint: 'h2', text: 'Hangzhou · Light Rain' } } },
        { id: 'rain', component: { Badge: { text: 'Rain 70%' } } },
      ],
    },
  }),
});

const stage = registry.get('live-stage');
assert.ok(stage, 'expected #live-stage element');
const wxText = stage.collectText();
assert.ok(wxText.includes('18°'), `expected temp in stage: ${wxText}`);
assert.ok(wxText.includes('Hangzhou'), `expected location in stage: ${wxText}`);
assert.ok(wxText.includes('Rain 70%'), `expected rain badge in stage: ${wxText}`);

// 2. Feed dynamic ui_show card with Metric, ListItem, Progress, and interactive Button.
es1.onmessage({
  data: JSON.stringify({
    type: 'show_card',
    kind: 'home',
    a2ui: {
      version: '0.8',
      surfaceId: 'home-1',
      root: 'root',
      components: [
        { id: 'root', component: { Column: { children: ['title', 'm1', 'li1', 'p1', 'btn'] } } },
        { id: 'title', component: { Text: { usageHint: 'h1', text: 'Living Room' } } },
        { id: 'm1', component: { Metric: { value: '23°C', label: 'Temp' } } },
        { id: 'li1', component: { ListItem: { title: 'Desk Lamp', trailing: 'On' } } },
        { id: 'p1', component: { Progress: { label: 'Brightness', value: 65 } } },
        {
          id: 'btn',
          component: {
            Button: {
              label: 'Turn Off Lamp',
              variant: 'danger',
              action: { name: 'agent', context: { task: 'turn off desk lamp' } },
            },
          },
        },
      ],
    },
  }),
});

const dynText = stage.collectText();
for (const expected of ['Living Room', '23°C', 'Temp', 'Desk Lamp', 'On', 'Brightness', '65%', 'Turn Off Lamp']) {
  assert.ok(dynText.includes(expected), `missing '${expected}' in rendered stage: ${dynText}`);
}

const btn = stage.find((n) => n.tagName === 'BUTTON' && n.textContent === 'Turn Off Lamp');
assert.ok(btn, 'expected Turn Off Lamp button');
await btn.click();

const actionCall = fetchCalls.find((c) => c.url === '/api/a2ui/action');
assert.ok(actionCall, 'expected POST /api/a2ui/action call on button click');
const actionBody = JSON.parse(actionCall.opts.body);
assert.equal(actionBody.name, 'agent');
assert.equal(actionBody.context.task, 'turn off desk lamp');

// 3. clear_card clears the card back to the quiet default state.
es1.onmessage({ data: JSON.stringify({ type: 'clear_card' }) });
assert.ok(stage.collectText().includes('Quiet'), `expected quiet state after clear_card, got: ${stage.collectText()}`);

// 4. EventSource CLOSED error schedules a reconnect instead of abandoning the stream.
es1.readyState = 2;
es1.onerror();
assert.equal(es1.closed, true, 'closed EventSource should be cleaned up');
const reconnect = scheduledTimers.find((t) => !t.cleared && t.ms === 2000);
assert.ok(reconnect, 'expected 2000ms SSE reconnect timer');
reconnect.fn();
assert.equal(createdEventSources.length, 2, 'expected reconnect to open a new EventSource');

console.log('web_ui_render.mjs: ok (weather, dynamic ui_show, action click, clear, SSE reconnect)');
