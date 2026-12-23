// FarsiteGameSdk.java — Engine-agnostic, zero-dependency Java 17+ dev SDK binding for `farsite-game`.
//
// Works with any Java/Kotlin JVM game loop over localhost TCP (`sdk://127.0.0.1:9911`).

import java.io.BufferedReader;
import java.io.BufferedWriter;
import java.io.Closeable;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.OutputStreamWriter;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;

public final class FarsiteGameSdk implements Closeable {
    @FunctionalInterface
    public interface UiActionListener {
        void onUiAction(long uiId, String op, String value);
    }

    @FunctionalInterface
    public interface SetPropListener {
        void onSetProp(long entityId, String key, String valueJson);
    }

    @FunctionalInterface
    public interface InvokeListener {
        String onInvoke(String target, String method, String argsJson);
    }

    @FunctionalInterface
    public interface RaycastListener {
        String onRaycast(float x, float y);
    }

    @FunctionalInterface
    public interface CaptureFrameListener {
        String onCaptureFrame();
    }

    @FunctionalInterface
    public interface SendInputListener {
        void onSendInput(String eventJson);
    }

    @FunctionalInterface
    public interface AudioCaptureListener {
        String onAudioCapture(long durationMs);
    }

    @FunctionalInterface
    public interface AudioMuteListener {
        void onAudioMute(boolean muted);
    }

    @FunctionalInterface
    public interface SetDebugDrawListener {
        void onSetDebugDraw(String mode);
    }

    @FunctionalInterface
    public interface CaptureBuffersListener {
        String onCaptureBuffers(String kindsJson);
    }

    private final Object lock = new Object();
    private final String title;
    private final ServerSocket server;
    private final List<Socket> activeClients = new ArrayList<>();
    private volatile boolean running = true;

    private static final int MAX_LINE_CHARS = 4 * 1024 * 1024;

    private record DispatchResult(String json, int drainLogs) {}

    private String scene = "Main";
    private long tick = 1;
    private double simTimeSecs = 0.0;
    private boolean paused = false;
    private float timeScale = 1.0f;
    private long pendingSteps = 0;
    private float fps = 60.0f;
    private float frameTimeMs = 16.6f;
    private String cameraJson = null;
    private String language = "java";
    private String framework = null;
    private String uiMiddleware = null;
    private final Map<String, String> hints = new LinkedHashMap<>();
    private volatile AudioMuteListener audioMuteListener = null;

    public void setMetadata(String language, String framework, String ui) {
        synchronized (lock) {
            if (language != null && !language.isEmpty()) this.language = language;
            if (framework != null && !framework.isEmpty()) this.framework = framework;
            if (ui != null && !ui.isEmpty()) this.uiMiddleware = ui;
        }
    }

    public void setHint(String capability, String hint) {
        if (capability == null || capability.isEmpty() || hint == null || hint.isEmpty()) return;
        synchronized (lock) { hints.put(capability, hint); }
    }

    public void setAudioMuteListener(AudioMuteListener listener) {
        this.audioMuteListener = listener;
    }

    public double effectiveDt(double rawDt) {
        synchronized (lock) {
            if (paused) {
                if (pendingSteps > 0) { pendingSteps--; return rawDt; }
                return 0.0;
            }
            return rawDt * timeScale;
        }
    }
    private String audioJson = null;

    private final List<String> entities = new ArrayList<>();
    private final Map<Long, String> entityProps = new HashMap<>();
    private final List<String> uiNodes = new ArrayList<>();
    private final List<String> logs = new ArrayList<>();
    private UiActionListener uiListener;
    private SetPropListener setPropListener;
    private InvokeListener invokeListener;
    private RaycastListener raycastListener;
    private CaptureFrameListener captureFrameListener;
    private SendInputListener sendInputListener;
    private AudioCaptureListener audioCaptureListener;
    private SetDebugDrawListener setDebugDrawListener;
    private CaptureBuffersListener captureBuffersListener;

