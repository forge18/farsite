// Package farsitegamesdk provides an engine-agnostic, zero-dependency Go dev SDK binding
// for `farsite-game` over localhost TCP (`sdk://127.0.0.1:9911`).
package farsitegamesdk

import (
	"bufio"
	"encoding/json"
	"fmt"
	"net"
	"os"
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

type Sdk struct {
	mu           sync.Mutex
	title        string
	scene        string
	tick         uint64
	simTimeSecs  float64
	paused       bool
	timeScale    float32
	pendingSteps uint32
	fps          float32
	frameTimeMs  float32
	entities     []map[string]any
	ui           []map[string]any
	logs         []map[string]any
	onUiAction   UiActionHandler
	onSetProp    SetPropHandler
	listener     net.Listener
	port         int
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
		tick:        1,
		timeScale:   1.0,
		fps:         60.0,
		frameTimeMs: 16.6,
		listener:    ln,
		port:        actualPort,
	}
	go s.acceptLoop()
	return s, nil
}

func (s *Sdk) Port() int        { return s.port }
func (s *Sdk) Endpoint() string { return fmt.Sprintf("sdk://127.0.0.1:%d", s.port) }
func (s *Sdk) Close() error     { return s.listener.Close() }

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
	if props == nil {
		props = map[string]any{}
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
		"properties": props,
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

func (s *Sdk) acceptLoop() {
	for {
		conn, err := s.listener.Accept()
		if err != nil {
			return
		}
		go s.serveClient(conn)
	}
}

func (s *Sdk) serveClient(conn net.Conn) {
	defer conn.Close()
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
		if err := json.Unmarshal([]byte(line), &req); err != nil {
			continue
		}
		resp := s.dispatch(req.ID, req.Method, req.Params)
		encoded, err := json.Marshal(resp)
		if err != nil {
			continue
		}
		encoded = append(encoded, '\n')
		if _, err := conn.Write(encoded); err != nil {
			return
		}
	}
}

func (s *Sdk) dispatch(id uint64, method string, params map[string]any) map[string]any {
	s.mu.Lock()
	defer s.mu.Unlock()

	switch method {
	case "handshake":
		return map[string]any{
			"id": id,
			"result": map[string]any{
				"title": s.title,
				"pid":   os.Getpid(),
				"capabilities": map[string]any{
					"lifecycle": "sdk", "scene": "sdk", "ui": "sdk",
					"input": "core_default", "renderer": "core_default",
					"clock": "sdk", "telemetry": "sdk",
					"invoke": true, "single_step": true,
				},
			},
		}
	case "snapshot":
		drained := append([]map[string]any(nil), s.logs...)
		s.logs = s.logs[:0]
		ents := append([]map[string]any(nil), s.entities...)
		uis := append([]map[string]any(nil), s.ui...)
		return map[string]any{
			"id": id,
			"result": map[string]any{
				"scene": s.scene,
				"clock": map[string]any{
					"tick": s.tick, "sim_time_secs": s.simTimeSecs,
					"paused": s.paused, "time_scale": s.timeScale,
				},
				"perf":     map[string]any{"fps": s.fps, "frame_time_ms": s.frameTimeMs},
				"entities": ents,
				"ui":       uis,
				"logs":     drained,
			},
		}
	case "clock_op":
		if opObj, ok := params["op"].(map[string]any); ok {
			switch opObj["op"] {
			case "pause":
				s.paused = true
			case "resume":
				s.paused = false
			case "step":
				frames := uint32(1)
				if f, ok := opObj["frames"].(float64); ok && f >= 1 {
					frames = uint32(f)
				}
				s.pendingSteps += frames
				s.tick += uint64(frames)
			case "time_scale":
				if sc, ok := opObj["scale"].(float64); ok {
					s.timeScale = float32(sc)
				}
			}
		}
		return map[string]any{
			"id": id,
			"result": map[string]any{
				"tick": s.tick, "sim_time_secs": s.simTimeSecs,
				"paused": s.paused, "time_scale": s.timeScale,
			},
		}
	case "ui_action":
		if s.onUiAction != nil {
			var uid uint64
			if f, ok := params["id"].(float64); ok {
				uid = uint64(f)
			}
			opMap, _ := params["op"].(map[string]any)
			s.onUiAction(uid, opMap)
		}
		return map[string]any{"id": id, "result": map[string]any{"ok": true}}
	case "set_prop":
		if s.onSetProp != nil {
			var eid uint64
			if f, ok := params["id"].(float64); ok {
				eid = uint64(f)
			}
			key, _ := params["key"].(string)
			s.onSetProp(eid, key, params["value"])
		}
		return map[string]any{"id": id, "result": map[string]any{"ok": true}}
	default:
		return map[string]any{"id": id, "result": map[string]any{"ok": true}}
	}
}
