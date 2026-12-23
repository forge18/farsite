// FarsiteGameSdk.cs — Engine-agnostic, zero-dependency C# (.NET 8+) dev SDK binding for `farsite-game`.
//
// Drop into any C# game loop (custom engines, MonoGame, FNA, Silk.NET, Stride, etc.) and gate
// behind `#if DEBUG` / `FARSITE_GAME_DEV` so release builds carry zero overhead.
// Attach from CLI: `farsite-game attach sdk://127.0.0.1:9911`

#nullable enable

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
        private string _language = "csharp";
        private string? _framework;
        private string? _uiMiddleware;
        private readonly Dictionary<string, string> _hints = new();
        private Dictionary<string, object?>? _camera;
        private Dictionary<string, object?>? _audio;

        private readonly List<Dictionary<string, object?>> _entities = new();
        private readonly List<Dictionary<string, object?>> _ui = new();
        private readonly List<Dictionary<string, object?>> _logs = new();
        private readonly List<TcpClient> _clients = new();

        public event Action<ulong, string, string?>? OnUiAction;
        public event Action<ulong, string, JsonElement>? OnSetProp;
        public Func<string, string, JsonElement, object?>? OnInvoke;
        public Func<float, float, List<Dictionary<string, object?>>>? OnRaycast;
        public Func<Dictionary<string, object?>?>? OnCaptureFrame;
        public Action<JsonElement>? OnSendInput;
        public Func<ulong, Dictionary<string, object?>?>? OnAudioCapture;
        public Action<bool>? OnAudioMute;
        public Action<string>? OnSetDebugDraw;
        public Func<List<string>, Dictionary<string, object?>?>? OnCaptureBuffers;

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
        public float TimeScale { get { lock (_gate) return _timeScale; } }

        public void SetMetadata(string? language = null, string? framework = null, string? ui = null)
        {
            lock (_gate)
            {
                if (!string.IsNullOrEmpty(language)) _language = language;
                if (!string.IsNullOrEmpty(framework)) _framework = framework;
                if (!string.IsNullOrEmpty(ui)) _uiMiddleware = ui;
            }
        }

        public void SetHint(string capability, string hint)
        {
            if (string.IsNullOrEmpty(capability) || string.IsNullOrEmpty(hint)) return;
            lock (_gate) _hints[capability] = hint;
        }

        public TimeSpan EffectiveDelta(TimeSpan rawDelta)
        {
            lock (_gate)
            {
                if (_paused)
                {
                    if (_pendingSteps > 0) { _pendingSteps--; return rawDelta; }
                    return TimeSpan.Zero;
                }
                return TimeSpan.FromSeconds(rawDelta.TotalSeconds * _timeScale);
            }
        }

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

        public void SetCamera(Dictionary<string, object?>? camera)
        {
            lock (_gate) { _camera = camera != null ? new Dictionary<string, object?>(camera) : null; }
        }

        public void SetAudio(Dictionary<string, object?>? audio)
        {
            lock (_gate) { _audio = audio != null ? new Dictionary<string, object?>(audio) : null; }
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

        private const int MaxLineChars = 4 * 1024 * 1024;

        private static string? ReadBoundedLine(StreamReader reader)
        {
            var sb = new StringBuilder(256);
            while (true)
            {
                int ch = reader.Read();
                if (ch == -1) return sb.Length > 0 ? sb.ToString() : null;
                if (ch == '\n') return sb.ToString();
                if (ch == '\r') continue;
                if (sb.Length >= MaxLineChars) throw new IOException("RPC line exceeded 4 MiB limit");
                sb.Append((char)ch);
            }
        }

        private void ServeClient(TcpClient client)
        {
            lock (_gate) { _clients.Add(client); }
            try
            {
                using var _ = client;
                using var stream = client.GetStream();
                using var reader = new StreamReader(stream, Encoding.UTF8);
                using var writer = new StreamWriter(stream, new UTF8Encoding(false)) { AutoFlush = true };

                while (_running)
                {
                    var line = ReadBoundedLine(reader);
                    if (line is null) break;
                    if (string.IsNullOrWhiteSpace(line)) continue;
                    string replyJson;
                    int drainLogs = 0;
                    try
                    {
                        (replyJson, drainLogs) = DispatchAndSerialize(line);
                    }
                    catch (Exception ex)
                    {
                        replyJson = JsonSerializer.Serialize(new Dictionary<string, object?>
                        {
                            ["id"] = 0,
                            ["error"] = new Dictionary<string, object?> { ["code"] = -32700, ["message"] = ex.Message }
                        });
                    }
                    writer.WriteLine(replyJson);
                    if (drainLogs > 0)
                    {
                        lock (_gate)
                        {
                            var count = Math.Min(drainLogs, _logs.Count);
                            if (count > 0) _logs.RemoveRange(0, count);
                        }
                    }
                }
            }
            catch (IOException) { }
            catch (SocketException) { }
            catch (ObjectDisposedException) { }
            finally
            {
                lock (_gate) { _clients.Remove(client); }
            }
        }

        private static ulong TryU64(JsonElement obj, string prop, ulong fallback = 0)
            => obj.ValueKind == JsonValueKind.Object && obj.TryGetProperty(prop, out var el) && el.TryGetUInt64(out var v) ? v : fallback;

        private static float TryF32(JsonElement obj, string prop, float fallback = 0f)
            => obj.ValueKind == JsonValueKind.Object && obj.TryGetProperty(prop, out var el) && el.TryGetSingle(out var v) ? v : fallback;

        private (string Json, int DrainLogs) DispatchAndSerialize(string rawLine)
        {
            using var doc = JsonDocument.Parse(rawLine);
            var root = doc.RootElement;
            if (root.ValueKind != JsonValueKind.Object)
                return (JsonSerializer.Serialize(new Dictionary<string, object?> { ["id"] = 0, ["error"] = new Dictionary<string, object?> { ["code"] = -32600, ["message"] = "expected object" } }), 0);
            var id = TryU64(root, "id", 0UL);
            var method = root.TryGetProperty("method", out var mEl) && mEl.ValueKind == JsonValueKind.String ? mEl.GetString() ?? "" : "";
            root.TryGetProperty("params", out var prms);

            // Callback-bearing RPCs release `_gate` before invoking user delegates to prevent deadlock.
            if (method == "ui_action")
            {
                var uiId = TryU64(prms, "id", 0UL);
                var opName = prms.ValueKind == JsonValueKind.Object && prms.TryGetProperty("op", out var opEl) && opEl.ValueKind == JsonValueKind.Object && opEl.TryGetProperty("op", out var k) && k.ValueKind == JsonValueKind.String ? k.GetString() ?? "click" : "click";
                string? val = prms.ValueKind == JsonValueKind.Object && prms.TryGetProperty("op", out var opEl2) && opEl2.ValueKind == JsonValueKind.Object && opEl2.TryGetProperty("value", out var v) && v.ValueKind == JsonValueKind.String ? v.GetString() : null;
                Action<ulong, string, string?>? cb;
                lock (_gate)
                {
                    if (opName == "set_value" && val != null)
                    {
                        var uiItem = _ui.Find(n => n.TryGetValue("id", out var x) && x is ulong uid && uid == uiId);
                        if (uiItem != null) uiItem["value"] = val;
                    }
                    cb = OnUiAction;
                }
                cb?.Invoke(uiId, opName, val);
                return (JsonSerializer.Serialize(new Dictionary<string, object?> { ["id"] = id, ["result"] = new Dictionary<string, object?> { ["ok"] = true } }), 0);
            }
            if (method == "set_prop")
            {
                var eid = TryU64(prms, "id", 0UL);
                var key = prms.ValueKind == JsonValueKind.Object && prms.TryGetProperty("key", out var k) && k.ValueKind == JsonValueKind.String ? k.GetString() ?? "" : "";
                JsonElement? clonedVal = prms.ValueKind == JsonValueKind.Object && prms.TryGetProperty("value", out var val) ? val.Clone() : null;
                Action<ulong, string, JsonElement>? cb;
                lock (_gate)
                {
                    if (clonedVal.HasValue)
                    {
                        var ent = _entities.Find(x => x.TryGetValue("id", out var v) && v is ulong u && u == eid);
                        if (ent != null && ent.TryGetValue("properties", out var po) && po is Dictionary<string, object?> dict)
                        {
                            dict[key] = JsonSerializer.Deserialize<object?>(clonedVal.Value.GetRawText());
                        }
                    }
                    cb = OnSetProp;
                }
                if (clonedVal.HasValue) cb?.Invoke(eid, key, clonedVal.Value);
                return (JsonSerializer.Serialize(new Dictionary<string, object?> { ["id"] = id, ["result"] = new Dictionary<string, object?> { ["ok"] = true } }), 0);
            }
            if (method == "invoke")
            {
                var tgt = prms.ValueKind == JsonValueKind.Object && prms.TryGetProperty("target", out var tEl) && tEl.ValueKind == JsonValueKind.String ? tEl.GetString() ?? "" : "";
                var mth = prms.ValueKind == JsonValueKind.Object && prms.TryGetProperty("method", out var mEl2) && mEl2.ValueKind == JsonValueKind.String ? mEl2.GetString() ?? "" : "";
                var argsEl = prms.ValueKind == JsonValueKind.Object && prms.TryGetProperty("args", out var aEl) ? aEl.Clone() : default;
                Func<string, string, JsonElement, object?>? cb;
                lock (_gate) { cb = OnInvoke; }
                object? invRes = cb != null ? cb(tgt, mth, argsEl) : new Dictionary<string, object?> { ["invoked"] = mth, ["target"] = tgt };
                return (JsonSerializer.Serialize(new Dictionary<string, object?> { ["id"] = id, ["result"] = invRes }), 0);
            }
            if (method == "raycast")
            {
                var rx = TryF32(prms, "x", 0f);
                var ry = TryF32(prms, "y", 0f);
                Func<float, float, List<Dictionary<string, object?>>>? cb;
                lock (_gate) { cb = OnRaycast; }
                var hits = cb != null ? cb(rx, ry) : new List<Dictionary<string, object?>>();
                return (JsonSerializer.Serialize(new Dictionary<string, object?> { ["id"] = id, ["result"] = hits }), 0);
            }
            if (method == "capture_frame")
            {
                Func<Dictionary<string, object?>?>? cb;
                lock (_gate) { cb = OnCaptureFrame; }
                var framePayload = cb?.Invoke();
                if (framePayload != null)
                    return (JsonSerializer.Serialize(new Dictionary<string, object?> { ["id"] = id, ["result"] = framePayload }), 0);
                return (JsonSerializer.Serialize(new Dictionary<string, object?>
                {
                    ["id"] = id,
                    ["error"] = new Dictionary<string, object?> { ["code"] = -32000, ["message"] = "capture_frame unsupported" }
                }), 0);
            }
            if (method == "send_input")
            {
                JsonElement evEl = prms.ValueKind == JsonValueKind.Object && prms.TryGetProperty("event", out var ev) ? ev.Clone() : default;
                Action<JsonElement>? cb;
                lock (_gate) { cb = OnSendInput; }
                if (cb == null)
                    return (JsonSerializer.Serialize(new Dictionary<string, object?> { ["id"] = id, ["error"] = new Dictionary<string, object?> { ["code"] = -32601, ["message"] = "method not found" } }), 0);
                cb(evEl);
                return (JsonSerializer.Serialize(new Dictionary<string, object?> { ["id"] = id, ["result"] = new Dictionary<string, object?> { ["ok"] = true } }), 0);
            }
            if (method == "audio_capture")
            {
                ulong dur = prms.ValueKind == JsonValueKind.Object && prms.TryGetProperty("duration_ms", out var dEl) && dEl.TryGetUInt64(out var d) ? d : 500UL;
                Func<ulong, Dictionary<string, object?>?>? cb;
                lock (_gate) { cb = OnAudioCapture; }
                var payload = cb?.Invoke(dur);
                if (payload != null)
                    return (JsonSerializer.Serialize(new Dictionary<string, object?> { ["id"] = id, ["result"] = payload }), 0);
                return (JsonSerializer.Serialize(new Dictionary<string, object?> { ["id"] = id, ["error"] = new Dictionary<string, object?> { ["code"] = -32601, ["message"] = "method not found" } }), 0);
            }
            if (method == "set_debug_draw")
            {
                string mode = prms.ValueKind == JsonValueKind.Object && prms.TryGetProperty("mode", out var modeEl) ? (modeEl.GetString() ?? "normal") : "normal";
                Action<string>? cb;
                lock (_gate) { cb = OnSetDebugDraw; }
                if (cb == null)
                    return (JsonSerializer.Serialize(new Dictionary<string, object?> { ["id"] = id, ["error"] = new Dictionary<string, object?> { ["code"] = -32601, ["message"] = "method not found" } }), 0);
                cb(mode);
                return (JsonSerializer.Serialize(new Dictionary<string, object?> { ["id"] = id, ["result"] = new Dictionary<string, object?> { ["ok"] = true } }), 0);
            }
            if (method == "capture_buffers")
            {
                var kinds = new List<string>();
                if (prms.ValueKind == JsonValueKind.Object && prms.TryGetProperty("kinds", out var kEl) && kEl.ValueKind == JsonValueKind.Array)
                {
                    foreach (var item in kEl.EnumerateArray())
                    {
                        var ks = item.GetString();
                        if (ks != null) kinds.Add(ks);
                    }
                }
                Func<List<string>, Dictionary<string, object?>?>? cb;
                lock (_gate) { cb = OnCaptureBuffers; }
                var payload = cb?.Invoke(kinds);
                if (payload != null)
                    return (JsonSerializer.Serialize(new Dictionary<string, object?> { ["id"] = id, ["result"] = payload }), 0);
                return (JsonSerializer.Serialize(new Dictionary<string, object?> { ["id"] = id, ["error"] = new Dictionary<string, object?> { ["code"] = -32601, ["message"] = "method not found" } }), 0);
            }

            lock (_gate)
            {
                switch (method)
                {
                    case "handshake":
                        var hsResult = new Dictionary<string, object?>
                        {
                            ["title"] = _title,
                            ["pid"] = Environment.ProcessId,
                            ["language"] = _language,
                            ["capabilities"] = new Dictionary<string, object?>
                            {
                                ["lifecycle"] = "sdk", ["scene"] = "sdk", ["ui"] = "sdk",
                                ["input"] = OnSendInput != null ? "sdk" : "core_default",
                                ["renderer"] = OnCaptureFrame != null ? "sdk" : "core_default",
                                ["clock"] = "sdk", ["telemetry"] = "sdk",
                                ["deep_buffers"] = OnCaptureBuffers != null,
                                ["invoke"] = true, ["single_step"] = true
                            }
                        };
                        if (!string.IsNullOrEmpty(_framework)) hsResult["framework"] = _framework;
                        if (!string.IsNullOrEmpty(_uiMiddleware)) hsResult["ui"] = _uiMiddleware;
                        if (_hints.Count > 0) hsResult["hints"] = new Dictionary<string, string>(_hints);
                        return (JsonSerializer.Serialize(new Dictionary<string, object?>
                        {
                            ["id"] = id,
                            ["result"] = hsResult
                        }), 0);
                    case "snapshot":
                        var logCount = _logs.Count;
                        var snapResult = new Dictionary<string, object?>
                        {
                            ["scene"] = _scene,
                            ["clock"] = new Dictionary<string, object?>
                            {
                                ["tick"] = _tick, ["sim_time_secs"] = _simTimeSecs,
                                ["paused"] = _paused, ["time_scale"] = _timeScale
                            },
                            ["entities"] = _entities,
                            ["ui"] = _ui,
                            ["perf"] = new Dictionary<string, object?> { ["fps"] = _fps, ["frame_time_ms"] = _frameTimeMs },
                            ["logs"] = _logs
                        };
                        if (_camera != null) snapResult["camera"] = _camera;
                        if (_audio != null) snapResult["audio"] = _audio;
                        var snapJson = JsonSerializer.Serialize(new Dictionary<string, object?>
                        {
                            ["id"] = id,
                            ["result"] = snapResult
                        });
                        return (snapJson, logCount);
                    case "audio_set_muted":
                        var muted = prms.ValueKind == JsonValueKind.Object && prms.TryGetProperty("muted", out var mVal) && mVal.ValueKind == JsonValueKind.True;
                        OnAudioMute?.Invoke(muted);
                        _audio ??= new Dictionary<string, object?>
                        {
                            ["active_sources"] = Array.Empty<object>(), ["silent"] = muted, ["clipping"] = false, ["muted"] = muted, ["source"] = "sdk"
                        };
                        _audio["muted"] = muted;
                        if (muted) _audio["silent"] = true;
                        return (JsonSerializer.Serialize(new Dictionary<string, object?>
                        {
                            ["id"] = id,
                            ["result"] = new Dictionary<string, object?> { ["muted"] = muted }
                        }), 0);
                    case "clock_op":
                        if (prms.ValueKind == JsonValueKind.Object && prms.TryGetProperty("op", out var opObj) && opObj.ValueKind == JsonValueKind.Object)
                        {
                            var op = opObj.TryGetProperty("op", out var k) && k.ValueKind == JsonValueKind.String ? k.GetString() : null;
                            if (op == "pause") _paused = true;
                            else if (op == "resume") _paused = false;
                            else if (op == "step")
                            {
                                var frames = (uint)Math.Min(uint.MaxValue, Math.Max(1UL, TryU64(opObj, "frames", 1UL)));
                                _pendingSteps = uint.MaxValue - _pendingSteps < frames ? uint.MaxValue : _pendingSteps + frames;
                                _tick += frames;
                            }
                            else if (op == "time_scale")
                            {
                                var sc = TryF32(opObj, "scale", _timeScale);
                                if (float.IsFinite(sc)) _timeScale = sc;
                            }
                        }
                        return (JsonSerializer.Serialize(new Dictionary<string, object?>
                        {
                            ["id"] = id,
                            ["result"] = new Dictionary<string, object?>
                            {
                                ["tick"] = _tick, ["sim_time_secs"] = _simTimeSecs,
                                ["paused"] = _paused, ["time_scale"] = _timeScale
                            }
                        }), 0);
                    case "get_props":
                        var gid = TryU64(prms, "id", 0UL);
                        var found = _entities.Find(e => e.TryGetValue("id", out var v) && v is ulong u && u == gid);
                        var props = found != null && found.TryGetValue("properties", out var p) ? p : new Dictionary<string, object?>();
                        return (JsonSerializer.Serialize(new Dictionary<string, object?> { ["id"] = id, ["result"] = props }), 0);
                    default:
                        return (JsonSerializer.Serialize(new Dictionary<string, object?>
                        {
                            ["id"] = id,
                            ["error"] = new Dictionary<string, object?> { ["code"] = -32601, ["message"] = "method not found" }
                        }), 0);
                }
            }
        }

        public void Dispose()
        {
            _running = false;
            _listener.Stop();
            List<TcpClient> active;
            lock (_gate)
            {
                active = new List<TcpClient>(_clients);
                _clients.Clear();
            }
            foreach (var c in active)
            {
                try { c.Close(); } catch { }
            }
        }
    }
}