    public FarsiteGameSdk(String title, int port) throws IOException {
        this.title = title != null ? title : "JavaGame";
        this.server = new ServerSocket(port, 8, InetAddress.getLoopbackAddress());
        Thread acceptThread = new Thread(this::acceptLoop, "FarsiteGameSdk");
        acceptThread.setDaemon(true);
        acceptThread.start();
    }

    public int getPort() { return server.getLocalPort(); }
    public String getEndpoint() { return "sdk://127.0.0.1:" + getPort(); }
    public void setUiActionListener(UiActionListener listener) { synchronized (lock) { this.uiListener = listener; } }
    public void setSetPropListener(SetPropListener listener) { synchronized (lock) { this.setPropListener = listener; } }
    public void setInvokeListener(InvokeListener listener) { synchronized (lock) { this.invokeListener = listener; } }
    public void setRaycastListener(RaycastListener listener) { synchronized (lock) { this.raycastListener = listener; } }
    public void setCaptureFrameListener(CaptureFrameListener listener) { synchronized (lock) { this.captureFrameListener = listener; } }
    public void setSendInputListener(SendInputListener listener) { synchronized (lock) { this.sendInputListener = listener; } }
    public void setAudioCaptureListener(AudioCaptureListener listener) { synchronized (lock) { this.audioCaptureListener = listener; } }
    public void setSetDebugDrawListener(SetDebugDrawListener listener) { synchronized (lock) { this.setDebugDrawListener = listener; } }
    public void setCaptureBuffersListener(CaptureBuffersListener listener) { synchronized (lock) { this.captureBuffersListener = listener; } }
    public boolean isPaused() { synchronized (lock) { return paused; } }
    public float getTimeScale() { synchronized (lock) { return timeScale; } }

    public boolean consumeStep() {
        synchronized (lock) {
            if (pendingSteps <= 0) return false;
            pendingSteps--;
            return true;
        }
    }

    public void beginFrame(String scene, long tick, double simTimeSecs) {
        synchronized (lock) {
            this.scene = scene;
            this.tick = tick;
            this.simTimeSecs = simTimeSecs;
            this.entities.clear();
            this.entityProps.clear();
            this.uiNodes.clear();
        }
    }

    public void registerEntity(long id, String name, String kind, float x, float y, float z, String propsJson) {
        String props = (propsJson == null || propsJson.isBlank()) ? "{}" : propsJson;
        String json = String.format(
            Locale.ROOT,
            "{\"id\":%s,\"name\":%s,\"kind\":%s,\"path\":%s,\"active\":true,\"in_frustum\":true,\"transform\":{\"position\":{\"x\":%.3f,\"y\":%.3f,\"z\":%.3f}},\"properties\":%s}",
            Long.toUnsignedString(id), q(name), q(kind), q("/" + name), x, y, z, props
        );
        synchronized (lock) {
            entities.add(json);
            entityProps.put(id, props);
        }
    }

    public void registerUi(long id, String role, String name, float x, float y, float w, float h, String value, boolean visible, boolean enabled) {
        String states = visible ? (enabled ? "[\"visible\",\"enabled\"]" : "[\"visible\"]") : "[\"offscreen\"]";
        String valField = value == null ? "null" : q(value);
        String json = String.format(
            Locale.ROOT,
            "{\"id\":%s,\"role\":%s,\"name\":%s,\"value\":%s,\"rect\":{\"x\":%.1f,\"y\":%.1f,\"width\":%.1f,\"height\":%.1f},\"states\":%s,\"actions\":[\"click\",\"focus\",\"set_value\"]}",
            Long.toUnsignedString(id), q(role), q(name), valField, x, y, w, h, states
        );
        synchronized (lock) { uiNodes.add(json); }
    }

    public void log(String level, String message) {
        synchronized (lock) {
            logs.add("{\"level\":" + q(level) + ",\"message\":" + q(message) + "}");
        }
    }

