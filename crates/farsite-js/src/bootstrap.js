// Minimal WebIDL DOM, Event, MutationObserver, Storage, History, Timer, Console,
// Fetch, and XMLHttpRequest bootstrap running inside QuickJS-ng over `__sim_*` host primitives.
(function (global) {
  'use strict';

  // --- Console ---
  function fmtArgs(args) {
    return Array.prototype.map
      .call(args, function (a) {
        if (typeof a === 'string') return a;
        try {
          return JSON.stringify(a);
        } catch (_) {
          return String(a);
        }
      })
      .join(' ');
  }

  global.console = {
    log: function () { __sim_console('log', fmtArgs(arguments)); },
    info: function () { __sim_console('info', fmtArgs(arguments)); },
    warn: function () { __sim_console('warn', fmtArgs(arguments)); },
    error: function () { __sim_console('error', fmtArgs(arguments)); },
    debug: function () { __sim_console('debug', fmtArgs(arguments)); },
  };

  // --- Timers, Virtual Clock & rAF ---
  const OrigDate = global.Date;
  let nextTimerId = 1;
  let virtualClockOffsetMs = 0;
  let clockFrozen = false;
  let frozenNowMs = 0;
  const timers = new Map();
  function currentNowMs() {
    if (clockFrozen) return frozenNowMs;
    return __sim_now_ms() + virtualClockOffsetMs;
  }
  function VirtualDate(...args) {
    if (!(this instanceof VirtualDate)) {
      return new OrigDate(currentNowMs()).toString();
    }
    if (args.length === 0) return new OrigDate(currentNowMs());
    return new OrigDate(...args);
  }
  VirtualDate.prototype = OrigDate.prototype;
  VirtualDate.now = function () { return currentNowMs(); };
  VirtualDate.parse = OrigDate.parse.bind(OrigDate);
  VirtualDate.UTC = OrigDate.UTC.bind(OrigDate);
  global.Date = VirtualDate;

  global.__sim_advance_ms = function (ms) {
    const delta = Math.max(0, Number(ms) || 0);
    if (clockFrozen) frozenNowMs += delta;
    else virtualClockOffsetMs += delta;
  };

  function fireDueUpTo(limitNow) {
    let totalFired = 0;
    let guard = 0;
    while (guard++ < 1000) {
      let earliestId = null;
      let earliestDue = Infinity;
      for (const [id, t] of timers.entries()) {
        if (t.due <= limitNow && t.due < earliestDue) {
          earliestDue = t.due;
          earliestId = id;
        }
      }
      if (earliestId === null) break;
      const t = timers.get(earliestId);
      if (!t) break;
      if (clockFrozen && earliestDue > frozenNowMs) {
        frozenNowMs = earliestDue;
      }
      if (t.interval !== null) {
        t.due = earliestDue + t.interval;
      } else {
        timers.delete(earliestId);
      }
      totalFired++;
      try {
        if (typeof t.fn === 'function') t.fn.apply(global, t.args);
      } catch (err) {
        const msg = err && err.message ? `${err.name || 'Error'}: ${err.message}` : String(err);
        __sim_record_error(msg);
      }
    }
    __sim_set_pending_timers(timers.size);
    return totalFired;
  }

  global.__farsiteClock = {
    freeze(tsMs) {
      clockFrozen = true;
      frozenNowMs = (tsMs !== null && tsMs !== undefined) ? Number(tsMs) : currentNowMs();
      return JSON.stringify({ frozen: true, now_ms: frozenNowMs, pending_timers: timers.size });
    },
    set(tsMs) {
      clockFrozen = true;
      frozenNowMs = Number(tsMs);
      const fired = fireDueUpTo(frozenNowMs);
      return JSON.stringify({ frozen: true, now_ms: frozenNowMs, fired, pending_timers: timers.size });
    },
    fastForward(ms) {
      const delta = Math.max(0, Number(ms) || 0);
      if (!clockFrozen) {
        clockFrozen = true;
        frozenNowMs = __sim_now_ms() + virtualClockOffsetMs;
      }
      const target = frozenNowMs + delta;
      const fired = fireDueUpTo(target);
      frozenNowMs = target;
      return JSON.stringify({ frozen: true, now_ms: frozenNowMs, advanced_ms: delta, fired, pending_timers: timers.size });
    },
    step(frames, fps) {
      const count = Math.max(1, Math.min(600, Math.round(Number(frames) || 1)));
      const rate = Math.max(1, Math.min(240, Number(fps) || 60));
      const frameMs = 1000 / rate;
      if (!clockFrozen) {
        clockFrozen = true;
        frozenNowMs = __sim_now_ms() + virtualClockOffsetMs;
      }
      let fired = 0;
      for (let i = 0; i < count; i++) {
        frozenNowMs += frameMs;
        fired += fireDueUpTo(frozenNowMs);
      }
      return JSON.stringify({
        frozen: true,
        frames: count,
        fps: rate,
        frame_ms: Number(frameMs.toFixed(3)),
        now_ms: Math.round(frozenNowMs),
        fired,
        pending_timers: timers.size,
      });
    },
    pending() {
      const now = currentNowMs();
      const list = Array.from(timers.entries())
        .map(([id, t]) => ({
          id,
          kind: t.interval !== null ? 'interval' : 'timeout',
          due_in_ms: Math.max(0, Math.round(t.due - now)),
          interval_ms: t.interval,
        }))
        .sort((a, b) => a.due_in_ms - b.due_in_ms);
      return JSON.stringify({ frozen: clockFrozen, now_ms: now, timers: list });
    },
    next() {
      if (!clockFrozen) {
        clockFrozen = true;
        frozenNowMs = __sim_now_ms() + virtualClockOffsetMs;
      }
      let nextDue = null;
      for (const t of timers.values()) {
        if (nextDue === null || t.due < nextDue) nextDue = t.due;
      }
      if (nextDue === null) {
        return JSON.stringify({ frozen: clockFrozen, now_ms: frozenNowMs, jumped_ms: 0, fired: 0, pending_timers: 0 });
      }
      const jumped = Math.max(0, Math.round(nextDue - frozenNowMs));
      frozenNowMs = nextDue;
      const fired = fireDueUpTo(frozenNowMs);
      return JSON.stringify({ frozen: clockFrozen, now_ms: frozenNowMs, jumped_ms: jumped, fired, pending_timers: timers.size });
    },
    resume() {
      if (clockFrozen) {
        virtualClockOffsetMs = frozenNowMs - __sim_now_ms();
        clockFrozen = false;
      }
      return JSON.stringify({ frozen: false, now_ms: currentNowMs(), pending_timers: timers.size });
    },
  };

  global.setTimeout = function (fn, delay) {
    const id = nextTimerId++;
    const args = Array.prototype.slice.call(arguments, 2);
    const ms = Math.max(0, Number(delay) || 0);
    timers.set(id, { fn, args, due: currentNowMs() + ms, interval: null });
    __sim_set_pending_timers(timers.size);
    return id;
  };
  global.clearTimeout = function (id) {
    timers.delete(Number(id));
    __sim_set_pending_timers(timers.size);
  };
  global.setInterval = function (fn, delay) {
    const id = nextTimerId++;
    const args = Array.prototype.slice.call(arguments, 2);
    const ms = Math.max(10, Number(delay) || 10);
    timers.set(id, { fn, args, due: currentNowMs() + ms, interval: ms });
    __sim_set_pending_timers(timers.size);
    return id;
  };
  global.clearInterval = global.clearTimeout;
  global.requestAnimationFrame = function (fn) {
    return global.setTimeout(function () { fn(currentNowMs()); }, 0);
  };
  global.cancelAnimationFrame = global.clearTimeout;

  global.__sim_fire_due_timers = function () {
    const now = currentNowMs();
    let fired = 0;
    for (const [id, t] of Array.from(timers.entries())) {
      if (t.due <= now) {
        if (t.interval !== null) {
          t.due = now + t.interval;
        } else {
          timers.delete(id);
        }
        fired++;
        try {
          if (typeof t.fn === 'function') t.fn.apply(global, t.args);
        } catch (err) {
          const msg = err && err.message ? `${err.name || 'Error'}: ${err.message}` : String(err);
          __sim_record_error(msg);
        }
      }
    }
    __sim_set_pending_timers(timers.size);
    return fired;
  };

  // --- MutationObserver ---
  const observers = new Set();
  function notifyObservers(targetId, type, attrName) {
    if (observers.size === 0) return;
    const record = { type, target: wrapElement(targetId), attributeName: attrName || null };
    for (const obs of observers) {
      if (obs._matches(targetId, type)) {
        obs._queue.push(record);
        if (!obs._scheduled) {
          obs._scheduled = true;
          Promise.resolve().then(function () {
            obs._scheduled = false;
            const batch = obs._queue.splice(0, obs._queue.length);
            if (batch.length > 0) {
              try {
                obs._cb(batch, obs);
              } catch (err) {
                __sim_record_error(String(err));
              }
            }
          });
        }
      }
    }
  }

  class MutationObserver {
    constructor(cb) {
      this._cb = cb;
      this._targets = [];
      this._queue = [];
      this._scheduled = false;
    }
    observe(target, options) {
      if (!target || typeof target.__id !== 'number') return;
      this._targets.push({ id: target.__id, opts: options || {} });
      observers.add(this);
    }
    disconnect() {
      this._targets = [];
      this._queue = [];
      observers.delete(this);
    }
    takeRecords() {
      return this._queue.splice(0, this._queue.length);
    }
    _matches(nodeId, type) {
      for (const t of this._targets) {
        const typeOk =
          (type === 'attributes' && t.opts.attributes) ||
          (type === 'childList' && t.opts.childList) ||
          (type === 'characterData' && t.opts.characterData) ||
          (!t.opts.attributes && !t.opts.childList && !t.opts.characterData);
        if (!typeOk) continue;
        if (t.id === nodeId) return true;
        if (t.opts.subtree) {
          let cur = __sim_parent_id(nodeId);
          while (cur >= 0) {
            if (cur === t.id) return true;
            cur = __sim_parent_id(cur);
          }
        }
      }
      return false;
    }
  }
  global.MutationObserver = MutationObserver;

  // --- Events ---
  class Event {
    constructor(type, init) {
      init = init || {};
      this.type = String(type);
      this.bubbles = Boolean(init.bubbles);
      this.cancelable = Boolean(init.cancelable);
      this.isTrusted = Boolean(init.trusted);
      this.key = init.key || '';
      this.code = init.code || '';
      this.ctrlKey = Boolean(init.ctrlKey);
      this.shiftKey = Boolean(init.shiftKey);
      this.altKey = Boolean(init.altKey);
      this.metaKey = Boolean(init.metaKey);
      this.button = Number(init.button || 0);
      this.defaultPrevented = false;
      this._stopped = false;
      this.target = null;
      this.currentTarget = null;
    }
    preventDefault() {
      if (this.cancelable) this.defaultPrevented = true;
    }
    stopPropagation() {
      this._stopped = true;
    }
    stopImmediatePropagation() {
      this._stopped = true;
    }
  }
  class CustomEvent extends Event {
    constructor(type, init) {
      super(type, init);
      this.detail = init && 'detail' in init ? init.detail : null;
    }
  }
  global.Event = Event;
  global.CustomEvent = CustomEvent;
  global.MouseEvent = Event;
  global.KeyboardEvent = Event;
  global.FocusEvent = Event;
  global.DragEvent = Event;

  // --- DOM Wrapper Cache (canonical identity: el1 === el2) ---
  const elementCache = new Map();
  const listenerMap = new Map(); // nodeId -> Map<type, Set<fn>>

  function getListeners(nodeId, type) {
    const byType = listenerMap.get(nodeId);
    if (!byType) return [];
    const set = byType.get(type);
    return set ? Array.from(set) : [];
  }

  class DOMTokenList {
    constructor(el) {
      this._el = el;
    }
    _tokens() {
      const raw = this._el.getAttribute('class') || '';
      return raw.split(/\s+/).filter(Boolean);
    }
    _save(list) {
      this._el.setAttribute('class', list.join(' '));
    }
    contains(tok) {
      return this._tokens().includes(tok);
    }
    add() {
      const list = this._tokens();
      for (const tok of arguments) {
        if (tok && !list.includes(tok)) list.push(tok);
      }
      this._save(list);
    }
    remove() {
      const drop = new Set(arguments);
      this._save(this._tokens().filter((t) => !drop.has(t)));
    }
    toggle(tok, force) {
      const has = this.contains(tok);
      const want = force === undefined ? !has : Boolean(force);
      if (want) this.add(tok);
      else this.remove(tok);
      return want;
    }
  }

  class Element {
    constructor(id) {
      this.__id = id;
      this.scrollTop = 0;
      this.scrollLeft = 0;
    }
    get id() { return this.getAttribute('id') || ''; }
    set id(v) { this.setAttribute('id', String(v)); }
    get className() { return this.getAttribute('class') || ''; }
    set className(v) { this.setAttribute('class', String(v)); }
    get classList() { return new DOMTokenList(this); }
    get tagName() { return (__sim_tag_name(this.__id) || '').toUpperCase(); }
    get nodeName() { return this.tagName; }
    get parentNode() {
      const p = __sim_parent_id(this.__id);
      return p >= 0 ? wrapElement(p) : null;
    }
    get parentElement() { return this.parentNode; }
    get children() {
      return JSON.parse(__sim_child_ids(this.__id)).map(wrapElement);
    }
    get textContent() { return __sim_get_text(this.__id); }
    set textContent(v) {
      __sim_set_text(this.__id, String(v == null ? '' : v));
      notifyObservers(this.__id, 'characterData', null);
    }
    get innerText() { return this.textContent; }
    set innerText(v) { this.textContent = v; }
    get innerHTML() { return __sim_get_text(this.__id); }
    set innerHTML(v) {
      __sim_set_inner_html(this.__id, String(v == null ? '' : v));
      notifyObservers(this.__id, 'childList', null);
    }
    get value() {
      const v = this.getAttribute('value');
      if (v !== null) return v;
      if (this.tagName === 'SELECT') {
        const opts = this.querySelectorAll('option');
        const sel = opts.find((o) => o.getAttribute('selected') !== null) || opts[0];
        if (sel) return sel.getAttribute('value') !== null ? sel.getAttribute('value') : sel.textContent;
      }
      return '';
    }
    set value(v) {
      this.setAttribute('value', String(v == null ? '' : v));
    }
    get checked() { return this.getAttribute('checked') !== null; }
    set checked(v) {
      if (v) this.setAttribute('checked', '');
      else this.removeAttribute('checked');
    }
    get disabled() { return this.getAttribute('disabled') !== null; }
    set disabled(v) {
      if (v) this.setAttribute('disabled', '');
      else this.removeAttribute('disabled');
    }
    get width() {
      const a = this.getAttribute('width');
      return a !== null ? (parseInt(a, 10) || 0) : (this.tagName === 'CANVAS' ? 300 : 0);
    }
    set width(v) {
      const n = parseInt(v, 10) || 0;
      this.setAttribute('width', String(n));
      if (this.tagName === 'CANVAS') {
        __sim_canvas_op(this.__id, JSON.stringify({ op: 'resize', w: n, h: this.height }));
      }
    }
    get height() {
      const a = this.getAttribute('height');
      return a !== null ? (parseInt(a, 10) || 0) : (this.tagName === 'CANVAS' ? 150 : 0);
    }
    set height(v) {
      const n = parseInt(v, 10) || 0;
      this.setAttribute('height', String(n));
      if (this.tagName === 'CANVAS') {
        __sim_canvas_op(this.__id, JSON.stringify({ op: 'resize', w: this.width, h: n }));
      }
    }
    getContext(kind) {
      if (this.tagName !== 'CANVAS') return null;
      const k = String(kind || '').toLowerCase();
      if (k === 'webgl' || k === 'webgl2' || k === 'experimental-webgl' || k === 'webgpu') {
        __sim_canvas_op(this.__id, JSON.stringify({ op: 'webglRequested', kind: k }));
        return null;
      }
      if (k !== '2d') return null;
      if (this.__ctx2d) return this.__ctx2d;
      const canvas = this;
      const id = this.__id;
      __sim_canvas_op(id, JSON.stringify({ op: 'init', w: canvas.width, h: canvas.height }));
      let _fillStyle = '#000000';
      let _strokeStyle = '#000000';
      let _lineWidth = 1;
      let _globalAlpha = 1;
      let _font = '10px sans-serif';
      const send = (payload) => __sim_canvas_op(id, JSON.stringify(payload));
      const ctx = {
        canvas,
        get fillStyle() { return _fillStyle; },
        set fillStyle(v) { _fillStyle = String(v); send({ op: 'fillStyle', v: _fillStyle }); },
        get strokeStyle() { return _strokeStyle; },
        set strokeStyle(v) { _strokeStyle = String(v); send({ op: 'strokeStyle', v: _strokeStyle }); },
        get lineWidth() { return _lineWidth; },
        set lineWidth(v) { _lineWidth = Number(v); send({ op: 'lineWidth', v: _lineWidth }); },
        get globalAlpha() { return _globalAlpha; },
        set globalAlpha(v) { _globalAlpha = Number(v); send({ op: 'globalAlpha', v: _globalAlpha }); },
        get font() { return _font; },
        set font(v) { _font = String(v); },
        save() { send({ op: 'save' }); },
        restore() { send({ op: 'restore' }); },
        translate(x, y) { send({ op: 'translate', x: Number(x), y: Number(y) }); },
        clearRect(x, y, rw, rh) { send({ op: 'clearRect', x: Number(x), y: Number(y), rw: Number(rw), rh: Number(rh) }); },
        fillRect(x, y, rw, rh) { send({ op: 'fillRect', x: Number(x), y: Number(y), rw: Number(rw), rh: Number(rh) }); },
        strokeRect(x, y, rw, rh) { send({ op: 'strokeRect', x: Number(x), y: Number(y), rw: Number(rw), rh: Number(rh) }); },
        beginPath() { send({ op: 'beginPath' }); },
        closePath() {},
        moveTo(x, y) { send({ op: 'moveTo', x: Number(x), y: Number(y) }); },
        lineTo(x, y) { send({ op: 'lineTo', x: Number(x), y: Number(y) }); },
        rect(x, y, rw, rh) { send({ op: 'rect', x: Number(x), y: Number(y), rw: Number(rw), rh: Number(rh) }); },
        arc(x, y, r) { send({ op: 'arc', x: Number(x), y: Number(y), r: Number(r) }); },
        fill() { send({ op: 'fill' }); },
        stroke() { send({ op: 'stroke' }); },
        fillText(text, x, y) { send({ op: 'fillText', text: String(text), x: Number(x), y: Number(y) }); },
        measureText(text) { return { width: String(text || '').length * 6 }; },
        getImageData(x, y, rw, rh) {
          const raw = JSON.parse(send({ op: 'getImageData', x: Math.floor(x), y: Math.floor(y), rw: Math.max(1, Math.floor(rw)), rh: Math.max(1, Math.floor(rh)) }) || '[]');
          return { width: Math.floor(rw), height: Math.floor(rh), data: new Uint8ClampedArray(raw) };
        },
        putImageData(imgData, x, y) {
          send({ op: 'putImageData', x: Math.floor(x), y: Math.floor(y), rw: imgData.width, rh: imgData.height, data: Array.from(imgData.data) });
        },
      };
      this.__ctx2d = ctx;
      return ctx;
    }
    toDataURL() {
      if (this.tagName !== 'CANVAS') return '';
      return __sim_canvas_op(this.__id, JSON.stringify({ op: 'toDataURL', w: this.width, h: this.height }));
    }
    get dataset() {
      const self = this;
      return new Proxy(
        {},
        {
          get(_, prop) {
            const kebab = String(prop).replace(/[A-Z]/g, (m) => '-' + m.toLowerCase());
            return self.getAttribute('data-' + kebab) ?? undefined;
          },
          set(_, prop, val) {
            const kebab = String(prop).replace(/[A-Z]/g, (m) => '-' + m.toLowerCase());
            self.setAttribute('data-' + kebab, String(val));
            return true;
          },
        }
      );
    }
    get style() {
      const self = this;
      return new Proxy(
        {},
        {
          set(_, prop, val) {
            if (prop === 'cssText') {
              self.setAttribute('style', String(val));
            } else {
              const kebab = String(prop).replace(/[A-Z]/g, (m) => '-' + m.toLowerCase());
              __sim_set_style(self.__id, kebab, String(val));
              notifyObservers(self.__id, 'attributes', 'style');
            }
            return true;
          },
          get(_, prop) {
            if (prop === 'cssText') return self.getAttribute('style') || '';
            return '';
          },
        }
      );
    }
    getAttribute(name) {
      const val = __sim_get_attr(this.__id, String(name));
      return val === undefined ? null : val;
    }
    setAttribute(name, value) {
      __sim_set_attr(this.__id, String(name), String(value));
      notifyObservers(this.__id, 'attributes', String(name));
    }
    removeAttribute(name) {
      __sim_remove_attr(this.__id, String(name));
      notifyObservers(this.__id, 'attributes', String(name));
    }
    hasAttribute(name) {
      return this.getAttribute(name) !== null;
    }
    appendChild(child) {
      if (child && typeof child.__id === 'number') {
        __sim_append_child(this.__id, child.__id);
        notifyObservers(this.__id, 'childList', null);
      }
      return child;
    }
    remove() {
      const p = __sim_parent_id(this.__id);
      __sim_remove_node(this.__id);
      if (p >= 0) notifyObservers(p, 'childList', null);
    }
    querySelector(sel) {
      const id = __sim_query_selector_in(this.__id, String(sel));
      return id >= 0 ? wrapElement(id) : null;
    }
    querySelectorAll(sel) {
      return JSON.parse(__sim_query_selector_all_in(this.__id, String(sel))).map(wrapElement);
    }
    addEventListener(type, fn) {
      if (typeof fn !== 'function') return;
      const t = String(type).toLowerCase();
      let byType = listenerMap.get(this.__id);
      if (!byType) {
        byType = new Map();
        listenerMap.set(this.__id, byType);
      }
      let set = byType.get(t);
      if (!set) {
        set = new Set();
        byType.set(t, set);
      }
      set.add(fn);
      __sim_register_listener(this.__id, t);
    }
    removeEventListener(type, fn) {
      const t = String(type).toLowerCase();
      const byType = listenerMap.get(this.__id);
      if (!byType) return;
      const set = byType.get(t);
      if (set) {
        set.delete(fn);
        if (set.size === 0) __sim_unregister_listener(this.__id, t);
      }
    }
    dispatchEvent(event) {
      const ev = typeof event === 'string' ? new Event(event, { bubbles: true, cancelable: true }) : event;
      ev.target = this;
      let curId = this.__id;
      let invoked = 0;
      while (curId >= 0) {
        const curEl = wrapElement(curId);
        ev.currentTarget = curEl;
        for (const fn of getListeners(curId, ev.type.toLowerCase())) {
          invoked++;
          try {
            fn.call(curEl, ev);
          } catch (err) {
            const msg = err && err.message ? `${err.name || 'Error'}: ${err.message}` : String(err);
            __sim_record_error(msg);
          }
          if (ev._stopped) break;
        }
        if (ev._stopped || !ev.bubbles) break;
        curId = __sim_parent_id(curId);
      }
      ev._invoked = invoked;
      return !ev.defaultPrevented;
    }
    click() {
      this.dispatchEvent(new Event('click', { bubbles: true, cancelable: true, trusted: false }));
    }
    focus() {
      const prevId = __sim_get_focus();
      if (prevId >= 0 && prevId !== this.__id) {
        const prev = wrapElement(prevId);
        prev.dispatchEvent(new Event('blur', { bubbles: false, cancelable: false, trusted: true }));
        prev.dispatchEvent(new Event('focusout', { bubbles: true, cancelable: false, trusted: true }));
      }
      __sim_focus(this.__id);
      this.dispatchEvent(new Event('focus', { bubbles: false, cancelable: false, trusted: true }));
      this.dispatchEvent(new Event('focusin', { bubbles: true, cancelable: false, trusted: true }));
    }
    blur() {
      if (__sim_get_focus() === this.__id) {
        __sim_clear_focus();
      }
      this.dispatchEvent(new Event('blur', { bubbles: false, cancelable: false, trusted: true }));
      this.dispatchEvent(new Event('focusout', { bubbles: true, cancelable: false, trusted: true }));
    }
  }

  function wrapElement(id) {
    let el = elementCache.get(id);
    if (!el) {
      el = new Element(id);
      elementCache.set(id, el);
    }
    return el;
  }

  function parseKeyChord(raw) {
    const str = String(raw || '');
    const parts = str.split('+');
    const out = { key: str, ctrlKey: false, shiftKey: false, altKey: false, metaKey: false };
    if (parts.length <= 1) return out;
    out.key = parts[parts.length - 1];
    for (let i = 0; i < parts.length - 1; i++) {
      const m = parts[i].toLowerCase();
      if (m === 'control' || m === 'ctrl') out.ctrlKey = true;
      else if (m === 'shift') out.shiftKey = true;
      else if (m === 'alt' || m === 'option') out.altKey = true;
      else if (m === 'meta' || m === 'cmd' || m === 'command') out.metaKey = true;
    }
    return out;
  }

  global.__sim_dispatch_trusted = function (nodeId, type, bubbles, cancelable, key) {
    const el = wrapElement(nodeId);
    const chord = key ? parseKeyChord(key) : { key: '', ctrlKey: false, shiftKey: false, altKey: false, metaKey: false };
    const ev = new Event(type, {
      bubbles,
      cancelable,
      trusted: true,
      key: chord.key,
      ctrlKey: chord.ctrlKey,
      shiftKey: chord.shiftKey,
      altKey: chord.altKey,
      metaKey: chord.metaKey,
      button: type === 'contextmenu' ? 2 : 0,
    });
    el.dispatchEvent(ev);
    return JSON.stringify({
      default_prevented: Boolean(ev.defaultPrevented),
      listeners_invoked: ev._invoked || 0,
    });
  };

  // --- Document ---
  global.document = {
    get title() { return __sim_get_title(); },
    get URL() { return __sim_get_url(); },
    get activeElement() {
      const id = __sim_get_focus();
      if (id >= 0) return wrapElement(id);
      const bodyId = __sim_query_selector('body');
      return bodyId >= 0 ? wrapElement(bodyId) : null;
    },
    get body() {
      const id = __sim_query_selector('body');
      return id >= 0 ? wrapElement(id) : null;
    },
    get documentElement() {
      const id = __sim_query_selector('html');
      return id >= 0 ? wrapElement(id) : null;
    },
    getElementById: function (id) {
      const nid = __sim_get_element_by_id(String(id));
      return nid >= 0 ? wrapElement(nid) : null;
    },
    querySelector: function (sel) {
      const nid = __sim_query_selector(String(sel));
      return nid >= 0 ? wrapElement(nid) : null;
    },
    querySelectorAll: function (sel) {
      return JSON.parse(__sim_query_selector_all(String(sel))).map(wrapElement);
    },
    createElement: function (tag) {
      return wrapElement(__sim_create_element(String(tag)));
    },
    createTextNode: function (text) {
      return wrapElement(__sim_create_text_node(String(text)));
    },
    addEventListener: function (type, fn) {
      const root = global.document.documentElement;
      if (root) root.addEventListener(type, fn);
    },
  };

  // --- Storage & History & URL ---
  function makeStorage(kind) {
    return {
      getItem: function (k) {
        const v = __sim_storage_get(kind, String(k));
        return v === undefined ? null : v;
      },
      setItem: function (k, v) { __sim_storage_set(kind, String(k), String(v)); },
      removeItem: function (k) { __sim_storage_remove(kind, String(k)); },
      clear: function () { __sim_storage_clear(kind); },
      get length() { return __sim_storage_len(kind); },
    };
  }
  global.localStorage = makeStorage('local');
  global.sessionStorage = makeStorage('session');

  global.history = {
    pushState: function (_state, _title, url) {
      if (url !== undefined && url !== null) __sim_history_push(String(url));
    },
    replaceState: function (_state, _title, url) {
      if (url !== undefined && url !== null) __sim_history_push(String(url));
    },
  };

  global.location = {
    get href() { return __sim_get_url(); },
  };

  class URL {
    constructor(input, base) {
      const resolved = JSON.parse(__sim_parse_url(String(input), base ? String(base) : ''));
      if (resolved.error) throw new TypeError(resolved.error);
      this.href = resolved.href;
      this.protocol = resolved.protocol;
      this.host = resolved.host;
      this.hostname = resolved.hostname;
      this.port = resolved.port;
      this.pathname = resolved.pathname;
      this.search = resolved.search;
      this.hash = resolved.hash;
      this.origin = resolved.origin;
    }
    toString() { return this.href; }
  }
  global.URL = URL;

  // --- Fetch & XMLHttpRequest ---
  let nextFetchId = 1;
  const pendingFetches = new Map();

  class Response {
    constructor(info) {
      this.status = info.status;
      this.ok = info.status >= 200 && info.status < 300;
      this.url = info.url;
      this._body = info.body || '';
      this.headers = new Map(info.headers || []);
    }
    text() { return Promise.resolve(this._body); }
    json() { return Promise.resolve(JSON.parse(this._body)); }
  }
  global.Response = Response;

  global.fetch = function (input, init) {
    init = init || {};
    const url = typeof input === 'string' ? input : (input && input.url ? input.url : String(input));
    const method = (init.method || 'GET').toUpperCase();
    const body = init.body != null ? String(init.body) : '';
    const headers = init.headers ? JSON.stringify(init.headers) : '{}';
    const id = nextFetchId++;
    return new Promise(function (resolve, reject) {
      pendingFetches.set(id, { resolve, reject });
      __sim_fetch_start(id, method, url, headers, body);
    });
  };

  global.__sim_resolve_fetch = function (id, ok, payloadJson) {
    const entry = pendingFetches.get(id);
    if (!entry) return;
    pendingFetches.delete(id);
    if (ok) {
      entry.resolve(new Response(JSON.parse(payloadJson)));
    } else {
      entry.reject(new Error(payloadJson));
    }
  };

  class XMLHttpRequest {
    constructor() {
      this.readyState = 0;
      this.status = 0;
      this.responseText = '';
      this.onload = null;
      this.onerror = null;
      this._method = 'GET';
      this._url = '';
      this._headers = {};
    }
    open(method, url) {
      this._method = String(method).toUpperCase();
      this._url = String(url);
      this.readyState = 1;
    }
    setRequestHeader(k, v) {
      this._headers[String(k)] = String(v);
    }
    send(body) {
      const self = this;
      global.fetch(this._url, { method: this._method, headers: this._headers, body })
        .then(function (resp) {
          self.status = resp.status;
          return resp.text().then(function (t) {
            self.responseText = t;
            self.readyState = 4;
            if (typeof self.onload === 'function') self.onload();
          });
        })
        .catch(function (err) {
          self.readyState = 4;
          if (typeof self.onerror === 'function') self.onerror(err);
        });
    }
  }
  global.XMLHttpRequest = XMLHttpRequest;

  // --- Phase 9: Focus cycling, Popup capture, and Session-isolated virtual clipboard ---
  global.__farsitePopups = [];
  global.open = function (url) {
    const targetUrl = url !== undefined && url !== null ? String(url) : 'about:blank';
    global.__farsitePopups.push(targetUrl);
    return { closed: false, location: { href: targetUrl }, close() { this.closed = true; } };
  };
  global.__farsiteDrainPopups = function () {
    return JSON.stringify(global.__farsitePopups.splice(0, global.__farsitePopups.length));
  };

  global.__farsiteFocusNext = function (reverse) {
    const focusables = global.document.querySelectorAll(
      'a[href], button:not([disabled]), input:not([disabled]):not([type="hidden"]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])'
    );
    if (!focusables || focusables.length === 0) return -1;
    const curId = __sim_get_focus();
    const idx = focusables.findIndex((el) => el.__id === curId);
    let nextIdx;
    if (idx < 0) {
      nextIdx = reverse ? focusables.length - 1 : 0;
    } else {
      nextIdx = reverse
        ? (idx - 1 + focusables.length) % focusables.length
        : (idx + 1) % focusables.length;
    }
    focusables[nextIdx].focus();
    return focusables[nextIdx].__id;
  };

  global.window = global;
  global.self = global;
})(globalThis);
