// farsite_game_sdk.ts — Engine-agnostic, zero-dependency TypeScript / JavaScript dev SDK binding.
//
// Runs on Node.js, Bun, or Deno (`node:net`), feeding directly into `farsite-game attach sdk://127.0.0.1:9911`.

import * as net from "node:net";

export interface FgRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface FgEntityInput {
  id: number;
  name: string;
  kind: string;
  x: number;
  y: number;
  z?: number;
  properties?: Record<string, unknown>;
}

export interface FgUiInput {
  id: number;
  role: string;
  name: string;
  rect: FgRect;
  value?: string;
  visible?: boolean;
  enabled?: boolean;
}

export type UiActionHandler = (uiId: number, op: Record<string, unknown>) => void;
export type SetPropHandler = (entityId: number, key: string, value: unknown) => void;
export type InvokeHandler = (target: string, method: string, args: unknown[]) => unknown;
export type RaycastHandler = (x: number, y: number) => Record<string, unknown>[];
export type CaptureFrameHandler = () => Record<string, unknown> | null;
export type SendInputHandler = (event: Record<string, unknown>) => void;
export type AudioCaptureHandler = (durationMs: number) => Record<string, unknown> | null;
export type AudioMuteHandler = (muted: boolean) => void;
export type SetDebugDrawHandler = (mode: string) => void;
export type CaptureBuffersHandler = (kinds: string[]) => Record<string, unknown> | null;

const MAX_LINE_BYTES = 4 * 1024 * 1024;

function finiteOr(v: number, fallback: number): number {
  return Number.isFinite(v) ? v : fallback;
}

export class FarsiteGameSdk {
  private server: net.Server;
  private title: string;
  private scene = "Main";
  private tick = 1;
  private simTimeSecs = 0;
  private paused = false;
  private timeScale = 1.0;
  private pendingSteps = 0;
  private fps = 60.0;
  private frameTimeMs = 16.6;
  private camera: Record<string, unknown> | null = null;
  private audio: Record<string, unknown> | null = null;
  private language = "ts";
  private framework?: string;
  private uiMiddleware?: string;
  private hints: Record<string, string> = {};
  private entities: Record<string, unknown>[] = [];
  private ui: Record<string, unknown>[] = [];
  private logs: Record<string, unknown>[] = [];
  private uiHandler?: UiActionHandler;
  private propHandler?: SetPropHandler;
  private invokeHandler?: InvokeHandler;
  private raycastHandler?: RaycastHandler;
  private captureFrameHandler?: CaptureFrameHandler;
  private sendInputHandler?: SendInputHandler;
  private audioCaptureHandler?: AudioCaptureHandler;
  private audioMuteHandler?: AudioMuteHandler;
  private setDebugDrawHandler?: SetDebugDrawHandler;
  private captureBuffersHandler?: CaptureBuffersHandler;
  private sockets = new Set<net.Socket>();
  private readyPromise: Promise<number>;

  public port = 0;

  constructor(title = "JsTsGame", port = 9911) {
    this.title = title;
    this.server = net.createServer((socket) => this.handleClient(socket));
    this.readyPromise = new Promise<number>((resolve, reject) => {
      let settled = false;
      const onListenError = (err: Error) => {
        if (!settled) {
          settled = true;
          reject(err);
        }
      };
      this.server.once("error", onListenError);
      this.server.listen(port, "127.0.0.1", () => {
        settled = true;
        this.server.off("error", onListenError);
        this.server.on("error", () => {
          // Prevent unhandled 'error' event crashes after bind succeeds.
        });
        const addr = this.server.address();
        if (addr && typeof addr !== "string") this.port = addr.port;
        resolve(this.port);
      });
    });
  }

  ready(): Promise<number> {
    return this.readyPromise;
  }

  get endpoint(): string {
    return `sdk://127.0.0.1:${this.port}`;
  }

  get isPaused(): boolean {
    return this.paused;
  }

  consumeStep(): boolean {
    if (this.pendingSteps <= 0) return false;
    this.pendingSteps -= 1;
    return true;
  }

