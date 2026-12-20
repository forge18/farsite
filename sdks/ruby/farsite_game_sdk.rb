# farsite_game_sdk.rb — Engine-agnostic, zero-dependency Ruby dev SDK binding for `farsite-game`.
#
# Uses only Ruby stdlib (`socket`, `json`) over localhost TCP (`sdk://127.0.0.1:9911`).

require "json"
require "socket"

module FarsiteGame
  class Sdk
    attr_reader :port
    attr_accessor :on_ui_action, :on_set_prop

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
      @entities = []
      @ui = []
      @logs = []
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
      @mutex.synchronize do
        @entities << {
          id: id,
          name: name,
          kind: kind,
          path: "/#{name}",
          active: true,
          in_frustum: true,
          transform: { position: { x: x, y: y, z: z } },
          properties: properties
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

    def close
      @running = false
      @server.close unless @server.closed?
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
      while @running && (line = sock.gets)
        next if line.strip.empty?
        req = JSON.parse(line)
        resp = dispatch(req)
        sock.write("#{JSON.generate(resp)}\n")
        sock.flush
      end
    rescue IOError, JSON::ParserError
      nil
    ensure
      sock.close unless sock.closed?
    end

    def dispatch(req)
      req_id = req["id"] || 0
      method = req["method"].to_s
      params = req["params"] || {}

      @mutex.synchronize do
        case method
        when "handshake"
          {
            id: req_id,
            result: {
              title: @title,
              pid: Process.pid,
              capabilities: {
                lifecycle: "sdk", scene: "sdk", ui: "sdk",
                input: "core_default", renderer: "core_default",
                clock: "sdk", telemetry: "sdk", invoke: true, single_step: true
              }
            }
          }
        when "snapshot"
          drained = @logs.dup
          @logs.clear
          {
            id: req_id,
            result: {
              scene: @scene,
              clock: { tick: @tick, sim_time_secs: @sim_time_secs, paused: @paused, time_scale: @time_scale },
              perf: { fps: @fps, frame_time_ms: @frame_time_ms },
              entities: @entities.dup,
              ui: @ui.dup,
              logs: drained
            }
          }
        when "clock_op"
          op = params["op"] || {}
          case op["op"]
          when "pause" then @paused = true
          when "resume" then @paused = false
          when "step"
            frames = (op["frames"] || 1).to_i
            @pending_steps += frames
            @tick += frames
          when "time_scale"
            @time_scale = op["scale"].to_f if op["scale"]
          end
          {
            id: req_id,
            result: { tick: @tick, sim_time_secs: @sim_time_secs, paused: @paused, time_scale: @time_scale }
          }
        when "ui_action"
          @on_ui_action&.call(params["id"].to_i, params["op"] || {})
          { id: req_id, result: { ok: true } }
        when "set_prop"
          @on_set_prop&.call(params["id"].to_i, params["key"].to_s, params["value"])
          { id: req_id, result: { ok: true } }
        else
          { id: req_id, result: { ok: true } }
        end
      end
    end
  end
end
