import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';

const srcDir = path.resolve(path.dirname(new URL(import.meta.url).pathname), '../src');

function extractInlineScript(filename) {
  const html = fs.readFileSync(path.join(srcDir, filename), 'utf8');
  const match = html.match(/<script>([\s\S]*?)<\/script>/);
  assert.ok(match, `inline <script> block not found in ${filename}`);
  return match[1];
}

function createFakeDom(initialIds = []) {
  const registry = new Map();
  class FakeElement {
    constructor(tag) {
      this.tagName = String(tag || 'div').toUpperCase();
      this.className = '';
      this.id = '';
      this.src = '';
      this.alt = '';
      this._textContent = '';
      this.value = '';
      this.disabled = false;
      this.style = {};
      this.dataset = {};
      this.children = [];
      this.listeners = new Map();
      this.attrs = new Map();
      this.onload = null;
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
    get textContent() {
      return this._textContent;
    }
    set textContent(v) {
      this._textContent = String(v ?? '');
      if (this._textContent === '') this.children = [];
    }
    get childNodes() {
      return this.children;
    }
    appendChild(child) {
      this.children.push(child);
      if (child && child.id) registry.set(child.id, child);
      return child;
    }
    remove() {}
    setAttribute(k, v) {
      this.attrs.set(k, String(v));
      if (k === 'id') {
        this.id = String(v);
        registry.set(this.id, this);
      }
      if (k === 'class') this.className = String(v);
    }
    getAttribute(k) {
      return this.attrs.get(k) ?? null;
    }
    removeAttribute(k) {
      this.attrs.delete(k);
    }
    addEventListener(ev, fn) {
      if (!this.listeners.has(ev)) this.listeners.set(ev, []);
      this.listeners.get(ev).push(fn);
    }
    async click() {
      for (const fn of this.listeners.get('click') || []) {
        await fn({ target: this, stopPropagation: () => {} });
      }
    }
    querySelector(sel) {
      if (sel.startsWith('[data-a2ui-id="') && sel.endsWith('"]')) {
        const targetId = sel.slice('[data-a2ui-id="'.length, -2);
        return this.find((n) => n.dataset && n.dataset.a2uiId === targetId);
      }
      if (sel.startsWith('.')) {
        const cls = sel.slice(1);
        return this.find((n) => typeof n.className === 'string' && n.className.split(/\s+/).includes(cls));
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

  for (const id of initialIds) {
    const el = new FakeElement('div');
    el.id = id;
    registry.set(id, el);
  }
  return { registry, FakeElement };
}

// --- Part 1: Verify web_ui.html Live tab embeds canonical /display?mode=web iframe ---
{
  const { registry, FakeElement } = createFakeDom([
    'panel-title', 'tabs', 'panel-body', 'panel-msg', 'auth-overlay', 'auth-token', 'auth-submit', 'auth-msg',
  ]);
  const storage = new Map();
  const sandbox = {
    console, Date, Math, Number, String, Boolean, Array, Object, JSON,
    encodeURIComponent, URLSearchParams,
    document: {
      createElement: (tag) => new FakeElement(tag),
      getElementById: (id) => registry.get(id) || null,
      querySelectorAll: () => [],
      addEventListener: () => {},
    },
    localStorage: {
      getItem: (k) => storage.get(k) ?? null,
      setItem: (k, v) => storage.set(k, String(v)),
      removeItem: (k) => storage.delete(k),
    },
    window: { open: () => {} },
    fetch: async (url) => {
      if (url === '/api/config') {
        return { ok: true, status: 200, json: async () => ({ ok: true, nodeId: 'pb62', needsSetup: false }) };
      }
      return { ok: true, status: 200, json: async () => ({ ok: true }) };
    },
  };
  vm.runInNewContext(extractInlineScript('web_ui.html'), sandbox, { filename: 'web_ui.html' });
  await new Promise((r) => setImmediate(r));
  await new Promise((r) => setImmediate(r));
  const iframe = registry.get('live-display-frame');
  assert.ok(iframe, 'expected #live-display-frame iframe in web_ui.html Live tab');
  assert.equal(iframe.tagName, 'IFRAME');
  assert.equal(iframe.src, '/display?mode=web&embed=1');
}

// --- Part 2: Verify canonical display_ui.html renderer ---
{
  const { registry, FakeElement } = createFakeDom(['stage']);
  const body = new FakeElement('body');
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
    console, Date, Math, Number, String, Boolean, Array, Object, JSON,
    encodeURIComponent, URLSearchParams,
    window: { location: { search: '?mode=touch' } },
    DOMParser: class {
      parseFromString() {
        const svg = new FakeElement('svg');
        svg.nodeName = 'svg';
        svg.attributes = [];
        return { documentElement: svg };
      }
    },
    document: {
      body,
      createElement: (tag) => new FakeElement(tag),
      getElementById: (id) => registry.get(id) || null,
      importNode: (n) => n,
      addEventListener: () => {},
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
      if (url === '/api/a2ui/action') {
        return { ok: true, status: 200, json: async () => ({ ok: true, reply: 'Desk lamp turned off.' }) };
      }
      return { ok: true, status: 200, json: async () => ({ ok: true }) };
    },
  };

  vm.runInNewContext(extractInlineScript('display_ui.html'), sandbox, { filename: 'display_ui.html' });

  assert.ok(body.classList.contains('mode-touch'), 'expected mode-touch class on body');
  assert.equal(createdEventSources.length, 1, 'expected EventSource connection in display_ui.html');
  const es1 = createdEventSources[0];
  assert.equal(es1.url, '/api/display/events');

  const stage = registry.get('stage');

  // 1. Rich weather card with structured today + tomorrow forecast.
  es1.onmessage({
    data: JSON.stringify({
      type: 'show_card',
      kind: 'weather',
      weather: {
        location: 'Hangzhou',
        condition: 'Drizzle',
        code: 51,
        temperatureC: 8.2,
        feelsLikeC: 5.4,
        humidityPct: 91,
        windKmh: 10,
        today: { lowC: 5, highC: 10, rainProbPct: 85 },
        tomorrow: { condition: 'Partly cloudy', code: 2, lowC: 4, highC: 13, rainProbPct: 15 },
      },
      a2ui: { version: '0.8', root: 'root', styles: { primaryColor: '#4E8FD9' }, components: [] },
    }),
  });
  const wxText = stage.collectText();
  for (const expected of ['8°', 'Drizzle', 'Hangzhou', 'Feels 5°', '5° – 10°', '85%', '91%', 'Tomorrow', 'Partly cloudy']) {
    assert.ok(wxText.includes(expected), `missing '${expected}' in weather render: ${wxText}`);
  }

  // 2. Real-picture flashcard progressive loading -> photo cross-fade into same cardId.
  es1.onmessage({
    data: JSON.stringify({
      type: 'show_card',
      kind: 'picture',
      cardId: 'pic-42',
      picture: { title: 'Cat', subtitle: '猫', imageSrc: null, alt: 'Cat', loading: true },
      a2ui: { version: '0.8', root: 'root', components: [] },
    }),
  });
  assert.ok(stage.collectText().includes('Cat'));
  assert.ok(stage.collectText().includes('猫'));
  assert.ok(stage.find((n) => n.className === 'pic-pulse'), 'expected loading spinner before photo arrives');

  es1.onmessage({
    data: JSON.stringify({
      type: 'show_card',
      kind: 'picture',
      cardId: 'pic-42',
      picture: { title: 'Cat', subtitle: '猫', imageSrc: 'data:image/jpeg;base64,abc', alt: 'Cat', loading: false },
      a2ui: { version: '0.8', root: 'root', components: [] },
    }),
  });
  const img = stage.find((n) => n.tagName === 'IMG');
  assert.ok(img, 'expected real photo <img> appended on progressive update');
  assert.equal(img.src, 'data:image/jpeg;base64,abc');
  img.onload();
  assert.ok(img.classList.contains('loaded'), 'expected loaded fade-in class on img.onload');

  // 3. Generic dynamic A2UI card + interactive button action.
  es1.onmessage({
    data: JSON.stringify({
      type: 'show_card',
      kind: 'home',
      a2ui: {
        version: '0.8',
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

  // 4. clear_card leaves stage completely quiet and empty (#000000).
  es1.onmessage({ data: JSON.stringify({ type: 'clear_card' }) });
  assert.equal(stage.children.length, 0, 'expected empty quiet stage after clear_card');

  // 5. EventSource error schedules 1500ms reconnect.
  es1.onerror();
  assert.equal(es1.closed, true, 'errored EventSource should be closed');
  const reconnect = scheduledTimers.find((t) => !t.cleared && t.ms === 1500);
  assert.ok(reconnect, 'expected 1500ms SSE reconnect timer');
  reconnect.fn();
  assert.equal(createdEventSources.length, 2, 'expected reconnect to open a new EventSource');
}

console.log('web_ui_render.mjs: ok (web_ui iframe, /display weather + picture cross-fade + dynamic card + action + clear + SSE reconnect)');