  onUiAction(handler: UiActionHandler): void {
    this.uiHandler = handler;
  }

  onSetProp(handler: SetPropHandler): void {
    this.propHandler = handler;
  }

  onInvoke(handler: InvokeHandler): void {
    this.invokeHandler = handler;
  }

  onRaycast(handler: RaycastHandler): void {
    this.raycastHandler = handler;
  }

  onCaptureFrame(handler: CaptureFrameHandler): void {
    this.captureFrameHandler = handler;
  }

  onSendInput(handler: SendInputHandler): void {
    this.sendInputHandler = handler;
  }

  onAudioCapture(handler: AudioCaptureHandler): void {
    this.audioCaptureHandler = handler;
  }

  onAudioMute(handler: AudioMuteHandler): void {
    this.audioMuteHandler = handler;
  }

  setMetadata(language?: string, framework?: string, ui?: string): void {
    if (language) this.language = language;
    if (framework) this.framework = framework;
    if (ui) this.uiMiddleware = ui;
  }

  setHint(capability: string, hint: string): void {
    if (capability && hint) this.hints[capability] = hint;
  }

  effectiveDt(rawDt: number): number {
    if (this.paused) {
      if (this.pendingSteps > 0) {
        this.pendingSteps--;
        return rawDt;
      }
      return 0;
    }
    return rawDt * this.timeScale;
  }

  onSetDebugDraw(handler: SetDebugDrawHandler): void {
    this.setDebugDrawHandler = handler;
  }

  onCaptureBuffers(handler: CaptureBuffersHandler): void {
    this.captureBuffersHandler = handler;
  }

  beginFrame(scene: string, tick: number, simTimeSecs = tick / 60): void {
    this.scene = scene;
    this.tick = finiteOr(tick, this.tick);
    this.simTimeSecs = finiteOr(simTimeSecs, 0);
    this.entities = [];
    this.ui = [];
  }

  registerEntity(e: FgEntityInput): void {
    this.entities.push({
      id: e.id,
      name: e.name,
      kind: e.kind,
      path: `/${e.name}`,
      active: true,
      in_frustum: true,
      transform: { position: { x: finiteOr(e.x, 0), y: finiteOr(e.y, 0), z: finiteOr(e.z ?? 0, 0) } },
      properties: e.properties ?? {},
    });
  }

  registerUi(u: FgUiInput): void {
    const states = [u.visible === false ? "offscreen" : "visible"];
    if (u.enabled !== false) states.push("enabled");
    this.ui.push({
      id: u.id,
      role: u.role,
      name: u.name,
      value: u.value ?? null,
      rect: {
        x: finiteOr(u.rect.x, 0),
        y: finiteOr(u.rect.y, 0),
        width: finiteOr(u.rect.width, 0),
        height: finiteOr(u.rect.height, 0),
      },
      states,
      actions: ["click", "focus", "set_value"],
    });
  }

  log(level: "info" | "warn" | "error", message: string): void {
    this.logs.push({ level, message });
  }

  setPerf(fps: number, frameTimeMs: number): void {
    this.fps = finiteOr(fps, this.fps);
    this.frameTimeMs = finiteOr(frameTimeMs, this.frameTimeMs);
  }

  setCamera(camera: Record<string, unknown> | null): void {
    this.camera = camera ? { ...camera } : null;
  }

  setAudio(audio: Record<string, unknown> | null): void {
    this.audio = audio ? { ...audio } : null;
  }

  close(): void {
    for (const sock of this.sockets) {
      sock.destroy();
    }
    this.sockets.clear();
    this.server.close();
  }