    public void setPerf(float fps, float frameTimeMs) {
        synchronized (lock) { this.fps = fps; this.frameTimeMs = frameTimeMs; }
    }

    public void setCamera(String cameraJson) {
        synchronized (lock) { this.cameraJson = (cameraJson == null || cameraJson.isBlank()) ? null : cameraJson; }
    }

    public void setAudio(String audioJson) {
        synchronized (lock) { this.audioJson = (audioJson == null || audioJson.isBlank()) ? null : audioJson; }
    }

    private void acceptLoop() {
        while (running) {
            try {
                Socket sock = server.accept();
                Thread t = new Thread(() -> serveClient(sock), "FarsiteGameSdkClient");
                t.setDaemon(true);
                t.start();
            } catch (IOException ignored) {
                break;
            }
        }
    }

    private static String readBoundedLine(BufferedReader in) throws IOException {
        StringBuilder sb = new StringBuilder(256);
        while (true) {
            int ch = in.read();
            if (ch == -1) return sb.length() > 0 ? sb.toString() : null;
            if (ch == '\n') return sb.toString();
            if (ch == '\r') continue;
            if (sb.length() >= MAX_LINE_CHARS) {
                throw new IOException("RPC line exceeded 4 MiB limit");
            }
            sb.append((char) ch);
        }
    }

    private void serveClient(Socket sock) {
        synchronized (lock) { activeClients.add(sock); }
        try (Socket s = sock;
             BufferedReader in = new BufferedReader(new InputStreamReader(s.getInputStream(), StandardCharsets.UTF_8));
             BufferedWriter out = new BufferedWriter(new OutputStreamWriter(s.getOutputStream(), StandardCharsets.UTF_8))) {
            String line;
            while (running && (line = readBoundedLine(in)) != null) {
                if (line.isBlank()) continue;
                DispatchResult res;
                try {
                    res = dispatch(line);
                } catch (Exception ex) {
                    res = new DispatchResult("{\"id\":0,\"error\":{\"code\":-32700,\"message\":" + q(ex.getMessage()) + "}}", 0);
                }
                out.write(res.json());
                out.newLine();
                out.flush();
                if (res.drainLogs() > 0) {
                    synchronized (lock) {
                        int count = Math.min(res.drainLogs(), logs.size());
                        if (count > 0) logs.subList(0, count).clear();
                    }
                }
            }
        } catch (IOException ignored) {
        } finally {
            synchronized (lock) { activeClients.remove(sock); }
        }
    }

