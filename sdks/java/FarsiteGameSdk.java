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
import java.util.List;
import java.util.Locale;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

public final class FarsiteGameSdk implements Closeable {
    @FunctionalInterface
    public interface UiActionListener {
        void onUiAction(long uiId, String op, String value);
    }

    private static final Pattern ID_PATTERN = Pattern.compile("\"id\"\\s*:\\s*(\\d+)");
    private static final Pattern METHOD_PATTERN = Pattern.compile("\"method\"\\s*:\\s*\"([^\"]+)\"");
    private static final Pattern FRAMES_PATTERN = Pattern.compile("\"frames\"\\s*:\\s*(\\d+)");

    private final Object lock = new Object();
    private final String title;
    private final ServerSocket server;
    private volatile boolean running = true;

    private String scene = "Main";
    private long tick = 1;
    private double simTimeSecs = 0.0;
    private boolean paused = false;
    private float timeScale = 1.0f;
    private int pendingSteps = 0;
    private float fps = 60.0f;
    private float frameTimeMs = 16.6f;

    private final List<String> entities = new ArrayList<>();
    private final List<String> uiNodes = new ArrayList<>();
    private final List<String> logs = new ArrayList<>();
    private UiActionListener uiListener;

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
    public boolean isPaused() { synchronized (lock) { return paused; } }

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
            this.uiNodes.clear();
        }
    }

    public void registerEntity(long id, String name, String kind, float x, float y, float z, String propsJson) {
        String props = (propsJson == null || propsJson.isBlank()) ? "{}" : propsJson;
        String json = String.format(
            Locale.ROOT,
            "{\"id\":%d,\"name\":%s,\"kind\":%s,\"path\":%s,\"active\":true,\"in_frustum\":true,\"transform\":{\"position\":{\"x\":%.3f,\"y\":%.3f,\"z\":%.3f}},\"properties\":%s}",
            id, q(name), q(kind), q("/" + name), x, y, z, props
        );
        synchronized (lock) { entities.add(json); }
    }

    public void registerUi(long id, String role, String name, float x, float y, float w, float h, String value, boolean visible, boolean enabled) {
        String states = visible ? (enabled ? "[\"visible\",\"enabled\"]" : "[\"visible\"]") : "[\"offscreen\"]";
        String valField = value == null ? "null" : q(value);
        String json = String.format(
            Locale.ROOT,
            "{\"id\":%d,\"role\":%s,\"name\":%s,\"value\":%s,\"rect\":{\"x\":%.1f,\"y\":%.1f,\"width\":%.1f,\"height\":%.1f},\"states\":%s,\"actions\":[\"click\",\"focus\"]}",
            id, q(role), q(name), valField, x, y, w, h, states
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

    private void serveClient(Socket sock) {
        try (Socket s = sock;
             BufferedReader in = new BufferedReader(new InputStreamReader(s.getInputStream(), StandardCharsets.UTF_8));
             BufferedWriter out = new BufferedWriter(new OutputStreamWriter(s.getOutputStream(), StandardCharsets.UTF_8))) {
            String line;
            while (running && (line = in.readLine()) != null) {
                if (line.isBlank()) continue;
                out.write(dispatch(line));
                out.newLine();
                out.flush();
            }
        } catch (IOException ignored) {
        }
    }

    private String dispatch(String line) {
        long reqId = parseLong(ID_PATTERN, line, 0);
        String method = parseString(METHOD_PATTERN, line, "");
        synchronized (lock) {
            if ("handshake".equals(method)) {
                return String.format(
                    Locale.ROOT,
                    "{\"id\":%d,\"result\":{\"title\":%s,\"pid\":%d,\"capabilities\":{\"lifecycle\":\"sdk\",\"scene\":\"sdk\",\"ui\":\"sdk\",\"input\":\"core_default\",\"renderer\":\"core_default\",\"clock\":\"sdk\",\"telemetry\":\"sdk\",\"single_step\":true}}}",
                    reqId, q(title), ProcessHandle.current().pid()
                );
            }
            if ("snapshot".equals(method)) {
                String logArr = String.join(",", logs);
                logs.clear();
                return String.format(
                    Locale.ROOT,
                    "{\"id\":%d,\"result\":{\"scene\":%s,\"clock\":{\"tick\":%d,\"sim_time_secs\":%.3f,\"paused\":%b,\"time_scale\":%.3f},\"perf\":{\"fps\":%.2f,\"frame_time_ms\":%.2f},\"entities\":[%s],\"ui\":[%s],\"logs\":[%s]}}",
                    reqId, q(scene), tick, simTimeSecs, paused, timeScale, fps, frameTimeMs,
                    String.join(",", entities), String.join(",", uiNodes), logArr
                );
            }
            if ("clock_op".equals(method)) {
                if (line.contains("\"pause\"")) paused = true;
                else if (line.contains("\"resume\"")) paused = false;
                else if (line.contains("\"step\"")) {
                    int frames = (int) Math.max(1, parseLong(FRAMES_PATTERN, line, 1));
                    pendingSteps += frames;
                    tick += frames;
                }
                return String.format(
                    Locale.ROOT,
                    "{\"id\":%d,\"result\":{\"tick\":%d,\"sim_time_secs\":%.3f,\"paused\":%b,\"time_scale\":%.3f}}",
                    reqId, tick, simTimeSecs, paused, timeScale
                );
            }
            if ("ui_action".equals(method) && uiListener != null) {
                long targetId = parseLong(Pattern.compile("\"params\"\\s*:\\s*\\{[^}]*\"id\"\\s*:\\s*(\\d+)"), line, 0);
                uiListener.onUiAction(targetId, "click", null);
            }
            return "{\"id\":" + reqId + ",\"result\":{\"ok\":true}}";
        }
    }

    private static long parseLong(Pattern p, String text, long fallback) {
        Matcher m = p.matcher(text);
        return m.find() ? Long.parseLong(m.group(1)) : fallback;
    }

    private static String parseString(Pattern p, String text, String fallback) {
        Matcher m = p.matcher(text);
        return m.find() ? m.group(1) : fallback;
    }

    private static String q(String s) {
        if (s == null) return "\"\"";
        return "\"" + s.replace("\\", "\\\\").replace("\"", "\\\"").replace("\n", "\\n") + "\"";
    }

    @Override
    public void close() throws IOException {
        running = false;
        server.close();
    }
}
