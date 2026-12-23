// Package farsitegamesdk provides an engine-agnostic, zero-dependency Go dev SDK binding
// for `farsite-game` over localhost TCP (`sdk://127.0.0.1:9911`).
package farsitegamesdk

import (
	"bufio"
	"encoding/json"
	"fmt"
	"math"
	"net"
	"os"
	"strconv"
	"strings"
	"sync"
)

type Rect struct {
	X      float32 `json:"x"`
	Y      float32 `json:"y"`
	Width  float32 `json:"width"`
	Height float32 `json:"height"`
}

type Vec3 struct {
	X float32 `json:"x"`
	Y float32 `json:"y"`
	Z float32 `json:"z"`
}

type UiActionHandler func(uiID uint64, op map[string]any)
type SetPropHandler func(entityID uint64, key string, value any)
type InvokeHandler func(target, method string, args []any) any
type RaycastHandler func(x, y float32) []map[string]any
type CaptureFrameHandler func() map[string]any
type SendInputHandler func(event map[string]any)
type AudioCaptureHandler func(durationMs uint64) map[string]any
type AudioMuteHandler func(muted bool)
type SetDebugDrawHandler func(mode string)
type CaptureBuffersHandler func(kinds []string) map[string]any

type Sdk struct {
	mu             sync.Mutex
	title          string
	scene          string
	tick           uint64
	simTimeSecs    float64
	paused         bool
	timeScale      float32
	pendingSteps   uint32
	fps            float32
	frameTimeMs    float32
	camera           map[string]any
	audio            map[string]any
	language         string
	framework        string
	uiMiddleware     string
	hints            map[string]string
	entities         []map[string]any
	ui               []map[string]any
	logs             []map[string]any
	onUiAction       UiActionHandler
	onSetProp        SetPropHandler
	onInvoke         InvokeHandler
	onRaycast        RaycastHandler
	onCaptureFrame   CaptureFrameHandler
	onSendInput      SendInputHandler
	onAudioCapture   AudioCaptureHandler
	onAudioMute      AudioMuteHandler
	onSetDebugDraw   SetDebugDrawHandler
	onCaptureBuffers CaptureBuffersHandler
	listener       net.Listener
	clients        map[net.Conn]struct{}
	port           int
}

func Start(title string, port int) (*Sdk, error) {
	if title == "" {
		title = "GoGame"
	}
	ln, err := net.Listen("tcp", fmt.Sprintf("127.0.0.1:%d", port))
	if err != nil {
		return nil, err
	}
	actualPort := ln.Addr().(*net.TCPAddr).Port
	s := &Sdk{
		title:       title,
		scene:       "Main",
		language:    "go",
		hints:       make(map[string]string),
		tick:        1,
		timeScale:   1.0,
		fps:         60.0,
		frameTimeMs: 16.6,
		listener:    ln,
		clients:     make(map[net.Conn]struct{}),
		port:        actualPort,
	}
	go s.acceptLoop()
	return s, nil
}

func (s *Sdk) Port() int        { return s.port }
func (s *Sdk) Endpoint() string { return fmt.Sprintf("sdk://127.0.0.1:%d", s.port) }

func (s *Sdk) SetMetadata(language, framework, ui string) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if language != "" {
		s.language = language
	}
	if framework != "" {
		s.framework = framework
	}
	if ui != "" {
		s.uiMiddleware = ui
	}
}