  private handleClient(socket: net.Socket): void {
    this.sockets.add(socket);
    let buffer = "";
    socket.setEncoding("utf8");
    socket.on("error", () => {
      this.sockets.delete(socket);
      socket.destroy();
    });
    socket.on("close", () => {
      this.sockets.delete(socket);
    });
    socket.on("data", (chunk: string) => {
      buffer += chunk;
      if (Buffer.byteLength(buffer, "utf8") > MAX_LINE_BYTES) {
        this.sockets.delete(socket);
        socket.destroy();
        return;
      }
      let nl = buffer.indexOf("\n");
      while (nl !== -1) {
        const line = buffer.slice(0, nl).trim();
        buffer = buffer.slice(nl + 1);
        if (line.length > 0) {
          let resp: Record<string, unknown>;
          let drainLogs = 0;
          try {
            const parsed = JSON.parse(line);
            if (parsed && typeof parsed === "object") {
              const out = this.dispatch(parsed);
              resp = out.resp;
              drainLogs = out.drainLogs;
            } else {
              resp = { id: 0, error: { code: -32600, message: "expected json object" } };
            }
          } catch (err) {
            resp = { id: 0, error: { code: -32700, message: String(err) } };
          }
          if (!socket.destroyed && socket.writable) {
            socket.write(`${JSON.stringify(resp)}\n`, (err) => {
              if (!err && drainLogs > 0) {
                this.logs.splice(0, Math.min(drainLogs, this.logs.length));
              }
            });
          }
        }
        nl = buffer.indexOf("\n");
      }
    });
  }