    private DispatchResult dispatch(String line) {
        long reqId = parseUnsignedLong(extractTopFieldRaw(line, "id"), 0L);
        String reqIdStr = Long.toUnsignedString(reqId);
        String method = parseJsonString(extractTopFieldRaw(line, "method"), "");
        String params = extractTopFieldRaw(line, "params");
        if (params == null || !params.startsWith("{")) params = "{}";

        // Callback-bearing methods run listeners outside `lock` to avoid deadlocks.
        if ("ui_action".equals(method)) {
            long targetId = parseUnsignedLong(extractTopFieldRaw(params, "id"), 0L);
            String opObj = extractTopFieldRaw(params, "op");
            String opName = opObj != null ? parseJsonString(extractTopFieldRaw(opObj, "op"), "click") : "click";
            String val = opObj != null ? parseJsonString(extractTopFieldRaw(opObj, "value"), null) : null;
            UiActionListener listener;
            synchronized (lock) { listener = this.uiListener; }
            if (listener != null) listener.onUiAction(targetId, opName, val);
            return new DispatchResult("{\"id\":" + reqIdStr + ",\"result\":{\"ok\":true}}", 0);
        }
        if ("set_prop".equals(method)) {
            long eid = parseUnsignedLong(extractTopFieldRaw(params, "id"), 0L);
            String key = parseJsonString(extractTopFieldRaw(params, "key"), "");
            String rawVal = extractTopFieldRaw(params, "value");
            SetPropListener listener;
            synchronized (lock) { listener = this.setPropListener; }
            if (listener != null) listener.onSetProp(eid, key, rawVal != null ? rawVal : "null");
            return new DispatchResult("{\"id\":" + reqIdStr + ",\"result\":{\"ok\":true}}", 0);
        }
        if ("invoke".equals(method)) {
            String target = parseJsonString(extractTopFieldRaw(params, "target"), "");
            String invMethod = parseJsonString(extractTopFieldRaw(params, "method"), "");
            String argsRaw = extractTopFieldRaw(params, "args");
            if (argsRaw == null) argsRaw = "[]";
            InvokeListener listener;
            synchronized (lock) { listener = this.invokeListener; }
            String out = listener != null
                ? listener.onInvoke(target, invMethod, argsRaw)
                : "{\"invoked\":" + q(invMethod) + ",\"target\":" + q(target) + ",\"args\":" + argsRaw + "}";
            if (out == null || out.isBlank()) out = "null";
            return new DispatchResult("{\"id\":" + reqIdStr + ",\"result\":" + out + "}", 0);
        }
        if ("raycast".equals(method)) {
            float x = finiteF(parseFloat(extractTopFieldRaw(params, "x"), 0f), 0f);
            float y = finiteF(parseFloat(extractTopFieldRaw(params, "y"), 0f), 0f);
            RaycastListener listener;
            synchronized (lock) { listener = this.raycastListener; }
            String hits = listener != null ? listener.onRaycast(x, y) : "[]";
            if (hits == null || hits.isBlank()) hits = "[]";
            return new DispatchResult("{\"id\":" + reqIdStr + ",\"result\":" + hits + "}", 0);
        }
        if ("capture_frame".equals(method)) {
            CaptureFrameListener listener;
            synchronized (lock) { listener = this.captureFrameListener; }
            if (listener != null) {
                String payload = listener.onCaptureFrame();
                if (payload != null && !payload.isBlank()) {
                    return new DispatchResult("{\"id\":" + reqIdStr + ",\"result\":" + payload + "}", 0);
                }
            }
            return new DispatchResult("{\"id\":" + reqIdStr + ",\"error\":{\"code\":-32000,\"message\":\"capture_frame unsupported\"}}", 0);
        }
        if ("send_input".equals(method)) {
            String evRaw = extractTopFieldRaw(params, "event");
            if (evRaw == null) evRaw = "{}";
            SendInputListener listener;
            synchronized (lock) { listener = this.sendInputListener; }
            if (listener == null) {
                return new DispatchResult("{\"id\":" + reqIdStr + ",\"error\":{\"code\":-32601,\"message\":\"method not found\"}}", 0);
            }
            listener.onSendInput(evRaw);
            return new DispatchResult("{\"id\":" + reqIdStr + ",\"result\":{\"ok\":true}}", 0);
        }
        if ("audio_capture".equals(method)) {
            long dur = 500;
            String durRaw = extractTopFieldRaw(params, "duration_ms");
            if (durRaw != null) {
                try { dur = Long.parseLong(durRaw.trim()); } catch (NumberFormatException ignored) {}
            }
            AudioCaptureListener listener;
            synchronized (lock) { listener = this.audioCaptureListener; }
            if (listener != null) {
                String payload = listener.onAudioCapture(dur);
                if (payload != null && !payload.isBlank()) {
                    return new DispatchResult("{\"id\":" + reqIdStr + ",\"result\":" + payload + "}", 0);
                }
            }
            return new DispatchResult("{\"id\":" + reqIdStr + ",\"error\":{\"code\":-32601,\"message\":\"method not found\"}}", 0);
        }
        if ("set_debug_draw".equals(method)) {
            String mode = parseJsonString(extractTopFieldRaw(params, "mode"), "normal");
            SetDebugDrawListener listener;
            synchronized (lock) { listener = this.setDebugDrawListener; }
            if (listener == null) {
                return new DispatchResult("{\"id\":" + reqIdStr + ",\"error\":{\"code\":-32601,\"message\":\"method not found\"}}", 0);
            }
            listener.onSetDebugDraw(mode);
            return new DispatchResult("{\"id\":" + reqIdStr + ",\"result\":{\"ok\":true}}", 0);
        }
        if ("capture_buffers".equals(method)) {
            String kindsRaw = extractTopFieldRaw(params, "kinds");
            if (kindsRaw == null) kindsRaw = "[]";
            CaptureBuffersListener listener;
            synchronized (lock) { listener = this.captureBuffersListener; }
            if (listener != null) {
                String payload = listener.onCaptureBuffers(kindsRaw);
                if (payload != null && !payload.isBlank()) {
                    return new DispatchResult("{\"id\":" + reqIdStr + ",\"result\":" + payload + "}", 0);
                }
            }
            return new DispatchResult("{\"id\":" + reqIdStr + ",\"error\":{\"code\":-32601,\"message\":\"method not found\"}}", 0);
        }

        synchronized (lock) {
            if ("handshake".equals(method)) {
                String inp = sendInputListener != null ? "sdk" : "core_default";
                String ren = captureFrameListener != null ? "sdk" : "core_default";
                boolean deep = captureBuffersListener != null;
                StringBuilder meta = new StringBuilder();
                meta.append(",\"language\":").append(q(language));
                if (framework != null && !framework.isEmpty()) meta.append(",\"framework\":").append(q(framework));
                if (uiMiddleware != null && !uiMiddleware.isEmpty()) meta.append(",\"ui\":").append(q(uiMiddleware));
                if (!hints.isEmpty()) {
                    meta.append(",\"hints\":{");
                    int idx = 0;
                    for (Map.Entry<String, String> e : hints.entrySet()) {
                        if (idx++ > 0) meta.append(',');
                        meta.append(q(e.getKey())).append(':').append(q(e.getValue()));
                    }
                    meta.append('}');
                }
                return new DispatchResult(String.format(
                    Locale.ROOT,
                    "{\"id\":%s,\"result\":{\"title\":%s,\"pid\":%d%s,\"capabilities\":{\"lifecycle\":\"sdk\",\"scene\":\"sdk\",\"ui\":\"sdk\",\"input\":%s,\"renderer\":%s,\"clock\":\"sdk\",\"telemetry\":\"sdk\",\"deep_buffers\":%b,\"invoke\":true,\"single_step\":true}}}",
                    reqIdStr, q(title), ProcessHandle.current().pid(), meta.toString(), q(inp), q(ren), deep
                ), 0);
            }
            if ("snapshot".equals(method)) {
                int logCount = logs.size();
                String logArr = String.join(",", logs);
                String camField = cameraJson != null ? ",\"camera\":" + cameraJson : "";
                String audioField = audioJson != null ? ",\"audio\":" + audioJson : "";
                String json = String.format(
                    Locale.ROOT,
                    "{\"id\":%s,\"result\":{\"scene\":%s,\"clock\":{\"tick\":%s,\"sim_time_secs\":%.3f,\"paused\":%b,\"time_scale\":%.3f},\"perf\":{\"fps\":%.2f,\"frame_time_ms\":%.2f},\"entities\":[%s],\"ui\":[%s],\"logs\":[%s]%s%s}}",
                    reqIdStr, q(scene), Long.toUnsignedString(tick), finiteD(simTimeSecs, 0.0), paused, finiteF(timeScale, 1.0f),
                    finiteF(fps, 60.0f), finiteF(frameTimeMs, 16.6f),
                    String.join(",", entities), String.join(",", uiNodes), logArr, camField, audioField
                );
                return new DispatchResult(json, logCount);
            }
            if ("audio_set_muted".equals(method)) {
                boolean muted = "true".equals(extractTopFieldRaw(params, "muted"));
                AudioMuteListener ml = this.audioMuteListener;
                if (ml != null) ml.onAudioMute(muted);
                this.audioJson = String.format(
                    Locale.ROOT,
                    "{\"active_sources\":[],\"silent\":%b,\"clipping\":false,\"muted\":%b,\"source\":\"sdk\"}",
                    muted, muted
                );
                return new DispatchResult("{\"id\":" + reqIdStr + ",\"result\":{\"muted\":" + muted + "}}", 0);
            }
            if ("get_props".equals(method)) {
                long eid = parseUnsignedLong(extractTopFieldRaw(params, "id"), 0L);
                String props = entityProps.getOrDefault(eid, "{}");
                return new DispatchResult("{\"id\":" + reqIdStr + ",\"result\":" + props + "}", 0);
            }
            if ("clock_op".equals(method)) {
                String opObj = extractTopFieldRaw(params, "op");
                String opName = opObj != null ? parseJsonString(extractTopFieldRaw(opObj, "op"), "") : "";
                if ("pause".equals(opName)) paused = true;
                else if ("resume".equals(opName)) paused = false;
                else if ("step".equals(opName)) {
                    long rawFrames = parseUnsignedLong(extractTopFieldRaw(opObj, "frames"), 1L);
                    long frames;
                    if (rawFrames == 0L) frames = 1L;
                    else if (Long.compareUnsigned(rawFrames, 0xFFFF_FFFFL) > 0) frames = 0xFFFF_FFFFL;
                    else frames = rawFrames;
                    pendingSteps = Long.MAX_VALUE - pendingSteps < frames ? Long.MAX_VALUE : pendingSteps + frames;
                    tick += frames;
                } else if ("time_scale".equals(opName)) {
                    float sc = parseFloat(extractTopFieldRaw(opObj, "scale"), timeScale);
                    if (Float.isFinite(sc)) timeScale = sc;
                }
                return new DispatchResult(String.format(
                    Locale.ROOT,
                    "{\"id\":%s,\"result\":{\"tick\":%s,\"sim_time_secs\":%.3f,\"paused\":%b,\"time_scale\":%.3f}}",
                    reqIdStr, Long.toUnsignedString(tick), finiteD(simTimeSecs, 0.0), paused, finiteF(timeScale, 1.0f)
                ), 0);
            }
            return new DispatchResult("{\"id\":" + reqIdStr + ",\"error\":{\"code\":-32601,\"message\":\"method not found\"}}", 0);
        }
    }