func (s *Sdk) SetHint(capability, hint string) {
	if capability == "" || hint == "" {
		return
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	s.hints[capability] = hint
}

func (s *Sdk) OnAudioMute(h AudioMuteHandler) {
	s.mu.Lock()
	s.onAudioMute = h
	s.mu.Unlock()
}

func (s *Sdk) EffectiveDt(rawDt float64) float64 {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.paused {
		if s.pendingSteps > 0 {
			s.pendingSteps--
			return rawDt
		}
		return 0
	}
	return rawDt * float64(s.timeScale)
}
func (s *Sdk) Close() error {
	err := s.listener.Close()
	s.mu.Lock()
	conns := make([]net.Conn, 0, len(s.clients))
	for c := range s.clients {
		conns = append(conns, c)
	}
	s.clients = make(map[net.Conn]struct{})
	s.mu.Unlock()
	for _, c := range conns {
		_ = c.Close()
	}
	return err
}

func (s *Sdk) OnUiAction(fn UiActionHandler) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.onUiAction = fn
}

func (s *Sdk) OnSetProp(fn SetPropHandler) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.onSetProp = fn
}

func (s *Sdk) OnInvoke(fn InvokeHandler) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.onInvoke = fn
}

func (s *Sdk) OnRaycast(fn RaycastHandler) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.onRaycast = fn
}

func (s *Sdk) OnCaptureFrame(fn CaptureFrameHandler) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.onCaptureFrame = fn
}

func (s *Sdk) OnSendInput(fn SendInputHandler) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.onSendInput = fn
}

func (s *Sdk) OnAudioCapture(fn AudioCaptureHandler) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.onAudioCapture = fn
}

func (s *Sdk) OnSetDebugDraw(fn SetDebugDrawHandler) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.onSetDebugDraw = fn
}

func (s *Sdk) OnCaptureBuffers(fn CaptureBuffersHandler) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.onCaptureBuffers = fn
}

func (s *Sdk) IsPaused() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.paused
}

func (s *Sdk) ConsumeStep() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.pendingSteps == 0 {
		return false
	}
	s.pendingSteps--
	return true
}

func (s *Sdk) BeginFrame(scene string, tick uint64, simTimeSecs float64) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.scene = scene
	s.tick = tick
	s.simTimeSecs = simTimeSecs
	s.entities = s.entities[:0]
	s.ui = s.ui[:0]
}

func (s *Sdk) RegisterEntity(id uint64, name, kind string, pos Vec3, props map[string]any) {
	copied := make(map[string]any, len(props))
	for k, v := range props {
		copied[k] = v
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	s.entities = append(s.entities, map[string]any{
		"id":         id,
		"name":       name,
		"kind":       kind,
		"path":       "/" + name,
		"active":     true,
		"in_frustum": true,
		"transform":  map[string]any{"position": pos},
		"properties": copied,
	})
}

func (s *Sdk) RegisterUi(id uint64, role, name string, rect Rect, value string, visible, enabled bool) {
	states := []string{"visible"}
	if !visible {
		states = []string{"offscreen"}
	}
	if enabled {
		states = append(states, "enabled")
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	s.ui = append(s.ui, map[string]any{
		"id":      id,
		"role":    role,
		"name":    name,
		"value":   value,
		"rect":    rect,
		"states":  states,
		"actions": []string{"click", "focus", "set_value"},
	})
}

func (s *Sdk) Log(level, message string) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.logs = append(s.logs, map[string]any{"level": level, "message": message})
}

func (s *Sdk) SetPerf(fps, frameTimeMs float32) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.fps = fps
	s.frameTimeMs = frameTimeMs
}

func (s *Sdk) SetCamera(camera map[string]any) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if camera == nil {
		s.camera = nil
		return
	}
	copied := make(map[string]any, len(camera))
	for k, v := range camera {
		copied[k] = v
	}
	s.camera = copied
}

func (s *Sdk) SetAudio(audio map[string]any) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if audio == nil {
		s.audio = nil
		return
	}
	copied := make(map[string]any, len(audio))
	for k, v := range audio {
		copied[k] = v
	}
	s.audio = copied
}

func (s *Sdk) acceptLoop() {
	for {
		conn, err := s.listener.Accept()
		if err != nil {
			return
		}
		go s.serveClient(conn)
	}
}

