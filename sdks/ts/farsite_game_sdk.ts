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
  private entities: Record<string, unknown>[] = [];
  private ui: Record<string, unknown>[] = [];
  private logs: Record<string, unknown>[] = [];
  private uiHandler?: UiActionHandler;
  private propHandler?: SetPropHandler;

  public port = 0;

  constructor(title = "JsTsGame", port = 9911) {
    this.title = title;
    this.server = net.createServer((socket) => this.handleClient(socket));
    this.server.listen(port, "127.0.0.1", () => {
      const addr = this.server.address();
      if (addr && typeof addr !== "string") this.port = addr.port;
    });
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

  beginFrame(scene: string, tick: number, simTimeSecs = tick / 60): void {
    this.scene = scene;
    this.tick = tick;
    this.simTimeSecs = simTimeSecs;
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
      transform: { position: { x: e.x, y: e.y, z: e.z ?? 0 } },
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
      rect: u.rect,
      states,
      actions: ["click", "focus", "set_value"],
    });
  }

  log(level: "info" | "warn" | "error", message: string): void {
    this.logs.push({ level, message });
  }

  setPerf(fps: number, frameTimeMs: number): void {
    this.fps = fps;
    this.frameTimeMs = frameTimeMs;
  }

  close(): void {
    this.server.close();
  }

  private handleClient(socket: net.Socket): void {
    let buffer = "";
    socket.setEncoding("utf8");
    socket.on("data", (chunk: string) => {
      buffer += chunk;
      let nl = buffer.indexOf("\n");
      while (nl !== -1) {
        const line = buffer.slice(0, nl).trim();
        buffer = buffer.slice(nl + 1);
        if (line.length > 0) {
          const resp = this.dispatch(JSON.parse(line));
          socket.write(`${JSON.stringify(resp)}\n`);
        }
        nl = buffer.indexOf("\n");
      }
    });
  }

  private dispatch(req: { id?: number; method?: string; params?: Record<string, unknown> }): Record<string, unknown> {
    const id = req.id ?? 0;
    const method = req.method ?? "";
    const params = req.params ?? {};

    if (method === "handshake") {
      return {
        id,
        result: {
          title: this.title,
          pid: process.pid,
          capabilities: {
            lifecycle: "sdk",
            scene: "sdk",
            ui: "sdk",
            input: "core_default",
            renderer: "core_default",
            clock: "sdk",
            telemetry: "sdk",
            invoke: true,
            single_step: true,
          },
        },
      };
    }
    if (method === "snapshot") {
      const drained = this.logs.splice(0, this.logs.length);
      return {
        id,
        result: {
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
          logs: drained,
        },
      };
    }
    if (method === "clock_op") {
      const opObj = (params.op as Record<string, unknown>) ?? {};
      if (opObj.op === "pause") this.paused = true;
      else if (opObj.op === "resume") this.paused = false;
      else if (opObj.op === "step") {
        const frames = Number(opObj.frames ?? 1);
        this.pendingSteps += frames;
        this.tick += frames;
      } else if (opObj.op === "time_scale") {
        this.timeScale = Number(opObj.scale ?? 1.0);
      }
      return {
        id,
        result: {
          tick: this.tick,
          sim_time_secs: this.simTimeSecs,
          paused: this.paused,
          time_scale: this.timeScale,
        },
      };
    }
    if (method === "ui_action" && this.uiHandler) {
      this.uiHandler(Number(params.id ?? 0), (params.op as Record<string, unknown>) ?? {});
    } else if (method === "set_prop" && this.propHandler) {
      this.propHandler(Number(params.id ?? 0), String(params.key ?? ""), params.value);
    }
    return { id, result: { ok: true } };
  }
}