    /** Extract the raw JSON value of `targetKey` at depth 1 of JSON object `json` (never matches nested keys). */
    private static String extractTopFieldRaw(String json, String targetKey) {
        if (json == null || targetKey == null) return null;
        int n = json.length();
        int i = 0;
        while (i < n && json.charAt(i) != '{') i++;
        if (i >= n) return null;
        i++;
        while (i < n) {
            while (i < n && (Character.isWhitespace(json.charAt(i)) || json.charAt(i) == ',')) i++;
            if (i >= n || json.charAt(i) == '}') return null;
            if (json.charAt(i) != '"') return null;
            int kStart = i + 1;
            int kEnd = skipJsonString(json, i) - 1;
            if (kEnd < kStart) return null;
            String key = unescapeJson(json.substring(kStart, kEnd));
            i = kEnd + 1;
            while (i < n && Character.isWhitespace(json.charAt(i))) i++;
            if (i >= n || json.charAt(i) != ':') return null;
            i++;
            while (i < n && Character.isWhitespace(json.charAt(i))) i++;
            int vStart = i;
            int vEnd = skipJsonValue(json, vStart);
            if (targetKey.equals(key)) {
                return json.substring(vStart, vEnd).trim();
            }
            i = vEnd;
        }
        return null;
    }

    private static int skipJsonString(String s, int quotePos) {
        int i = quotePos + 1;
        while (i < s.length()) {
            char c = s.charAt(i);
            if (c == '\\' && i + 1 < s.length()) { i += 2; continue; }
            if (c == '"') return i + 1;
            i++;
        }
        return s.length();
    }

