(function () {
  if (globalThis.__farsitePreloadInstalled) return;
  globalThis.__farsitePreloadInstalled = true;
  const OrigDate = globalThis.Date;

  // Bound each database operation and reject blocked requests without leaving pending writes.
  function idbOpen(name, version, deadline, upgrade) {
    return new Promise((resolve, reject) => {
      const request = version === undefined ? indexedDB.open(name) : indexedDB.open(name, version);
      let settled = false;
      const fail = (error) => {
        if (settled) return;
        settled = true;
        origClearTimeout(timer);
        reject(error || new Error("IndexedDB open failed"));
      };
      const timer = origSetTimeout(() => fail(new Error("IndexedDB open timed out")), Math.max(0, deadline - OrigDate.now()));
      request.onblocked = () => fail(new Error("IndexedDB open blocked: " + name));
      request.onerror = () => fail(request.error);
      request.onupgradeneeded = () => {
        if (settled || !upgrade) {
          request.transaction.abort();
          fail(new Error("IndexedDB database disappeared: " + name));
          return;
        }
        try { upgrade(request.result); }
        catch (error) {
          request.transaction.abort();
          fail(error);
        }
      };
      request.onsuccess = () => {
        const db = request.result;
        if (settled) { db.close(); return; }
        settled = true;
        origClearTimeout(timer);
        db.onversionchange = () => db.close();
        resolve(db);
      };
    });
  }

  function idbTransaction(db, stores, mode, deadline, work) {
    return new Promise((resolve, reject) => {
      const tx = db.transaction(stores, mode);
      const timer = origSetTimeout(() => {
        try { tx.abort(); } catch (_) {}
        reject(new Error("IndexedDB transaction timed out"));
      }, Math.max(0, deadline - OrigDate.now()));
      tx.oncomplete = () => { origClearTimeout(timer); resolve(); };
      tx.onabort = () => {
        origClearTimeout(timer);
        reject(tx.error || new Error("IndexedDB transaction aborted"));
      };
      try { work(tx); }
      catch (error) {
        origClearTimeout(timer);
        tx.abort();
        reject(error);
      }
    });
  }

  async function idbDatabaseList(deadline) {
    if (typeof indexedDB.databases !== "function") {
      throw new Error("IndexedDB database enumeration unavailable");
    }
    let timer;
    try {
      return await Promise.race([
        indexedDB.databases(),
        new Promise((_, reject) => {
          timer = origSetTimeout(() => reject(new Error("IndexedDB enumeration timed out")), Math.max(0, deadline - OrigDate.now()));
        }),
      ]);
    } finally { origClearTimeout(timer); }
  }

  globalThis.__farsiteDumpIndexedDb = async function () {
    const deadline = OrigDate.now() + 10000;
    const databases = await idbDatabaseList(deadline);
    if (databases.length > 100) throw new Error("IndexedDB database limit exceeded");
    const result = [];
    let records = 0;
    for (const info of databases) {
      const db = await idbOpen(info.name, undefined, deadline);
      try {
        const names = Array.from(db.objectStoreNames);
        if (names.length > 100) throw new Error("IndexedDB store limit exceeded");
        const stores = [];
        if (names.length) await idbTransaction(db, names, "readonly", deadline, (tx) => {
          for (const name of names) {
            const store = tx.objectStore(name);
            const entries = [];
            stores.push({ name, key_path: store.keyPath, auto_increment: store.autoIncrement, entries });
            const request = store.openCursor();
            request.onsuccess = () => {
              const cursor = request.result;
              if (!cursor) return;
              if (++records > 10000 || OrigDate.now() >= deadline) {
                tx.abort();
                return;
              }
              entries.push({ key: cursor.key, value: cursor.value });
              cursor.continue();
            };
          }
        });
        result.push({ name: db.name, version: db.version, stores });
      } finally { db.close(); }
    }
    return result;
  };

  globalThis.__farsiteRestoreIndexedDb = async function (dbs) {
    const deadline = OrigDate.now() + 10000;
    if (!Array.isArray(dbs) || dbs.length > 100) throw new Error("Invalid IndexedDB state");
    let records = 0;
    // Validate limits before changing any databases.
    for (const saved of dbs) {
      if (!Array.isArray(saved.stores) || saved.stores.length > 100) throw new Error("Invalid IndexedDB stores");
      for (const store of saved.stores) {
        if (!Array.isArray(store.entries)) throw new Error("Invalid IndexedDB entries");
        records += store.entries.length;
        if (records > 10000) throw new Error("IndexedDB record limit exceeded");
      }
    }
    for (const saved of dbs) {
      const db = await idbOpen(saved.name, saved.version, deadline, (db) => {
        for (const store of saved.stores) {
          if (!db.objectStoreNames.contains(store.name)) {
            db.createObjectStore(store.name, { keyPath: store.key_path, autoIncrement: store.auto_increment });
          }
        }
      });
      try {
        const names = saved.stores.map((store) => store.name);
        if (names.length) await idbTransaction(db, names, "readwrite", deadline, (tx) => {
          for (const savedStore of saved.stores) {
            const store = tx.objectStore(savedStore.name);
            if (JSON.stringify(store.keyPath) !== JSON.stringify(savedStore.key_path) ||
                store.autoIncrement !== savedStore.auto_increment) {
              throw new Error("IndexedDB store schema mismatch: " + store.name);
            }
            store.clear();
            for (const entry of savedStore.entries) {
              if (store.keyPath === null) store.put(entry.value, entry.key);
              else store.put(entry.value);
            }
          }
        });
      } finally { db.close(); }
    }
    return true;
  };

  // Keep recently created Blob objects available even after the page revokes the URL.
  if (typeof URL.createObjectURL === "function") {
    const createObjectURL = URL.createObjectURL;
    const captured = Object.create(null);
    const order = [];
    globalThis.__farsiteBlobs = captured;
    URL.createObjectURL = function (object) {
      const url = createObjectURL.call(this, object);
      if (object instanceof Blob) {
        captured[url] = object;
        order.push(url);
        if (order.length > 64) delete captured[order.shift()];
      }
      return url;
    };
  }


  // Extend the shared socket shim with browser-native event and binary capture.
  // The shared shim still owns connection IDs, mock registration, and message delivery.
  const realtime = globalThis.__farsiteWs;
  if (realtime) {
    const connections = new Map();
    const socketRecords = new WeakMap();
    const messages = [];
    const seenEvents = new WeakSet();
    const originalList = realtime.list.bind(realtime);
    const encodeBytes = (bytes) => {
      let binary = "";
      for (let i = 0; i < bytes.length; i += 8192) {
        binary += String.fromCharCode(...bytes.subarray(i, i + 8192));
      }
      return { encoding: "base64", data: btoa(binary) };
    };
    function capture(rec, direction, data, event) {
      if (event) {
        if (seenEvents.has(event)) return;
        seenEvents.add(event);
      }
      const row = {
        id: rec.id, kind: rec.kind, url: rec.url, direction,
        data: null, decoded: null, is_heartbeat: false, ts_ms: OrigDate.now(),
      };
      if (event && rec.kind === "sse") {
        row.event = event.type;
        row.lastEventId = event.lastEventId || "";
      }
      if (typeof data === "string") {
        row.data = data;
        const trimmed = data.trim();
        row.is_heartbeat = ["", "ping", "pong", "2", "3"].includes(trimmed);
        if (trimmed.startsWith("{") || trimmed.startsWith("[")) {
          try {
            row.decoded = JSON.parse(trimmed);
            if (trimmed.length < 120 && row.decoded) {
              const type = String(row.decoded.type || row.decoded.op || row.decoded.event || "").toLowerCase();
              row.is_heartbeat ||= ["ping", "pong", "heartbeat", "keepalive"].includes(type);
            }
          } catch (_) {}
        }
      } else if (data instanceof ArrayBuffer) {
        row.data = encodeBytes(new Uint8Array(data));
      } else if (ArrayBuffer.isView(data)) {
        row.data = encodeBytes(new Uint8Array(data.buffer, data.byteOffset, data.byteLength));
      } else if (data instanceof Blob) {
        row.data = { encoding: "base64", data: null };
        data.arrayBuffer().then(
          (buffer) => { row.data = encodeBytes(new Uint8Array(buffer)); },
          () => { row.data = { encoding: "base64", data: null, error: "Blob read failed" }; }
        );
      } else {
        row.data = String(data ?? "");
      }
      if (row.is_heartbeat) rec.heartbeats_coalesced++;
      messages.push(row);
      if (messages.length > 400) messages.shift();
    }

    function watchEvent(socket, type, addListener) {
      const rec = socketRecords.get(socket);
      if (!rec || rec.types.has(type)) return;
      rec.types.add(type);
      addListener.call(socket, type, (event) => {
        if ("data" in event) capture(rec, "in", event.data, event);
      });
    }

    function watchConnection(socket, kind) {
      const entries = JSON.parse(originalList());
      const entry = entries[entries.length - 1];
      if (!entry) return socket;
      const rec = { ...entry, socket, types: new Set(), heartbeats_coalesced: 0, closeCode: null, closeReason: null };
      connections.set(rec.id, rec);
      if (connections.size > 200) connections.delete(connections.keys().next().value);
      socketRecords.set(socket, rec);
      const addListener = socket.addEventListener;
      if (Object.prototype.hasOwnProperty.call(socket, "_emit")) {
        const inject = socket._injectInbound;
        const beforeOpen = new Map();
        let opening = true;
        let replaying = false;
        addListener.call(socket, "open", () => {
          opening = false;
          replaying = true;
          Promise.resolve().then(() => { replaying = false; beforeOpen.clear(); });
        });
        socket._injectInbound = function (message) {
          const count = beforeOpen.get(message) || 0;
          if (opening) beforeOpen.set(message, count + 1);
          else if (replaying && count > 0) {
            beforeOpen.set(message, count - 1);
            return;
          }
          return inject.call(this, message);
        };
      }
      watchEvent(socket, "message", addListener);
      if (kind === "ws") {
        addListener.call(socket, "close", (event) => {
          rec.closeCode = event.code ?? null;
          rec.closeReason = event.reason ?? "";
        });
        const send = socket.send;
        socket.send = function (data) {
          const result = send.call(this, data);
          capture(rec, "out", data);
          return result;
        };
      } else if (Object.prototype.hasOwnProperty.call(socket, "addEventListener")) {
        // Mock EventSources have their own listener registry.
        socket.addEventListener = function (type, listener, options) {
          watchEvent(this, String(type), addListener);
          return addListener.call(this, type, listener, options);
        };
      }
      return socket;
    }

    if (typeof WebSocket === "function") {
      const Original = WebSocket;
      globalThis.WebSocket = function (url, protocols) {
        return watchConnection(protocols === undefined ? new Original(url) : new Original(url, protocols), "ws");
      };
      globalThis.WebSocket.prototype = Original.prototype;
      for (const name of ["CONNECTING", "OPEN", "CLOSING", "CLOSED"]) {
        globalThis.WebSocket[name] = Original[name];
      }
    }
    if (typeof EventSource === "function") {
      const Original = EventSource;
      const addListener = Original.prototype.addEventListener;
      if (typeof addListener === "function") {
        Original.prototype.addEventListener = function (type, listener, options) {
          watchEvent(this, String(type), addListener);
          return addListener.call(this, type, listener, options);
        };
      }
      globalThis.EventSource = function (url, options) {
        return watchConnection(options === undefined ? new Original(url) : new Original(url, options), "sse");
      };
      globalThis.EventSource.prototype = Original.prototype;
      globalThis.EventSource.CONNECTING = 0;
      globalThis.EventSource.OPEN = 1;
      globalThis.EventSource.CLOSED = 2;
    }
    realtime.list = function () {
      return JSON.stringify(JSON.parse(originalList()).map((entry) => {
        const rec = connections.get(entry.id);
        if (!rec) return entry;
        const readyState = rec.socket.readyState;
        const closed = readyState === (rec.kind === "ws" ? 3 : 2);
        return {
          ...entry, status: closed ? "closed" : readyState === 0 ? "connecting" : entry.status,
          heartbeats_coalesced: rec.heartbeats_coalesced,
          subprotocol: rec.socket.protocol || "",
          readyState, closeCode: rec.closeCode, closeReason: rec.closeReason,
        };
      }));
    };
    realtime.messages = function (id, includeHeartbeats, limit) {
      const rows = messages.filter((m) => !id || m.id === Number(id));
      const coalesced = rows.filter((m) => m.is_heartbeat).length;
      const visible = includeHeartbeats ? rows : rows.filter((m) => !m.is_heartbeat);
      return JSON.stringify({ messages: visible.slice(-Math.max(1, Number(limit) || 50)), heartbeats_coalesced: coalesced });
    };
    realtime.hasMatch = function (pattern) {
      const pat = String(pattern || "");
      return JSON.stringify(messages.find((m) => !m.is_heartbeat &&
        (typeof m.data === "string" ? m.data : m.data?.data || "").includes(pat)) || null);
    };
  }

  // Stealth guard: keep navigator.webdriver false.
  try {
    Object.defineProperty(Navigator.prototype, "webdriver", {
      get: () => false,
      configurable: true,
    });
  } catch (_) {}

  const shadowRoots = new WeakMap();
  const listenerMap = new WeakMap();
  const nodeIds = new WeakMap();
  const byId = new Map();
  const observedRoots = new WeakSet();
  const dirtyIds = new Set();
  const removedIds = new Set();
  let nextId = 1;
  let lastPruneTs = OrigDate.now();
  let lastMutationTs = OrigDate.now();
  const consoleLogs = [];
  const jsErrors = [];

  // Capture console logs & uncaught JS errors without needing Runtime.enable.
  for (const level of ["log", "info", "warn", "error", "debug"]) {
    const orig = console[level];
    if (typeof orig === "function") {
      console[level] = function (...args) {
        try {
          if (consoleLogs.length >= 200) consoleLogs.shift();
          consoleLogs.push({
            level,
            message: args
              .map((a) => {
                if (typeof a === "string") return a;
                try {
                  return JSON.stringify(a);
                } catch (_) {
                  return String(a);
                }
              })
              .join(" "),
          });
        } catch (_) {}
        return orig.apply(this, args);
      };
    }
  }
  globalThis.addEventListener("error", (ev) => {
    try {
      if (jsErrors.length >= 100) jsErrors.shift();
      jsErrors.push(ev && ev.message ? String(ev.message) : "uncaught error");
    } catch (_) {}
  });
  globalThis.addEventListener("unhandledrejection", (ev) => {
    try {
      if (jsErrors.length >= 100) jsErrors.shift();
      jsErrors.push("UnhandledRejection: " + String(ev && ev.reason));
    } catch (_) {}
  });
  globalThis.addEventListener(
    "webglcontextlost",
    (ev) => {
      try {
        if (jsErrors.length >= 100) jsErrors.shift();
        jsErrors.push(
          "WebGLContextLost: " + String((ev && ev.statusMessage) || "context lost"),
        );
      } catch (_) {}
    },
    true,
  );

  // Intercept open & closed shadow roots.
  const origAttachShadow = Element.prototype.attachShadow;
  if (typeof origAttachShadow === "function") {
    Element.prototype.attachShadow = function (init) {
      const root = origAttachShadow.call(this, init);
      try {
        shadowRoots.set(this, root);
        observeRoot(root);
      } catch (_) {}
      return root;
    };
  }

  // Track event listeners added to DOM targets.
  const origAdd = EventTarget.prototype.addEventListener;
  const origRemove = EventTarget.prototype.removeEventListener;
  if (typeof origAdd === "function") {
    EventTarget.prototype.addEventListener = function (type, listener, options) {
      try {
        if (type && listener) {
          let types = listenerMap.get(this);
          if (!types) {
            types = new Map();
            listenerMap.set(this, types);
          }
          const key = String(type);
          if (!types.has(key)) types.set(key, new Set());
          types.get(key).add(listener);
        }
      } catch (_) {}
      return origAdd.call(this, type, listener, options);
    };
  }
  if (typeof origRemove === "function") {
    EventTarget.prototype.removeEventListener = function (type, listener, options) {
      try {
        const types = listenerMap.get(this);
        const key = String(type);
        const listeners = types && types.get(key);
        if (listeners) {
          listeners.delete(listener);
          if (!listeners.size) types.delete(key);
        }
      } catch (_) {}
      return origRemove.call(this, type, listener, options);
    };
  }

  function ensureId(el) {
    let id = nodeIds.get(el);
    if (!id) {
      id = nextId++;
      nodeIds.set(el, id);
      byId.set(id, new WeakRef(el));
      if (nextId % 1024 === 0 && OrigDate.now() - lastPruneTs >= 10000) pruneIds();
    }
    return id;
  }

  function pruneIds() {
    for (const [id, ref] of byId) {
      if (!ref.deref()) byId.delete(id);
    }
    lastPruneTs = OrigDate.now();
  }

  function observeRoot(root) {
    if (!root || observedRoots.has(root) || typeof MutationObserver !== "function") return;
    try {
      const mo = new MutationObserver((records) => {
        lastMutationTs = OrigDate.now();
        for (const rec of records) {
          if (rec.target && rec.target.nodeType === 1) {
            dirtyIds.add(ensureId(rec.target));
          } else if (rec.target && rec.target.parentElement) {
            dirtyIds.add(ensureId(rec.target.parentElement));
          }
          for (const added of rec.addedNodes || []) {
            if (added && added.nodeType === 1) {
              dirtyIds.add(ensureId(added));
            }
          }
          for (const rem of rec.removedNodes || []) {
            if (rem && rem.nodeType === 1) {
              const rid = nodeIds.get(rem);
              if (rid) removedIds.add(rid);
            }
          }
        }
      });
      mo.observe(root, {
        subtree: true,
        childList: true,
        attributes: true,
        characterData: true,
      });
      observedRoots.add(root);
    } catch (_) {}
  }

  if (document.documentElement) {
    observeRoot(document);
  } else {
    document.addEventListener("DOMContentLoaded", () => observeRoot(document), { once: true });
  }

  function collapseWs(s) {
    return String(s || "").replace(/\s+/g, " ").trim();
  }

  function inferRole(el) {
    const explicit = el.getAttribute("role");
    if (explicit && explicit.trim()) return explicit.trim().toLowerCase();
    const tag = el.tagName.toLowerCase();
    switch (tag) {
      case "a":
        return el.hasAttribute("href") ? "link" : "generic";
      case "button":
      case "summary":
        return "button";
      case "textarea":
        return "textbox";
      case "select":
        return el.multiple || el.size > 1 ? "listbox" : "combobox";
      case "option":
        return "option";
      case "nav":
        return "navigation";
      case "main":
        return "main";
      case "aside":
        return "complementary";
      case "header":
        return "banner";
      case "footer":
        return "contentinfo";
      case "form":
        return "form";
      case "table":
        return "table";
      case "dialog":
        return "dialog";
      case "details":
        return "group";
      case "h1": case "h2": case "h3": case "h4": case "h5": case "h6":
        return "heading";
      case "article":
        return "article";
      case "input": {
        const t = (el.getAttribute("type") || "text").toLowerCase();
        if (t === "checkbox") return "checkbox";
        if (t === "radio") return "radio";
        if (t === "submit" || t === "button" || t === "reset") return "button";
        if (t === "search") return "searchbox";
        if (t === "range") return "slider";
        if (t === "number") return "spinbutton";
        if (t === "image") return "button";
        return "textbox";
      }
      default:
        return el.isContentEditable ? "textbox" : "generic";
    }
  }

  function nameHidden(el) {
    const cs = window.getComputedStyle(el);
    return el.getAttribute("aria-hidden") === "true" ||
      cs.display === "none" || cs.visibility === "hidden" ||
      cs.visibility === "collapse" || cs.contentVisibility === "hidden";
  }

  function referencedNameHidden(el) {
    for (let cur = el; cur; cur = composedParent(cur)) {
      if (nameHidden(cur)) return true;
    }
    return false;
  }

  function nameFromContent(el, includeHidden) {
    function text(node) {
      if (node.nodeType === 3) return node.nodeValue;
      if (node.nodeType !== 1 || (!includeHidden && nameHidden(node))) return "";
      if (node.matches("script,style,noscript,template")) return "";
      const label = node.getAttribute("aria-label") || node.getAttribute("alt");
      if (node !== el && collapseWs(label)) return label;
      const sr = node.shadowRoot || shadowRoots.get(node);
      const assigned = node.tagName === "SLOT" ? node.assignedNodes({ flatten: true }) : [];
      const children = assigned.length ? assigned : (sr || node).childNodes;
      return Array.from(children, text).join(" ");
    }
    return collapseWs(text(el));
  }

  function inferName(el, role, referenced = false) {
    const labelledBy = el.getAttribute("aria-labelledby");
    if (labelledBy && !referenced) {
      const root = el.getRootNode ? el.getRootNode() : document;
      const parts = labelledBy
        .trim().split(/\s+/)
        .map((id) => (root && root.getElementById ? root.getElementById(id) : document.getElementById(id)))
        .filter(Boolean)
        .map((n) => inferName(n, inferRole(n), true));
      const name = collapseWs(parts.filter(Boolean).join(" "));
      if (name) return name;
    }
    const aria = el.getAttribute("aria-label");
    if (aria && aria.trim()) return collapseWs(aria);
    if (el.labels && el.labels.length) {
      const txt = collapseWs(Array.from(el.labels, (label) => nameFromContent(label, referencedNameHidden(label))).join(" "));
      if (txt) return txt;
    }
    const alt = el.getAttribute("alt");
    if (alt && alt.trim()) return collapseWs(alt);
    if (
      referenced ||
      role === "button" ||
      role === "link" ||
      role === "tab" ||
      role === "option" ||
      role === "menuitem" ||
      role === "heading"
    ) {
      const txt = nameFromContent(el, referenced && referencedNameHidden(el));
      if (txt) return referenced ? txt : txt.slice(0, 120);
      if (role === "button" && el.tagName === "INPUT" && el.type !== "password" && el.value) return collapseWs(el.value);
    }
    const title = el.getAttribute("title");
    if (title && title.trim()) return collapseWs(title);
    const placeholder = el.getAttribute("placeholder");
    if (placeholder && placeholder.trim()) return collapseWs(placeholder);
    return null;
  }

  function isUntrustedMarker(el, role) {
    const tag = el.tagName.toLowerCase();
    if (tag === "article" || role === "article" || el.hasAttribute("data-untrusted")) {
      return true;
    }
    const cls = (el.getAttribute("class") || "") + " " + (el.getAttribute("id") || "");
    const tokens = cls.toLowerCase().split(/[^a-z0-9_-]+/);
    for (const t of tokens) {
      if (
        t === "comment" ||
        t === "comments" ||
        t === "review" ||
        t === "reviews" ||
        t === "user-content" ||
        t === "untrusted" ||
        t === "ugc"
      ) {
        return true;
      }
    }
    return false;
  }

  function getListeners(el) {
    const out = new Set();
    const types = listenerMap.get(el);
    if (types) {
      for (const type of types.keys()) out.add(type.toLowerCase());
    }
    for (const attr of ["onclick", "onmousedown", "onpointerdown", "oninput", "onchange", "onsubmit"]) {
      if (el.hasAttribute(attr)) out.add(attr.slice(2));
    }
    return Array.from(out);
  }

  function composedParent(el) {
    return el.assignedSlot || el.parentElement || el.getRootNode().host || null;
  }

  function isInert(el) {
    if (el.closest("[inert]")) return true;
    for (let cur = el; cur; cur = composedParent(cur)) {
      if (cur.hasAttribute("inert")) return true;
    }
    return false;
  }

  function isDisabled(el) {
    if (el.disabled || el.matches(":disabled")) return true;
    for (let cur = el; cur; cur = composedParent(cur)) {
      if (cur.getAttribute("aria-disabled") === "true") return true;
      if (cur.matches("fieldset[disabled]")) {
        const legend = Array.from(cur.children).find((child) => child.tagName === "LEGEND");
        if (!legend || !isAncestorOrSelf(legend, el)) return true;
      }
    }
    return false;
  }

  function matchesSupported(el, selector) {
    try { return el.matches(selector); } catch (_) { return false; }
  }

  function isAncestorOrSelf(ancestor, candidate) {
    let cur = candidate;
    let guard = 0;
    while (cur && guard++ < 256) {
      if (cur === ancestor) return true;
      if (cur.assignedSlot || cur.parentNode) {
        cur = cur.assignedSlot || cur.parentNode;
      } else if (cur.host) {
        cur = cur.host;
      } else {
        break;
      }
    }
    return false;
  }

  function visibleRectPoints(el) {
    const points = [];
    for (const rect of el.getClientRects()) {
      const left = Math.max(0, rect.left), top = Math.max(0, rect.top);
      const right = Math.min(window.innerWidth, rect.right), bottom = Math.min(window.innerHeight, rect.bottom);
      if (right > left && bottom > top) points.push([(left + right) / 2, (top + bottom) / 2]);
    }
    return points;
  }

  function hitTestOcclusion(el, generation) {
    let blocker = null;
    for (const [x, y] of visibleRectPoints(el)) {
      const top = hitElement(el, x, y);
      if (isAncestorOrSelf(el, top)) return null;
      if (!blocker && top) blocker = top;
    }
    return blocker ? `@g${generation}:e${ensureId(blocker)}` : null;
  }

  function hitElement(el, x, y) {
    let root = el.getRootNode();
    let hit = typeof root.elementFromPoint === "function" ? root.elementFromPoint(x, y) : document.elementFromPoint(x, y);
    // A shadow root's local hit result can miss an overlay outside that root.
    while (root.host) {
      const host = root.host;
      root = host.getRootNode();
      const outer = typeof root.elementFromPoint === "function" ? root.elementFromPoint(x, y) : document.elementFromPoint(x, y);
      if (!outer || !isAncestorOrSelf(host, outer)) hit = outer;
    }
    return hit;
  }

  const INTERACTIVE = new Set([
    "button",
    "link",
    "textbox",
    "searchbox",
    "checkbox",
    "radio",
    "combobox",
    "listbox",
    "slider",
    "spinbutton",
    "tab",
    "option",
    "menuitem",
  ]);

  // Browsing-context indices are accessible across origins; URLs are not unique frame identifiers.
  function childFrameIndex(parent, child) {
    for (let i = 0; i < parent.frames.length; i++) {
      if (parent.frames[i] === child) return i;
    }
    return -1;
  }

  function framePath() {
    const path = [];
    try {
      let child = window;
      while (child !== child.parent) {
        const index = childFrameIndex(child.parent, child);
        if (index < 0) return null;
        path.unshift(index);
        child = child.parent;
      }
      return path;
    } catch (_) { return null; }
  }

  globalThis.__farsiteCollectSnapshot = function (frameId, offsetX, offsetY, generation, idBase) {
    const base = Number(idBase || 0);
    const nodes = [];
    const iframeRects = [];
    const frame_path = framePath();
    let active = document.activeElement;
    while (active) {
      const root = active.shadowRoot || shadowRoots.get(active);
      if (!root || !root.activeElement) break;
      active = root.activeElement;
    }
    pruneIds();

    function walk(el, parentOutId, inheritedUntrusted) {
      if (!el || el.nodeType !== 1) return;
      const tag = el.tagName.toLowerCase();
      if (
        tag === "script" ||
        tag === "style" ||
        tag === "noscript" ||
        tag === "head" ||
        tag === "meta" ||
        tag === "link" ||
        tag === "title" ||
        tag === "base"
      ) {
        return;
      }
      const localId = ensureId(el);
      const outId = base + localId;
      const role = inferRole(el);
      const name = inferName(el, role);
      const cs = window.getComputedStyle(el);
      const opacity = cs ? parseFloat(cs.opacity || "1") : 1.0;
      const fontSize = cs ? parseFloat(cs.fontSize || "16") : 16.0;
      const hidden =
        el.hasAttribute("hidden") ||
        el.getAttribute("aria-hidden") === "true" ||
        (cs && (cs.display === "none" || cs.visibility === "hidden"));

      const r = el.getBoundingClientRect();
      const rect =
        r && (r.width > 0 || r.height > 0)
          ? {
              x: r.left + offsetX,
              y: r.top + offsetY,
              width: r.width,
              height: r.height,
            }
          : null;

      const offscreen =
        fontSize <= 0.5 ||
        !rect ||
        rect.width <= 0 ||
        rect.height <= 0 ||
        r.right < -500 ||
        r.bottom < -500;

      const states = [];
      if (isDisabled(el)) states.push("disabled");
      if (isInert(el)) states.push("inert");
      if (el.checked || el.getAttribute("aria-checked") === "true") states.push("checked");
      if (el.indeterminate || el.getAttribute("aria-checked") === "mixed" || el.getAttribute("aria-pressed") === "mixed") states.push("mixed");
      if (el.getAttribute("aria-pressed") === "true") states.push("pressed");
      const summaryDetails = tag === "summary" && el.parentElement && el.parentElement.tagName === "DETAILS"
        ? el.parentElement : null;
      const details = summaryDetails || (tag === "details" ? el : null);
      const expanded = el.getAttribute("aria-expanded") ?? (details ? String(details.open) : null);
      if (expanded === "true") states.push("expanded");
      if (el.selected || el.getAttribute("aria-selected") === "true") states.push("selected");
      if (el.getAttribute("aria-invalid") === "true") states.push("invalid");
      if (el.required || el.getAttribute("aria-required") === "true") states.push("required");
      if (el.readOnly || el.getAttribute("aria-readonly") === "true") states.push("readonly");
      if (active === el) states.push("focused");
      if (hidden) states.push("hidden");

      const listeners = getListeners(el);
      const isInteractive =
        INTERACTIVE.has(role) ||
        listeners.includes("click") ||
        listeners.includes("mousedown") ||
        Boolean(el.isContentEditable);

      let occludedBy = null;
      if (!hidden && isInteractive && rect && rect.width > 0 && rect.height > 0) {
        const occ = hitTestOcclusion(el, generation);
        if (occ) {
          if (base === 0) {
            occludedBy = occ;
          } else {
            const m = occ.match(/@g(\d+):e(\d+)/);
            occludedBy = m ? `@g${m[1]}:e${base + Number(m[2])}` : occ;
          }
        }
      }

      const isPasswordInput = tag === "input" && String(el.type || "").toLowerCase() === "password";
      const attrs = [];
      for (const a of el.attributes || []) {
        const av = isPasswordInput && a.name.toLowerCase() === "value" && a.value ? "[REDACTED]" : a.value;
        attrs.push([a.name, av]);
      }
      if (details && !el.hasAttribute("aria-expanded")) attrs.push(["aria-expanded", expanded]);
      const level = Number(el.getAttribute("aria-level") || (/^h[1-6]$/.test(tag) ? tag[1] : role === "heading" ? 2 : 0));

      let value = null;
      if (tag === "input" || tag === "textarea" || tag === "select") {
        if (el.value !== undefined && el.value !== null && String(el.value).length > 0) {
          value = isPasswordInput ? "[REDACTED]" : String(el.value);
        }
      }

      function cleanText(root, maxLen) {
        let out = "";
        const stack = [root];
        while (stack.length > 0 && out.length < maxLen) {
          const cur = stack.pop();
          if (!cur) continue;
          if (cur.nodeType === 3) {
            const v = cur.nodeValue;
            if (v) out += v + " ";
          } else if (cur.nodeType === 1) {
            const t = cur.tagName ? cur.tagName.toLowerCase() : "";
            if (t === "script" || t === "style" || t === "noscript" || t === "template") continue;
            const kids = cur.childNodes;
            for (let i = kids.length - 1; i >= 0; i--) stack.push(kids[i]);
          }
        }
        return collapseWs(out).slice(0, maxLen);
      }

      const untrusted = inheritedUntrusted || isUntrustedMarker(el, role);
      const rawText = tag === "html" || tag === "body" ? "" : cleanText(el, 2048);

      nodes.push({
        id: outId,
        parent_id: parentOutId,
        frame_id: frameId,
        tag,
        role,
        name,
        value,
        attrs,
        text: rawText,
        states,
        rect,
        occluded_by: occludedBy,
        listeners,
        opacity: Number.isFinite(opacity) ? opacity : 1.0,
        offscreen,
        untrusted_content: untrusted,
        aria_level: role === "heading" && Number.isInteger(level) && level > 0 && level <= 255 ? level : null,
        aria_controls: el.getAttribute("aria-controls"),
        aria_owns: el.getAttribute("aria-owns"),
        aria_activedescendant: el.getAttribute("aria-activedescendant"),
        aria_describedby: el.getAttribute("aria-describedby"),
        aria_errormessage: el.getAttribute("aria-errormessage"),
        is_modal_top_layer: tag === "dialog" && el.open && matchesSupported(el, "dialog:modal"),
        is_popover_open: matchesSupported(el, ":popover-open"),
        is_content_editable: Boolean(el.isContentEditable),
      });

      if (tag === "iframe") {
        const borderLeft = parseFloat(cs.borderLeftWidth) || 0;
        const borderRight = parseFloat(cs.borderRightWidth) || 0;
        const borderTop = parseFloat(cs.borderTopWidth) || 0;
        const borderBottom = parseFloat(cs.borderBottomWidth) || 0;
        const paddingLeft = parseFloat(cs.paddingLeft) || 0;
        const paddingTop = parseFloat(cs.paddingTop) || 0;
        const paddingRight = parseFloat(cs.paddingRight) || 0;
        const paddingBottom = parseFloat(cs.paddingBottom) || 0;
        // DOMRect measures the transformed border box; clientWidth/Height exclude borders.
        const scaleX = r.width / (el.clientWidth + borderLeft + borderRight || 1);
        const scaleY = r.height / (el.clientHeight + borderTop + borderBottom || 1);
        const index = childFrameIndex(window, el.contentWindow);
        iframeRects.push({
          src: el.hasAttribute("srcdoc") ? "about:srcdoc" : (el.src || "about:blank"),
          name: el.getAttribute("name") || "",
          id: el.getAttribute("id") || "",
          owner_node_id: outId,
          frame_path: frame_path && index >= 0 ? [...frame_path, index] : null,
          x: r.left + offsetX,
          y: r.top + offsetY,
          width: r.width,
          height: r.height,
          content_box: {
            x: r.left + offsetX + (borderLeft + paddingLeft) * scaleX,
            y: r.top + offsetY + (borderTop + paddingTop) * scaleY,
            width: Math.max(0, el.clientWidth - paddingLeft - paddingRight) * scaleX,
            height: Math.max(0, el.clientHeight - paddingTop - paddingBottom) * scaleY,
          },
          scale_x: scaleX,
          scale_y: scaleY,
        });
      }

      // Traverse open OR closed shadow root first, then light DOM children.
      const sr = el.shadowRoot || shadowRoots.get(el);
      if (sr) {
        observeRoot(sr);
        for (const child of sr.children || []) {
          walk(child, outId, untrusted);
        }
      }
      for (const child of el.children || []) {
        walk(child, outId, untrusted);
      }
    }

    if (document.documentElement) {
      walk(document.documentElement, null, false);
    }

    const dirtyOut = Array.from(dirtyIds).map((id) => base + id);
    const removedOut = Array.from(removedIds).map((id) => `@g${generation}:e${base + id}`);

    return {
      url: location.href,
      title: document.title || "",
      viewport: [window.innerWidth || 1280, window.innerHeight || 720],
      nodes,
      dirty_ids: dirtyOut,
      removed_refs: removedOut,
      iframe_rects: iframeRects,
      frame_path,
    };
  };

  globalThis.__farsiteClearDirty = function () {
    dirtyIds.clear();
    removedIds.clear();
  };

  globalThis.__farsiteLastMutationAgeMs = function () {
    return OrigDate.now() - lastMutationTs;
  };

  globalThis.__farsiteLocate = function (localId) {
    const wr = byId.get(Number(localId));
    const el = wr ? wr.deref() : null;
    if (!el || !el.isConnected) return null;
    try {
      el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    } catch (_) {}
    const r = el.getBoundingClientRect();
    return {
      x: r.left + r.width * 0.5,
      y: r.top + r.height * 0.5,
      left: r.left,
      top: r.top,
      width: r.width,
      height: r.height,
      tag: el.tagName.toLowerCase(),
      inputType: (el.getAttribute("type") || "").toLowerCase(),
      isEditable: Boolean(el.isContentEditable),
      isSelect: el.tagName.toLowerCase() === "select",
      value: el.value !== undefined ? String(el.value) : null,
    };
  };

  function waitForStableBox(el) {
    return new Promise((resolve) => {
      let previous = el.getBoundingClientRect();
      let stable = 0;
      let moved = false;
      let frame;
      const timer = origSetTimeout(() => {
        if (!el.isConnected) return finish(false);
        const now = el.getBoundingClientRect();
        const stillSame = ["left", "top", "width", "height"].every(
          (key) => Math.abs(now[key] - previous[key]) < 0.25,
        );
        // If headless/background tab throttled rAF before 2 ticks, treat a stationary box as stable.
        finish(!moved && stillSame);
      }, 250);
      function finish(ok) {
        origClearTimeout(timer);
        if (frame !== undefined && origCancelRAF) origCancelRAF(frame);
        resolve(ok);
      }
      function sample() {
        if (!el.isConnected) return finish(false);
        const next = el.getBoundingClientRect();
        const equal = ["left", "top", "width", "height"].every((key) => Math.abs(next[key] - previous[key]) < 0.25);
        if (!equal) moved = true;
        stable = equal ? stable + 1 : 0;
        previous = next;
        if (stable >= 2) return finish(true);
        frame = origRAF(sample);
      }
      frame = origRAF(sample);
    });
  }

  globalThis.__farsitePrepareAction = async function (localId, opts = {}) {
    const el = globalThis.__farsiteResolveElement(localId);
    const result = { ok: false, x: null, y: null, left: null, top: null, width: null, height: null, occluded_by: null, reason: null };
    const fail = (reason) => ({ ...result, reason });
    if (!el || !el.isConnected) return fail("detached");
    try {
      el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    } catch (_) {
      return fail("scroll_failed");
    }
    if (!opts.force && !clkActive && origRAF && !(await waitForStableBox(el))) {
      return fail(el.isConnected ? "unstable" : "detached");
    }
    if (!el.isConnected) return fail("detached");
    const r = el.getBoundingClientRect();
    Object.assign(result, { left: r.left, top: r.top, width: r.width, height: r.height });
    if (!opts.force) {
      if (isInert(el)) return fail("inert");
      if (isDisabled(el)) return fail("disabled");
      if (nameHidden(el)) return fail("hidden");
    }
    const points = opts.offsetX != null || opts.offsetY != null
      ? [[r.left + Number(opts.offsetX ?? r.width / 2), r.top + Number(opts.offsetY ?? r.height / 2)]]
      : visibleRectPoints(el);
    for (const [x, y] of points) {
      if (!(x >= 0 && x < window.innerWidth && y >= 0 && y < window.innerHeight)) continue;
      const hit = hitElement(el, x, y);
      if (isAncestorOrSelf(el, hit) || opts.force) return { ...result, ok: true, x, y };
      if (result.x === null) {
        Object.assign(result, { x, y, occluded_by: hit ? ensureId(hit) : null });
      }
    }
    return fail(result.x === null ? "not_visible" : "occluded");
  };

  function setNativeControlValue(el, nextVal) {
    const tag = el.tagName ? el.tagName.toLowerCase() : "";
    const proto =
      tag === "textarea"
        ? globalThis.HTMLTextAreaElement && globalThis.HTMLTextAreaElement.prototype
        : tag === "select"
          ? globalThis.HTMLSelectElement && globalThis.HTMLSelectElement.prototype
          : globalThis.HTMLInputElement && globalThis.HTMLInputElement.prototype;
    const desc = proto ? Object.getOwnPropertyDescriptor(proto, "value") : null;
    if (desc && typeof desc.set === "function") {
      desc.set.call(el, nextVal);
    } else {
      el.value = nextVal;
    }
  }

  globalThis.__farsiteSetValue = function (localId, val, clearFirst) {
    const wr = byId.get(Number(localId));
    const el = wr ? wr.deref() : null;
    if (!el || !el.isConnected) return false;
    el.focus();
    const text = String(val);
    if (el.isContentEditable) {
      let host = el;
      while (host.parentElement && host.parentElement.isContentEditable) host = host.parentElement;
      host.focus();
      const root = el.getRootNode();
      const selection = typeof root.getSelection === "function" ? root.getSelection() : document.getSelection();
      if (!selection) return false;
      const range = document.createRange();
      range.selectNodeContents(el);
      if (!clearFirst) range.collapse(false);
      selection.removeAllRanges();
      selection.addRange(range);
      const inputType = clearFirst && !text ? "deleteContentBackward" : "insertText";
      const init = { bubbles: true, composed: true, inputType, data: text };
      const targetRanges = typeof StaticRange === "function" ? [new StaticRange({
        startContainer: range.startContainer, startOffset: range.startOffset,
        endContainer: range.endContainer, endOffset: range.endOffset,
      })] : [];
      const before = new InputEvent("beforeinput", { ...init, targetRanges, cancelable: true });
      if (!el.dispatchEvent(before)) return true;
      if (!el.isConnected) return false;
      // Native editor commands preserve undo history and emit input events.
      const command = clearFirst && !text ? "delete" : "insertText";
      let edited = false;
      try { edited = document.execCommand(command, false, text); } catch (_) {}
      if (!edited) {
        range.deleteContents();
        if (text) {
          const node = document.createTextNode(text);
          range.insertNode(node);
          range.setStartAfter(node);
        }
        range.collapse(true);
        selection.removeAllRanges();
        selection.addRange(range);
        el.dispatchEvent(new InputEvent("input", init));
      }
      el.dispatchEvent(new Event("change", { bubbles: true }));
      return true;
    } else if ("value" in el) {
      const next = clearFirst ? text : String(el.value || "") + text;
      setNativeControlValue(el, next);
    } else return false;
    el.dispatchEvent(new Event("input", { bubbles: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
    return true;
  };

  globalThis.__farsiteSelectOption = function (localId, val) {
    return globalThis.__farsiteSelectOptions(localId, [val]).ok;
  };

  globalThis.__farsiteSelectOptions = function (localId, values) {
    const el = globalThis.__farsiteResolveElement(localId);
    if (!el || !el.isConnected || el.tagName !== "SELECT") return { ok: false, error: "select not found" };
    if (!Array.isArray(values) || (!el.multiple && values.length > 1)) return { ok: false, error: "expected options for this select" };
    const options = Array.from(el.options);
    const selected = new Set();
    for (const value of values) {
      const wanted = String(value);
      const option = options.find((o) => o.value === wanted) || options.find((o) => o.label === wanted);
      if (!option) return { ok: false, error: "option not found: " + wanted };
      selected.add(option);
    }
    el.focus();
    if (el.multiple) {
      for (const option of options) option.selected = selected.has(option);
    } else {
      el.selectedIndex = options.findIndex((o) => selected.has(o));
    }
    el.dispatchEvent(new Event("input", { bubbles: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
    const actual = Array.from(el.selectedOptions);
    if (actual.length !== selected.size || actual.some((o) => !selected.has(o))) {
      return { ok: false, error: "selection did not persist" };
    }
    return { ok: true, values: actual.map((o) => o.value) };
  };

  globalThis.__farsiteSetTypedValue = function (localId, value) {
    const el = globalThis.__farsiteResolveElement(localId);
    if (!el || !el.isConnected || el.tagName !== "INPUT" ||
        !["range", "color", "date", "datetime-local", "time", "number"].includes(el.type)) {
      return { ok: false, error: "typed input not found" };
    }
    el.focus();
    setNativeControlValue(el, String(value));
    el.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
    return { ok: true, value: el.value };
  };

  globalThis.__farsiteHtml5Drag = function (srcLocalId, dstLocalId) {
    const src = globalThis.__farsiteResolveElement(srcLocalId);
    const dst = globalThis.__farsiteResolveElement(dstLocalId);
    if (!src || !src.isConnected || !dst || !dst.isConnected || src.draggable !== true) {
      return { ok: false, error: "draggable source or destination not found" };
    }
    const dataTransfer = new DataTransfer();
    function dispatch(el, type) {
      const r = el.getBoundingClientRect();
      return el.dispatchEvent(new DragEvent(type, {
        bubbles: true, composed: true, cancelable: true, dataTransfer,
        clientX: r.left + r.width / 2, clientY: r.top + r.height / 2,
      }));
    }
    if (!dispatch(src, "dragstart")) return { ok: false, error: "dragstart canceled" };
    try {
      dispatch(dst, "dragenter");
      dispatch(dst, "dragover");
      dispatch(dst, "drop");
    } finally {
      dispatch(src, "dragend");
    }
    return { ok: true };
  };

  globalThis.__farsiteInspectNode = function (localId, wantStyles, wantHtml) {
    const wr = byId.get(Number(localId));
    const el = wr ? wr.deref() : null;
    if (!el || !el.isConnected) return null;
    const r = el.getBoundingClientRect();
    const attrs = [];
    for (const a of el.attributes || []) attrs.push([a.name, a.value]);
    let styles = null;
    if (wantStyles) {
      const cs = window.getComputedStyle(el);
      styles = [
        "display",
        "position",
        "visibility",
        "opacity",
        "z-index",
        "color",
        "background-color",
        "overflow-x",
        "overflow-y",
      ].map((p) => [p, cs.getPropertyValue(p)]);
    }
    return {
      tag: el.tagName.toLowerCase(),
      role: inferRole(el),
      name: inferName(el, inferRole(el)),
      rect: { x: r.left, y: r.top, width: r.width, height: r.height },
      attributes: attrs,
      listeners: getListeners(el),
      html: wantHtml ? el.outerHTML : null,
      styles,
    };
  };

  globalThis.__farsiteInlineScripts = function () {
    const out = [];
    for (const s of document.querySelectorAll("script:not([src])")) {
      const t = (s.getAttribute("type") || "").toLowerCase();
      if (!t || t === "text/javascript" || t === "application/javascript" || t === "module") {
        if (s.textContent && s.textContent.trim()) out.push(s.textContent);
      }
    }
    return out;
  };

  globalThis.__farsiteDiagnostics = function () {
    return { console: consoleLogs.slice(), js_errors: jsErrors.slice() };
  };

  globalThis.__farsiteResolveElement = function (localId) {
    const wr = byId.get(Number(localId));
    return wr ? wr.deref() || null : null;
  };

  globalThis.__farsiteSetChecked = function (localId, desired) {
    return globalThis.__farsiteCheckToggle(localId, desired).ok;
  };

  globalThis.__farsiteCheckToggle = function (localId, wantChecked) {
    const el = globalThis.__farsiteResolveElement(localId);
    if (!el || !el.isConnected) return { ok: false, error: "element not found" };
    const native = el.tagName === "INPUT" && ["checkbox", "radio"].includes(el.type);
    if (!native && !el.hasAttribute("aria-checked")) return { ok: false, error: "element is not checkable" };
    const read = () => {
      if (native) return el.indeterminate ? "mixed" : el.checked;
      const checked = el.getAttribute("aria-checked");
      return checked === "true" ? true : checked === "false" ? false : checked;
    };
    const want = Boolean(wantChecked);
    if (read() === want) return { ok: true, checked: want };
    if (isDisabled(el) || isInert(el)) return { ok: false, error: "element is disabled or inert" };
    el.focus();
    if (native && ((el.type === "radio" && !want) || (el.indeterminate && el.checked === want))) {
      el.checked = want;
      el.indeterminate = false;
      el.dispatchEvent(new Event("input", { bubbles: true }));
      el.dispatchEvent(new Event("change", { bubbles: true }));
    } else {
      el.click();
    }
    const checked = read();
    return checked === want && el.isConnected
      ? { ok: true, checked }
      : { ok: false, checked, error: "checked state did not change as requested" };
  };

  // An adapter arms local paths and consumes the captured input ID using its native upload API.
  // File objects supplied directly by a browser-side caller can be assigned without a chooser.
  const origInputClick = HTMLInputElement.prototype.click;
  HTMLInputElement.prototype.click = function (...args) {
    const files = globalThis.__farsiteArmedFiles;
    if (this.type !== "file" || !Array.isArray(files) || isDisabled(this) || isInert(this)) {
      return origInputClick.apply(this, args);
    }
    globalThis.__farsiteFileChooserTarget = ensureId(this);
    if (files.every((file) => file instanceof File)) {
      const transfer = new DataTransfer();
      for (const file of this.multiple ? files : files.slice(0, 1)) transfer.items.add(file);
      this.files = transfer.files;
      globalThis.__farsiteArmedFiles = null;
      this.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
      this.dispatchEvent(new Event("change", { bubbles: true }));
    }
  };

  globalThis.__farsiteFocusElement = function (localId) {
    const wr = byId.get(Number(localId));
    const el = wr ? wr.deref() : null;
    if (!el || !el.isConnected) return false;
    el.focus();
    return true;
  };

  globalThis.__farsiteBlurElement = function (localId) {
    const wr = byId.get(Number(localId));
    const el = wr ? wr.deref() : null;
    if (!el || !el.isConnected) return false;
    el.blur();
    return true;
  };

  globalThis.__farsiteGetHref = function (localId) {
    const wr = byId.get(Number(localId));
    const el = wr ? wr.deref() : null;
    if (!el || !el.isConnected) return null;
    const href = el.href || el.getAttribute("href");
    const dl = el.getAttribute("download");
    return JSON.stringify({ href: href ? String(href) : null, download: dl });
  };

  // CSS & XPath escape hatch returning tracked local element IDs for fresh @g:e refs.
  // Supports deep open/closed Shadow DOM piercing (default) and explicit `>>>` shadow combinator.
  function queryShadowDeep(root, selector, max, out, seen) {
    if (!root || out.length >= max) return;
    try {
      const matched = root.querySelectorAll(selector);
      for (const el of matched) {
        if (out.length >= max) break;
        if (!seen.has(el)) {
          seen.add(el);
          out.push(el);
        }
      }
    } catch (_) {}
    if (out.length >= max) return;
    try {
      const all = root.querySelectorAll("*");
      for (const el of all) {
        if (out.length >= max) break;
        const sr = el.shadowRoot || shadowRoots.get(el);
        if (sr) {
          observeRoot(sr);
          queryShadowDeep(sr, selector, max, out, seen);
        }
      }
    } catch (_) {}
  }

  function queryShadowCombinator(doc, selector, max) {
    const parts = String(selector)
      .split(">>>")
      .map((s) => s.trim())
      .filter(Boolean);
    if (parts.length === 0) return [];
    let roots = [doc];
    for (let i = 0; i < parts.length; i++) {
      const part = parts[i];
      const next = [];
      const seen = new Set();
      for (const r of roots) {
        if (!r || !r.querySelectorAll) continue;
        const hits = r.querySelectorAll(part);
        for (const el of hits) {
          if (i === parts.length - 1) {
            if (!seen.has(el)) {
              seen.add(el);
              next.push(el);
            }
          } else {
            const sr = el.shadowRoot || shadowRoots.get(el);
            if (sr && !seen.has(sr)) {
              observeRoot(sr);
              seen.add(sr);
              next.push(sr);
            }
          }
        }
      }
      roots = next;
      if (roots.length === 0) break;
    }
    return roots.slice(0, max);
  }

  function findInDoc(doc, selector, isXpath, limit, pierceShadow) {
    const max = Math.max(1, Number(limit || 10));
    const pierce = pierceShadow !== false;
    const out = [];
    try {
      if (isXpath) {
        const res = doc.evaluate(
          String(selector),
          doc,
          null,
          XPathResult.ORDERED_NODE_SNAPSHOT_TYPE,
          null
        );
        for (let i = 0; i < res.snapshotLength && out.length < max; i++) {
          const el = res.snapshotItem(i);
          if (el && el.nodeType === 1) {
            const role = inferRole(el);
            const text = collapseWs(el.innerText || el.textContent).slice(0, 160);
            out.push({ id: ensureId(el), tag: el.tagName.toLowerCase(), role, name: inferName(el, role), text });
          }
        }
      } else {
        const selStr = String(selector);
        let elems = [];
        if (selStr.includes(">>>")) {
          elems = queryShadowCombinator(doc, selStr, max);
        } else if (pierce) {
          queryShadowDeep(doc, selStr, max, elems, new Set());
        } else {
          elems = Array.from(doc.querySelectorAll(selStr)).slice(0, max);
        }
        for (const el of elems) {
          if (out.length >= max) break;
          const role = inferRole(el);
          const text = collapseWs(el.innerText || el.textContent).slice(0, 160);
          out.push({ id: ensureId(el), tag: el.tagName.toLowerCase(), role, name: inferName(el, role), text });
        }
      }
    } catch (err) {
      return JSON.stringify({ error: String(err && err.message ? err.message : err) });
    }
    return JSON.stringify({ hits: out });
  }

  function findSameOriginIframe(srcHint) {
    const iframes = Array.from(document.querySelectorAll("iframe"));
    for (const f of iframes) {
      try {
        const href = f.contentWindow && f.contentWindow.location ? f.contentWindow.location.href : "";
        const rawSrc = f.getAttribute("src") || "";
        if (!srcHint || href === srcHint || href.endsWith(srcHint) || rawSrc === srcHint || (f.src && f.src === srcHint)) {
          if (f.contentDocument && f.contentWindow) return f;
        }
      } catch (_) {}
    }
    return null;
  }

  globalThis.__farsiteFindSelector = function (selector, isXpath, limit, pierceShadow) {
    return findInDoc(document, selector, isXpath, limit, pierceShadow);
  };

  globalThis.__farsiteFindSelectorInFrame = function (srcHint, selector, isXpath, limit, pierceShadow) {
    const f = findSameOriginIframe(srcHint);
    if (!f || !f.contentDocument) {
      return JSON.stringify({ error: "same-origin frame not found", hits: [] });
    }
    return findInDoc(f.contentDocument, selector, isXpath, limit, pierceShadow);
  };

  globalThis.__farsiteEvalSameOriginFrame = function (srcHint, expression) {
    const f = findSameOriginIframe(srcHint);
    if (!f || !f.contentWindow) {
      throw new Error("same-origin frame not found for: " + srcHint);
    }
    return f.contentWindow.eval(String(expression));
  };

  // Phase 10: Opt-in Virtual Clock (zero overhead until freeze/set/fastForward is called).
  const origPerfNow = globalThis.performance && globalThis.performance.now ? globalThis.performance.now.bind(globalThis.performance) : () => OrigDate.now();
  const origSetTimeout = globalThis.setTimeout.bind(globalThis);
  const origClearTimeout = globalThis.clearTimeout.bind(globalThis);
  const origSetInterval = globalThis.setInterval.bind(globalThis);
  const origRAF = globalThis.requestAnimationFrame
    ? globalThis.requestAnimationFrame.bind(globalThis)
    : null;
  const origCancelRAF = globalThis.cancelAnimationFrame
    ? globalThis.cancelAnimationFrame.bind(globalThis)
    : null;
  const origAbortTimeout = globalThis.AbortSignal && globalThis.AbortSignal.timeout;
  let clkActive = false;
  let clkNow = 0;
  let clkPerfNow = 0;
  // Keep virtual handles distinct from native browser timer and rAF handles.
  const FIRST_VIRTUAL_HANDLE = 0x100000000;
  let clkNextId = FIRST_VIRTUAL_HANDLE;
  const clkTimers = new Map();
  const clkRafs = new Map();
  let clkRafNextId = FIRST_VIRTUAL_HANDLE;
  const resumedTimers = new Map();
  const resumedRafs = new Map();
  let cancelledInBatch = null;

  function moveClockTo(targetMs, targetPerf = Infinity) {
    const delta = Math.max(0, targetMs - clkNow);
    clkPerfNow += Math.min(delta, Math.max(0, targetPerf - clkPerfNow));
    clkNow = targetMs;
  }

  function clearClockTimer(id) {
    const key = Number(id);
    if (clkTimers.delete(key)) return;
    if (resumedTimers.has(key)) {
      origClearTimeout(resumedTimers.get(key));
      resumedTimers.delete(key);
    } else if (key < FIRST_VIRTUAL_HANDLE) {
      origClearTimeout(id);
    }
  }

  function cancelClockRAF(id) {
    const key = Number(id);
    if (cancelledInBatch) cancelledInBatch.add(key);
    if (clkRafs.delete(key)) return;
    if (resumedRafs.has(key)) {
      origCancelRAF(resumedRafs.get(key));
      resumedRafs.delete(key);
    } else if (key < FIRST_VIRTUAL_HANDLE) {
      origCancelRAF(id);
    }
  }

  function resumeTimer(id, t) {
    const remaining = Math.max(0, t.due - clkNow);
    const nativeId = origSetTimeout(() => {
      if (t.interval !== null) {
        resumedTimers.set(id, origSetInterval(t.fn, t.interval, ...t.args));
      } else {
        resumedTimers.delete(id);
      }
      if (typeof t.fn === "function") t.fn.apply(globalThis, t.args);
    }, remaining);
    resumedTimers.set(id, nativeId);
  }

  function activateVirtualClock(initialMs) {
    if (clkActive) return;
    clkActive = true;
    clkNow = initialMs !== null && initialMs !== undefined ? Number(initialMs) : OrigDate.now();
    clkPerfNow = origPerfNow();
    function VirtualDate(...args) {
      if (!(this instanceof VirtualDate)) {
        return new OrigDate(clkNow).toString();
      }
      if (args.length === 0) return new OrigDate(clkNow);
      return new OrigDate(...args);
    }
    Object.setPrototypeOf(VirtualDate, OrigDate);
    VirtualDate.prototype = OrigDate.prototype;
    VirtualDate.now = () => clkNow;
    VirtualDate.parse = OrigDate.parse.bind(OrigDate);
    VirtualDate.UTC = OrigDate.UTC.bind(OrigDate);
    globalThis.Date = VirtualDate;
    if (globalThis.performance) globalThis.performance.now = () => clkPerfNow;
    globalThis.setTimeout = function (fn, delay, ...args) {
      const id = clkNextId++;
      const ms = Math.max(0, Number(delay) || 0);
      clkTimers.set(id, { fn, args, due: clkNow + ms, interval: null });
      return id;
    };
    globalThis.clearTimeout = clearClockTimer;
    globalThis.setInterval = function (fn, delay, ...args) {
      const id = clkNextId++;
      const ms = Math.max(10, Number(delay) || 10);
      clkTimers.set(id, { fn, args, due: clkNow + ms, interval: ms });
      return id;
    };
    globalThis.clearInterval = clearClockTimer;
    if (typeof origAbortTimeout === "function") {
      globalThis.AbortSignal.timeout = function (ms) {
        const controller = new AbortController();
        globalThis.setTimeout(() => controller.abort(new DOMException("TimeoutError", "TimeoutError")), ms);
        return controller.signal;
      };
    }
    if (origRAF) {
      globalThis.requestAnimationFrame = function (fn) {
        const id = clkRafNextId++;
        clkRafs.set(id, fn);
        return id;
      };
      globalThis.cancelAnimationFrame = cancelClockRAF;
    }
  }

  function fireClkUpTo(targetMs, targetPerf = Infinity) {
    let fired = 0;
    while (fired < 1000) {
      let pickId = null;
      let pickDue = Infinity;
      for (const [id, t] of clkTimers.entries()) {
        if (t.due <= targetMs && t.due < pickDue) {
          pickDue = t.due;
          pickId = id;
        }
      }
      if (pickId === null) break;
      const t = clkTimers.get(pickId);
      if (!t) break;
      if (pickDue > clkNow) moveClockTo(pickDue, targetPerf);
      if (t.interval !== null) {
        t.due = pickDue + t.interval;
      } else {
        clkTimers.delete(pickId);
      }
      fired++;
      try {
        if (typeof t.fn === "function") t.fn.apply(globalThis, t.args);
      } catch (err) {
        jsErrors.push(err && err.message ? `${err.name || "Error"}: ${err.message}` : String(err));
      }
    }
    return { fired, truncated: fired === 1000 };
  }

  globalThis.__farsiteClock = {
    freeze(tsMs) {
      activateVirtualClock(tsMs);
      if (tsMs !== null && tsMs !== undefined) moveClockTo(Number(tsMs));
      return JSON.stringify({ frozen: true, now_ms: clkNow, pending_timers: clkTimers.size });
    },
    set(tsMs) {
      activateVirtualClock(tsMs);
      moveClockTo(Number(tsMs));
      const result = fireClkUpTo(clkNow);
      return JSON.stringify({ frozen: true, now_ms: clkNow, ...result, pending_timers: clkTimers.size });
    },
    fastForward(ms) {
      activateVirtualClock(null);
      const delta = Math.max(0, Number(ms) || 0);
      const target = clkNow + delta;
      const targetPerf = clkPerfNow + delta;
      const result = fireClkUpTo(target, targetPerf);
      clkNow = target;
      clkPerfNow = Math.max(clkPerfNow, targetPerf);
      return JSON.stringify({
        frozen: true,
        now_ms: clkNow,
        advanced_ms: delta,
        ...result,
        pending_timers: clkTimers.size,
      });
    },
    pending() {
      const now = clkActive ? clkNow : OrigDate.now();
      const list = Array.from(clkTimers.entries())
        .map(([id, t]) => ({
          id,
          kind: t.interval !== null ? "interval" : "timeout",
          due_in_ms: Math.max(0, Math.round(t.due - now)),
          interval_ms: t.interval,
        }))
        .sort((a, b) => a.due_in_ms - b.due_in_ms);
      return JSON.stringify({ frozen: clkActive, now_ms: now, timers: list });
    },
    next() {
      activateVirtualClock(null);
      let nextDue = null;
      for (const t of clkTimers.values()) {
        if (nextDue === null || t.due < nextDue) nextDue = t.due;
      }
      if (nextDue === null) {
        return JSON.stringify({ frozen: true, now_ms: clkNow, jumped_ms: 0, fired: 0, truncated: false, pending_timers: 0 });
      }
      const jumped = Math.max(0, Math.round(nextDue - clkNow));
      moveClockTo(Math.max(clkNow, nextDue));
      const result = fireClkUpTo(clkNow);
      return JSON.stringify({
        frozen: true,
        now_ms: clkNow,
        jumped_ms: jumped,
        ...result,
        pending_timers: clkTimers.size,
      });
    },
    step(frames, fps) {
      activateVirtualClock(null);
      const count = Math.max(1, Math.min(600, Number(frames) || 1));
      const rate = Math.max(1, Math.min(240, Number(fps) || 60));
      const dt = 1000 / rate;
      let rafFired = 0;
      let timerFired = 0;
      let truncated = false;
      for (let i = 0; i < count; i++) {
        clkNow += dt;
        clkPerfNow += dt;
        const result = fireClkUpTo(clkNow);
        timerFired += result.fired;
        truncated = truncated || result.truncated;
        const batch = Array.from(clkRafs.entries());
        const batchCancellations = new Set();
        const previousBatch = cancelledInBatch;
        cancelledInBatch = batchCancellations;
        for (const [id, fn] of batch) {
          if (batchCancellations.has(id) || !clkRafs.delete(id)) continue;
          rafFired++;
          try {
            if (typeof fn === "function") fn(clkPerfNow);
          } catch (err) {
            jsErrors.push(err && err.message ? `${err.name || "Error"}: ${err.message}` : String(err));
          }
        }
        cancelledInBatch = previousBatch;
      }
      return JSON.stringify({
        frozen: true,
        frames_stepped: count,
        fps: rate,
        now_ms: Math.round(clkNow),
        raf_fired: rafFired,
        timers_fired: timerFired,
        truncated,
        pending_raf: clkRafs.size,
        pending_timers: clkTimers.size,
      });
    },
    resume() {
      if (clkActive) {
        clkActive = false;
        for (const [id, t] of clkTimers) resumeTimer(id, t);
        clkTimers.clear();
        for (const [id, fn] of clkRafs) {
          resumedRafs.set(id, origRAF((ts) => {
            resumedRafs.delete(id);
            fn(ts);
          }));
        }
        clkRafs.clear();
        globalThis.Date = OrigDate;
        if (globalThis.performance) globalThis.performance.now = origPerfNow;
        if (typeof origAbortTimeout === "function") globalThis.AbortSignal.timeout = origAbortTimeout;
        // Keep the cancellation wrappers for migrated and expired virtual handles.
        globalThis.setTimeout = origSetTimeout;
        globalThis.setInterval = origSetInterval;
        if (origRAF) globalThis.requestAnimationFrame = origRAF;
      }
      return JSON.stringify({ frozen: false, now_ms: OrigDate.now(), pending_timers: 0 });
    },
  };
  if (globalThis.__farsiteInitialClock && globalThis.__farsiteInitialClock.frozen) {
    activateVirtualClock(globalThis.__farsiteInitialClock.nowMs);
  }

  // Bounded fetch + XMLHttpRequest response body capture (enables Firefox BiDi `net body <id>` parity).
  const netBodies = [];
  const MAX_NET_BODIES = 200;
  const MAX_NET_BODY_CHARS = 262144;
  function recordNetBody(url, method, status, body, truncated = false) {
    try {
      const absUrl = new URL(String(url || ""), globalThis.location ? globalThis.location.href : undefined).href;
      const text = typeof body === "string" ? body.slice(0, MAX_NET_BODY_CHARS) : "";
      if (netBodies.length >= MAX_NET_BODIES) netBodies.shift();
      netBodies.push({
        url: absUrl,
        method: String(method || "GET").toUpperCase(),
        status: Number(status || 0),
        body: text,
        truncated: truncated || (typeof body === "string" && body.length > MAX_NET_BODY_CHARS),
      });
    } catch (_) {}
  }

  async function readBoundedNetBody(clone) {
    if (!clone.body) return { body: "", truncated: false };
    const reader = clone.body.getReader();
    const decoder = new TextDecoder();
    let body = "";
    let remaining = MAX_NET_BODY_CHARS;
    try {
      while (remaining > 0) {
        const { done, value } = await reader.read();
        if (done) return { body: body + decoder.decode(), truncated: false };
        const chunk = value.subarray(0, remaining);
        body += decoder.decode(chunk, { stream: true });
        remaining -= chunk.byteLength;
      }
      return { body: body + decoder.decode(), truncated: true };
    } finally {
      // Cancel only the clone branch. Its cancellation may remain pending until the page
      // finishes reading the original response, so do not await it.
      if (remaining === 0) reader.cancel().catch(() => {});
      reader.releaseLock();
    }
  }
  // Unified request + response-stage interception, extra headers, and route hit counting.
  let requestRules = [];
  let responseRules = [];
  let extraReqHeaders = [];
  let nextNetLogId = 1;
  const netLog = [];
  globalThis.__farsiteWkNet = netLog;
  const jsRouteHits = Object.create(null);
  function matchUrlPattern(pat, url) {
    return globalThis.__farsiteGlobMatch ? globalThis.__farsiteGlobMatch(pat, url) : String(url || "").includes(String(pat || ""));
  }
  function jsonMergePatch(target, patch) {
    return globalThis.__farsiteJsonMergePatch ? globalThis.__farsiteJsonMergePatch(target, patch) : patch;
  }
  function pushNetLog(entry) {
    if (netLog.length >= MAX_NET_BODIES) netLog.shift();
    netLog.push(entry);
  }
  function findMatchingRule(list, url) {
    for (let i = list.length - 1; i >= 0; i--) {
      if (matchUrlPattern(list[i].url_pattern, url)) return list[i];
    }
    return null;
  }
  globalThis.__farsiteSetExtraHeaders = function (hdrsJson) {
    try {
      const parsed = typeof hdrsJson === "string" ? JSON.parse(hdrsJson) : hdrsJson;
      extraReqHeaders = Array.isArray(parsed) ? parsed : [];
    } catch (_) {
      extraReqHeaders = [];
    }
    return extraReqHeaders.length;
  };
  globalThis.__farsiteSetRequestRules = function (rulesJson) {
    try {
      const parsed = typeof rulesJson === "string" ? JSON.parse(rulesJson) : rulesJson;
      requestRules = Array.isArray(parsed) ? parsed : [];
    } catch (_) {
      requestRules = [];
    }
    return requestRules.length;
  };
  globalThis.__farsiteSetResponseRules = function (rulesJson) {
    try {
      const parsed = typeof rulesJson === "string" ? JSON.parse(rulesJson) : rulesJson;
      responseRules = Array.isArray(parsed) ? parsed : [];
    } catch (_) {
      responseRules = [];
    }
    return responseRules.length;
  };
  let httpPolicy = null;
  globalThis.__farsiteSetHttpPolicy = function (policyJson) {
    try {
      httpPolicy = typeof policyJson === "string" ? JSON.parse(policyJson) : policyJson;
    } catch (_) {
      httpPolicy = null;
    }
    return !!httpPolicy;
  };
  function policyOriginMatches(pattern, origin, host) {
    const p = String(pattern || "").trim().replace(/\/+$/, "").toLowerCase();
    if (!p) return false;
    if (p === origin.toLowerCase() || p === host.toLowerCase()) return true;
    if (p.startsWith("*.")) {
      const suf = p.slice(2);
      const h = host.toLowerCase();
      return h === suf || h.endsWith("." + suf);
    }
    return false;
  }
  function checkClientHttpPolicy(method, rawUrl) {
    if (!httpPolicy) return null;
    const m = String(method || "GET").toUpperCase();
    const isMut = m === "POST" || m === "PUT" || m === "PATCH" || m === "DELETE";
    if (httpPolicy.read_only_http && isMut) return "HTTP policy (read_only_http) blocked " + m + " " + rawUrl;
    if (httpPolicy.gate_mutations && isMut) return "HTTP policy (confirm_writes) gated mutating " + m + " " + rawUrl;
    const allow = Array.isArray(httpPolicy.allow_origins) ? httpPolicy.allow_origins : [];
    const block = Array.isArray(httpPolicy.block_origins) ? httpPolicy.block_origins : [];
    if (allow.length === 0 && block.length === 0) return null;
    let u;
    try { u = new URL(rawUrl, globalThis.location ? globalThis.location.href : undefined); } catch (_) {
      return "HTTP policy rejected unparseable URL " + rawUrl;
    }
    if (u.protocol !== "http:" && u.protocol !== "https:") return "HTTP policy blocked non-HTTP scheme " + u.protocol;
    const origin = u.origin || "";
    const host = u.hostname || "";
    if (block.some((b) => policyOriginMatches(b, origin, host))) return "HTTP policy (block_origins) blocked " + m + " " + rawUrl;
    if (allow.length > 0 && !allow.some((a) => policyOriginMatches(a, origin, host))) return "HTTP policy (allow_origins) blocked cross-origin " + m + " " + rawUrl;
    return null;
  }
  globalThis.__farsiteRouteHits = function () {
    return JSON.stringify(jsRouteHits);
  };
  globalThis.__farsiteClearRouteHits = function (pattern) {
    if (pattern) delete jsRouteHits[pattern];
    else {
      for (const k of Object.keys(jsRouteHits)) delete jsRouteHits[k];
    }
    return true;
  };

  if (typeof globalThis.fetch === "function") {
    const origFetch = globalThis.fetch.bind(globalThis);
    globalThis.fetch = async function (input, init) {
      const rawUrl = typeof input === "string" ? input : input && input.url ? input.url : String(input || "");
      let reqUrl = rawUrl;
      try { reqUrl = new URL(rawUrl, globalThis.location ? globalThis.location.href : undefined).href; } catch (_) {}
      const reqMethod = String((init && init.method) || (input && input.method) || "GET").toUpperCase();
      const reqBody = init && typeof init.body === "string" ? init.body : null;
      const logId = nextNetLogId++;

      const policyErr = checkClientHttpPolicy(reqMethod, reqUrl);
      if (policyErr) {
        pushNetLog({ id: logId, method: reqMethod, url: reqUrl, status: 0, mime_type: null, request_headers: [], request_body: reqBody, response_headers: [["x-farsite-policy", policyErr]], failed: true, body: null });
        throw new TypeError(policyErr);
      }

      let nextInit = init;
      let reqHdrPairs = [];
      if (extraReqHeaders.length > 0) {
        const hdrs = new Headers((init && init.headers) || undefined);
        const pageOrigin = globalThis.location ? globalThis.location.origin : "";
        let targetOrigin = pageOrigin;
        try { targetOrigin = new URL(reqUrl, pageOrigin || undefined).origin; } catch (_) {}
        const sameOrigin = !pageOrigin || targetOrigin === pageOrigin;
        for (const pair of extraReqHeaders) {
          if (!Array.isArray(pair) || pair.length < 2) continue;
          const k = String(pair[0]);
          if (k.toLowerCase() === "authorization" && !sameOrigin) continue;
          if (!hdrs.has(k)) hdrs.set(k, pair[1]);
        }
        reqHdrPairs = Array.from(hdrs.entries());
        nextInit = Object.assign({}, init || {}, { headers: hdrs });
      }

      const reqRule = findMatchingRule(requestRules, reqUrl);
      if (reqRule) {
        jsRouteHits[reqRule.url_pattern] = (jsRouteHits[reqRule.url_pattern] || 0) + 1;
        if (reqRule.delay_ms > 0) await new Promise((r) => setTimeout(r, reqRule.delay_ms));
        if (reqRule.action === "abort") {
          pushNetLog({ id: logId, method: reqMethod, url: reqUrl, status: 0, mime_type: null, request_headers: reqHdrPairs, request_body: reqBody, response_headers: [], failed: true, body: null });
          throw new TypeError("Aborted by farsite net intercept");
        }
        if (reqRule.action === "fulfill") {
          const ct = reqRule.content_type || "application/json";
          const st = reqRule.status || 200;
          const b = String(reqRule.body || "");
          recordNetBody(reqUrl, reqMethod, st, b);
          pushNetLog({ id: logId, method: reqMethod, url: reqUrl, status: st, mime_type: ct, request_headers: reqHdrPairs, request_body: reqBody, response_headers: [["content-type", ct]], failed: st >= 400, body: b });
          return new Response(b, { status: st, headers: { "content-type": ct } });
        }
      }

      let resp = await origFetch(input, nextInit);
      const finalUrl = resp.url || reqUrl;
      const rule = findMatchingRule(responseRules, finalUrl) || findMatchingRule(responseRules, reqUrl);
      if (rule) {
        jsRouteHits[rule.url_pattern] = (jsRouteHits[rule.url_pattern] || 0) + 1;
        try {
          let bodyText = typeof rule.replace_body === "string" ? rule.replace_body : null;
          if (typeof rule.patch_json === "string") {
            const mime = (resp.headers.get("content-type") || "").split(";")[0].trim().toLowerCase();
            const streaming = mime === "text/event-stream" || mime === "application/octet-stream" ||
              mime.startsWith("video/") || mime.startsWith("audio/") ||
              Number(resp.headers.get("content-length")) > MAX_NET_BODY_CHARS;
            let patchSource = bodyText;
            if (patchSource === null && !streaming) {
              const captured = await readBoundedNetBody(resp.clone());
              if (!captured.truncated) patchSource = captured.body;
            }
            if (patchSource !== null) {
              try {
                const origObj = JSON.parse(patchSource || "{}");
                const patchObj = JSON.parse(rule.patch_json);
                bodyText = JSON.stringify(jsonMergePatch(origObj, patchObj));
              } catch (_) {}
            }
          }
          const hdrs = new Headers(resp.headers);
          if (Array.isArray(rule.set_headers)) {
            for (const pair of rule.set_headers) {
              if (Array.isArray(pair) && pair.length >= 2) hdrs.set(String(pair[0]), String(pair[1]));
            }
          }
          const outStatus = rule.status && rule.status !== 200 ? rule.status : resp.status;
          const modified = new Response(bodyText === null ? resp.body : bodyText, { status: outStatus, statusText: resp.statusText, headers: hdrs });
          if (bodyText !== null && resp.body) resp.body.cancel().catch(() => {});
          resp = modified;
        } catch (_) {}
      }
      try {
        const clone = resp.clone();
        const rHdrs = [];
        resp.headers.forEach((v, k) => rHdrs.push([k, v]));
        readBoundedNetBody(clone).then(({ body, truncated }) => {
          recordNetBody(finalUrl, reqMethod, resp.status, body, truncated);
          pushNetLog({ id: logId, method: reqMethod, url: finalUrl, status: resp.status, mime_type: resp.headers.get("content-type"), request_headers: reqHdrPairs, request_body: reqBody, response_headers: rHdrs, failed: resp.status >= 400, body, truncated });
        }).catch(() => {});
      } catch (_) {}
      return resp;
    };
  }
  if (typeof globalThis.XMLHttpRequest === "function") {
    const origOpen = XMLHttpRequest.prototype.open;
    const origSend = XMLHttpRequest.prototype.send;
    XMLHttpRequest.prototype.open = function (method, url) {
      this.__farsiteMethod = method || "GET";
      this.__farsiteUrl = url || "";
      const policyErr = checkClientHttpPolicy(this.__farsiteMethod, this.__farsiteUrl);
      if (policyErr) {
        throw new DOMException(policyErr, "SecurityError");
      }
      return origOpen.apply(this, arguments);
    };
    XMLHttpRequest.prototype.send = function () {
      try {
        this.addEventListener("loadend", function () {
          try {
            if (!this.responseType || this.responseType === "text" || this.responseType === "json") {
              const txt = this.responseType === "json" ? JSON.stringify(this.response) : String(this.responseText || "");
              recordNetBody(this.responseURL || this.__farsiteUrl, this.__farsiteMethod, this.status, txt);
            }
          } catch (_) {}
        });
      } catch (_) {}
      return origSend.apply(this, arguments);
    };
  }
  globalThis.__farsiteGetNetBody = function (url, method) {
    const targetUrl = String(url || "");
    const targetMethod = String(method || "").toUpperCase();
    for (let i = netBodies.length - 1; i >= 0; i--) {
      const e = netBodies[i];
      if (e.url === targetUrl && (!targetMethod || e.method === targetMethod)) {
        return JSON.stringify({ found: true, body: e.body, truncated: e.truncated });
      }
    }
    for (let i = netBodies.length - 1; i >= 0; i--) {
      const e = netBodies[i];
      if (e.url === targetUrl) {
        return JSON.stringify({ found: true, body: e.body, truncated: e.truncated });
      }
    }
    return JSON.stringify({ found: false, body: "" });
  };

  // Direct node lookup, visual highlight overlay, and animation freezing helpers (shared across Chrome, Firefox, WebKit).
  globalThis.__farsiteNodeById = function (localId) {
    const wr = byId.get(Number(localId));
    return wr ? wr.deref() || null : null;
  };
  globalThis.__farsiteHighlight = function (localId) {
    const el = globalThis.__farsiteNodeById(localId);
    if (!el || !el.getBoundingClientRect) return JSON.stringify({ highlighted: false });
    const r = el.getBoundingClientRect();
    let box = document.getElementById("__farsite_highlight_box");
    if (!box) {
      box = document.createElement("div");
      box.id = "__farsite_highlight_box";
      box.style.cssText =
        "position:fixed;pointer-events:none;z-index:2147483647;border:2px solid #e11d48;background:rgba(225,29,72,0.14);border-radius:3px;";
      (document.body || document.documentElement).appendChild(box);
    }
    box.style.left = r.left + "px";
    box.style.top = r.top + "px";
    box.style.width = Math.max(2, r.width) + "px";
    box.style.height = Math.max(2, r.height) + "px";
    return JSON.stringify({ highlighted: true, rect: { x: r.left, y: r.top, width: r.width, height: r.height } });
  };
  globalThis.__farsiteSetAnimationsDisabled = function (disabled) {
    let style = document.getElementById("__farsite_freeze_anim");
    if (disabled) {
      if (!style) {
        style = document.createElement("style");
        style.id = "__farsite_freeze_anim";
        style.textContent = "*,*::before,*::after{animation-duration:0s!important;animation-delay:0s!important;transition-duration:0s!important;transition-delay:0s!important;}";
        (document.head || document.documentElement).appendChild(style);
      }
    } else if (style && style.parentNode) {
      style.parentNode.removeChild(style);
    }
    return true;
  };

  // Core Web Vitals observer (LCP, CLS, INP, FCP, TTFB) shared across Chrome, Firefox, WebKit.
  const vitalsState = { lcp_ms: null, cls: 0, inp_ms: null, fcp_ms: null };
  if (typeof PerformanceObserver === "function") {
    try {
      new PerformanceObserver((list) => {
        for (const e of list.getEntries()) {
          const t = e.renderTime || e.loadTime || e.startTime;
          if (typeof t === "number" && t >= 0) vitalsState.lcp_ms = t;
        }
      }).observe({ type: "largest-contentful-paint", buffered: true });
    } catch (_) {}
    try {
      new PerformanceObserver((list) => {
        for (const e of list.getEntries()) {
          if (!e.hadRecentInput && typeof e.value === "number") {
            vitalsState.cls += e.value;
          }
        }
      }).observe({ type: "layout-shift", buffered: true });
    } catch (_) {}
    try {
      new PerformanceObserver((list) => {
        for (const e of list.getEntries()) {
          if (typeof e.duration === "number") {
            vitalsState.inp_ms = vitalsState.inp_ms === null ? e.duration : Math.max(vitalsState.inp_ms, e.duration);
          }
        }
      }).observe({ type: "event", buffered: true, durationThreshold: 16 });
    } catch (_) {}
    try {
      new PerformanceObserver((list) => {
        for (const e of list.getEntries()) {
          if (e.name === "first-contentful-paint" && typeof e.startTime === "number") {
            vitalsState.fcp_ms = e.startTime;
          }
        }
      }).observe({ type: "paint", buffered: true });
    } catch (_) {}
  }
  globalThis.__farsiteVitals = function () {
    let ttfb = null;
    let dcl = null;
    let load = null;
    try {
      const nav = performance.getEntriesByType && performance.getEntriesByType("navigation")[0];
      if (nav) {
        if (typeof nav.responseStart === "number" && typeof nav.requestStart === "number") {
          ttfb = Math.max(0, nav.responseStart - nav.requestStart);
        }
        if (typeof nav.domContentLoadedEventEnd === "number") dcl = Math.max(0, nav.domContentLoadedEventEnd);
        if (typeof nav.loadEventEnd === "number" && nav.loadEventEnd > 0) load = Math.max(0, nav.loadEventEnd);
      }
      if (vitalsState.fcp_ms === null && performance.getEntriesByType) {
        for (const p of performance.getEntriesByType("paint")) {
          if (p.name === "first-contentful-paint") vitalsState.fcp_ms = p.startTime;
        }
      }
    } catch (_) {}
    return JSON.stringify({
      lcp_ms: vitalsState.lcp_ms,
      cls: Math.round(vitalsState.cls * 10000) / 10000,
      inp_ms: vitalsState.inp_ms,
      fcp_ms: vitalsState.fcp_ms,
      ttfb_ms: ttfb,
      dom_content_loaded_ms: dcl,
      load_ms: load,
    });
  };

  // Memory & detached-DOM leak probe shared across Chrome, Firefox, WebKit.
  globalThis.__farsiteMemoryMetrics = function () {
    let domNodes = 0;
    function countTree(root) {
      if (!root || !root.querySelectorAll) return;
      const els = root.querySelectorAll("*");
      domNodes += els.length;
      for (const el of els) {
        const sr = el.shadowRoot || shadowRoots.get(el);
        if (sr) countTree(sr);
      }
    }
    try { countTree(document); } catch (_) {}
    let detached = 0;
    let trackedLive = 0;
    for (const wr of byId.values()) {
      const el = wr.deref();
      if (el) {
        trackedLive++;
        if (!el.isConnected) detached++;
      }
    }
    const mem = performance && performance.memory ? performance.memory : null;
    return JSON.stringify({
      dom_nodes: domNodes,
      tracked_live_nodes: trackedLive,
      detached_dom_nodes: detached,
      js_heap_used_bytes: mem ? mem.usedJSHeapSize : null,
      js_heap_total_bytes: mem ? mem.totalJSHeapSize : null,
      js_heap_limit_bytes: mem ? mem.jsHeapSizeLimit : null,
    });
  };

  // Bidirectional reverse hit-test (`farsite probe --at x,y`) shared across Chrome, Firefox, WebKit.
  globalThis.__farsiteProbePoint = function (x, y, generation) {
    const gen = Number(generation || 1);
    const hits = [];
    const seen = new Set();
    let els = [];
    try {
      els = document.elementsFromPoint ? document.elementsFromPoint(Number(x), Number(y)) : [];
    } catch (_) {
      els = [];
    }
    for (const el of els) {
      if (!el || el.nodeType !== 1) continue;
      const id = ensureId(el);
      if (seen.has(id)) continue;
      seen.add(id);
      const tag = el.tagName.toLowerCase();
      const role = inferRole(el);
      const name = inferName(el, role);
      const r = el.getBoundingClientRect();
      hits.push({
        ref: `@g${gen}:e${id}`,
        id,
        tag,
        role,
        name: name || null,
        rect: r ? { x: Math.round(r.left), y: Math.round(r.top), width: Math.round(r.width), height: Math.round(r.height) } : null,
      });
      if (hits.length >= 20) break;
    }
    return JSON.stringify(hits);
  };

  // Scroll an inner overflow/virtualized container by (dx, dy) without mutating window scroll.
  globalThis.__farsiteScrollContainer = function (localId, dx, dy) {
    const wr = byId.get(Number(localId));
    const el = wr ? wr.deref() : null;
    if (!el || !el.isConnected) return JSON.stringify({ ok: false, error: "element not found" });
    if (typeof el.scrollBy === "function") {
      el.scrollBy(Number(dx) || 0, Number(dy) || 0);
    } else {
      el.scrollLeft = (el.scrollLeft || 0) + (Number(dx) || 0);
      el.scrollTop = (el.scrollTop || 0) + (Number(dy) || 0);
    }
    return JSON.stringify({
      ok: true,
      scrollLeft: Math.round(el.scrollLeft || 0),
      scrollTop: Math.round(el.scrollTop || 0),
      scrollWidth: Math.round(el.scrollWidth || 0),
      scrollHeight: Math.round(el.scrollHeight || 0),
    });
  };

  // Unified web canvas/WebGL/SVG scene introspection (`farsite scene`):
  // 1) Custom `window.__farsiteScene()` hook
  // 2) Phaser 3 (`Phaser.GAMES`)
  // 3) Three.js (`__THREE_SCENE__` / `scene` + `camera` with 3D->2D projection & raycast occlusion)
  // 4) PixiJS (`__PIXI_APP__`) / Babylon.js (`__BABYLON_SCENE__` / `BABYLON.Engine.Instances`)
  // 5) D3 / SVG chart primitives & bound `__data__`
  function safeSceneData(v) {
    if (v === undefined || v === null) return null;
    if (typeof v === "string" || typeof v === "number" || typeof v === "boolean") return v;
    try {
      const s = JSON.stringify(v);
      return s && s.length <= 256 ? JSON.parse(s) : s ? s.slice(0, 256) : null;
    } catch (_) {
      return null;
    }
  }

  globalThis.__farsiteInspectScene = function (targetLocalId, limit) {
    const maxNodes = Math.max(1, Math.min(200, Number(limit) || 64));
    const targetEl = targetLocalId ? (byId.get(Number(targetLocalId)) || { deref: () => null }).deref() : null;

    // 1. Explicit custom hook
    if (typeof globalThis.__farsiteScene === "function") {
      try {
        const res = globalThis.__farsiteScene(targetEl || null);
        if (res && Array.isArray(res.nodes)) {
          return JSON.stringify({
            adapter: res.engine || res.adapter || "custom",
            count: res.nodes.length,
            nodes: res.nodes.slice(0, maxNodes),
          });
        }
      } catch (e) {
        return JSON.stringify({ adapter: "custom", error: String(e), count: 0, nodes: [] });
      }
    }

    // 2. Phaser 3 auto-adapter
    const phaserGames =
      (globalThis.Phaser && Array.isArray(globalThis.Phaser.GAMES) && globalThis.Phaser.GAMES) ||
      (globalThis.__PHASER_GAME__ ? [globalThis.__PHASER_GAME__] : null);
    if (phaserGames && phaserGames.length > 0) {
      const nodes = [];
      for (const game of phaserGames) {
        if (!game || !game.canvas) continue;
        if (targetEl && game.canvas !== targetEl) continue;
        const cr = game.canvas.getBoundingClientRect();
        const scaleX = game.scale && game.scale.width ? cr.width / game.scale.width : 1;
        const scaleY = game.scale && game.scale.height ? cr.height / game.scale.height : 1;
        const scenes = (game.scene && game.scene.scenes) || [];
        for (const sc of scenes) {
          if (!sc || (sc.sys && sc.sys.isActive && !sc.sys.isActive())) continue;
          const list = (sc.children && sc.children.list) || [];
          for (let i = 0; i < list.length && nodes.length < maxNodes; i++) {
            const obj = list[i];
            if (!obj || obj.visible === false) continue;
            const b = typeof obj.getBounds === "function" ? obj.getBounds() : null;
            const rect = b
              ? {
                  x: Math.round(cr.left + b.x * scaleX),
                  y: Math.round(cr.top + b.y * scaleY),
                  width: Math.round(b.width * scaleX),
                  height: Math.round(b.height * scaleY),
                }
              : {
                  x: Math.round(cr.left + (obj.x || 0) * scaleX),
                  y: Math.round(cr.top + (obj.y || 0) * scaleY),
                  width: Math.round((obj.displayWidth || obj.width || 0) * scaleX),
                  height: Math.round((obj.displayHeight || obj.height || 0) * scaleY),
                };
            nodes.push({
              id: obj.name || `phaser_${i}`,
              name: obj.name || (typeof obj.text === "string" ? obj.text : null) || obj.type || "GameObject",
              kind: String(obj.type || "sprite").toLowerCase(),
              rect,
              interactive: Boolean(obj.input && obj.input.enabled),
              data: safeSceneData(obj.data && obj.data.list ? obj.data.list : null),
            });
          }
        }
      }
      if (nodes.length > 0) {
        return JSON.stringify({ adapter: "phaser", count: nodes.length, nodes });
      }
    }

    // 3. Three.js auto-adapter (3D world AABB -> camera View-Projection -> viewport 2D rect + raycast occlusion)
    const threeScene = globalThis.__THREE_SCENE__ || (globalThis.scene && globalThis.scene.isScene ? globalThis.scene : null);
    const threeCam = globalThis.__THREE_CAMERA__ || (globalThis.camera && globalThis.camera.isCamera ? globalThis.camera : null);
    if (threeScene && threeCam) {
      const canvas = targetEl || document.querySelector("canvas");
      const cr = canvas ? canvas.getBoundingClientRect() : { left: 0, top: 0, width: window.innerWidth, height: window.innerHeight };
      const THREE = globalThis.THREE;
      if (threeScene.updateMatrixWorld) threeScene.updateMatrixWorld(true);
      if (threeCam.updateMatrixWorld) threeCam.updateMatrixWorld(true);
      const raycaster = THREE && THREE.Raycaster ? new THREE.Raycaster() : null;
      const nodes = [];
      const visit = (obj) => {
        if (!obj || obj.visible === false || nodes.length >= maxNodes) return;
        const isRenderable = obj.isMesh || obj.isSprite || (obj.name && obj !== threeScene);
        if (isRenderable && obj.matrixWorld) {
          let pts = [];
          if (THREE && THREE.Box3 && THREE.Vector3) {
            const box = new THREE.Box3().setFromObject(obj);
            if (!box.isEmpty()) {
              const mn = box.min, mx = box.max;
              for (const x of [mn.x, mx.x])
                for (const y of [mn.y, mx.y])
                  for (const z of [mn.z, mx.z])
                    pts.push(new THREE.Vector3(x, y, z).project(threeCam));
            }
          }
          if (pts.length === 0 && obj.getWorldPosition && THREE && THREE.Vector3) {
            const wp = obj.getWorldPosition(new THREE.Vector3());
            pts.push(wp.clone().project(threeCam));
          }
          if (pts.length > 0) {
            let minX = Infinity, maxX = -Infinity, minY = Infinity, maxY = -Infinity, minZ = Infinity;
            for (const p of pts) {
              if (p.z < minZ) minZ = p.z;
              const sx = cr.left + (p.x * 0.5 + 0.5) * cr.width;
              const sy = cr.top + (-p.y * 0.5 + 0.5) * cr.height;
              if (sx < minX) minX = sx;
              if (sx > maxX) maxX = sx;
              if (sy < minY) minY = sy;
              if (sy > maxY) maxY = sy;
            }
            const inFrustum = minZ >= -1 && minZ <= 1 && maxX >= cr.left && minX <= cr.left + cr.width && maxY >= cr.top && minY <= cr.top + cr.height;
            if (inFrustum) {
              const wpos = obj.position ? [Number(obj.position.x.toFixed(2)), Number(obj.position.y.toFixed(2)), Number(obj.position.z.toFixed(2))] : null;
              const dist = threeCam.position && obj.position && threeCam.position.distanceTo ? Number(threeCam.position.distanceTo(obj.position).toFixed(2)) : null;
              let occludedBy = null;
              if (raycaster && THREE && THREE.Vector2 && cr.width > 0 && cr.height > 0) {
                try {
                  const cx = (minX + maxX) * 0.5;
                  const cy = (minY + maxY) * 0.5;
                  const ndc = new THREE.Vector2(((cx - cr.left) / cr.width) * 2 - 1, -((cy - cr.top) / cr.height) * 2 + 1);
                  raycaster.setFromCamera(ndc, threeCam);
                  const hits = raycaster.intersectObjects(threeScene.children, true);
                  if (hits.length > 0 && hits[0].object !== obj) {
                    occludedBy = hits[0].object.name || hits[0].object.uuid || "mesh";
                  }
                } catch (_) {}
              }
              nodes.push({
                id: obj.name || obj.uuid || `three_${nodes.length}`,
                name: obj.name || obj.type || "Object3D",
                kind: String(obj.type || "object3d").toLowerCase(),
                pos3d: wpos,
                dist,
                rect: {
                  x: Math.round(minX),
                  y: Math.round(minY),
                  width: Math.max(1, Math.round(maxX - minX)),
                  height: Math.max(1, Math.round(maxY - minY)),
                },
                occluded_by: occludedBy,
                interactive: true,
                data: safeSceneData(obj.userData && Object.keys(obj.userData).length ? obj.userData : null),
              });
            }
          }
        }
        if (Array.isArray(obj.children)) {
          for (const c of obj.children) visit(c);
        }
      };
      visit(threeScene);
      return JSON.stringify({ adapter: "threejs", count: nodes.length, nodes });
    }

    // 4. PixiJS auto-adapter
    const pixiApp = globalThis.__PIXI_APP__ || null;
    if (pixiApp && pixiApp.stage) {
      const cv = pixiApp.canvas || pixiApp.view || targetEl;
      const cr = cv ? cv.getBoundingClientRect() : { left: 0, top: 0, width: window.innerWidth, height: window.innerHeight };
      const nodes = [];
      const walkPixi = (node) => {
        if (!node || node.visible === false || nodes.length >= maxNodes) return;
        if (node !== pixiApp.stage && typeof node.getBounds === "function") {
          const b = node.getBounds();
          nodes.push({
            id: node.label || node.name || `pixi_${nodes.length}`,
            name: node.label || node.name || (typeof node.text === "string" ? node.text : "DisplayObject"),
            kind: "pixi",
            rect: { x: Math.round(cr.left + b.x), y: Math.round(cr.top + b.y), width: Math.round(b.width), height: Math.round(b.height) },
            interactive: Boolean(node.eventMode && node.eventMode !== "none") || Boolean(node.interactive),
            data: null,
          });
        }
        if (Array.isArray(node.children)) for (const c of node.children) walkPixi(c);
      };
      walkPixi(pixiApp.stage);
      return JSON.stringify({ adapter: "pixijs", count: nodes.length, nodes });
    }

    // 5. D3 / SVG chart primitive + `__data__` auto-adapter
    const svgs = targetEl && targetEl.tagName && targetEl.tagName.toLowerCase() === "svg"
      ? [targetEl]
      : Array.from(document.querySelectorAll("svg"));
    if (svgs.length > 0) {
      const nodes = [];
      let hasD3 = Boolean(globalThis.d3);
      for (const svg of svgs) {
        const items = svg.querySelectorAll("rect, circle, ellipse, path, polygon, line, text, g[role], g[aria-label]");
        for (const el of items) {
          if (nodes.length >= maxNodes) break;
          const r = el.getBoundingClientRect();
          if (!r || r.width <= 0 || r.height <= 0) continue;
          const datum = "__data__" in el ? safeSceneData(el.__data__) : null;
          if (datum !== null) hasD3 = true;
          const titleEl = el.querySelector && el.querySelector(":scope > title");
          const label =
            el.getAttribute("aria-label") ||
            (titleEl ? titleEl.textContent.trim() : "") ||
            (el.tagName.toLowerCase() === "text" ? (el.textContent || "").trim() : "") ||
            el.getAttribute("id") ||
            el.getAttribute("class") ||
            el.tagName.toLowerCase();
          nodes.push({
            id: ensureId(el),
            name: label || el.tagName.toLowerCase(),
            kind: el.tagName.toLowerCase(),
            rect: { x: Math.round(r.left), y: Math.round(r.top), width: Math.round(r.width), height: Math.round(r.height) },
            interactive: Boolean(datum !== null || el.getAttribute("role") || getListeners(el).length > 0),
            data: datum,
          });
        }
      }
      if (nodes.length > 0) {
        return JSON.stringify({ adapter: hasD3 ? "d3-svg" : "svg", count: nodes.length, nodes });
      }
    }

    return JSON.stringify({ adapter: "none", count: 0, nodes: [] });
  };
})();
