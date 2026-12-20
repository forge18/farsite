// FarsiteGameSdk.cs — Engine-agnostic, zero-dependency C# (.NET 8+) dev SDK binding for `farsite-game`.
//
// Drop into any C# game loop (custom engines, MonoGame, FNA, Silk.NET, Stride, etc.) and gate
// behind `#if DEBUG` / `FARSITE_GAME_DEV` so release builds carry zero overhead.
// Attach from CLI: `farsite-game attach sdk://127.0.0.1:9911`

using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Net;
using System.Net.Sockets;
using System.Text;
using System.Text.Json;
using System.Threading;

namespace FarsiteGame
{
    public sealed class FarsiteGameSdk : IDisposable
    {
        private readonly object _gate = new();
        private readonly string _title;
        private readonly TcpListener _listener;
        private readonly Thread _acceptThread;
        private volatile bool _running = true;

        private string _scene = "Main";
        private ulong _tick = 1;
        private double _simTimeSecs;
        private bool _paused;
        private float _timeScale = 1.0f;
        private uint _pendingSteps;
        private float _fps = 60.0f;
        private float _frameTimeMs = 16.6f;

        private readonly List<Dictionary<string, object?>> _entities = new();
        private readonly List<Dictionary<string, object?>> _ui = new();
        private readonly List<Dictionary<string, object?>> _logs = new();

        public event Action<ulong, string, string?>? OnUiAction;
        public event Action<ulong, string, JsonElement>? OnSetProp;

        public int Port { get; }
        public string Endpoint => $"sdk://127.0.0.1:{Port}";

        public FarsiteGameSdk(string title = "CSharpGame", int port = 9911)
        {
            _title = title;
            _listener = new TcpListener(IPAddress.Loopback, port);
            _listener.Start();
            Port = ((IPEndPoint)_listener.LocalEndpoint).Port;
            _acceptThread = new Thread(AcceptLoop) { IsBackground = true, Name = "FarsiteGameSdk" };
            _acceptThread.Start();
        }

        public bool IsPaused { get { lock (_gate) return _paused; } }

        public bool ConsumeStep()
        {
            lock (_gate)
            {
                if (_pendingSteps == 0) return false;
                _pendingSteps--;
                return true;
            }
        }

        public void BeginFrame(string scene, ulong tick, double simTimeSecs)
        {
            lock (_gate)
            {
                _scene = scene;
                _tick = tick;
                _simTimeSecs = simTimeSecs;
                _entities.Clear();
                _ui.Clear();
            }
        }

        public void RegisterEntity(
            ulong id,
            string name,
            string kind,
            float x,
            float y,
            float z = 0f,
            Dictionary<string, object?>? properties = null)
        {
            lock (_gate)
            {
                _entities.Add(new Dictionary<string, object?>
                {
                    ["id"] = id,
                    ["name"] = name,
                    ["kind"] = kind,
                    ["path"] = "/" + name,
                    ["active"] = true,
                    ["in_frustum"] = true,
                    ["transform"] = new Dictionary<string, object?>
                    {
                        ["position"] = new Dictionary<string, object?> { ["x"] = x, ["y"] = y, ["z"] = z }
                    },
                    ["properties"] = properties ?? new Dictionary<string, object?>()
                });
            }
        }

        public void RegisterUi(
            ulong id,
            string role,
            string name,
            float x,
            float y,
            float width,
            float height,
            string? value = null,
            bool visible = true,
            bool enabled = true)
        {
            var states = new List<string> { visible ? "visible" : "offscreen" };
            if (enabled) states.Add("enabled");
            lock (_gate)
            {
                _ui.Add(new Dictionary<string, object?>
                {
                    ["id"] = id,
                    ["role"] = role,
                    ["name"] = name,
                    ["value"] = value,
                    ["rect"] = new Dictionary<string, object?> { ["x"] = x, ["y"] = y, ["width"] = width, ["height"] = height },
                    ["states"] = states,
                    ["actions"] = new[] { "click", "focus", "set_value" }
                });
            }
        }

        public void Log(string level, string message)
        {
            lock (_gate)
            {
                _logs.Add(new Dictionary<string, object?> { ["level"] = level, ["message"] = message });
            }
        }

        public void SetPerf(float fps, float frameTimeMs)
        {
            lock (_gate) { _fps = fps; _frameTimeMs = frameTimeMs; }
        }

        private void AcceptLoop()
        {
            while (_running)
            {
                try
                {
                    var client = _listener.AcceptTcpClient();
                    var t = new Thread(() => ServeClient(client)) { IsBackground = true };
                    t.Start();
                }
                catch (SocketException) { break; }
            }
        }

