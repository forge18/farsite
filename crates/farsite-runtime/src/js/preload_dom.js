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


  // Stealth guard: keep navigator.webdriver false.
  try {
    Object.defineProperty(Navigator.prototype, "webdriver", {
      get: () => false,
      configurable: true,
    });
  } catch (_) {}

  // Keep Chromium's reported browser identity consistent in headless mode.
  try {
    const ua = navigator.userAgent;
    if (ua.includes("HeadlessChrome")) {
      const nativeUa = Object.getOwnPropertyDescriptor(Navigator.prototype, "userAgent");
      Object.defineProperty(Navigator.prototype, "userAgent", {
        ...nativeUa,
        get() { return nativeUa.get.call(this).replace(/HeadlessChrome/g, "Chrome"); },
      });
    }
    const data = navigator.userAgentData;
    if (data && ua.includes("Chrome")) {
      const normalizeBrands = (brands) => brands.map((brand) => ({
        ...brand, brand: brand.brand.replace(/HeadlessChrome/g, "Chrome"),
      }));
      const proto = Object.getPrototypeOf(data);
      const nativeBrands = Object.getOwnPropertyDescriptor(proto, "brands");
      if (typeof nativeBrands?.get === "function") {
        Object.defineProperty(proto, "brands", {
          ...nativeBrands,
          get() { return normalizeBrands(nativeBrands.get.call(this)); },
        });
      }
      const normalizeData = (value) => {
        if (value.brands) value.brands = normalizeBrands(value.brands);
        if (value.fullVersionList) value.fullVersionList = normalizeBrands(value.fullVersionList);
        return value;
      };
      const highEntropy = proto.getHighEntropyValues;
      if (typeof highEntropy === "function") {
        proto.getHighEntropyValues = async function (...args) {
          return normalizeData(await highEntropy.apply(this, args));
        };
      }
      const toJSON = proto.toJSON;
      if (typeof toJSON === "function") {
        proto.toJSON = function () { return normalizeData(toJSON.call(this)); };
      }
    }
    if (ua.includes("Chrome") && !window.chrome) window.chrome = { runtime: {} };
  } catch (_) {}
  for (const [outer, inner] of [["outerWidth", "innerWidth"], ["outerHeight", "innerHeight"]]) {
    if (window[outer] === 0) {
      try {
        Object.defineProperty(window, outer, { get: () => window[inner], configurable: true });
      } catch (_) {}
    }
  }

  const shadowRoots = new WeakMap();
  const listenerMap = new WeakMap();
  const nodeIds = new WeakMap();
  const byId = new Map();
  const idFinalizer = typeof FinalizationRegistry === "function"
    ? new FinalizationRegistry((id) => byId.delete(id)) : null;
  // Must agree with farsite_runtime::FRAME_ID_STRIDE.
  const FRAME_ID_STRIDE = 1000000;
  const observedRoots = new WeakSet();
  const dirtyIds = new Set();
  const removedIds = new Set();
  let nextId = 1;
  let lastPruneTs = OrigDate.now();
  let lastMutationTs = OrigDate.now();
  let loadCompleteTs = document.readyState === "complete" ? OrigDate.now() : 0;
  let mutatedAfterLoad = false;
  const docToken = `${OrigDate.now().toString(36)}_${Math.random().toString(36).slice(2, 10)}`;
  let domVersion = 1;
  const bumpDomVersion = () => { domVersion += 1; };
  if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
    window.addEventListener("load", () => {
      loadCompleteTs = OrigDate.now();
      domVersion += 1;
    }, { once: true, capture: true });
    for (const ev of ["input", "change", "focus", "blur", "scroll", "resize", "popstate", "hashchange", "toggle", "DOMContentLoaded"]) {
      window.addEventListener(ev, bumpDomVersion, { capture: true, passive: true });
    }
  }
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
  function listenerCapture(options) {
    return typeof options === "boolean" ? options : Boolean(options && options.capture);
  }

  if (typeof origAdd === "function") {
    EventTarget.prototype.addEventListener = function (type, listener, options) {
      let capture;
      let once;
      let signal;
      try {
        capture = listenerCapture(options);
        once = typeof options === "object" && options !== null && Boolean(options.once);
        signal = typeof options === "object" && options !== null ? options.signal : null;
      } catch (_) {
        return origAdd.call(this, type, listener, options);
      }
      const key = String(type);
      const types = listenerMap.get(this);
      const listeners = types && types.get(key);
      const captures = listeners && listeners.get(listener);
      const existing = captures && captures.get(capture);
      if (existing) return origAdd.call(this, type, existing.actual, options);

      const target = this;
      const validListener = typeof listener === "function" ||
        (listener && typeof listener === "object");
      if (!listener || !validListener) return origAdd.call(target, type, listener, options);
      if (signal?.aborted) return origAdd.call(target, type, listener, options);

      let record;
      const actual = once ? function (...args) {
        cleanupListener(target, key, listener, capture, record);
        return typeof listener === "function"
          ? listener.apply(this, args)
          : typeof listener.handleEvent === "function" ? listener.handleEvent.apply(listener, args) : undefined;
      } : listener;
      const result = origAdd.call(target, type, actual, options);
      try {
        let targetTypes = listenerMap.get(target);
        if (!targetTypes) {
          targetTypes = new Map();
          listenerMap.set(target, targetTypes);
        }
        let targetListeners = targetTypes.get(key);
        if (!targetListeners) {
          targetListeners = new Map();
          targetTypes.set(key, targetListeners);
        }
        let targetCaptures = targetListeners.get(listener);
        if (!targetCaptures) {
          targetCaptures = new Map();
          targetListeners.set(listener, targetCaptures);
        }
        record = { actual, signal, abort: null };
        targetCaptures.set(capture, record);
        if (signal) {
          record.abort = () => {
            try { origRemove.call(target, type, actual, capture); } catch (_) {}
            cleanupListener(target, key, listener, capture, record);
          };
          origAdd.call(signal, "abort", record.abort, { once: true });
        }
      } catch (_) {}
      return result;
    };
  }

  function cleanupListener(target, type, listener, capture, record) {
    const types = listenerMap.get(target);
    const listeners = types && types.get(type);
    const captures = listeners && listeners.get(listener);
    if (!captures || captures.get(capture) !== record) return;
    captures.delete(capture);
    if (!captures.size) listeners.delete(listener);
    if (!listeners.size) types.delete(type);
    if (record.signal && record.abort) {
      try { origRemove.call(record.signal, "abort", record.abort); } catch (_) {}
    }
  }

  if (typeof origRemove === "function") {
    EventTarget.prototype.removeEventListener = function (type, listener, options) {
      let capture;
      try {
        capture = listenerCapture(options);
      } catch (_) {
        return origRemove.call(this, type, listener, options);
      }
      const key = String(type);
      const record = listenerMap.get(this)?.get(key)?.get(listener)?.get(capture);
      const result = origRemove.call(this, type, record ? record.actual : listener, options);
      if (record) cleanupListener(this, key, listener, capture, record);
      return result;
    };
  }

  function ensureId(el) {
    let id = nodeIds.get(el);
    if (!id) {
      if (nextId >= FRAME_ID_STRIDE) {
        throw new RangeError("farsite frame node ID namespace exhausted");
      }
      id = nextId++;
      nodeIds.set(el, id);
      byId.set(id, new WeakRef(el));
      if (idFinalizer) idFinalizer.register(el, id);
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
        domVersion += 1;
        if (loadCompleteTs > 0 || document.readyState === "complete") {
          mutatedAfterLoad = true;
        }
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
    if (el.isContentEditable && !el.parentElement?.isContentEditable) return "textbox";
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
      case "p":
        return "paragraph";
      case "svg":
      case "img":
        return "img";
      case "math":
        return "math";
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

  function composedChildren(el) {
    if (typeof el.assignedNodes === "function") return el.assignedNodes({ flatten: true });
    const root = el.shadowRoot || shadowRoots.get(el);
    if (root) observeRoot(root);
    return (root || el).childNodes;
  }

  function nameFromContent(el, includeHidden) {
    function text(node) {
      if (node.nodeType === 3) return node.nodeValue;
      if (node.nodeType !== 1 || (!includeHidden && nameHidden(node))) return "";
      if (node.matches("script,style,noscript,template")) return "";
      const label = node.getAttribute("aria-label") || node.getAttribute("alt");
      if (node !== el && collapseWs(label)) return label;
      return Array.from(composedChildren(node), text).join(" ");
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
    if (el.namespaceURI === "http://www.w3.org/2000/svg") {
      for (const tag of ["title", "desc"]) {
        const child = Array.from(el.children).find((node) => node.localName === tag);
        const name = collapseWs(child?.textContent);
        if (name) return name;
      }
    }
    if (
      referenced ||
      role === "button" ||
      role === "link" ||
      role === "tab" ||
      role === "option" ||
      role === "menuitem" ||
      role === "menuitemcheckbox" ||
      role === "menuitemradio" ||
      role === "switch" ||
      role === "treeitem" ||
      role === "gridcell" ||
      role === "heading" ||
      role === "math"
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
      try {
        if (el.hasAttribute(attr) || typeof el[attr] === "function") out.add(attr.slice(2));
      } catch (_) {}
    }
    // React delegates events at the root; the element still owns its props.
    for (const key of Object.keys(el)) {
      if (!key.startsWith("__reactProps$")) continue;
      const props = Object.getOwnPropertyDescriptor(el, key)?.value;
      for (const event of ["Click", "MouseDown", "PointerDown", "Input", "Change", "Submit"]) {
        try {
          if (typeof props?.["on" + event] === "function" || typeof props?.["on" + event + "Capture"] === "function") {
            out.add(event.toLowerCase());
          }
        } catch (_) {}
      }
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
    while (hit) {
      const shadow = hit.shadowRoot || shadowRoots.get(hit);
      const inner = shadow && typeof shadow.elementFromPoint === "function"
        ? shadow.elementFromPoint(x, y) : null;
      if (!inner || inner === hit || !isAncestorOrSelf(hit, inner)) break;
      hit = inner;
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
    "menuitemcheckbox",
    "menuitemradio",
    "switch",
    "treeitem",
    "gridcell",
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
    if (!Number.isSafeInteger(frameId) || frameId < 0 || base !== frameId * FRAME_ID_STRIDE ||
        !Number.isSafeInteger(base + FRAME_ID_STRIDE - 1)) {
      throw new RangeError("farsite frame ID namespace exceeds safe integer range");
    }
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

    function walk(el, parentOutId, inheritedUntrusted, inheritedInert, inheritedAriaDisabled, inheritedFieldsetDisabled, inheritedCvAuto) {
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
      const listeners = getListeners(el);
      const hasPointerListener = listeners.some((type) => ["click", "mousedown", "pointerdown"].includes(type));
      const name = (inferName(el, role) || (hasPointerListener ? nameFromContent(el, false) || null : null))?.slice(0, 1024) ?? null;
      const cs = window.getComputedStyle(el);
      const opacity = cs ? parseFloat(cs.opacity || "1") : 1.0;
      const fontSize = cs ? parseFloat(cs.fontSize || "16") : 16.0;
      const hidden =
        el.hasAttribute("hidden") ||
        el.getAttribute("aria-hidden") === "true" ||
        (cs && (cs.display === "none" || cs.visibility === "hidden" ||
          cs.visibility === "collapse" || cs.contentVisibility === "hidden"));
      const inCvAuto = inheritedCvAuto || Boolean(cs && cs.contentVisibility === "auto");
      // An auto-skipped subtree is still in the DOM and can be scrolled into view.
      const autoSkipped = inCvAuto && typeof el.checkVisibility === "function" &&
        el.checkVisibility() && !el.checkVisibility({ contentVisibilityAuto: true });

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
        autoSkipped ||
        fontSize <= 0.5 ||
        !rect ||
        rect.width <= 0 ||
        rect.height <= 0 ||
        r.right < -500 ||
        r.bottom < -500;

      const inert = inheritedInert || el.hasAttribute("inert");
      const ariaDisabled = inheritedAriaDisabled || el.getAttribute("aria-disabled") === "true";
      const nativeDisabled = Boolean(el.disabled) ||
        ((tag === "button" || tag === "input" || tag === "select" || tag === "textarea" || tag === "option" || tag === "optgroup" || tag === "fieldset") &&
          matchesSupported(el, ":disabled"));
      const disabled = nativeDisabled || ariaDisabled || inheritedFieldsetDisabled;

      const states = [];
      if (disabled) states.push("disabled");
      if (inert) states.push("inert");
      if (el.checked || el.getAttribute("aria-checked") === "true") states.push("checked");
      if (el.indeterminate || el.getAttribute("aria-checked") === "mixed" || el.getAttribute("aria-pressed") === "mixed") states.push("mixed");
      const pressed = el.getAttribute("aria-pressed");
      if (pressed === "true") states.push("pressed");
      else if (pressed === "false") states.push("not_pressed");
      const summaryDetails = tag === "summary" && el.parentElement && el.parentElement.tagName === "DETAILS"
        ? el.parentElement : null;
      const details = summaryDetails || (tag === "details" ? el : null);
      const expanded = el.getAttribute("aria-expanded") ?? (details ? String(details.open) : null);
      if (expanded === "true") states.push("expanded");
      else if (expanded === "false") states.push("collapsed");
      const selected = el.getAttribute("aria-selected");
      if (el.selected || selected === "true") states.push("selected");
      else if (selected === "false") states.push("not_selected");
      const invalid = el.getAttribute("aria-invalid");
      if (invalid === "true" || invalid === "grammar" || invalid === "spelling") states.push("invalid");
      if (el.required || el.getAttribute("aria-required") === "true") states.push("required");
      if (el.readOnly || el.getAttribute("aria-readonly") === "true") states.push("readonly");
      if (active === el) states.push("focused");
      if (hidden) states.push("hidden");

      const isInteractive = INTERACTIVE.has(role) || hasPointerListener || Boolean(el.isContentEditable);

      let occludedBy = null;
      if (
        !hidden &&
        isInteractive &&
        rect &&
        rect.width > 0 &&
        rect.height > 0 &&
        r.bottom > 0 &&
        r.top < window.innerHeight &&
        r.right > 0 &&
        r.left < window.innerWidth
      ) {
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
      const attrs = [["base_uri", el.baseURI || document.baseURI || ""]];
      const root = el.getRootNode && el.getRootNode();
      if (root && root.host) attrs.push(["shadow_root_id", String(ensureId(root.host))]);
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
        if (
          !root.firstElementChild &&
          !root.shadowRoot &&
          !shadowRoots.has(root) &&
          typeof root.assignedNodes !== "function"
        ) {
          return collapseWs(root.textContent).slice(0, maxLen);
        }
        let out = "";
        const stack = [root];
        while (stack.length > 0 && out.length < maxLen) {
          const cur = stack.pop();
          if (!cur) continue;
          if (cur.nodeType === 3) {
            const v = cur.nodeValue;
            if (v) out += v;
          } else if (cur.nodeType === 1) {
            const t = cur.tagName ? cur.tagName.toLowerCase() : "";
            if (t === "script" || t === "style" || t === "noscript" || t === "template") continue;
            const kids = composedChildren(cur);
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
        is_popover_open: el.hasAttribute("popover") && matchesSupported(el, ":popover-open"),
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

      // The flattened slot assignments replace fallback and unslotted light DOM.
      const fieldsetDisablesChildren = tag === "fieldset" && el.hasAttribute("disabled");
      const firstLegend = fieldsetDisablesChildren
        ? Array.from(el.children).find((node) => node.tagName === "LEGEND") || null
        : null;
      for (const child of composedChildren(el)) {
        const childFieldsetDisabled =
          inheritedFieldsetDisabled || (fieldsetDisablesChildren && child !== firstLegend);
        walk(child, outId, untrusted, inert, ariaDisabled, childFieldsetDisabled, inCvAuto);
      }
    }

    if (document.documentElement) {
      walk(document.documentElement, null, false, false, false, false, false);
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
      snapshot_key: globalThis.__farsiteSnapshotState(),
    };
  };

  globalThis.__farsiteSnapshotState = function () {
    return `${docToken}:${domVersion}:${document.readyState}:${location.href}:${window.innerWidth}x${window.innerHeight}:${Math.round(window.scrollX)},${Math.round(window.scrollY)}:${dirtyIds.size}:${removedIds.size}`;
  };

  globalThis.__farsiteClearDirty = function () {
    dirtyIds.clear();
    removedIds.clear();
    domVersion += 1;
  };

  globalThis.__farsiteLastMutationAgeMs = function () {
    return OrigDate.now() - lastMutationTs;
  };

  globalThis.__farsiteWaitQuiet = function (quietMs, maxWaitMs) {
    const quiet = Number(quietMs) || 25;
    const budget = Math.max(10, Number(maxWaitMs) || 100);
    return new Promise((resolve) => {
      const start = OrigDate.now();
      function check() {
        const ready = document.readyState === "complete";
        if (ready && !mutatedAfterLoad) {
          return resolve(JSON.stringify({ ready: true, installed: true, quiet }));
        }
        const age = OrigDate.now() - lastMutationTs;
        if (ready && age >= quiet) {
          return resolve(JSON.stringify({ ready: true, installed: true, quiet: age }));
        }
        const elapsed = OrigDate.now() - start;
        if (elapsed >= budget) {
          return resolve(JSON.stringify({ ready, installed: true, quiet: age }));
        }
        const remaining = ready ? Math.max(1, quiet - age) : 8;
        origSetTimeout(check, Math.min(remaining, Math.max(1, budget - elapsed)));
      }
      check();
    });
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
        if (stable >= (moved ? 2 : 1)) return finish(true);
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
    const beforeScroll = el.getBoundingClientRect();
    try {
      el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    } catch (_) {
      return fail("scroll_failed");
    }
    const afterScroll = el.getBoundingClientRect();
    const scrollShifted = ["left", "top", "width", "height"].some(
      (key) => Math.abs(afterScroll[key] - beforeScroll[key]) >= 0.25,
    );
    const hasRunningAnimations =
      typeof document.getAnimations === "function" &&
      document.getAnimations().some((anim) => anim.playState === "running");
    const needsStabilityCheck =
      scrollShifted || hasRunningAnimations || OrigDate.now() - lastMutationTs < 50;
    if (!opts.force && !clkActive && origRAF && needsStabilityCheck && !(await waitForStableBox(el))) {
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

  function editValue(el, text, clearFirst, composing) {
    el.focus();
    let host = el;
    if (el.isContentEditable) {
      while (host.parentElement && host.parentElement.isContentEditable) host = host.parentElement;
      host.focus();
    } else if (!("value" in el)) return false;

    if (composing) {
      host.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true, composed: true, data: "" }));
      host.dispatchEvent(new CompositionEvent("compositionupdate", { bubbles: true, composed: true, data: text }));
    }
    try {
      if (!el.isConnected) return false;
      if (el.isContentEditable) {
        const root = el.getRootNode();
        const selection = typeof root.getSelection === "function" ? root.getSelection() : document.getSelection();
        if (!selection) return false;
        const range = document.createRange();
        range.selectNodeContents(el);
        if (!clearFirst) range.collapse(false);
        selection.removeAllRanges();
        selection.addRange(range);
        const deleting = clearFirst && !text;
        const inputType = deleting ? "deleteContentBackward" : composing ? "insertCompositionText" : "insertText";
        const init = { bubbles: true, composed: true, inputType, data: deleting ? null : text, isComposing: composing };
        const targetRanges = typeof StaticRange === "function" ? [new StaticRange({
          startContainer: range.startContainer, startOffset: range.startOffset,
          endContainer: range.endContainer, endOffset: range.endOffset,
        })] : [];
        const before = new InputEvent("beforeinput", { ...init, targetRanges, cancelable: true });
        // Editors may handle the entire operation through their own transaction.
        if (!host.dispatchEvent(before)) return true;
        if (!el.isConnected || !host.isConnected) return false;
        // Native editor commands preserve undo history and emit input events.
        let edited = false;
        try { edited = document.execCommand(deleting ? "delete" : "insertText", false, text); } catch (_) {}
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
          host.dispatchEvent(new InputEvent("input", init));
        }
      } else {
        const next = clearFirst ? text : String(el.value || "") + text;
        if (composing) {
          const init = { bubbles: true, composed: true, inputType: "insertCompositionText", data: text, isComposing: true };
          if (!el.dispatchEvent(new InputEvent("beforeinput", { ...init, cancelable: true }))) return true;
          if (!el.isConnected) return false;
          setNativeControlValue(el, next);
          el.dispatchEvent(new InputEvent("input", init));
        } else {
          setNativeControlValue(el, next);
          el.dispatchEvent(new Event("input", { bubbles: true }));
        }
      }
    } finally {
      if (composing) {
        host.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, composed: true, data: text }));
      }
    }
    host.dispatchEvent(new Event("change", { bubbles: true }));
    return true;
  }

  globalThis.__farsiteSetValue = function (localId, val, clearFirst) {
    const el = globalThis.__farsiteResolveElement(localId);
    if (!el || !el.isConnected) return false;
    const text = String(val);
    return editValue(el, text, clearFirst, /[^\x00-\x7f]/.test(text));
  };

  globalThis.__farsiteInsertComposition = function (localId, val, clearFirst = false) {
    const el = globalThis.__farsiteResolveElement(localId);
    if (!el || !el.isConnected) return false;
    return editValue(el, String(val), clearFirst, true);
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
    const id = Number(localId);
    const el = byId.get(id)?.deref();
    if (!el) byId.delete(id);
    return el || null;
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
    {
      const matched = root.querySelectorAll(selector);
      for (const el of matched) {
        if (out.length >= max) break;
        if (!seen.has(el)) {
          seen.add(el);
          out.push(el);
        }
      }
    }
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
    if (!pierce && String(selector).includes(">>>")) throw new SyntaxError("Shadow combinator requires shadow piercing");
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

  // Canvas scene telemetry. Install before the virtual clock captures the native rAF
  // so resuming the clock also restores this wrapper.
  const sceneCanvasRecords = new WeakMap();
  const sceneCanvasRefs = [];
  const sceneInstanceRefs = [];
  const sceneInstances = new WeakSet();
  const threeRenderStates = new WeakMap();
  const webgpuTelemetry = {
    supported: Boolean(globalThis.navigator?.gpu), context_count: 0, adapter_requests: 0,
    devices: 0, lost_devices: 0, last_loss: null,
  };
  const trackedGpuDevices = new WeakSet();
  const hookedGpuPrototypes = new WeakSet();
  let sceneFrame = null;

  function rememberSceneRef(refs, value) {
    if (refs.length >= 128) refs.shift();
    refs.push(new WeakRef(value));
  }

  function canvasRecord(ctx, kind) {
    const canvas = ctx.canvas;
    if (!canvas || canvas.tagName !== "CANVAS") return null;
    let record = sceneCanvasRecords.get(canvas);
    if (!record) {
      record = { kind, calls: 0, frame: null, frameCalls: 0, elements: 0, bounds: null, viewport: null };
      sceneCanvasRecords.set(canvas, record);
      rememberSceneRef(sceneCanvasRefs, canvas);
      if (kind === "webgpu") webgpuTelemetry.context_count++;
    }
    return record;
  }

  function trackGpuDevice(device) {
    if (!device || (typeof device !== "object" && typeof device !== "function") || trackedGpuDevices.has(device)) return;
    trackedGpuDevices.add(device);
    webgpuTelemetry.devices++;
    try {
      device.lost.then(info => {
        webgpuTelemetry.lost_devices++;
        webgpuTelemetry.last_loss = {
          reason: String(info?.reason || "unknown"),
          message: String(info?.message || ""),
        };
      }, () => {});
    } catch (_) {}
  }

  function hookGpuAdapter(adapter) {
    const proto = adapter && Object.getPrototypeOf(adapter);
    if (!proto || hookedGpuPrototypes.has(proto)) return;
    hookedGpuPrototypes.add(proto);
    wrapSceneMethod(proto, "requestDevice", (_adapter, _args, result) => {
      if (result && typeof result.then === "function") {
        result.then(trackGpuDevice, () => {});
      }
    });
  }

  const gpu = globalThis.navigator?.gpu;
  const gpuProto = gpu && Object.getPrototypeOf(gpu);
  if (gpuProto && !hookedGpuPrototypes.has(gpuProto)) {
    hookedGpuPrototypes.add(gpuProto);
    wrapSceneMethod(gpuProto, "requestAdapter", (_gpu, _args, result) => {
      webgpuTelemetry.adapter_requests++;
      if (result && typeof result.then === "function") result.then(hookGpuAdapter, () => {});
    });
  }

  function sceneRect(points) {
    const xs = points.map(p => p.x), ys = points.map(p => p.y);
    const x = Math.min(...xs), y = Math.min(...ys);
    return { x, y, width: Math.max(...xs) - x, height: Math.max(...ys) - y };
  }

  function sceneCorners(x, y, width, height) {
    return [{ x, y }, { x: x + width, y }, { x, y: y + height }, { x: x + width, y: y + height }];
  }

  function mergeSceneRects(a, b) {
    if (!a) return b;
    const x = Math.min(a.x, b.x), y = Math.min(a.y, b.y);
    return { x, y, width: Math.max(a.x + a.width, b.x + b.width) - x,
      height: Math.max(a.y + a.height, b.y + b.height) - y };
  }

  function recordSceneDraw(record, bounds, elements = 0) {
    if (!record) return;
    if (record.frame !== sceneFrame) {
      record.frame = sceneFrame;
      record.frameCalls = 0;
      record.bounds = null;
    }
    record.calls++;
    record.frameCalls++;
    record.elements += elements;
    if (bounds && Object.values(bounds).every(Number.isFinite)) {
      record.bounds = mergeSceneRects(record.bounds, bounds);
    }
  }

  function wrapSceneMethod(proto, name, after) {
    const descriptor = proto && Object.getOwnPropertyDescriptor(proto, name);
    if (!descriptor || typeof descriptor.value !== "function" || !descriptor.writable) return;
    const original = descriptor.value;
    proto[name] = function (...args) {
      const result = original.apply(this, args);
      try { after(this, args, result); } catch (_) {}
      return result;
    };
  }

  // A viewport is a conservative draw bound; shader geometry is opaque at this layer.
  for (const [type, kind] of [["WebGLRenderingContext", "webgl"], ["WebGL2RenderingContext", "webgl2"]]) {
    const proto = globalThis[type]?.prototype;
    wrapSceneMethod(proto, "viewport", (ctx, args) => {
      const record = canvasRecord(ctx, kind);
      if (record && args.every(Number.isFinite) && args[2] >= 0 && args[3] >= 0) {
        record.viewport = args.slice(0, 4);
      }
    });
    for (const [name, countIndex, instanceIndex] of [
      ["drawArrays", 2, null], ["drawElements", 1, null],
      ["drawArraysInstanced", 2, 3], ["drawElementsInstanced", 1, 4],
      ["drawRangeElements", 3, null],
    ]) {
      wrapSceneMethod(proto, name, (ctx, args) => {
        const record = canvasRecord(ctx, kind);
        if (!record) return;
        const viewport = record.viewport || Array.from(ctx.getParameter(ctx.VIEWPORT));
        record.viewport = viewport;
        const [x, y, width, height] = viewport;
        const count = Math.max(0, Number(args[countIndex]) || 0);
        const instances = instanceIndex === null ? 1 : Math.max(0, Number(args[instanceIndex]) || 0);
        recordSceneDraw(record, { x, y: ctx.drawingBufferHeight - y - height, width, height }, count * instances);
      });
    }
  }

  const canvas2dProto = globalThis.CanvasRenderingContext2D?.prototype;
  for (const name of ["fillRect", "strokeRect", "drawImage", "putImageData", "fill", "stroke", "fillText", "strokeText"]) {
    wrapSceneMethod(canvas2dProto, name, (ctx, args) => {
      const record = canvasRecord(ctx, "2d");
      if (!record) return;
      let rect = null;
      if (name === "fillRect" || name === "strokeRect") rect = args.slice(0, 4);
      if (name === "drawImage") {
        const image = args[0];
        rect = args.length >= 9 ? args.slice(5, 9) : args.length >= 5 ? args.slice(1, 5) :
          [args[1], args[2], image.videoWidth || image.naturalWidth || image.width, image.videoHeight || image.naturalHeight || image.height];
      }
      if (name === "putImageData") rect = [args[1], args[2], args[0].width, args[0].height];
      let bounds = { x: 0, y: 0, width: ctx.canvas.width, height: ctx.canvas.height };
      if (rect && rect.every(Number.isFinite)) {
        const corners = sceneCorners(...rect);
        if (name !== "putImageData") {
          const m = ctx.getTransform();
          bounds = sceneRect(corners.map(p => ({ x: m.a * p.x + m.c * p.y + m.e, y: m.b * p.x + m.d * p.y + m.f })));
        } else {
          bounds = sceneRect(corners);
        }
      }
      recordSceneDraw(record, bounds);
    });
  }

  // Constructor hooks catch global builds, including async-initialized Pixi apps.
  // Module builds are discovered from attached component state at inspection time.
  function rememberSceneInstance(instance, kind) {
    if (sceneInstances.has(instance)) return;
    sceneInstances.add(instance);
    rememberSceneRef(sceneInstanceRefs, instance);
    if (kind === "threejs" && typeof instance.render === "function") {
      const render = instance.render;
      instance.render = function (scene, camera, ...args) {
        const result = render.call(this, scene, camera, ...args);
        if (scene?.isScene && camera?.isCamera) threeRenderStates.set(this, { scene, camera, renderer: this });
        return result;
      };
    }
  }

  const sceneConstructorProxies = new WeakSet();
  function watchSceneProperty(owner, name, transform) {
    if (!owner) return;
    try {
      const descriptor = Object.getOwnPropertyDescriptor(owner, name);
      if (descriptor) {
        if (descriptor.writable) owner[name] = transform(descriptor.value);
        return;
      }
      // Restore a normal property on assignment, including for UMD namespaces
      // which are assigned an empty object before their exports are populated.
      Object.defineProperty(owner, name, {
        configurable: true,
        get: () => undefined,
        set(value) {
          Object.defineProperty(owner, name, { configurable: true, enumerable: true, writable: true, value: transform(value) });
        },
      });
    } catch (_) {}
  }

  function hookSceneNamespace(namespace, constructors) {
    for (const [name, kind] of constructors) {
      watchSceneProperty(namespace, name, (ctor) => {
        if (typeof ctor !== "function" || sceneConstructorProxies.has(ctor)) return ctor;
        const proxy = new Proxy(ctor, {
          construct(target, args, newTarget) {
            const instance = Reflect.construct(target, args, newTarget === proxy ? target : newTarget);
            try { rememberSceneInstance(instance, kind); } catch (_) {}
            return instance;
          },
        });
        sceneConstructorProxies.add(proxy);
        return proxy;
      });
    }
  }

  const sceneNamespaces = [
    ["THREE", [["WebGLRenderer", "threejs"]]],
    ["Phaser", [["Game", "phaser"]]],
    ["PIXI", [["Application", "pixijs"]]],
    ["BABYLON", [["Engine", "babylonjs"]]],
    ["fabric", [["Canvas", "fabric"], ["StaticCanvas", "fabric"]]],
  ];
  for (const [name, constructors] of sceneNamespaces) {
    watchSceneProperty(globalThis, name, namespace => {
      hookSceneNamespace(namespace, constructors);
      return namespace;
    });
  }
  wrapSceneMethod(globalThis.HTMLCanvasElement?.prototype, "getContext", (canvas, args, ctx) => {
    if (!ctx) return;
    const kind = String(args[0]).toLowerCase();
    if (["2d", "webgl", "webgl2", "experimental-webgl", "webgpu"].includes(kind)) {
      if (kind === "webgpu") webgpuTelemetry.supported = true;
      canvasRecord(ctx, kind === "experimental-webgl" ? "webgl" : kind);
      for (const [name, constructors] of sceneNamespaces) hookSceneNamespace(globalThis[name], constructors);
    }
  });
  if (typeof globalThis.requestAnimationFrame === "function") {
    const requestFrame = globalThis.requestAnimationFrame;
    globalThis.requestAnimationFrame = function (callback) {
      if (typeof callback !== "function") return requestFrame.call(this, callback);
      return requestFrame.call(this, function (timestamp) {
        sceneFrame = timestamp;
        return callback.call(this, timestamp);
      });
    };
  }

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
      const ms = Math.max(1, Number(delay || 0));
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
      for (const id of clkRafs.keys()) list.push({ id, kind: "raf", due_in_ms: 0, interval_ms: null });
      return JSON.stringify({ frozen: clkActive, now_ms: now, timers: list });
    },
    next() {
      activateVirtualClock(null);
      let nextDue = null;
      for (const t of clkTimers.values()) {
        if (nextDue === null || t.due < nextDue) nextDue = t.due;
      }
      if (clkRafs.size && nextDue === null) nextDue = clkNow;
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
        const wallOffset = clkNow - OrigDate.now();
        const perfOffset = clkPerfNow - origPerfNow();
        globalThis.Date = class extends OrigDate { constructor(...args) { super(...(args.length ? args : [OrigDate.now() + wallOffset])); } static now() { return OrigDate.now() + wallOffset; } };
        if (globalThis.performance) globalThis.performance.now = () => origPerfNow() + perfOffset;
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
  const vitalsState = {
    lcp_ms: null, cls: 0, cls_session_start: null, cls_last_shift: null, cls_session_value: 0,
    inp_ms: null, fcp_ms: null, supported: { lcp: false, cls: false, inp: false, fcp: false },
  };
  if (typeof PerformanceObserver === "function") {
    const supportedTypes = PerformanceObserver.supportedEntryTypes;
    const observeVital = (metric, type, callback, options) => {
      if (Array.isArray(supportedTypes) && !supportedTypes.includes(type)) return;
      try {
        new PerformanceObserver(callback).observe(options);
        vitalsState.supported[metric] = true;
      } catch (_) {}
    };
    observeVital("lcp", "largest-contentful-paint", (list) => {
        for (const e of list.getEntries()) {
          const t = e.renderTime || e.loadTime || e.startTime;
          if (typeof t === "number" && t >= 0) vitalsState.lcp_ms = t;
        }
      }, { type: "largest-contentful-paint", buffered: true });
    observeVital("cls", "layout-shift", (list) => {
        for (const e of list.getEntries()) {
          if (!e.hadRecentInput && typeof e.value === "number") {
            const startTime = Number(e.startTime) || 0;
            if (vitalsState.cls_session_start === null ||
                startTime - vitalsState.cls_last_shift >= 1000 ||
                startTime - vitalsState.cls_session_start >= 5000) {
              vitalsState.cls_session_start = startTime;
              vitalsState.cls_session_value = 0;
            }
            vitalsState.cls_session_value += e.value;
            vitalsState.cls_last_shift = startTime;
            vitalsState.cls = Math.max(vitalsState.cls, vitalsState.cls_session_value);
          }
        }
      }, { type: "layout-shift", buffered: true });
    observeVital("inp", "event", (list) => {
        for (const e of list.getEntries()) {
          if (typeof e.duration === "number") {
            vitalsState.inp_ms = vitalsState.inp_ms === null ? e.duration : Math.max(vitalsState.inp_ms, e.duration);
          }
        }
      }, { type: "event", buffered: true, durationThreshold: 16 });
    observeVital("fcp", "paint", (list) => {
        for (const e of list.getEntries()) {
          if (e.name === "first-contentful-paint" && typeof e.startTime === "number") {
            vitalsState.fcp_ms = e.startTime;
          }
        }
      }, { type: "paint", buffered: true });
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
      supported: vitalsState.supported,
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
      scroll_left: Math.round(el.scrollLeft || 0),
      scroll_top: Math.round(el.scrollTop || 0),
      scroll_width: Math.round(el.scrollWidth || 0),
      scroll_height: Math.round(el.scrollHeight || 0),
    });
  };

  // Unified web canvas/WebGL/SVG scene introspection (`farsite scene`).
  function sceneWebGpuTelemetry() {
    return {
      supported: webgpuTelemetry.supported,
      context_count: webgpuTelemetry.context_count,
      adapter_requests: webgpuTelemetry.adapter_requests,
      devices: webgpuTelemetry.devices,
      lost_devices: webgpuTelemetry.lost_devices,
      last_loss: webgpuTelemetry.last_loss,
    };
  }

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

  function sceneViewport(canvas) {
    return canvas ? canvas.getBoundingClientRect() :
      { left: 0, top: 0, width: globalThis.innerWidth, height: globalThis.innerHeight };
  }

  function sceneScreenRect(bounds, viewport, width, height) {
    const sx = width > 0 ? viewport.width / width : 1;
    const sy = height > 0 ? viewport.height / height : 1;
    return { x: Math.round(viewport.left + bounds.x * sx), y: Math.round(viewport.top + bounds.y * sy),
      width: Math.round(bounds.width * sx), height: Math.round(bounds.height * sy) };
  }

  function sceneCanvasList(target) {
    if (target) return target.tagName === "CANVAS" ? [target] : [];
    const canvases = new Set();
    for (const ref of sceneCanvasRefs) {
      const canvas = ref.deref();
      if (canvas?.isConnected) canvases.add(canvas);
    }
    for (const canvas of document.querySelectorAll("canvas")) {
      if (canvases.size >= 128) break;
      canvases.add(canvas);
    }
    return Array.from(canvases);
  }

  function sceneTelemetry(canvases) {
    const nodes = [];
    for (const canvas of canvases) {
      const record = sceneCanvasRecords.get(canvas);
      if (!record) continue;
      const viewport = sceneViewport(canvas);
      const surface = { x: 0, y: 0, width: canvas.width, height: canvas.height };
      const bounds = record.bounds || surface;
      nodes.push({
        id: ensureId(canvas),
        name: canvas.getAttribute("aria-label") || canvas.id || record.kind + " canvas",
        kind: record.kind,
        rect: sceneScreenRect(bounds, viewport, surface.width, surface.height),
        interactive: getListeners(canvas).length > 0,
        data: { draw_calls: record.calls, frame_draw_calls: record.frameCalls,
          submitted_elements: record.elements, frame_timestamp: record.frame,
          bounds_source: record.kind === "2d" ? "draw_operations" : "viewport",
          draw_bounds: bounds, canvas_width: surface.width, canvas_height: surface.height },
      });
    }
    return nodes;
  }

  function rendererCanvas(renderer) {
    return renderer?.domElement || renderer?.canvas || renderer?.view || null;
  }

  // Discover framework objects by capabilities, even when the module namespace is
  // private. Only examine bounded component/expando graphs, never the whole window.
  function discoverSceneSources(canvases, target) {
    const sources = [];
    const add = (adapter, value, canvas, extra = {}) => {
      if (target && canvas !== target) return;
      if (canvas && !canvas.isConnected) return;
      const previous = sources.find(s => s.adapter === adapter && s.value === value && s.canvas === canvas);
      if (!previous) sources.push({ adapter, value, canvas, ...extra });
      else if (extra.raycaster && !previous.raycaster) previous.raycaster = extra.raycaster;
    };
    const registry = globalThis.__FARSITE_SCENE_ADAPTERS__;
    const defaultCanvas = document.querySelector("canvas") || canvases[0] || null;
    const registryRoots = (canvas) => {
      if (!registry) return [];
      let values;
      try {
        if (registry instanceof Map || registry instanceof WeakMap) {
          values = [registry.get(canvas)];
          if (!canvas) return [];
        } else if (typeof registry === "function") values = [registry(canvas)];
        else values = [registry, ...Object.values(registry).slice(0, 32)];
        return values.map(value => {
          try { return typeof value === "function" ? value(canvas) : value; }
          catch (_) { return null; }
        });
      } catch (_) { return []; }
    };

    const priorityKeys = ["current", "return", "memoizedState", "memoizedProps", "stateNode",
      "next", "ref", "store", "state", "setupState", "ctx", "component", "exposed", "proxy",
      "value", "scene", "camera", "raycaster", "renderer", "gl", "game", "app", "props", "$$"];
    const scan = (roots, hint) => {
      const queue = [];
      const seen = new WeakSet();
      const enqueue = (value, depth) => {
        if (!value || (typeof value !== "object" && typeof value !== "function") ||
            value === globalThis || seen.has(value) || queue.length >= 512) return;
        seen.add(value);
        queue.push([value, depth]);
      };
      for (const root of roots) enqueue(root, 0);
      const scenes = new Set(), cameras = new Set();
      let raycaster = null;
      for (let i = 0; i < queue.length; i++) {
        const [value, depth] = queue[i];
        try {
          if (typeof value.nodeType === "number" || ArrayBuffer.isView(value)) continue;
          if (Array.isArray(value.nodes) && (value.adapter || value.engine)) {
            add("custom", value, value.canvas || hint);
            continue;
          }
          const state = threeRenderStates.get(value) || value;
          if (state.scene?.isScene && state.camera?.isCamera) {
            add("threejs", state.scene, rendererCanvas(state.renderer || state.gl) || state.canvas || hint, {
              camera: state.camera, namespace: state.THREE || state.three || globalThis.THREE, raycaster: state.raycaster,
            });
            continue;
          }
          if (value.isWebGLRenderer && value.domElement) {
            // An attached module renderer may expose its scene only on a later render.
            rememberSceneInstance(value, "threejs");
            continue;
          }
          if (value.isScene) { scenes.add(value); continue; }
          if (value.isCamera) { cameras.add(value); continue; }
          if (typeof value.setFromCamera === "function" && typeof value.intersectObjects === "function") {
            raycaster = value;
            continue;
          }
          if (value.canvas && Array.isArray(value.scene?.scenes)) {
            add("phaser", value, value.canvas);
            continue;
          }
          if (value.stage && (value.renderer || value.canvas || value.view)) {
            const canvas = rendererCanvas(value.renderer) || value.canvas || value.view;
            if (canvas) add("pixijs", value, canvas);
            continue;
          }
          if (Array.isArray(value.meshes) && typeof value.getEngine === "function") {
            add("babylonjs", value, value.getEngine().getRenderingCanvas());
            continue;
          }
          if (typeof value.getRenderingCanvas === "function" && Array.isArray(value.scenes)) {
            for (const scene of value.scenes) add("babylonjs", scene, value.getRenderingCanvas());
            continue;
          }
          if (typeof value.container === "function" && (value.nodeType === "Stage" || value.getClassName?.() === "Stage")) {
            const container = value.container();
            const canvas = target && container.contains(target) ? target : container.querySelector("canvas");
            add("konva", value, canvas, { container });
            continue;
          }
          if (typeof value.getObjects === "function") {
            const lower = value.lowerCanvasEl || value.elements?.lower?.el || value.getElement?.();
            const upper = value.upperCanvasEl || value.elements?.upper?.el;
            if (lower) {
              add("fabric", value, target === upper ? upper : lower);
              continue;
            }
          }

          if (depth >= 12 || queue.length >= 512) continue;
          // React Three Fiber stores its scene/camera in Zustand state.
          if (typeof value.getState === "function" && typeof value.subscribe === "function") {
            enqueue(value.getState(), depth + 1);
          }
          const keys = new Set([...priorityKeys, ...Object.keys(value).slice(0, 48)]);
          for (const key of keys) {
            if (queue.length >= 512) break;
            const descriptor = Object.getOwnPropertyDescriptor(value, key);
            let child = descriptor?.value;
            if (child === undefined && priorityKeys.includes(key)) child = value[key];
            enqueue(child, depth + 1);
          }
        } catch (_) {}
      }
      if (scenes.size === 1 && cameras.size === 1) {
        add("threejs", scenes.values().next().value, hint, {
          camera: cameras.values().next().value, namespace: globalThis.THREE, raycaster,
        });
      }
    };

    const threeScene = globalThis.__THREE_SCENE__ || globalThis.scene;
    const threeCamera = globalThis.__THREE_CAMERA__ || globalThis.camera;
    const globals = [
      globalThis.Phaser?.GAMES, globalThis.__PHASER_GAME__,
      { scene: threeScene, camera: threeCamera, renderer: globalThis.__THREE_RENDERER__ || globalThis.renderer },
      globalThis.__PIXI_APP__, globalThis.__BABYLON_SCENE__,
      globalThis.BABYLON?.Engine?.Instances, globalThis.Konva?.stages,
      ...sceneInstanceRefs.map(ref => ref.deref()),
      ...(canvases.length ? [] : registryRoots(null)),
    ];
    scan(globals, defaultCanvas);
    for (const canvas of canvases) {
      const roots = [...registryRoots(canvas), canvas.__fabric, canvas.fabric];
      let element = canvas;
      for (let level = 0; element && level < 8; level++) {
        for (const key of Object.getOwnPropertyNames(element).slice(0, 64)) {
          const value = Object.getOwnPropertyDescriptor(element, key)?.value;
          if (value && (typeof value === "object" || typeof value === "function")) roots.push(value);
        }
        element = element.parentElement || element.getRootNode?.().host;
      }
      scan(roots, canvas);
    }
    return sources;
  }

  function inspectPhaser(game, canvas, maxNodes) {
    const nodes = [];
    const cr = sceneViewport(canvas);
    const width = game.scale?.width || canvas.width, height = game.scale?.height || canvas.height;
    for (const sc of game.scene.scenes) {
      if (!sc || (sc.sys?.isActive && !sc.sys.isActive())) continue;
      const main = sc.cameras?.main;
      const cam = main && main.visible !== false ? main : sc.cameras?.cameras?.find(c => c.visible !== false);
      const cameraPoint = (p, obj) => {
        if (!cam) return p;
        const x = p.x - (cam.scrollX || 0) * (obj.scrollFactorX ?? 1);
        const y = p.y - (cam.scrollY || 0) * (obj.scrollFactorY ?? 1);
        if (cam.matrix?.transformPoint) return cam.matrix.transformPoint(x, y);
        const ox = (cam.width ?? width) * (cam.originX ?? 0.5);
        const oy = (cam.height ?? height) * (cam.originY ?? 0.5);
        const dx = (x - ox) * (cam.zoomX ?? cam.zoom ?? 1);
        const dy = (y - oy) * (cam.zoomY ?? cam.zoom ?? 1);
        const cos = Math.cos(cam.rotation || 0), sin = Math.sin(cam.rotation || 0);
        return { x: (cam.x || 0) + ox + cos * dx - sin * dy, y: (cam.y || 0) + oy + sin * dx + cos * dy };
      };
      const visit = (obj) => {
        if (!obj || obj.visible === false || nodes.length >= maxNodes || (cam?.id && (obj.cameraFilter & cam.id))) return;
        let corners;
        const matrix = obj.getWorldTransformMatrix?.();
        if (matrix?.transformPoint && obj.width > 0 && obj.height > 0 && obj.type !== "Container") {
          const ox = obj.displayOriginX ?? obj.width * (obj.originX ?? 0);
          const oy = obj.displayOriginY ?? obj.height * (obj.originY ?? 0);
          corners = sceneCorners(-ox, -oy, obj.width, obj.height).map(p => matrix.transformPoint(p.x, p.y));
        } else {
          const b = obj.getBounds?.() || { x: obj.x || 0, y: obj.y || 0,
            width: obj.displayWidth || obj.width || 0, height: obj.displayHeight || obj.height || 0 };
          corners = sceneCorners(b.x, b.y, b.width, b.height);
        }
        const projected = sceneRect(corners.map(p => cameraPoint(p, obj)));
        nodes.push({
          id: obj.name || `phaser_${nodes.length}`,
          name: obj.name || (typeof obj.text === "string" ? obj.text : null) || obj.type || "GameObject",
          kind: String(obj.type || "sprite").toLowerCase(),
          rect: sceneScreenRect(projected, cr, width, height),
          interactive: Boolean(obj.input?.enabled),
          data: safeSceneData(obj.data?.list),
        });
        if (Array.isArray(obj.list)) for (const child of obj.list) visit(child);
      };
      for (const obj of sc.children?.list || []) visit(obj);
    }
    return nodes;
  }

  function inspectThree(source, maxNodes) {
    const { value: scene, camera, namespace, canvas } = source;
    const cr = sceneViewport(canvas);
    scene.updateMatrixWorld?.(true);
    camera.updateWorldMatrix?.(true, false);
    camera.updateMatrixWorld?.(true);
    // The constructors of vectors and geometry bounds are available on module
    // instances themselves, without importing another copy of Three.js.
    let Box3 = namespace?.Box3;
    scene.traverse?.(obj => {
      if (obj.isInstancedMesh || obj.isSkinnedMesh) {
        obj.computeBoundingBox?.();
        obj.computeBoundingSphere?.();
      }
      if (!Box3 && obj.geometry) {
        if (!obj.geometry.boundingBox) obj.geometry.computeBoundingBox?.();
        Box3 = obj.geometry.boundingBox?.constructor;
      }
    });
    const Raycaster = namespace?.Raycaster || source.raycaster?.constructor;
    const raycaster = Raycaster ? new Raycaster() : null;
    const vector = (x = 0, y = 0, z = 0) => namespace?.Vector3 ? new namespace.Vector3(x, y, z) : camera.position.clone().set(x, y, z);
    const cameraPos = camera.getWorldPosition ? camera.getWorldPosition(vector()) : camera.position;
    const nodes = [];
    const isDescendant = (hit, obj) => {
      for (let ancestor = hit; ancestor; ancestor = ancestor.parent) if (ancestor === obj) return true;
      return false;
    };
    const visible = (obj) => {
      for (let ancestor = obj; ancestor; ancestor = ancestor.parent) if (ancestor.visible === false) return false;
      return true;
    };
    const cast = ndc => {
      if (raycaster) {
        if (raycaster.layers && camera.layers) raycaster.layers.mask = camera.layers.mask;
        raycaster.setFromCamera(ndc, camera);
        return raycaster.intersectObjects(scene.children, true);
      }
      // The module namespace may be unavailable even with a live scene. Meshes
      // can still perform their own intersection tests with world-space rays.
      if (!camera.isPerspectiveCamera && !camera.isOrthographicCamera) return [];
      const ortho = camera.isOrthographicCamera;
      const origin = ortho ? vector(ndc.x, ndc.y, camera.projectionMatrix.elements[14]).unproject(camera) : cameraPos.clone();
      const direction = ortho ? vector(0, 0, -1).transformDirection(camera.matrixWorld) :
        vector(ndc.x, ndc.y, 0.5).unproject(camera).sub(origin).normalize();
      const ray = {
        origin, direction,
        intersectsSphere(sphere) {
          const delta = sphere.center.clone().sub(origin);
          const along = Math.max(0, delta.dot(direction));
          return delta.lengthSq() - along * along <= sphere.radius * sphere.radius;
        },
      };
      const hits = [];
      const meshRaycaster = { ray, camera, near: 0, far: Infinity, params: { Mesh: {} } };
      scene.traverseVisible?.(mesh => {
        if (mesh.isMesh && (!mesh.layers || mesh.layers.test(camera.layers))) {
          try { mesh.raycast(meshRaycaster, hits); } catch (_) {}
        }
      });
      return hits.sort((a, b) => a.distance - b.distance);
    };
    const visit = (obj) => {
      if (!obj || obj.visible === false || nodes.length >= maxNodes) return;
      if (obj !== scene && (obj.isMesh || obj.isSprite || obj.isGroup || obj.name) && obj.matrixWorld) {
        obj.updateWorldMatrix?.(true, false);
        const wp = obj.getWorldPosition ? obj.getWorldPosition(vector()) : vector().setFromMatrixPosition(obj.matrixWorld);
        const box = Box3 ? new Box3().setFromObject(obj, true) : null;
        let worldBounds = null;
        const points = [];
        if (box && !box.isEmpty()) {
          worldBounds = { min: box.min.toArray(), max: box.max.toArray() };
          for (const x of [box.min.x, box.max.x])
            for (const y of [box.min.y, box.max.y])
              for (const z of [box.min.z, box.max.z]) points.push(vector(x, y, z));
        } else {
          points.push(wp.clone());
        }
        // Clip the AABB edges to the camera depth range before projecting to
        // avoid mirroring corners behind the eye across the screen.
        const viewPoints = points.map(p => p.clone().applyMatrix4(camera.matrixWorldInverse));
        const near = -camera.near, far = -camera.far;
        const inDepth = p => p.z <= near && p.z >= far;
        const clipped = viewPoints.filter(inDepth);
        if (viewPoints.length === 8) {
          for (let a = 0; a < 8; a++) {
            for (const bit of [1, 2, 4]) {
              const b = a ^ bit;
              if (b <= a) continue;
              const p = viewPoints[a], q = viewPoints[b];
              for (const plane of [near, far]) {
                if ((p.z < plane && q.z > plane) || (q.z < plane && p.z > plane)) {
                  clipped.push(p.clone().lerp(q, (plane - p.z) / (q.z - p.z)));
                }
              }
            }
          }
        }
        const projected = clipped.map(p => p.applyMatrix4(camera.projectionMatrix));
        if (projected.length && projected.every(p => Number.isFinite(p.x) && Number.isFinite(p.y))) {
          const bounds = sceneRect(projected.map(p => ({ x: (p.x + 1) * 0.5, y: (1 - p.y) * 0.5 })));
          if (bounds.x + bounds.width >= 0 && bounds.x <= 1 && bounds.y + bounds.height >= 0 && bounds.y <= 1) {
            const rect = sceneScreenRect(bounds, cr, 1, 1);
            rect.width = Math.max(1, rect.width);
            rect.height = Math.max(1, rect.height);
            let occludedBy = null;
            try {
              const ndc = { x: (bounds.x + bounds.width / 2) * 2 - 1, y: 1 - (bounds.y + bounds.height / 2) * 2 };
              const hits = cast(ndc).filter(hit => visible(hit.object) &&
                (!hit.point || inDepth(hit.point.clone().applyMatrix4(camera.matrixWorldInverse))));
              const own = hits.find(hit => isDescendant(hit.object, obj));
              if (own && !isDescendant(hits[0].object, obj)) {
                occludedBy = hits[0].object.name || hits[0].object.uuid || "mesh";
              }
            } catch (_) {}
            nodes.push({
              id: obj.name || obj.uuid || `three_${nodes.length}`,
              name: obj.name || obj.type || "Object3D",
              kind: String(obj.type || "object3d").toLowerCase(),
              pos3d: wp.toArray().map(n => Number(n.toFixed(2))),
              dist: Number(cameraPos.distanceTo(wp).toFixed(2)),
              world_bounds: worldBounds,
              ...(obj.isInstancedMesh ? { instance_count: obj.count } : {}),
              rect, occluded_by: occludedBy, interactive: true,
              data: safeSceneData(obj.userData && Object.keys(obj.userData).length ? obj.userData : null),
            });
          }
        }
      }
      for (const child of obj.children || []) visit(child);
    };
    visit(scene);
    return nodes;
  }

  function inspectPixi(app, canvas, maxNodes) {
    const cr = sceneViewport(canvas);
    const width = app.renderer?.screen?.width || app.renderer?.width || canvas?.width || cr.width;
    const height = app.renderer?.screen?.height || app.renderer?.height || canvas?.height || cr.height;
    const nodes = [];
    const visit = node => {
      if (!node || node.visible === false || node.renderable === false || nodes.length >= maxNodes) return;
      if (node !== app.stage && typeof node.getBounds === "function") {
        const b = node.getBounds();
        nodes.push({
          id: node.label || node.name || `pixi_${nodes.length}`,
          name: node.label || node.name || (typeof node.text === "string" ? node.text : "DisplayObject"),
          kind: "pixi",
          rect: sceneScreenRect(b, cr, width, height),
          interactive: ["static", "dynamic"].includes(node.eventMode) || Boolean(node.interactive),
          data: null,
        });
      }
      for (const child of node.children || []) visit(child);
    };
    visit(app.stage);
    return nodes;
  }

  function inspectBabylon(scene, canvas, maxNodes) {
    const camera = scene.activeCamera;
    if (!camera) return [];
    const engine = scene.getEngine();
    const width = engine.getRenderWidth(), height = engine.getRenderHeight();
    const viewport = camera.viewport.toGlobal(width, height);
    const cr = sceneViewport(canvas);
    const transform = scene.getTransformMatrix();
    const nodes = [];
    for (const mesh of scene.meshes) {
      if (nodes.length >= maxNodes) break;
      if (!mesh || mesh.isVisible === false || mesh.visibility === 0 || mesh.isEnabled?.() === false) continue;
      mesh.computeWorldMatrix?.(true);
      const box = mesh.getBoundingInfo?.().boundingBox;
      if (!box) continue;
      const wp = mesh.getAbsolutePosition();
      const Vector3 = globalThis.BABYLON?.Vector3 || wp.constructor;
      const Matrix = globalThis.BABYLON?.Matrix || mesh.getWorldMatrix().constructor;
      const points = box.vectorsWorld.map(p => Vector3.Project(p, Matrix.Identity(), transform, viewport));
      if (!points.some(p => p.z >= 0 && p.z <= 1)) continue;
      const bounds = sceneRect(points);
      nodes.push({
        id: mesh.id || mesh.name || String(mesh.uniqueId), name: mesh.name || mesh.id || "Mesh",
        kind: "mesh", pos3d: [wp.x, wp.y, wp.z],
        world_bounds: { min: [box.minimumWorld.x, box.minimumWorld.y, box.minimumWorld.z],
          max: [box.maximumWorld.x, box.maximumWorld.y, box.maximumWorld.z] },
        rect: sceneScreenRect(bounds, cr, width, height),
        interactive: Boolean(mesh.isPickable), data: safeSceneData(mesh.metadata),
      });
    }
    return nodes;
  }

  function inspectKonva(stage, container, maxNodes) {
    const cr = sceneViewport(stage.getContent?.() || container);
    const nodes = [];
    const visit = node => {
      if (!node || node.isVisible?.() === false || nodes.length >= maxNodes) return;
      const kind = node.getClassName?.() || node.nodeType;
      if (node !== stage && node.nodeType !== "Layer" && node.nodeType !== "FastLayer") {
        nodes.push({
          id: node.id?.() || String(node._id), name: node.name?.() || kind, kind: String(kind).toLowerCase(),
          rect: sceneScreenRect(node.getClientRect(), cr, stage.width(), stage.height()),
          interactive: Boolean(node.isListening?.()), data: null,
        });
      }
      for (const child of node.getChildren?.() || []) visit(child);
    };
    visit(stage);
    return nodes;
  }

  function inspectFabric(instance, canvas, maxNodes) {
    const cr = sceneViewport(canvas);
    const width = instance.getWidth?.() || canvas.width, height = instance.getHeight?.() || canvas.height;
    const m = instance.viewportTransform || [1, 0, 0, 1, 0, 0];
    const nodes = [];
    const visit = obj => {
      if (!obj || obj.visible === false || nodes.length >= maxNodes) return;
      const b = obj.getBoundingRect(true, true);
      const points = obj.getCoords?.(true, true) || sceneCorners(b.left, b.top, b.width, b.height);
      const bounds = sceneRect(points.map(p => ({ x: m[0] * p.x + m[2] * p.y + m[4], y: m[1] * p.x + m[3] * p.y + m[5] })));
      nodes.push({
        id: obj.id || obj.name || `fabric_${nodes.length}`, name: obj.name || obj.text || obj.type || "Object",
        kind: String(obj.type || "object").toLowerCase(), rect: sceneScreenRect(bounds, cr, width, height),
        interactive: obj.evented !== false, data: null,
      });
      for (const child of obj.getObjects?.() || []) visit(child);
    };
    for (const obj of instance.getObjects()) visit(obj);
    return nodes;
  }

  globalThis.__farsiteInspectScene = function (targetLocalId, limit) {
    const maxNodes = Math.max(1, Math.min(200, Number(limit) || 64));
    const targetEl = targetLocalId ? byId.get(Number(targetLocalId))?.deref() : null;
    if (targetLocalId && (!targetEl || !targetEl.isConnected)) {
      return JSON.stringify({ adapter: "none", count: 0, nodes: [], webgpu: sceneWebGpuTelemetry() });
    }
    if (typeof globalThis.__farsiteScene === "function") {
      try {
        const res = globalThis.__farsiteScene(targetEl || null);
        if (res && Array.isArray(res.nodes)) {
          return JSON.stringify({ adapter: res.engine || res.adapter || "custom", count: res.nodes.length,
            nodes: res.nodes.slice(0, maxNodes), webgpu: sceneWebGpuTelemetry() });
        }
      } catch (e) {
        return JSON.stringify({ adapter: "custom", error: String(e), count: 0, nodes: [], webgpu: sceneWebGpuTelemetry() });
      }
    }
    const canvases = sceneCanvasList(targetEl);
    const telemetry = sceneTelemetry(canvases);
    const sources = discoverSceneSources(canvases, targetEl);
    const adapterErrors = [];
    for (const adapter of ["custom", "phaser", "threejs", "pixijs", "babylonjs", "konva", "fabric"]) {
      const nodes = [];
      for (const source of sources.filter(s => s.adapter === adapter)) {
        if (nodes.length >= maxNodes) break;
        const remaining = maxNodes - nodes.length;
        try {
          let found;
          switch (adapter) {
            case "custom":
              return JSON.stringify({ adapter: source.value.adapter || source.value.engine, count: source.value.nodes.length,
                nodes: source.value.nodes.slice(0, maxNodes), telemetry: telemetry.slice(0, maxNodes),
                webgpu: sceneWebGpuTelemetry() });
            case "phaser": found = inspectPhaser(source.value, source.canvas, remaining); break;
            case "threejs": found = inspectThree(source, remaining); break;
            case "pixijs": found = inspectPixi(source.value, source.canvas, remaining); break;
            case "babylonjs": found = inspectBabylon(source.value, source.canvas, remaining); break;
            case "konva": found = inspectKonva(source.value, source.container, remaining); break;
            case "fabric": found = inspectFabric(source.value, source.canvas, remaining); break;
          }
          nodes.push(...found);
        } catch (error) {
          adapterErrors.push({ adapter, error: String(error) });
        }
      }
      if (nodes.length > 0) return JSON.stringify({ adapter, count: nodes.length, nodes,
        telemetry: telemetry.slice(0, maxNodes), errors: adapterErrors, webgpu: sceneWebGpuTelemetry() });
    }

    if (telemetry.length) {
      const kind = telemetry[0].kind;
      const adapter = telemetry.every(node => node.kind === kind) ? (kind === "2d" ? "canvas2d" : kind) : "canvas";
      return JSON.stringify({ adapter, count: telemetry.length, nodes: telemetry.slice(0, maxNodes),
        errors: adapterErrors, webgpu: sceneWebGpuTelemetry() });
    }

    // D3 / SVG chart primitive + `__data__` auto-adapter
    const svgs = targetEl && targetEl.tagName && targetEl.tagName.toLowerCase() === "svg"
      ? [targetEl]
      : targetEl ? [] : Array.from(document.querySelectorAll("svg"));
    if (svgs.length > 0) {
      const nodes = [];
      let hasD3 = Boolean(globalThis.d3);
      for (const svg of svgs) {
        const items = svg.querySelectorAll("rect, circle, ellipse, path, polygon, line, text, g[role], g[aria-label]");
        for (const el of items) {
          if (nodes.length >= maxNodes) break;
          const r = el.getBoundingClientRect();
          if (!r) continue;
          let left = r.left, top = r.top, width = r.width, height = r.height;
          let strokeBounds = false;
          const tag = el.tagName.toLowerCase();
          if ((tag === "line" || tag === "path") && (width <= 0 || height <= 0)) {
            let strokeStyle;
            try { strokeStyle = getComputedStyle(el); } catch (_) {}
            const strokeWidth = Number.parseFloat(strokeStyle?.strokeWidth || el.getAttribute("stroke-width") || "0");
            if (strokeWidth > 0 && strokeStyle?.stroke !== "none") {
              if (width <= 0) { left -= strokeWidth / 2; width = strokeWidth; }
              if (height <= 0) { top -= strokeWidth / 2; height = strokeWidth; }
              strokeBounds = true;
            }
          }
          if (width <= 0 || height <= 0) continue;
          const datum = "__data__" in el ? safeSceneData(el.__data__) : null;
          if (datum !== null) hasD3 = true;
          const titleEl = el.querySelector && el.querySelector(":scope > title");
          const label =
            el.getAttribute("aria-label") ||
            (titleEl ? titleEl.textContent.trim() : "") ||
            (tag === "text" ? (el.textContent || "").trim() : "") ||
            el.getAttribute("id") ||
            el.getAttribute("class") ||
            el.tagName.toLowerCase();
          nodes.push({
            id: ensureId(el),
            name: label || el.tagName.toLowerCase(),
            kind: tag,
            rect: { x: Math.round(left), y: Math.round(top),
              width: strokeBounds ? Math.max(1, Math.round(width)) : Math.round(width),
              height: strokeBounds ? Math.max(1, Math.round(height)) : Math.round(height) },
            interactive: Boolean(datum !== null || el.getAttribute("role") || getListeners(el).length > 0),
            data: datum,
          });
        }
      }
      if (nodes.length > 0) {
        return JSON.stringify({ adapter: hasD3 ? "d3-svg" : "svg", count: nodes.length, nodes,
          errors: adapterErrors, webgpu: sceneWebGpuTelemetry() });
      }
    }

    if (adapterErrors.length) {
      return JSON.stringify({ adapter: adapterErrors[0].adapter, error: adapterErrors[0].error,
        errors: adapterErrors, count: 0, nodes: [], webgpu: sceneWebGpuTelemetry() });
    }

    return JSON.stringify({ adapter: "none", count: 0, nodes: [], webgpu: sceneWebGpuTelemetry() });
  };

  // HTML media uses the same weak local element IDs as DOM snapshots.
  globalThis.__farsiteMediaInspect = function () {
    const media = [];
    const inspect = root => {
      for (const el of root.querySelectorAll("video, audio")) {
        const bufferedRanges = [];
        const buffered = el.buffered;
        for (let i = 0; i < buffered.length; i++) {
          bufferedRanges.push({ start: buffered.start(i), end: buffered.end(i) });
        }
        media.push({
          ref_id: ensureId(el), tag: el.tagName.toLowerCase(),
          src: el.src, currentSrc: el.currentSrc, paused: el.paused, ended: el.ended,
          muted: el.muted, volume: el.volume, currentTime: el.currentTime, duration: el.duration,
          playbackRate: el.playbackRate, readyState: el.readyState,
          videoWidth: el.videoWidth ?? null, videoHeight: el.videoHeight ?? null, bufferedRanges,
        });
      }
      for (const el of root.querySelectorAll("*")) {
        const shadow = el.shadowRoot || shadowRoots.get(el);
        if (shadow) inspect(shadow);
      }
    };
    inspect(document);
    return JSON.stringify(media);
  };

  globalThis.__farsiteMediaControl = async function (localId, op) {
    const el = byId.get(Number(localId))?.deref();
    if (!el?.isConnected || !["VIDEO", "AUDIO"].includes(el.tagName)) {
      return JSON.stringify({ ok: false, error: "media element not found" });
    }
    const action = typeof op === "string" ? op : op?.op || op?.type || op?.kind ||
      ["play", "pause", "seek", "mute", "volume", "rate"].find(key => op && Object.prototype.hasOwnProperty.call(op, key));
    const value = op?.value ?? op?.[action];
    try {
      switch (action) {
        case "play": await el.play(); break;
        case "pause": el.pause(); break;
        case "seek": {
          const seconds = op.seconds ?? value;
          if (!Number.isFinite(seconds) || seconds < 0) throw new Error("seek requires non-negative finite seconds");
          el.currentTime = seconds;
          break;
        }
        case "mute": {
          const muted = op.muted ?? value;
          if (typeof muted !== "boolean") throw new Error("mute requires a boolean");
          el.muted = muted;
          break;
        }
        case "volume": {
          const volume = op.volume ?? value;
          if (!Number.isFinite(volume) || volume < 0 || volume > 1) throw new Error("volume must be between 0 and 1");
          el.volume = volume;
          break;
        }
        case "rate": {
          const rate = op.playbackRate ?? op.rate ?? value;
          if (!Number.isFinite(rate)) throw new Error("rate requires a finite playback rate");
          el.playbackRate = rate;
          break;
        }
        default: throw new Error("unknown media operation");
      }
      return JSON.stringify({ ok: true, ref_id: Number(localId), paused: el.paused,
        currentTime: el.currentTime, muted: el.muted, volume: el.volume, playbackRate: el.playbackRate });
    } catch (error) {
      return JSON.stringify({ ok: false, error: String(error) });
    }
  };
})();