  private dispatch(req: { id?: number; method?: string; params?: Record<string, unknown> }): { resp: Record<string, unknown>; drainLogs: number } {
    const id = req.id ?? 0;
    const method = req.method ?? "";
    const params = req.params ?? {};

    if (method === "handshake") {
      const hs: Record<string, unknown> = {
        title: this.title,
        pid: process.pid,
        language: this.language,
        capabilities: {
          lifecycle: "sdk",
          scene: "sdk",
          ui: "sdk",
          input: this.sendInputHandler ? "sdk" : "core_default",
          renderer: this.captureFrameHandler ? "sdk" : "core_default",
          clock: "sdk",
          telemetry: "sdk",
          deep_buffers: Boolean(this.captureBuffersHandler),
          invoke: true,
          single_step: true,
        },
      };
      if (this.framework) hs.framework = this.framework;
      if (this.uiMiddleware) hs.ui = this.uiMiddleware;
      if (Object.keys(this.hints).length > 0) hs.hints = { ...this.hints };
      return { drainLogs: 0, resp: { id, result: hs } };
    }
    if (method === "snapshot") {
      const logSnapshot = this.logs.slice();
      const result: Record<string, unknown> = {
        scene: this.scene,
        clock: {
          tick: this.tick,
          sim_time_secs: this.simTimeSecs,
          paused: this.paused,
          time_scale: this.timeScale,
        },
        perf: { fps: this.fps, frame_time_ms: this.frameTimeMs },
        entities: this.entities,
        ui: this.ui,
        logs: logSnapshot,
      };
      if (this.camera !== null) result.camera = this.camera;
      if (this.audio !== null) result.audio = this.audio;
      return { drainLogs: logSnapshot.length, resp: { id, result } };
    }
    if (method === "audio_set_muted") {
      const muted = Boolean(params.muted);
      if (this.audioMuteHandler) this.audioMuteHandler(muted);
      if (this.audio === null) {
        this.audio = { active_sources: [], silent: muted, clipping: false, muted, source: "sdk" };
      } else {
        this.audio.muted = muted;
        if (muted) this.audio.silent = true;
      }
      return { drainLogs: 0, resp: { id, result: { muted } } };
    }
    if (method === "clock_op") {
      const opObj = (params.op as Record<string, unknown>) ?? {};
      if (opObj.op === "pause") this.paused = true;
      else if (opObj.op === "resume") this.paused = false;
      else if (opObj.op === "step") {
        const raw = Number(opObj.frames ?? 1);
        const frames = Number.isFinite(raw) && raw >= 1 ? Math.floor(raw) : 1;
        this.pendingSteps += frames;
        this.tick += frames;
      } else if (opObj.op === "time_scale") {
        const sc = Number(opObj.scale ?? this.timeScale);
        if (Number.isFinite(sc)) this.timeScale = sc;
      }
      return {
        drainLogs: 0,
        resp: {
          id,
          result: {
            tick: this.tick,
            sim_time_secs: this.simTimeSecs,
            paused: this.paused,
            time_scale: this.timeScale,
          },
        },
      };
    }
    if (method === "get_props") {
      const eid = Number(params.id ?? 0);
      const ent = this.entities.find((e) => e.id === eid);
      return { drainLogs: 0, resp: { id, result: (ent?.properties as Record<string, unknown>) ?? {} } };
    }
    if (method === "ui_action") {
      const uid = Number(params.id ?? 0);
      const opObj = (params.op as Record<string, unknown>) ?? {};
      if (opObj.op === "set_value" && typeof opObj.value === "string") {
        const node = this.ui.find((u) => u.id === uid);
        if (node) node.value = opObj.value;
      }
      if (this.uiHandler) this.uiHandler(uid, opObj);
      return { drainLogs: 0, resp: { id, result: { ok: true } } };
    }
    if (method === "set_prop") {
      const eid = Number(params.id ?? 0);
      const key = String(params.key ?? "");
      const ent = this.entities.find((e) => e.id === eid);
      if (ent && ent.properties && typeof ent.properties === "object") {
        (ent.properties as Record<string, unknown>)[key] = params.value;
      }
      if (this.propHandler) this.propHandler(eid, key, params.value);
      return { drainLogs: 0, resp: { id, result: { ok: true } } };
    }
    if (method === "invoke") {
      const target = String(params.target ?? "");
      const mth = String(params.method ?? "");
      const args = Array.isArray(params.args) ? params.args : [];
      const res = this.invokeHandler
        ? this.invokeHandler(target, mth, args)
        : { invoked: mth, target, args };
      return { drainLogs: 0, resp: { id, result: res } };
    }
    if (method === "raycast") {
      const x = finiteOr(Number(params.x ?? 0), 0);
      const y = finiteOr(Number(params.y ?? 0), 0);
      return { drainLogs: 0, resp: { id, result: this.raycastHandler ? this.raycastHandler(x, y) : [] } };
    }
    if (method === "capture_frame") {
      const payload = this.captureFrameHandler ? this.captureFrameHandler() : null;
      if (payload) return { drainLogs: 0, resp: { id, result: payload } };
      return { drainLogs: 0, resp: { id, error: { code: -32000, message: "capture_frame unsupported" } } };
    }
    if (method === "send_input") {
      if (!this.sendInputHandler) {
        return { drainLogs: 0, resp: { id, error: { code: -32601, message: "method not found" } } };
      }
      this.sendInputHandler((params.event as Record<string, unknown>) ?? {});
      return { drainLogs: 0, resp: { id, result: { ok: true } } };
    }
    if (method === "audio_capture") {
      const dur = Number(params.duration_ms ?? 500);
      const payload = this.audioCaptureHandler ? this.audioCaptureHandler(dur) : null;
      if (payload) return { drainLogs: 0, resp: { id, result: payload } };
      return { drainLogs: 0, resp: { id, error: { code: -32601, message: "method not found" } } };
    }
    if (method === "set_debug_draw") {
      if (!this.setDebugDrawHandler) {
        return { drainLogs: 0, resp: { id, error: { code: -32601, message: "method not found" } } };
      }
      this.setDebugDrawHandler(String(params.mode ?? "normal"));
      return { drainLogs: 0, resp: { id, result: { ok: true } } };
    }
    if (method === "capture_buffers") {
      const kinds = Array.isArray(params.kinds) ? params.kinds.map(String) : [];
      const payload = this.captureBuffersHandler ? this.captureBuffersHandler(kinds) : null;
      if (payload) return { drainLogs: 0, resp: { id, result: payload } };
      return { drainLogs: 0, resp: { id, error: { code: -32601, message: "method not found" } } };
    }
    return { drainLogs: 0, resp: { id, error: { code: -32601, message: "method not found" } } };
  }
}