        private void ServeClient(TcpClient client)
        {
            using var _ = client;
            using var stream = client.GetStream();
            using var reader = new StreamReader(stream, Encoding.UTF8);
            using var writer = new StreamWriter(stream, new UTF8Encoding(false)) { AutoFlush = true };

            while (_running)
            {
                var line = reader.ReadLine();
                if (line is null) break;
                if (string.IsNullOrWhiteSpace(line)) continue;
                var reply = Dispatch(line);
                writer.WriteLine(JsonSerializer.Serialize(reply));
            }
        }

        private Dictionary<string, object?> Dispatch(string rawLine)
        {
            using var doc = JsonDocument.Parse(rawLine);
            var root = doc.RootElement;
            var id = root.TryGetProperty("id", out var idEl) ? idEl.GetUInt64() : 0UL;
            var method = root.TryGetProperty("method", out var mEl) ? mEl.GetString() ?? "" : "";
            root.TryGetProperty("params", out var prms);

            lock (_gate)
            {
                switch (method)
                {
                    case "handshake":
                        return new Dictionary<string, object?>
                        {
                            ["id"] = id,
                            ["result"] = new Dictionary<string, object?>
                            {
                                ["title"] = _title,
                                ["pid"] = Environment.ProcessId,
                                ["capabilities"] = new Dictionary<string, object?>
                                {
                                    ["lifecycle"] = "sdk", ["scene"] = "sdk", ["ui"] = "sdk",
                                    ["input"] = "core_default", ["renderer"] = "core_default",
                                    ["clock"] = "sdk", ["telemetry"] = "sdk",
                                    ["invoke"] = true, ["single_step"] = true
                                }
                            }
                        };
                    case "snapshot":
                        var drained = new List<Dictionary<string, object?>>(_logs);
                        _logs.Clear();
                        return new Dictionary<string, object?>
                        {
                            ["id"] = id,
                            ["result"] = new Dictionary<string, object?>
                            {
                                ["scene"] = _scene,
                                ["clock"] = new Dictionary<string, object?>
                                {
                                    ["tick"] = _tick, ["sim_time_secs"] = _simTimeSecs,
                                    ["paused"] = _paused, ["time_scale"] = _timeScale
                                },
                                ["entities"] = new List<Dictionary<string, object?>>(_entities),
                                ["ui"] = new List<Dictionary<string, object?>>(_ui),
                                ["perf"] = new Dictionary<string, object?> { ["fps"] = _fps, ["frame_time_ms"] = _frameTimeMs },
                                ["logs"] = drained
                            }
                        };
                    case "clock_op":
                        if (prms.ValueKind == JsonValueKind.Object && prms.TryGetProperty("op", out var opObj))
                        {
                            var op = opObj.TryGetProperty("op", out var k) ? k.GetString() : null;
                            if (op == "pause") _paused = true;
                            else if (op == "resume") _paused = false;
                            else if (op == "step")
                            {
                                var frames = opObj.TryGetProperty("frames", out var f) ? f.GetUInt32() : 1u;
                                _pendingSteps += frames;
                                _tick += frames;
                            }
                            else if (op == "time_scale" && opObj.TryGetProperty("scale", out var s))
                            {
                                _timeScale = s.GetSingle();
                            }
                        }
                        return new Dictionary<string, object?>
                        {
                            ["id"] = id,
                            ["result"] = new Dictionary<string, object?>
                            {
                                ["tick"] = _tick, ["sim_time_secs"] = _simTimeSecs,
                                ["paused"] = _paused, ["time_scale"] = _timeScale
                            }
                        };
                    case "ui_action":
                        if (prms.ValueKind == JsonValueKind.Object)
                        {
                            var uiId = prms.TryGetProperty("id", out var u) ? u.GetUInt64() : 0UL;
                            var opName = prms.TryGetProperty("op", out var opEl) && opEl.TryGetProperty("op", out var k) ? k.GetString() ?? "click" : "click";
                            string? val = prms.TryGetProperty("op", out var opEl2) && opEl2.TryGetProperty("value", out var v) ? v.GetString() : null;
                            OnUiAction?.Invoke(uiId, opName, val);
                        }
                        return new Dictionary<string, object?> { ["id"] = id, ["result"] = new Dictionary<string, object?> { ["ok"] = true } };
                    case "set_prop":
                        if (prms.ValueKind == JsonValueKind.Object)
                        {
                            var eid = prms.TryGetProperty("id", out var e) ? e.GetUInt64() : 0UL;
                            var key = prms.TryGetProperty("key", out var k) ? k.GetString() ?? "" : "";
                            if (prms.TryGetProperty("value", out var val)) OnSetProp?.Invoke(eid, key, val.Clone());
                        }
                        return new Dictionary<string, object?> { ["id"] = id, ["result"] = new Dictionary<string, object?> { ["ok"] = true } };
                    default:
                        return new Dictionary<string, object?> { ["id"] = id, ["result"] = new Dictionary<string, object?> { ["ok"] = true } };
                }
            }
        }

        public void Dispose()
        {
            _running = false;
            _listener.Stop();
        }
    }
}
