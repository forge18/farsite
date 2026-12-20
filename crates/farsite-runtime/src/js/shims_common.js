// Shared pure ES2020 browser runtime shims injected into BOTH Native QuickJS and external
// browsers (Chrome CDP, Firefox BiDi, WebKit WebDriver) so pattern matching, JSON merge-patch,
// SpeechRecognition, audio/speech listen, virtual clipboard, WebSocket/SSE, ServiceWorker, and
// virtual WebAuthn stay 100% identical across every engine.
(function () {
  if (globalThis.__farsiteCommonShimsInstalled) return;
  globalThis.__farsiteCommonShimsInstalled = true;

  // --- 1. Pattern matching & RFC 7396 JSON Merge Patch ---
  globalThis.__farsiteGlobMatch = function (pattern, value) {
    const pat = String(pattern || "");
    const val = String(value || "");
    if (!pat) return false;
    if (!pat.includes("*")) return val === pat || val.endsWith(pat);
    const parts = pat.split("*");
    let rest = val;
    for (let i = 0; i < parts.length; i++) {
      const p = parts[i];
      if (!p) continue;
      if (i === parts.length - 1 && !pat.endsWith("*")) return rest.endsWith(p);
      const pos = rest.indexOf(p);
      if (pos < 0) return false;
      rest = rest.slice(pos + p.length);
    }
    return true;
  };

  globalThis.__farsiteJsonMergePatch = function (target, patch) {
    if (patch === null || typeof patch !== "object" || Array.isArray(patch)) return patch;
    const base =
      target && typeof target === "object" && !Array.isArray(target)
        ? Object.assign({}, target)
        : {};
    for (const k of Object.keys(patch)) {
      if (patch[k] === null) delete base[k];
      else base[k] = globalThis.__farsiteJsonMergePatch(base[k], patch[k]);
    }
    return base;
  };

  // --- 2. Deterministic W3C SpeechRecognition / webkitSpeechRecognition shim ---
  const speechInstances = [];
  const speechQueue = [];
  class FarsiteSpeechRecognition {
    constructor() {
      this.lang = "en-US";
      this.continuous = false;
      this.interimResults = false;
      this.maxAlternatives = 1;
      this.onstart = null;
      this.onresult = null;
      this.onend = null;
      this.onerror = null;
      this._started = false;
      this._listeners = {};
      speechInstances.push(this);
    }
    addEventListener(type, fn) {
      if (!this._listeners[type]) this._listeners[type] = [];
      this._listeners[type].push(fn);
    }
    removeEventListener(type, fn) {
      if (!this._listeners[type]) return;
      this._listeners[type] = this._listeners[type].filter((f) => f !== fn);
    }
    _emit(type, ev) {
      const handler = this["on" + type];
      if (typeof handler === "function") handler.call(this, ev);
      for (const fn of this._listeners[type] || []) fn.call(this, ev);
    }
    start() {
      this._started = true;
      this._emit("start", { type: "start", target: this });
      while (speechQueue.length > 0 && this._started) {
        const next = speechQueue.shift();
        this._deliver(next.transcript, next.interim, next.confidence);
      }
    }
    stop() {
      if (!this._started) return;
      this._started = false;
      this._emit("end", { type: "end", target: this });
    }
    abort() {
      this.stop();
    }
    _deliver(transcript, interim, confidence) {
      const alt = { transcript: String(transcript), confidence: Number(confidence) };
      const resItem = [alt];
      resItem.isFinal = !interim;
      const results = [resItem];
      const ev = { type: "result", resultIndex: 0, results, target: this };
      this._emit("result", ev);
      if (!interim && !this.continuous) {
        this._started = false;
        this._emit("end", { type: "end", target: this });
      }
    }
  }
  globalThis.SpeechRecognition = FarsiteSpeechRecognition;
  globalThis.webkitSpeechRecognition = FarsiteSpeechRecognition;
  globalThis.__farsiteEmitSpeech = function (transcript, interim, confidence, lang) {
    let delivered = 0;
    for (const inst of speechInstances) {
      if (lang) inst.lang = String(lang);
      if (inst._started) {
        inst._deliver(transcript, !!interim, confidence);
        delivered++;
      }
    }
    if (delivered === 0) {
      speechQueue.push({ transcript, interim: !!interim, confidence });
    }
    return delivered;
  };

  // --- 3. Audio / speechSynthesis / WebAudio / <audio>/<video> / WebRTC listen hooks ---
  const listenState = {
    active: false,
    startedAt: 0,
    utterances: [],
    captions: [],
    audioEvents: [],
    uCursor: 0,
    cCursor: 0,
    aCursor: 0,
    pcmChunks: [],
    sampleRate: 48000,
    totalSamples: 0,
    maxSamples: 48000 * 30,
    contexts: new Set(),
  };
  const ctxTaps = new WeakMap();
  const tappedMedia = new WeakSet();
  let sharedTapCtx = null;

  const origAudioConnect =
    typeof AudioNode !== "undefined" && AudioNode.prototype && AudioNode.prototype.connect;

  function ensureContextTap(ctx) {
    if (!ctx || !origAudioConnect) return null;
    listenState.contexts.add(ctx);
    let tap = ctxTaps.get(ctx);
    if (tap) return tap;
    try {
      const gain = ctx.createGain();
      const proc = ctx.createScriptProcessor(2048, 1, 1);
      const silence = ctx.createGain();
      silence.gain.value = 0;
      proc.onaudioprocess = function (ev) {
        if (!listenState.active) return;
        const ch = ev.inputBuffer.getChannelData(0);
        if (!ch || !ch.length) return;
        listenState.sampleRate = ctx.sampleRate || 48000;
        listenState.maxSamples = listenState.sampleRate * 30;
        if (listenState.totalSamples >= listenState.maxSamples) return;
        const copy = new Float32Array(ch.length);
        copy.set(ch);
        listenState.pcmChunks.push(copy);
        listenState.totalSamples += copy.length;
      };
      origAudioConnect.call(gain, proc);
      origAudioConnect.call(proc, silence);
      origAudioConnect.call(silence, ctx.destination);
      tap = gain;
      ctxTaps.set(ctx, tap);
      return tap;
    } catch (_) {
      return null;
    }
  }

  function ensureSharedTapCtx() {
    if (sharedTapCtx) return sharedTapCtx;
    const Ctor = globalThis.AudioContext || globalThis.webkitAudioContext;
    if (!Ctor) return null;
    try {
      sharedTapCtx = new Ctor();
      ensureContextTap(sharedTapCtx);
      return sharedTapCtx;
    } catch (_) {
      return null;
    }
  }

  function tapMediaStream(stream) {
    if (!stream || !origAudioConnect) return;
    const ctx = ensureSharedTapCtx();
    if (!ctx) return;
    try {
      const tap = ensureContextTap(ctx);
      if (!tap) return;
      const src = ctx.createMediaStreamSource(stream);
      origAudioConnect.call(src, tap);
    } catch (_) {}
  }

  if (origAudioConnect) {
    AudioNode.prototype.connect = function (dest, ...rest) {
      const res = origAudioConnect.apply(this, [dest, ...rest]);
      try {
        if (dest && this.context && dest === this.context.destination) {
          const tap = ensureContextTap(this.context);
          if (tap && this !== tap) {
            origAudioConnect.call(this, tap);
          }
        }
      } catch (_) {}
      return res;
    };
  }

  if (typeof globalThis.SpeechSynthesisUtterance === "undefined") {
    globalThis.SpeechSynthesisUtterance = class {
      constructor(text) {
        this.text = text === undefined ? "" : String(text);
        this.lang = "en-US";
        this.rate = 1;
        this.pitch = 1;
        this.volume = 1;
        this.onstart = null;
        this.onend = null;
        this.onerror = null;
      }
    };
  }
  try {
    if (globalThis.speechSynthesis && typeof globalThis.speechSynthesis.speak === "function") {
      const origSpeak = globalThis.speechSynthesis.speak.bind(globalThis.speechSynthesis);
      globalThis.speechSynthesis.speak = function (u) {
        try {
          listenState.utterances.push({
            text: String((u && u.text) || ""),
            lang: String((u && u.lang) || "en-US"),
            rate: Number((u && u.rate) || 1),
            pitch: Number((u && u.pitch) || 1),
            ts_ms: Date.now(),
          });
          if (listenState.utterances.length > 200) listenState.utterances.shift();
        } catch (_) {}
        try {
          return origSpeak(u);
        } catch (_) {}
      };
    } else {
      globalThis.speechSynthesis = {
        speaking: false,
        pending: false,
        paused: false,
        getVoices() { return []; },
        cancel() { this.speaking = false; this.pending = false; },
        pause() { this.paused = true; },
        resume() { this.paused = false; },
        speak(utterance) {
          const u =
            typeof utterance === "string"
              ? new globalThis.SpeechSynthesisUtterance(utterance)
              : utterance || new globalThis.SpeechSynthesisUtterance("");
          listenState.utterances.push({
            text: String(u.text || ""),
            lang: String(u.lang || "en-US"),
            rate: Number(u.rate || 1),
            pitch: Number(u.pitch || 1),
            ts_ms: Date.now(),
          });
          if (listenState.utterances.length > 200) listenState.utterances.shift();
          this.speaking = true;
          try { if (typeof u.onstart === "function") u.onstart({ type: "start", utterance: u }); } catch (_) {}
          this.speaking = false;
          try { if (typeof u.onend === "function") u.onend({ type: "end", utterance: u }); } catch (_) {}
        },
      };
    }
  } catch (_) {}

  if (typeof HTMLMediaElement !== "undefined" && HTMLMediaElement.prototype) {
    const origPlay = HTMLMediaElement.prototype.play;
    if (typeof origPlay === "function") {
      HTMLMediaElement.prototype.play = function (...args) {
        try {
          const tag = (this.tagName || "").toLowerCase();
          listenState.audioEvents.push({
            kind: tag === "video" ? "video_element" : "audio_element",
            src: String(this.currentSrc || this.src || ""),
            ts_ms: Date.now(),
          });
          if (listenState.audioEvents.length > 200) listenState.audioEvents.shift();
          if (this.textTracks) {
            for (const track of this.textTracks) {
              if (!track.__farsiteHooked) {
                track.__farsiteHooked = true;
                track.addEventListener("cuechange", () => {
                  try {
                    for (const cue of track.activeCues || []) {
                      if (cue.text) {
                        listenState.captions.push({ text: String(cue.text), ts_ms: Date.now() });
                        if (listenState.captions.length > 200) listenState.captions.shift();
                      }
                    }
                  } catch (_) {}
                });
              }
            }
          }
          if (!tappedMedia.has(this)) {
            tappedMedia.add(this);
            const cap = this.captureStream || this.mozCaptureStream;
            if (typeof cap === "function") {
              try {
                const st = cap.call(this);
                if (st) tapMediaStream(st);
              } catch (_) {}
            }
          }
        } catch (_) {}
        return origPlay.apply(this, args);
      };
    }
  } else if (typeof Element !== "undefined" && Element.prototype) {
    Element.prototype.play = function () {
      const tag = String(this.tagName || "").toLowerCase();
      listenState.audioEvents.push({
        kind: tag === "video" ? "video_element" : "audio_element",
        src: String((this.getAttribute && this.getAttribute("src")) || this.src || ""),
        ts_ms: Date.now(),
      });
      if (listenState.audioEvents.length > 200) listenState.audioEvents.shift();
      return Promise.resolve();
    };
    Element.prototype.pause = function () {};
  }

  if (typeof globalThis.Audio === "undefined") {
    globalThis.Audio = function (src) {
      return {
        src: src ? String(src) : "",
        volume: 1,
        paused: true,
        play() {
          this.paused = false;
          listenState.audioEvents.push({
            kind: "audio_element",
            src: this.src,
            ts_ms: Date.now(),
          });
          if (listenState.audioEvents.length > 200) listenState.audioEvents.shift();
          return Promise.resolve();
        },
        pause() { this.paused = true; },
      };
    };
  }

  if (typeof globalThis.RTCPeerConnection === "function") {
    const OrigRTC = globalThis.RTCPeerConnection;
    const WrappedRTC = function (...args) {
      const pc = new OrigRTC(...args);
      try {
        pc.addEventListener("track", (ev) => {
          try {
            if (ev && ev.track && ev.track.kind === "audio") {
              listenState.audioEvents.push({
                kind: "webrtc",
                src: String(ev.track.label || "remote-audio"),
                ts_ms: Date.now(),
              });
              if (listenState.audioEvents.length > 200) listenState.audioEvents.shift();
              if (typeof MediaStream === "function") {
                tapMediaStream(new MediaStream([ev.track]));
              }
            }
          } catch (_) {}
        });
      } catch (_) {}
      return pc;
    };
    WrappedRTC.prototype = OrigRTC.prototype;
    Object.setPrototypeOf(WrappedRTC, OrigRTC);
    globalThis.RTCPeerConnection = WrappedRTC;
  }

  function encodePcmI16Base64(chunks, srcRate, dstRate) {
    if (!chunks.length || typeof btoa !== "function") return null;
    let total = 0;
    for (const c of chunks) total += c.length;
    if (total === 0) return null;
    const merged = new Float32Array(total);
    let offset = 0;
    for (const c of chunks) {
      merged.set(c, offset);
      offset += c.length;
    }
    const ratio = srcRate / dstRate;
    const outLen = Math.max(1, Math.floor(total / ratio));
    const bytes = new Uint8Array(outLen * 2);
    const view = new DataView(bytes.buffer);
    for (let i = 0; i < outLen; i++) {
      const srcIdx = Math.min(total - 1, Math.floor(i * ratio));
      const clamped = Math.max(-1, Math.min(1, merged[srcIdx]));
      const sample = clamped < 0 ? Math.round(clamped * 32768) : Math.round(clamped * 32767);
      view.setInt16(i * 2, sample, true);
    }
    let bin = "";
    const step = 8192;
    for (let i = 0; i < bytes.length; i += step) {
      const slice = bytes.subarray(i, Math.min(bytes.length, i + step));
      bin += String.fromCharCode.apply(null, slice);
    }
    return btoa(bin);
  }

  globalThis.__farsiteListenStart = function (preserveCursors) {
    listenState.active = true;
    listenState.startedAt = Date.now();
    if (!preserveCursors) {
      listenState.uCursor = listenState.utterances.length;
      listenState.cCursor = listenState.captions.length;
      listenState.aCursor = listenState.audioEvents.length;
    }
    listenState.pcmChunks = [];
    listenState.totalSamples = 0;
    for (const ctx of listenState.contexts) {
      try {
        if (ctx.state === "suspended" && typeof ctx.resume === "function") {
          ctx.resume();
        }
      } catch (_) {}
    }
    return true;
  };

  globalThis.__farsiteListenCollect = function (allSinceLoad) {
    listenState.active = false;
    const uStart = allSinceLoad ? 0 : listenState.uCursor;
    const cStart = allSinceLoad ? 0 : listenState.cCursor;
    const aStart = allSinceLoad ? 0 : listenState.aCursor;
    const speech_synthesis = listenState.utterances.slice(uStart);
    const captions = listenState.captions.slice(cStart);
    const audio_events = listenState.audioEvents.slice(aStart);
    const pcm_i16_b64 = encodePcmI16Base64(listenState.pcmChunks, listenState.sampleRate, 16000);
    listenState.pcmChunks = [];
    listenState.totalSamples = 0;
    listenState.uCursor = listenState.utterances.length;
    listenState.cCursor = listenState.captions.length;
    listenState.aCursor = listenState.audioEvents.length;
    return JSON.stringify({
      speech_synthesis,
      captions,
      audio_events,
      pcm_i16_b64,
      sample_rate: 16000,
    });
  };

  // --- 4. Session-isolated virtual clipboard ---
  globalThis.__farsiteClipboard = "";
  const virtualClipboard = {
    readText() {
      return Promise.resolve(String(globalThis.__farsiteClipboard || ""));
    },
    writeText(text) {
      globalThis.__farsiteClipboard = String(text === undefined || text === null ? "" : text);
      return Promise.resolve();
    },
  };
  try {
    if (typeof Navigator !== "undefined" && Navigator.prototype) {
      Object.defineProperty(Navigator.prototype, "clipboard", {
        get: () => virtualClipboard,
        configurable: true,
      });
    } else {
      if (!globalThis.navigator || typeof globalThis.navigator !== "object") {
        globalThis.navigator = {};
      }
      globalThis.navigator.clipboard = virtualClipboard;
    }
  } catch (_) {}

  globalThis.__farsiteClipboardCopy = function () {
    let text = "";
    try {
      const sel = globalThis.window && globalThis.window.getSelection
        ? String(globalThis.window.getSelection())
        : "";
      if (sel) {
        text = sel;
      } else {
        const el = globalThis.document && globalThis.document.activeElement;
        if (el && el.value !== undefined && el.value !== "") text = String(el.value);
        else if (el && el.textContent) text = String(el.textContent).trim();
      }
    } catch (_) {}
    globalThis.__farsiteClipboard = text;
    return text;
  };

  globalThis.__farsiteClipboardPaste = function () {
    const text = String(globalThis.__farsiteClipboard || "");
    const el = globalThis.document && globalThis.document.activeElement;
    if (el) {
      const tag = String(el.tagName || "").toLowerCase();
      if (tag === "input" || tag === "textarea") {
        el.value = String(el.value || "") + text;
        el.dispatchEvent(new Event("input", { bubbles: true, cancelable: false, trusted: true }));
        el.dispatchEvent(new Event("change", { bubbles: true, cancelable: false, trusted: true }));
      } else if (el.getAttribute && el.getAttribute("contenteditable") === "true") {
        el.textContent = String(el.textContent || "") + text;
        el.dispatchEvent(new Event("input", { bubbles: true, cancelable: false, trusted: true }));
      }
    }
    return text;
  };

  // --- 5. WebSocket & EventSource (SSE) interception, heartbeat coalescing & mocking ---
  const wsConns = [];
  const wsMsgs = [];
  const wsMocks = [];
  let wsNextId = 1;

  function isHeartbeat(raw) {
    const s = String(raw || "").trim();
    if (s === "" || s === "ping" || s === "pong" || s === "2" || s === "3") return true;
    if (s.startsWith("{") && s.length < 120) {
      try {
        const o = JSON.parse(s);
        const t = String(o.type || o.op || o.event || "").toLowerCase();
        if (t === "ping" || t === "pong" || t === "heartbeat" || t === "keepalive") return true;
      } catch (_) {}
    }
    return false;
  }
  function decodePayload(raw) {
    const s = String(raw || "").trim();
    if (s.startsWith("{") || s.startsWith("[")) {
      try { return JSON.parse(s); } catch (_) {}
    }
    return null;
  }
  function wsMatchUrl(pat, url) {
    if (!pat) return false;
    if (pat.endsWith("*")) return url.includes(pat.slice(0, -1));
    return url === pat || url.includes(pat);
  }
  function pushWsMsg(rec, dir, data) {
    const text = typeof data === "string" ? data : String(data === undefined || data === null ? "" : data);
    const hb = isHeartbeat(text);
    if (hb) rec.heartbeats_coalesced++;
    wsMsgs.push({
      id: rec.id,
      kind: rec.kind,
      url: rec.url,
      direction: dir,
      data: text,
      decoded: decodePayload(text),
      is_heartbeat: hb,
      ts_ms: Date.now(),
    });
    if (wsMsgs.length > 400) wsMsgs.shift();
  }
  function makeMessageEv(data) {
    if (typeof MessageEvent === "function") {
      return new MessageEvent("message", { data: String(data) });
    }
    return { type: "message", data: String(data) };
  }
  function makeMockSocket(kind, urlStr) {
    const listeners = {};
    const fake = {
      url: urlStr,
      readyState: 1,
      onopen: null,
      onmessage: null,
      onerror: null,
      onclose: null,
      addEventListener(t, fn) {
        (listeners[t] = listeners[t] || []).push(fn);
      },
      removeEventListener(t, fn) {
        if (listeners[t]) listeners[t] = listeners[t].filter((f) => f !== fn);
      },
      _emit(t, ev) {
        if (typeof this["on" + t] === "function") this["on" + t].call(this, ev);
        for (const fn of listeners[t] || []) fn.call(this, ev);
      },
      _injectInbound(msg) {
        pushWsMsg(rec, "in", msg);
        this._emit("message", makeMessageEv(msg));
      },
      send(data) {
        pushWsMsg(rec, "out", data);
      },
      close() {
        this.readyState = kind === "sse" ? 2 : 3;
        rec.status = "closed";
        if (kind === "ws") {
          const ev = typeof CloseEvent === "function"
            ? new CloseEvent("close", { code: 1000 })
            : { type: "close", code: 1000, target: this };
          this._emit("close", ev);
        }
      },
    };
    const rec = { id: wsNextId++, kind, url: urlStr, status: "open", heartbeats_coalesced: 0, inst: fake };
    wsConns.push(rec);
    if (wsConns.length > 200) wsConns.shift();
    Promise.resolve().then(() => {
      const openEv = typeof Event === "function" ? new Event("open") : { type: "open", target: fake };
      fake._emit("open", openEv);
      for (const m of wsMocks) {
        if (wsMatchUrl(m.url_pattern, urlStr)) fake._injectInbound(m.message);
      }
    });
    return fake;
  }

  if (typeof globalThis.WebSocket === "function") {
    const OrigWS = globalThis.WebSocket;
    const WrappedWS = function (url, protocols) {
      const urlStr = String(url);
      if (wsMocks.some((m) => wsMatchUrl(m.url_pattern, urlStr))) {
        return makeMockSocket("ws", urlStr);
      }
      const ws = protocols !== undefined ? new OrigWS(url, protocols) : new OrigWS(url);
      const rec = { id: wsNextId++, kind: "ws", url: urlStr, status: "connecting", heartbeats_coalesced: 0, inst: ws };
      wsConns.push(rec);
      if (wsConns.length > 200) wsConns.shift();
      ws.addEventListener("open", () => { rec.status = "open"; });
      ws.addEventListener("close", () => { rec.status = "closed"; });
      ws.addEventListener("message", (ev) => { pushWsMsg(rec, "in", ev.data); });
      const origSend = ws.send.bind(ws);
      ws.send = function (data) {
        pushWsMsg(rec, "out", data);
        return origSend(data);
      };
      ws._injectInbound = function (msg) {
        pushWsMsg(rec, "in", msg);
        ws.dispatchEvent(makeMessageEv(msg));
      };
      return ws;
    };
    WrappedWS.prototype = OrigWS.prototype;
    WrappedWS.CONNECTING = 0;
    WrappedWS.OPEN = 1;
    WrappedWS.CLOSING = 2;
    WrappedWS.CLOSED = 3;
    globalThis.WebSocket = WrappedWS;
  } else {
    const MockWS = function (url) { return makeMockSocket("ws", String(url)); };
    MockWS.CONNECTING = 0;
    MockWS.OPEN = 1;
    MockWS.CLOSING = 2;
    MockWS.CLOSED = 3;
    globalThis.WebSocket = MockWS;
  }

  if (typeof globalThis.EventSource === "function") {
    const OrigES = globalThis.EventSource;
    const WrappedES = function (url, init) {
      const es = init !== undefined ? new OrigES(url, init) : new OrigES(url);
      const rec = { id: wsNextId++, kind: "sse", url: String(url), status: "open", heartbeats_coalesced: 0, inst: es };
      wsConns.push(rec);
      if (wsConns.length > 200) wsConns.shift();
      es.addEventListener("message", (ev) => { pushWsMsg(rec, "in", ev.data); });
      es._injectInbound = function (msg) {
        pushWsMsg(rec, "in", msg);
        es.dispatchEvent(makeMessageEv(msg));
      };
      return es;
    };
    WrappedES.prototype = OrigES.prototype;
    globalThis.EventSource = WrappedES;
  } else {
    globalThis.EventSource = function (url) { return makeMockSocket("sse", String(url)); };
  }

  globalThis.__farsiteWs = {
    list() {
      return JSON.stringify(
        wsConns.map((c) => ({
          id: c.id,
          kind: c.kind,
          url: c.url,
          status: c.status,
          heartbeats_coalesced: c.heartbeats_coalesced,
        }))
      );
    },
    messages(id, includeHeartbeats, limit) {
      const lim = Number(limit || 50);
      let rows = wsMsgs.filter((m) => (id ? m.id === Number(id) : true));
      const coalesced = rows.filter((m) => m.is_heartbeat).length;
      if (!includeHeartbeats) rows = rows.filter((m) => !m.is_heartbeat);
      if (rows.length > lim) rows = rows.slice(rows.length - lim);
      return JSON.stringify({ messages: rows, heartbeats_coalesced: coalesced });
    },
    mock(urlPattern, message) {
      wsMocks.push({ url_pattern: String(urlPattern), message: String(message) });
      let delivered = 0;
      for (const c of wsConns) {
        if (c.status !== "closed" && wsMatchUrl(urlPattern, c.url) && typeof c.inst._injectInbound === "function") {
          c.inst._injectInbound(message);
          delivered++;
        }
      }
      return JSON.stringify({ url_pattern: urlPattern, delivered });
    },
    send(id, message) {
      const target = id ? wsConns.find((c) => c.id === Number(id)) : wsConns[wsConns.length - 1];
      if (!target) return JSON.stringify({ sent: false, error: "no active WebSocket/SSE connection" });
      if (typeof target.inst._injectInbound === "function" && target.inst.readyState === 1) {
        // Real WS exposes native send; mock WS injects inbound for deterministic tests.
        if (typeof globalThis.WebSocket === "function" && target.inst instanceof globalThis.WebSocket) {
          try {
            target.inst.send(String(message));
            return JSON.stringify({ sent: true, id: target.id, url: target.url });
          } catch (_) {}
        }
        target.inst._injectInbound(message);
        return JSON.stringify({ sent: true, id: target.id, url: target.url });
      }
      return JSON.stringify({ sent: false, error: "connection not writable" });
    },
    hasMatch(pattern) {
      const pat = String(pattern || "");
      const hit = wsMsgs.find((m) => !m.is_heartbeat && m.data.includes(pat));
      return JSON.stringify(hit || null);
    },
  };

  // --- 6. Service Worker registry & blocker ---
  const swBlocked = () => Boolean(globalThis.__farsiteBlockSw);
  if (globalThis.navigator && globalThis.navigator.serviceWorker && typeof globalThis.navigator.serviceWorker.register === "function") {
    const origReg = globalThis.navigator.serviceWorker.register.bind(globalThis.navigator.serviceWorker);
    globalThis.navigator.serviceWorker.register = function (...args) {
      if (swBlocked()) {
        const err = typeof DOMException === "function"
          ? new DOMException("ServiceWorker blocked by farsite sw block", "SecurityError")
          : new Error("SecurityError: ServiceWorker registration blocked by farsite sw block");
        return Promise.reject(err);
      }
      return origReg(...args);
    };
    globalThis.__farsiteSw = {
      async list() {
        const regs =
          globalThis.navigator.serviceWorker && typeof globalThis.navigator.serviceWorker.getRegistrations === "function"
            ? await globalThis.navigator.serviceWorker.getRegistrations()
            : [];
        return JSON.stringify({
          blocked: swBlocked(),
          registrations: regs.map((r) => ({
            script_url: r.active ? r.active.scriptURL : r.installing ? r.installing.scriptURL : "",
            scope: r.scope || "",
          })),
        });
      },
      async clear() {
        const regs =
          globalThis.navigator.serviceWorker && typeof globalThis.navigator.serviceWorker.getRegistrations === "function"
            ? await globalThis.navigator.serviceWorker.getRegistrations()
            : [];
        let cleared = 0;
        for (const r of regs) {
          try {
            if (await r.unregister()) cleared++;
          } catch (_) {}
        }
        return JSON.stringify({ cleared, blocked: swBlocked() });
      },
      block(enabled) {
        globalThis.__farsiteBlockSw = Boolean(enabled);
        return JSON.stringify({ blocked: swBlocked() });
      },
    };
  } else {
    const swRegs = [];
    if (!globalThis.navigator || typeof globalThis.navigator !== "object") {
      globalThis.navigator = {};
    }
    globalThis.navigator.serviceWorker = {
      register(scriptURL, opts) {
        if (swBlocked()) {
          return Promise.reject(new Error("SecurityError: ServiceWorker registration blocked by farsite sw block"));
        }
        const reg = {
          scriptURL: String(scriptURL),
          scope: opts && opts.scope ? String(opts.scope) : "/",
          active: { scriptURL: String(scriptURL), state: "activated" },
          unregister() {
            const idx = swRegs.indexOf(reg);
            if (idx >= 0) swRegs.splice(idx, 1);
            return Promise.resolve(true);
          },
        };
        swRegs.push(reg);
        return Promise.resolve(reg);
      },
      getRegistrations() {
        return Promise.resolve(swRegs.slice());
      },
    };
    globalThis.__farsiteSw = {
      list() {
        return JSON.stringify({
          blocked: swBlocked(),
          registrations: swRegs.map((r) => ({ script_url: r.scriptURL, scope: r.scope })),
        });
      },
      clear() {
        const count = swRegs.length;
        swRegs.splice(0, swRegs.length);
        return JSON.stringify({ cleared: count, blocked: swBlocked() });
      },
      block(enabled) {
        globalThis.__farsiteBlockSw = Boolean(enabled);
        return JSON.stringify({ blocked: swBlocked() });
      },
    };
  }

  // --- 7. Virtual WebAuthn authenticator (`navigator.credentials` installed lazily on enable/add) ---
  const webAuthnState = {
    enabled: false,
    installed: false,
    protocol: "ctap2",
    transport: "internal",
    userVerified: true,
    creds: [],
  };
  function ensureWebAuthnCredentials() {
    if (webAuthnState.installed) return;
    webAuthnState.installed = true;
    if (!globalThis.navigator || typeof globalThis.navigator !== "object") {
      globalThis.navigator = {};
    }
    globalThis.navigator.credentials = {
      create: async (opts) => {
        if (!webAuthnState.enabled) throw new Error("WebAuthn virtual authenticator not enabled");
        const pk = (opts && opts.publicKey) || {};
        const id = "cred_" + (webAuthnState.creds.length + 1);
        const rec = {
          credentialId: id,
          rpId: (pk.rp && pk.rp.id) || (globalThis.location && globalThis.location.hostname) || "localhost",
          userHandle: String((pk.user && pk.user.name) || "user"),
          signCount: 0,
        };
        webAuthnState.creds.push(rec);
        return { id, type: "public-key", response: { clientDataJSON: "{}" } };
      },
      get: async (opts) => {
        if (!webAuthnState.enabled) throw new Error("WebAuthn virtual authenticator not enabled");
        const pk = (opts && opts.publicKey) || {};
        const rp = pk.rpId || (globalThis.location && globalThis.location.hostname) || "localhost";
        const rec = webAuthnState.creds.find((c) => c.rpId === rp) || webAuthnState.creds[0];
        if (!rec) throw new Error("no virtual passkey credential registered");
        rec.signCount += 1;
        return {
          id: rec.credentialId,
          type: "public-key",
          response: { authenticatorData: "ok", signature: "sig_" + rec.signCount },
        };
      },
    };
  }
  globalThis.__farsiteWebAuthn = {
    enable(protocol, transport, userVerified) {
      ensureWebAuthnCredentials();
      webAuthnState.enabled = true;
      webAuthnState.protocol = String(protocol || "ctap2");
      webAuthnState.transport = String(transport || "internal");
      webAuthnState.userVerified = Boolean(userVerified);
      return JSON.stringify({
        enabled: true,
        authenticator_id: "virtual-js-1",
        protocol: webAuthnState.protocol,
        transport: webAuthnState.transport,
        user_verified: webAuthnState.userVerified,
      });
    },
    addCredential(rpId, userHandle, signCount) {
      ensureWebAuthnCredentials();
      webAuthnState.enabled = true;
      const cid = "cred_" + (webAuthnState.creds.length + 1);
      webAuthnState.creds.push({
        credentialId: cid,
        rpId: String(rpId || "localhost"),
        userHandle: String(userHandle || "user"),
        signCount: Number(signCount || 0),
      });
      return JSON.stringify({
        added: true,
        credential_id: cid,
        rp_id: String(rpId || "localhost"),
        user_handle: String(userHandle || "user"),
        sign_count: Number(signCount || 0),
      });
    },
    list() {
      return JSON.stringify({
        count: webAuthnState.creds.length,
        credentials: webAuthnState.creds,
      });
    },
    clear() {
      webAuthnState.creds = [];
      return JSON.stringify({ cleared: true });
    },
  };
})();
