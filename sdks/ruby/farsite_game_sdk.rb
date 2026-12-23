# farsite_game_sdk.rb — Engine-agnostic, zero-dependency Ruby dev SDK binding for `farsite-game`.
#
# Uses only Ruby stdlib (`socket`, `json`) over localhost TCP (`sdk://127.0.0.1:9911`).

require "json"
require "socket"

module FarsiteGame
  class Sdk
    MAX_LINE_BYTES = 4 * 1024 * 1024

    attr_reader :port
    attr_accessor :on_ui_action, :on_set_prop, :on_invoke, :on_raycast, :on_capture_frame, :on_send_input,
                  :on_audio_capture, :on_set_debug_draw, :on_capture_buffers

    def initialize(title: "RubyGame", port: 9911)
      @mutex = Mutex.new
      @title = title
      @scene = "Main"
      @tick = 1
      @sim_time_secs = 0.0
      @paused = false
      @time_scale = 1.0
      @pending_steps = 0
      @fps = 60.0
      @frame_time_ms = 16.6
      @camera = nil
      @audio = nil
      @language = "ruby"
      @framework = nil
      @ui_middleware = nil
      @hints = {}
      @on_audio_mute = nil
      @entities = []
      @ui = []
      @logs = []
      @clients = []
      @running = true
      @server = TCPServer.new("127.0.0.1", port)
      @port = @server.addr[1]
      @thread = Thread.new { accept_loop }
    end

    def endpoint
      "sdk://127.0.0.1:#{@port}"
    end

    def paused?
      @mutex.synchronize { @paused }
    end

    def consume_step
      @mutex.synchronize do
        return false if @pending_steps <= 0
        @pending_steps -= 1
        true
      end
    end

    def effective_dt(raw_dt)
      @mutex.synchronize do
        if @paused
          if @pending_steps > 0
            @pending_steps -= 1
            return raw_dt
          end
          return 0.0
        end
        raw_dt * @time_scale
      end
    end

    def set_metadata(language: nil, framework: nil, ui: nil)
      @mutex.synchronize do
        @language = language if language && !language.empty?
        @framework = framework if framework && !framework.empty?
        @ui_middleware = ui if ui && !ui.empty?
      end
    end

    def set_hint(capability, hint)
      return if capability.nil? || capability.empty? || hint.nil? || hint.empty?
      @mutex.synchronize { @hints[capability.to_s] = hint.to_s }
    end

    def on_audio_mute(&block)
      @mutex.synchronize { @on_audio_mute = block }
    end

    def begin_frame(scene, tick, sim_time_secs = tick.to_f / 60.0)
      @mutex.synchronize do
        @scene = scene
        @tick = tick
        @sim_time_secs = sim_time_secs
        @entities.clear
        @ui.clear
      end
    end

    def register_entity(id:, name:, kind:, x:, y:, z: 0.0, properties: {})
      stringified = properties.is_a?(Hash) ? properties.transform_keys(&:to_s) : {}
      @mutex.synchronize do
        @entities << {
          id: id,
          name: name,
          kind: kind,
          path: "/#{name}",
          active: true,
          in_frustum: true,
          transform: { position: { x: x, y: y, z: z } },
          properties: stringified
        }
      end
    end

    def register_ui(id:, role:, name:, x:, y:, width:, height:, value: nil, visible: true, enabled: true)
      states = [visible ? "visible" : "offscreen"]
      states << "enabled" if enabled
      @mutex.synchronize do
        @ui << {
          id: id,
          role: role,
          name: name,
          value: value,
          rect: { x: x, y: y, width: width, height: height },
          states: states,
          actions: %w[click focus set_value]
        }
      end
    end

    def log(level, message)
      @mutex.synchronize { @logs << { level: level, message: message } }
    end

    def set_perf(fps, frame_time_ms)
      @mutex.synchronize do
        @fps = fps
        @frame_time_ms = frame_time_ms
      end
    end

    def set_camera(camera)
      @mutex.synchronize { @camera = camera.is_a?(Hash) ? camera.dup : nil }
    end

    def set_audio(audio)
      @mutex.synchronize { @audio = audio.is_a?(Hash) ? audio.dup : nil }
    end

    def close
      @running = false
      @server.close unless @server.closed?
      active = @mutex.synchronize { c = @clients.dup; @clients.clear; c }
      active.each { |s| s.close unless s.closed? }
    end

    private

    def accept_loop
      while @running
        begin
          client = @server.accept
          Thread.new(client) { |sock| serve_client(sock) }
        rescue IOError, Errno::EBADF
          break
        end
      end
    end

    def serve_client(sock)
      @mutex.synchronize { @clients << sock }
      while @running && (line = sock.gets("\n", MAX_LINE_BYTES + 1))
        break if line.bytesize > MAX_LINE_BYTES && !line.end_with?("\n")
        next if line.strip.empty?
        drain_logs = 0
        encoded = begin
          req = JSON.parse(line)
          if req.is_a?(Hash)
            encoded_reply, drain_logs = dispatch_json(req)
            encoded_reply
          else
            JSON.generate({ id: 0, error: { code: -32600, message: "expected json object" } })
          end
        rescue StandardError => e
          JSON.generate({ id: 0, error: { code: -32700, message: e.message } })
        end
        sock.write("#{encoded}\n")
        sock.flush
        if drain_logs > 0
          @mutex.synchronize { @logs.shift([drain_logs, @logs.length].min) }
        end
      end
    rescue SystemCallError, IOError
      nil
    ensure
      @mutex.synchronize { @clients.delete(sock) }
      sock.close unless sock.closed?
    end

    def dispatch_json(req)
      req_id = req["id"] || 0
      method = req["method"].to_s
      params = req["params"].is_a?(Hash) ? req["params"] : {}

      case method
      when "ui_action"
        uid = params["id"].to_i
        op = params["op"].is_a?(Hash) ? params["op"] : {}
        cb = @mutex.synchronize do
          if op["op"] == "set_value" && op.key?("value")
            node = @ui.find { |u| u[:id] == uid }
            node[:value] = op["value"].to_s if node
          end
          @on_ui_action
        end
        cb&.call(uid, op)
        return [JSON.generate({ id: req_id, result: { ok: true } }), 0]
      when "set_prop"
        eid = params["id"].to_i
        key = params["key"].to_s
        cb = @mutex.synchronize do
          ent = @entities.find { |e| e[:id] == eid }
          ent[:properties][key] = params["value"] if ent && ent[:properties].is_a?(Hash)
          @on_set_prop
        end
        cb&.call(eid, key, params["value"])
        return [JSON.generate({ id: req_id, result: { ok: true } }), 0]
      when "invoke"
        tgt = params["target"].to_s
        mth = params["method"].to_s
        args = params["args"].is_a?(Array) ? params["args"] : []
        cb = @mutex.synchronize { @on_invoke }
        res = cb ? cb.call(tgt, mth, args) : { invoked: mth, target: tgt, args: args }
        return [JSON.generate({ id: req_id, result: res }), 0]
      when "raycast"
        cb = @mutex.synchronize { @on_raycast }
        hits = cb ? cb.call(params["x"].to_f, params["y"].to_f) : []
        return [JSON.generate({ id: req_id, result: hits }), 0]
      when "capture_frame"
        cb = @mutex.synchronize { @on_capture_frame }
        payload = cb&.call
        return [JSON.generate(
          payload ? { id: req_id, result: payload } : { id: req_id, error: { code: -32000, message: "capture_frame unsupported" } }
        ), 0]
      when "send_input"
        ev = params["event"].is_a?(Hash) ? params["event"] : {}
        cb = @mutex.synchronize { @on_send_input }
        if cb
          cb.call(ev)
          return [JSON.generate({ id: req_id, result: { ok: true } }), 0]
        end
        return [JSON.generate({ id: req_id, error: { code: -32601, message: "method not found" } }), 0]
      when "audio_capture"
        dur = (params["duration_ms"] || 500).to_i
        cb = @mutex.synchronize { @on_audio_capture }
        payload = cb&.call(dur)
        return [JSON.generate(
          payload ? { id: req_id, result: payload } : { id: req_id, error: { code: -32601, message: "method not found" } }
        ), 0]
      when "set_debug_draw"
        mode = (params["mode"] || "normal").to_s
        cb = @mutex.synchronize { @on_set_debug_draw }
        if cb
          cb.call(mode)
          return [JSON.generate({ id: req_id, result: { ok: true } }), 0]
        end
        return [JSON.generate({ id: req_id, error: { code: -32601, message: "method not found" } }), 0]
      when "capture_buffers"
        kinds = params["kinds"].is_a?(Array) ? params["kinds"].map(&:to_s) : []
        cb = @mutex.synchronize { @on_capture_buffers }
        payload = cb&.call(kinds)
        return [JSON.generate(
          payload ? { id: req_id, result: payload } : { id: req_id, error: { code: -32601, message: "method not found" } }
        ), 0]
      end

      @mutex.synchronize do
        drain_logs = 0
        resp = case method
        when "handshake"
          hs = {
            title: @title,
            pid: Process.pid,
            language: @language,
            capabilities: {
              lifecycle: "sdk", scene: "sdk", ui: "sdk",
              input: @on_send_input ? "sdk" : "core_default",
              renderer: @on_capture_frame ? "sdk" : "core_default",
              clock: "sdk", telemetry: "sdk", deep_buffers: !@on_capture_buffers.nil?, invoke: true, single_step: true
            }
          }
          hs[:framework] = @framework if @framework
          hs[:ui] = @ui_middleware if @ui_middleware
          hs[:hints] = @hints.dup unless @hints.empty?
          { id: req_id, result: hs }
        when "snapshot"
          drain_logs = @logs.length
          res = {
            scene: @scene,
            clock: { tick: @tick, sim_time_secs: @sim_time_secs, paused: @paused, time_scale: @time_scale },
            perf: { fps: @fps, frame_time_ms: @frame_time_ms },
            entities: @entities,
            ui: @ui,
            logs: @logs.dup
          }
          res[:camera] = @camera if @camera
          res[:audio] = @audio if @audio
          { id: req_id, result: res }
        when "audio_set_muted"
          muted = !!params["muted"]
          @on_audio_mute.call(muted) if @on_audio_mute
          @audio ||= { "active_sources" => [], "silent" => muted, "clipping" => false, "muted" => muted, "source" => "sdk" }
          @audio["muted"] = muted
          @audio["silent"] = true if muted
          { id: req_id, result: { muted: muted } }
        when "clock_op"
          op = params["op"].is_a?(Hash) ? params["op"] : {}
          case op["op"]
          when "pause" then @paused = true
          when "resume" then @paused = false
          when "step"
            frames = [1, (op["frames"] || 1).to_i].max
            @pending_steps += frames
            @tick += frames
          when "time_scale"
            if op["scale"]
              sc = op["scale"].to_f
              @time_scale = sc if sc.finite?
            end
          end
          {
            id: req_id,
            result: { tick: @tick, sim_time_secs: @sim_time_secs, paused: @paused, time_scale: @time_scale }
          }
        when "get_props"
          eid = params["id"].to_i
          ent = @entities.find { |e| e[:id] == eid }
          { id: req_id, result: ent ? (ent[:properties] || {}) : {} }
        else
          { id: req_id, error: { code: -32601, message: "method not found" } }
        end
        [JSON.generate(resp), drain_logs]
      end
    end
  end
end