func decodeU64(v any) uint64 {
	switch n := v.(type) {
	case json.Number:
		if u, err := strconv.ParseUint(n.String(), 10, 64); err == nil {
			return u
		}
		if f, err := n.Float64(); err == nil && f >= 0 {
			return uint64(f)
		}
	case float64:
		if n >= 0 {
			return uint64(n)
		}
	}
	return 0
}

func decodeF32(v any) (float32, bool) {
	switch n := v.(type) {
	case json.Number:
		if f, err := n.Float64(); err == nil && !math.IsNaN(f) && !math.IsInf(f, 0) {
			return float32(f), true
		}
	case float64:
		if !math.IsNaN(n) && !math.IsInf(n, 0) {
			return float32(n), true
		}
	}
	return 0, false
}

func (s *Sdk) serveClient(conn net.Conn) {
	s.mu.Lock()
	s.clients[conn] = struct{}{}
	s.mu.Unlock()
	defer func() {
		s.mu.Lock()
		delete(s.clients, conn)
		s.mu.Unlock()
		_ = conn.Close()
	}()
	scanner := bufio.NewScanner(conn)
	scanner.Buffer(make([]byte, 0, 64*1024), 4*1024*1024)
	for scanner.Scan() {
		line := strings.TrimSpace(scanner.Text())
		if line == "" {
			continue
		}
		var req struct {
			ID     uint64         `json:"id"`
			Method string         `json:"method"`
			Params map[string]any `json:"params"`
		}
		dec := json.NewDecoder(strings.NewReader(line))
		dec.UseNumber()
		if err := dec.Decode(&req); err != nil {
			_, _ = conn.Write([]byte("{\"id\":0,\"error\":{\"code\":-32700,\"message\":\"invalid json\"}}\n"))
			continue
		}
		encoded, drainLogs, err := s.dispatchAndMarshal(req.ID, req.Method, req.Params)
		if err != nil {
			encoded = []byte(fmt.Sprintf("{\"id\":%d,\"error\":{\"code\":-32000,\"message\":\"response serialization failed\"}}", req.ID))
			drainLogs = 0
		}
		encoded = append(encoded, '\n')
		if _, err := conn.Write(encoded); err != nil {
			return
		}
		if drainLogs > 0 {
			s.mu.Lock()
			if drainLogs >= len(s.logs) {
				s.logs = s.logs[:0]
			} else {
				s.logs = append(s.logs[:0], s.logs[drainLogs:]...)
			}
			s.mu.Unlock()
		}
	}
}