    private static int skipJsonValue(String s, int start) {
        int n = s.length();
        if (start >= n) return n;
        char first = s.charAt(start);
        if (first == '"') return skipJsonString(s, start);
        if (first == '{' || first == '[') {
            int depth = 0;
            int i = start;
            while (i < n) {
                char c = s.charAt(i);
                if (c == '"') { i = skipJsonString(s, i); continue; }
                if (c == '{' || c == '[') depth++;
                else if (c == '}' || c == ']') {
                    depth--;
                    if (depth == 0) return i + 1;
                }
                i++;
            }
            return n;
        }
        int i = start;
        while (i < n) {
            char c = s.charAt(i);
            if (c == ',' || c == '}' || c == ']') break;
            i++;
        }
        return i;
    }

    private static String parseJsonString(String raw, String fallback) {
        if (raw == null || raw.length() < 2 || raw.charAt(0) != '"' || raw.charAt(raw.length() - 1) != '"') {
            return fallback;
        }
        return unescapeJson(raw.substring(1, raw.length() - 1));
    }

    private static String unescapeJson(String s) {
        StringBuilder sb = new StringBuilder(s.length());
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            if (c == '\\' && i + 1 < s.length()) {
                char nxt = s.charAt(++i);
                switch (nxt) {
                    case 'n' -> sb.append('\n');
                    case 'r' -> sb.append('\r');
                    case 't' -> sb.append('\t');
                    case 'b' -> sb.append('\b');
                    case 'f' -> sb.append('\f');
                    case '"' -> sb.append('"');
                    case '\\' -> sb.append('\\');
                    case '/' -> sb.append('/');
                    case 'u' -> {
                        if (i + 4 < s.length()) {
                            try {
                                int cp = Integer.parseInt(s.substring(i + 1, i + 5), 16);
                                sb.append((char) cp);
                                i += 4;
                            } catch (NumberFormatException ignored) {
                                sb.append('u');
                            }
                        } else {
                            sb.append('u');
                        }
                    }
                    default -> sb.append(nxt);
                }
            } else {
                sb.append(c);
            }
        }
        return sb.toString();
    }

    private static float finiteF(float v, float fallback) {
        return Float.isFinite(v) ? v : fallback;
    }

    private static double finiteD(double v, double fallback) {
        return Double.isFinite(v) ? v : fallback;
    }

    private static long parseUnsignedLong(String raw, long fallback) {
        if (raw == null || raw.isEmpty() || raw.charAt(0) == '-') return fallback;
        try { return Long.parseUnsignedLong(raw); } catch (NumberFormatException e) { return fallback; }
    }

    private static float parseFloat(String raw, float fallback) {
        if (raw == null || raw.isEmpty()) return fallback;
        try { return Float.parseFloat(raw); } catch (NumberFormatException e) { return fallback; }
    }

    private static String q(String s) {
        if (s == null) return "\"\"";
        StringBuilder sb = new StringBuilder(s.length() + 4);
        sb.append('"');
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            if (c == '\\') sb.append("\\\\");
            else if (c == '"') sb.append("\\\"");
            else if (c == '\n') sb.append("\\n");
            else if (c == '\r') sb.append("\\r");
            else if (c == '\t') sb.append("\\t");
            else if (c >= 0x20) sb.append(c);
        }
        sb.append('"');
        return sb.toString();
    }

    @Override
    public void close() throws IOException {
        running = false;
        server.close();
        List<Socket> copy;
        synchronized (lock) {
            copy = new ArrayList<>(activeClients);
            activeClients.clear();
        }
        for (Socket s : copy) {
            try { s.close(); } catch (IOException ignored) {}
        }
    }
}
