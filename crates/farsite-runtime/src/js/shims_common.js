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
    if (pat === "*") return true;
    const escaped = pat.split(/(\*\*|\*)/).map(part => {
      if (part === "**") return ".*";
      if (part === "*") return "[^/]*";
      return part.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    }).join("");
    return new RegExp("^(?:" + escaped + ")$").test(val);
  };

  globalThis.__farsiteJsonMergePatch = function (target, patch) {
    if (patch === null || typeof patch !== "object" || Array.isArray(patch)) return patch;
    const base =
      target && typeof target === "object" && !Array.isArray(target)
        ? { ...target }
        : {};
    for (const k of Object.keys(patch)) {
      if (patch[k] === null) delete base[k];
      else Object.defineProperty(base, k, { value: globalThis.__farsiteJsonMergePatch(Object.prototype.hasOwnProperty.call(base, k) ? base[k] : undefined, patch[k]), enumerable: true, configurable: true, writable: true });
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
      if (this._started) throw socketError("Recognition already started", "InvalidStateError");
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
      if (!this._started) return;
      this._started = false;
      this._emit("error", { type: "error", error: "aborted", target: this });
      this._emit("end", { type: "end", target: this });
    }
    _deliver(transcript, interim, confidence) {
      if (interim && !this.interimResults) return;
      const alternatives = Array.isArray(transcript) ? transcript : [transcript];
      const resItem = alternatives.slice(0, Math.max(1, this.maxAlternatives)).map(item => ({
        transcript: String(item?.transcript ?? item),
        confidence: Number(item?.confidence ?? confidence),
      }));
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

  // --- 5. WebSocket & EventSource interception and mocking ---
  const wsConns = [];
  const wsMsgs = [];
  const wsMocks = [];
  let wsNextId = 1;
  let wsNextSeq = 1;

  function socketError(message, name) {
    if (typeof DOMException === "function") return new DOMException(message, name);
    const err = new Error(message);
    err.name = name;
    return err;
  }

  function isHeartbeat(raw) {
    const s = raw.trim().toLowerCase();
    if (["ping", "pong", "2", "3", ""].includes(s)) return true;
    if (s.startsWith("{") && s.length < 120) {
      try {
        const o = JSON.parse(s);
        return ["ping", "pong", "heartbeat", "keepalive"].includes(String(o.type || o.op || o.event || "").toLowerCase());
      } catch (_) {}
    }
    return false;
  }

  function wsMatchUrl(pat, url) {
    if (!pat) return false;
    if (pat.endsWith("*")) return url.includes(pat.slice(0, -1));
    return url === pat || url.includes(pat);
  }

  function encodeBytes(bytes) {
    // Also works in the embedded JS engine, which need not supply btoa.
    const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let out = "";
    for (let i = 0; i < bytes.length; i += 3) {
      const bits = (bytes[i] << 16) | ((bytes[i + 1] || 0) << 8) | (bytes[i + 2] || 0);
      out += alphabet[bits >> 18] + alphabet[(bits >> 12) & 63] +
        (i + 1 < bytes.length ? alphabet[(bits >> 6) & 63] : "=") +
        (i + 2 < bytes.length ? alphabet[bits & 63] : "=");
    }
    return out;
  }

  function pushWsMsg(rec, direction, data, event) {
    const row = {
      id: rec.id, kind: rec.kind, url: rec.url, direction, seq: wsNextSeq++,
      data: null, decoded: null, binary: false, is_heartbeat: false, ts_ms: Date.now(),
    };
    if (event && rec.kind === "sse") {
      row.event = event.type;
      row.lastEventId = event.lastEventId || "";
    }
    if (typeof data === "string") {
      row.data = data;
      row.is_heartbeat = isHeartbeat(data);
      try { row.decoded = JSON.parse(data); } catch (_) {}
    } else if (typeof ArrayBuffer !== "undefined" && (data instanceof ArrayBuffer || ArrayBuffer.isView(data))) {
      const bytes = ArrayBuffer.isView(data) ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength) : new Uint8Array(data);
      row.binary = true;
      row.data = { encoding: "base64", data: encodeBytes(bytes) };
    } else if (typeof Blob !== "undefined" && data instanceof Blob) {
      row.binary = true;
      row.data = { encoding: "base64", data: null };
      data.arrayBuffer().then(buffer => {
        row.data.data = encodeBytes(new Uint8Array(buffer));
      }, err => { row.data.error = String(err); });
    } else {
      row.data = String(data ?? "");
    }
    if (row.is_heartbeat) rec.heartbeats_coalesced++;
    wsMsgs.push(row);
    if (wsMsgs.length > 400) wsMsgs.shift();
  }

  function makeMessageEv(data, kind) {
    const init = kind === "sse" && data && typeof data === "object" && "data" in data
      ? data : { data };
    const type = kind === "sse" ? init.event || init.type || "message" : "message";
    return typeof MessageEvent === "function" ? new MessageEvent(type, init) : { ...init, type };
  }

  function recordSocket(kind, socket, mock) {
    const rec = { id: wsNextId++, kind, url: socket.url, inst: socket, mock,
      heartbeats_coalesced: 0, closeCode: null, closeReason: null };
    wsConns.push(rec);
    if (wsConns.length > 200) wsConns.shift();
    return rec;
  }

  function makeMockSocket(kind, urlStr, protocols) {
    const offered = protocols === undefined ? [] : typeof protocols === "string" ? [protocols] : Array.from(protocols);
    if (new Set(offered).size !== offered.length || offered.some(p => !/^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/.test(p))) {
      throw socketError("Invalid WebSocket subprotocol", "SyntaxError");
    }
    const listeners = new Map();
    const fake = {
      url: urlStr, readyState: 0, protocol: "", extensions: "", binaryType: "blob", bufferedAmount: 0,
      onopen: null, onmessage: null, onerror: null, onclose: null,
      addEventListener(t, fn) {
        if (!listeners.has(t)) listeners.set(t, new Set());
        listeners.get(t).add(fn);
      },
      removeEventListener(t, fn) { listeners.get(t)?.delete(fn); },
      _emit(t, ev) {
        if (typeof this["on" + t] === "function") this["on" + t].call(this, ev);
        for (const fn of listeners.get(t) || []) {
          if (typeof fn === "function") fn.call(this, ev);
          else fn?.handleEvent?.(ev);
        }
      },
      _injectInbound(msg) {
        if (this.readyState !== 1) return;
        const ev = makeMessageEv(msg, kind);
        pushWsMsg(rec, "in", ev.data, ev);
        this._emit(ev.type, ev);
      },
      send(data) {
        if (this.readyState === 0) throw socketError("Socket is connecting", "InvalidStateError");
        if (this.readyState === 1) pushWsMsg(rec, "out", data);
      },
      close(code = 1000, reason = "") {
        if (kind === "ws" && (code !== 1000 && !(code >= 3000 && code <= 4999))) {
          throw socketError("Invalid close code", "InvalidAccessError");
        }
        if (this.readyState >= 2) return;
        this.readyState = 2;
        if (kind === "sse") return;
        Promise.resolve().then(() => {
          this.readyState = 3;
          rec.closeCode = code;
          rec.closeReason = String(reason);
          const init = { code, reason: String(reason), wasClean: true };
          this._emit("close", typeof CloseEvent === "function" ? new CloseEvent("close", init) : { type: "close", ...init });
        });
      },
    };
    const rec = recordSocket(kind, fake, true);
    Promise.resolve().then(() => {
      if (fake.readyState !== 0) return;
      fake.readyState = 1;
      fake.protocol = offered[0] || "";
      const pendingMocks = wsMocks.slice();
      fake._emit("open", typeof Event === "function" ? new Event("open") : { type: "open", target: fake });
      for (const m of pendingMocks) {
        if (wsMatchUrl(m.url_pattern, urlStr)) fake._injectInbound(m.message);
      }
    });
    return fake;
  }

  if (typeof globalThis.WebSocket === "function") {
    const Original = globalThis.WebSocket;
    const Wrapped = function (url, protocols) {
      const urlStr = String(url);
      if (wsMocks.some(m => wsMatchUrl(m.url_pattern, urlStr))) return makeMockSocket("ws", urlStr, protocols);
      const ws = protocols === undefined ? new Original(url) : new Original(url, protocols);
      const rec = recordSocket("ws", ws, false);
      ws.addEventListener("close", ev => { rec.closeCode = ev.code; rec.closeReason = ev.reason; });
      ws.addEventListener("message", ev => pushWsMsg(rec, "in", ev.data, ev));
      const send = ws.send.bind(ws);
      ws.send = function (data) {
        const open = ws.readyState === 1;
        const result = send(data);
        if (open) pushWsMsg(rec, "out", data);
        return result;
      };
      ws._injectInbound = msg => ws.dispatchEvent(makeMessageEv(msg, "ws"));
      return ws;
    };
    Wrapped.prototype = Original.prototype;
    globalThis.WebSocket = Wrapped;
  } else {
    globalThis.WebSocket = function (url, protocols) { return makeMockSocket("ws", String(url), protocols); };
  }
  Object.assign(globalThis.WebSocket, { CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3 });

  if (typeof globalThis.EventSource === "function") {
    const Original = globalThis.EventSource;
    const Wrapped = function (url, init) {
      const es = new Original(url, init);
      const rec = recordSocket("sse", es, false);
      const types = new Set();
      const add = es.addEventListener.bind(es);
      function watch(type) {
        if (types.has(type)) return;
        types.add(type);
        add(type, ev => { if ("data" in ev) pushWsMsg(rec, "in", ev.data, ev); });
      }
      watch("message");
      es.addEventListener = function (type, listener, options) {
        watch(String(type));
        return add(type, listener, options);
      };
      es._injectInbound = msg => {
        const ev = makeMessageEv(msg, "sse");
        watch(ev.type);
        es.dispatchEvent(ev);
      };
      return es;
    };
    Wrapped.prototype = Original.prototype;
    globalThis.EventSource = Wrapped;
  } else {
    globalThis.EventSource = function (url) { return makeMockSocket("sse", String(url)); };
  }
  Object.assign(globalThis.EventSource, { CONNECTING: 0, OPEN: 1, CLOSED: 2 });

  globalThis.__farsiteWs = {
    list() {
      return JSON.stringify(wsConns.map(c => ({
        id: c.id, kind: c.kind, url: c.url,
        status: c.inst.readyState === 0 ? "connecting" : c.inst.readyState === 1 ? "open" :
          c.kind === "ws" && c.inst.readyState === 2 ? "closing" : "closed",
        heartbeats_coalesced: c.heartbeats_coalesced, readyState: c.inst.readyState,
        subprotocol: c.inst.protocol || "", closeCode: c.closeCode, closeReason: c.closeReason,
      })));
    },
    messages(id, includeHeartbeats, limit, minSeq = 0, direction = null) {
      const rows = wsMsgs.filter(m => (!id || m.id === Number(id)) && m.seq >= minSeq && (!direction || m.direction === direction));
      const coalesced = rows.filter(m => m.is_heartbeat).length;
      const visible = includeHeartbeats === false ? rows.filter(m => !m.is_heartbeat) : rows;
      return JSON.stringify({ messages: visible.slice(-Math.max(1, Number(limit) || 50)), heartbeats_coalesced: coalesced });
    },
    mock(urlPattern, message) {
      wsMocks.push({ url_pattern: String(urlPattern), message });
      let delivered = 0;
      for (const c of wsConns) {
        // Existing real sockets keep their native traffic. Only mocks receive simulated messages.
        if (c.mock && c.inst.readyState === 1 && wsMatchUrl(urlPattern, c.url)) {
          c.inst._injectInbound(message);
          delivered++;
        }
      }
      return JSON.stringify({ url_pattern: urlPattern, delivered });
    },
    send(id, message) {
      const target = id ? wsConns.find(c => c.id === Number(id)) : wsConns[wsConns.length - 1];
      if (!target) return JSON.stringify({ sent: false, error: "no active WebSocket/SSE connection" });
      if (target.inst.readyState !== 1 || (!target.mock && target.kind !== "ws")) {
        return JSON.stringify({ sent: false, error: "connection not writable" });
      }
      try {
        if (target.mock) target.inst._injectInbound(message);
        else target.inst.send(message);
        return JSON.stringify({ sent: true, id: target.id, url: target.url });
      } catch (err) {
        return JSON.stringify({ sent: false, error: String(err) });
      }
    },
    hasMatch(pattern, minSeq = 0, direction = null, includeHeartbeats = true) {
      if (minSeq && typeof minSeq === "object") {
        ({ minSeq = 0, direction = null, includeHeartbeats = true } = minSeq);
      }
      const pat = String(pattern || "");
      const hit = wsMsgs.find(m => m.seq >= minSeq && (!direction || m.direction === direction) &&
        (includeHeartbeats || !m.is_heartbeat) && (typeof m.data === "string" ? m.data : m.data?.data || "").includes(pat));
      return JSON.stringify(hit || null);
    },
  };

  // --- 6. Service Worker registry & blocker ---
  const swStorageKey = "__farsiteBlockSw";
  try {
    if (globalThis.__farsiteBlockSw === undefined) {
      globalThis.__farsiteBlockSw = globalThis.sessionStorage?.getItem(swStorageKey) === "true";
    }
  } catch (_) {}
  const swBlocked = () => Boolean(globalThis.__farsiteBlockSw);
  function setSwBlocked(enabled) {
    globalThis.__farsiteBlockSw = Boolean(enabled);
    try { globalThis.sessionStorage?.setItem(swStorageKey, String(swBlocked())); } catch (_) {}
  }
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
      async block(enabled) {
        setSwBlocked(enabled);
        if (swBlocked()) await this.clear();
        return JSON.stringify({ blocked: swBlocked() });
      },
    };
    if (swBlocked()) globalThis.__farsiteSw.clear().catch(console.error);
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
        setSwBlocked(enabled);
        if (swBlocked()) this.clear();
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