func (s *Sdk) dispatchAndMarshal(id uint64, method string, params map[string]any) ([]byte, int, error) {
	// Handle callback-invoking RPCs without holding s.mu during user callbacks (no deadlock).
	switch method {
	case "ui_action":
		uid := decodeU64(params["id"])
		opMap, _ := params["op"].(map[string]any)
		s.mu.Lock()
		if opMap != nil && opMap["op"] == "set_value" {
			if val, ok := opMap["value"].(string); ok {
				for _, u := range s.ui {
					if idv, ok := u["id"].(uint64); ok && idv == uid {
						u["value"] = val
						break
					}
				}
			}
		}
		cb := s.onUiAction
		s.mu.Unlock()
		if cb != nil {
			cb(uid, opMap)
		}
		b, err := json.Marshal(map[string]any{"id": id, "result": map[string]any{"ok": true}})
		return b, 0, err
	case "set_prop":
		eid := decodeU64(params["id"])
		key, _ := params["key"].(string)
		s.mu.Lock()
		for _, ent := range s.entities {
			if idv, ok := ent["id"].(uint64); ok && idv == eid {
				if pm, ok := ent["properties"].(map[string]any); ok {
					pm[key] = params["value"]
				}
				break
			}
		}
		cb := s.onSetProp
		s.mu.Unlock()
		if cb != nil {
			cb(eid, key, params["value"])
		}
		b, err := json.Marshal(map[string]any{"id": id, "result": map[string]any{"ok": true}})
		return b, 0, err
	case "invoke":
		tgt, _ := params["target"].(string)
		mth, _ := params["method"].(string)
		args, _ := params["args"].([]any)
		s.mu.Lock()
		cb := s.onInvoke
		s.mu.Unlock()
		if cb != nil {
			b, err := json.Marshal(map[string]any{"id": id, "result": cb(tgt, mth, args)})
			return b, 0, err
		}
		b, err := json.Marshal(map[string]any{"id": id, "result": map[string]any{"invoked": mth, "target": tgt, "args": args}})
		return b, 0, err
	case "raycast":
		x, _ := decodeF32(params["x"])
		y, _ := decodeF32(params["y"])
		s.mu.Lock()
		cb := s.onRaycast
		s.mu.Unlock()
		if cb != nil {
			b, err := json.Marshal(map[string]any{"id": id, "result": cb(x, y)})
			return b, 0, err
		}
		b, err := json.Marshal(map[string]any{"id": id, "result": []map[string]any{}})
		return b, 0, err
	case "capture_frame":
		s.mu.Lock()
		cb := s.onCaptureFrame
		s.mu.Unlock()
		if cb != nil {
			if payload := cb(); payload != nil {
				b, err := json.Marshal(map[string]any{"id": id, "result": payload})
				return b, 0, err
			}
		}
		b, err := json.Marshal(map[string]any{"id": id, "error": map[string]any{"code": -32000, "message": "capture_frame unsupported"}})
		return b, 0, err
	case "send_input":
		ev, _ := params["event"].(map[string]any)
		s.mu.Lock()
		cb := s.onSendInput
		s.mu.Unlock()
		if cb == nil {
			b, err := json.Marshal(map[string]any{"id": id, "error": map[string]any{"code": -32601, "message": "method not found"}})
			return b, 0, err
		}
		cb(ev)
		b, err := json.Marshal(map[string]any{"id": id, "result": map[string]any{"ok": true}})
		return b, 0, err
	case "audio_capture":
		dur := uint64(500)
		if v, ok := params["duration_ms"].(float64); ok && v > 0 {
			dur = uint64(v)
		}
		s.mu.Lock()
		cb := s.onAudioCapture
		s.mu.Unlock()
		if cb != nil {
			if payload := cb(dur); payload != nil {
				b, err := json.Marshal(map[string]any{"id": id, "result": payload})
				return b, 0, err
			}
		}
		b, err := json.Marshal(map[string]any{"id": id, "error": map[string]any{"code": -32601, "message": "method not found"}})
		return b, 0, err
	case "set_debug_draw":
		mode, _ := params["mode"].(string)
		s.mu.Lock()
		cb := s.onSetDebugDraw
		s.mu.Unlock()
		if cb != nil {
			cb(mode)
			b, err := json.Marshal(map[string]any{"id": id, "result": map[string]any{"ok": true}})
			return b, 0, err
		}
		b, err := json.Marshal(map[string]any{"id": id, "error": map[string]any{"code": -32601, "message": "method not found"}})
		return b, 0, err
	case "capture_buffers":
		var kinds []string
		if raw, ok := params["kinds"].([]any); ok {
			for _, item := range raw {
				if ks, ok := item.(string); ok {
					kinds = append(kinds, ks)
				}
			}
		}
		s.mu.Lock()
		cb := s.onCaptureBuffers
		s.mu.Unlock()
		if cb != nil {
			if payload := cb(kinds); payload != nil {
				b, err := json.Marshal(map[string]any{"id": id, "result": payload})
				return b, 0, err
			}
		}
		b, err := json.Marshal(map[string]any{"id": id, "error": map[string]any{"code": -32601, "message": "method not found"}})
		return b, 0, err
	}

	// Marshal state snapshots while holding s.mu so concurrent map reads/writes cannot race.
	s.mu.Lock()
	defer s.mu.Unlock()

	switch method {
	case "handshake":
		inputCap := "core_default"
		if s.onSendInput != nil {
			inputCap = "sdk"
		}
		rendererCap := "core_default"
		if s.onCaptureFrame != nil {
			rendererCap = "sdk"
		}
		hs := map[string]any{
			"title":    s.title,
			"pid":      os.Getpid(),
			"language": s.language,
			"capabilities": map[string]any{
				"lifecycle": "sdk", "scene": "sdk", "ui": "sdk",
				"input": inputCap, "renderer": rendererCap,
				"clock": "sdk", "telemetry": "sdk",
				"deep_buffers": s.onCaptureBuffers != nil,
				"invoke": true, "single_step": true,
			},
		}
		if s.framework != "" {
			hs["framework"] = s.framework
		}
		if s.uiMiddleware != "" {
			hs["ui"] = s.uiMiddleware
		}
		if len(s.hints) > 0 {
			hintsCopy := make(map[string]string, len(s.hints))
			for k, v := range s.hints {
				hintsCopy[k] = v
			}
			hs["hints"] = hintsCopy
		}
		b, err := json.Marshal(map[string]any{"id": id, "result": hs})
		return b, 0, err
	case "snapshot":
		logCount := len(s.logs)
		res := map[string]any{
			"scene": s.scene,
			"clock": map[string]any{
				"tick": s.tick, "sim_time_secs": s.simTimeSecs,
				"paused": s.paused, "time_scale": s.timeScale,
			},
			"perf":     map[string]any{"fps": s.fps, "frame_time_ms": s.frameTimeMs},
			"entities": s.entities,
			"ui":       s.ui,
			"logs":     s.logs,
		}
		if s.camera != nil {
			res["camera"] = s.camera
		}
		if s.audio != nil {
			res["audio"] = s.audio
		}
		b, err := json.Marshal(map[string]any{"id": id, "result": res})
		return b, logCount, err
	case "audio_set_muted":
		muted, _ := params["muted"].(bool)
		if s.onAudioMute != nil {
			s.onAudioMute(muted)
		}
		if s.audio == nil {
			s.audio = map[string]any{
				"active_sources": []any{}, "silent": muted, "clipping": false, "muted": muted, "source": "sdk",
			}
		} else {
			s.audio["muted"] = muted
			if muted {
				s.audio["silent"] = true
			}
		}
		b, err := json.Marshal(map[string]any{"id": id, "result": map[string]any{"muted": muted}})
		return b, 0, err
	case "get_props":
		gid := decodeU64(params["id"])
		for _, ent := range s.entities {
			if eid, ok := ent["id"].(uint64); ok && eid == gid {
				b, err := json.Marshal(map[string]any{"id": id, "result": ent["properties"]})
				return b, 0, err
			}
		}
		b, err := json.Marshal(map[string]any{"id": id, "result": map[string]any{}})
		return b, 0, err
	case "clock_op":
		if opObj, ok := params["op"].(map[string]any); ok {
			switch opObj["op"] {
			case "pause":
				s.paused = true
			case "resume":
				s.paused = false
			case "step":
				frames := uint32(decodeU64(opObj["frames"]))
				if frames == 0 {
					frames = 1
				}
				s.pendingSteps += frames
				s.tick += uint64(frames)
			case "time_scale":
				if sc, ok := opObj["scale"]; ok {
					if f, valid := decodeF32(sc); valid {
						s.timeScale = f
					}
				}
			}
		}
		b, err := json.Marshal(map[string]any{
			"id": id,
			"result": map[string]any{
				"tick": s.tick, "sim_time_secs": s.simTimeSecs,
				"paused": s.paused, "time_scale": s.timeScale,
			},
		})
		return b, 0, err
	default:
		b, err := json.Marshal(map[string]any{
			"id":    id,
			"error": map[string]any{"code": -32601, "message": "method not found"},
		})
		return b, 0, err
	}
}
