package org.mayphus.node;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.Service;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.ServiceInfo;
import android.os.BatteryManager;
import android.os.Build;
import android.os.IBinder;
import android.os.PowerManager;
import android.util.Log;
import java.io.BufferedReader;
import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.HttpURLConnection;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.util.ArrayDeque;
import java.util.HashMap;
import java.util.Map;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicReference;
import org.json.JSONArray;
import org.json.JSONObject;

public final class MayphusVoiceService extends Service {
    public static final String ACTION_STAGE_EMPTY = "org.mayphus.node.STAGE_EMPTY";
    public static final String ACTION_VOICE_STATE = "org.mayphus.node.VOICE_STATE";
    public static final String EXTRA_STATE = "state";

    private static final String TAG = "MayphusNode";
    private static final String CHANNEL_ID = "mayphus_headless";
    private static final int NOTIF_ID = 1001;
    private static final int TCP_BUTTON_PORT = 9140;
    private static final int UDP_LED_PORT = 9141;
    private static final long VOICE_IDLE_TIMEOUT_MS = 12_000L;

    private final ExecutorService executor = Executors.newCachedThreadPool();
    private final Object voiceLock = new Object();
    private final Object screenWlLock = new Object();
    private final AtomicBoolean meshReconnectScheduled = new AtomicBoolean(false);
    private final Object smsAgentLock = new Object();
    private final ArrayDeque<Long> smsAgentTimestamps = new ArrayDeque<>();
    private final FlavorBridge flavor = new FlavorBridge();
    private AudioEngine audio;

    private volatile boolean running = false;
    private volatile boolean localCoreStarted = false;
    private volatile boolean userUnlockedReceiverRegistered = false;
    private volatile String baseUrl = ConfigStore.DEFAULT_BASE_URL;
    private volatile String token = "";
    private volatile String nodeId = FlavorBridge.defaultNodeId();
    private volatile String geminiApiKey = "";
    private volatile String llmApiKey = "";
    private volatile String amapKey = "";
    private volatile String phoneWhitelist = "";
    private volatile String currentLedState = "idle";
    private String lastSmsAgentKey = "";
    private long lastSmsAgentAtMs = 0L;

    private PowerManager.WakeLock wakeLock;
    private PowerManager.WakeLock screenWakeLock;
    private volatile boolean phoneCallActive = false;
    private volatile boolean callVoiceMode = false;
    private ServerSocket tcpServer;
    private SimpleWebSocket meshWs;
    private volatile long meshBackoffMs = 3_000L;

    private volatile SimpleWebSocket voiceWs;
    private volatile boolean voiceSpeaking = false;
    private volatile boolean voiceEndSessionPending = false;
    private volatile long voiceLastActivityMs = 0L;

    private final android.content.BroadcastReceiver stageEmptyReceiver =
            new android.content.BroadcastReceiver() {
                @Override
                public void onReceive(android.content.Context context, Intent intent) {
                    if (intent == null || !ACTION_STAGE_EMPTY.equals(intent.getAction())) {
                        return;
                    }
                    releaseScreenWakeLock();
                    syncLocationModeWithTrip();
                }
            };

    private final android.content.BroadcastReceiver userUnlockedReceiver =
            new android.content.BroadcastReceiver() {
                @Override
                public void onReceive(android.content.Context context, Intent intent) {
                    if (intent == null || !Intent.ACTION_USER_UNLOCKED.equals(intent.getAction())) {
                        return;
                    }
                    ensureLocalCoreStarted(true);
                }
            };

    @Override
    public void onCreate() {
        super.onCreate();
        running = true;
        loadConfig();
        createNotificationChannel();
        startAsForeground(false);

        if (FlavorBridge.keepIdleWakeLock()) {
            PowerManager pm = getSystemService(PowerManager.class);
            if (pm != null) {
                wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "mayphus:headless");
                wakeLock.setReferenceCounted(false);
                wakeLock.acquire();
            }
        }

        if (FlavorBridge.isAppliance()) {
            startTcpButtonListener();
        }
        startHeartbeatLoop();
        startVoiceWatchdogLoop();
        ensureLocalCoreStarted(false);
        if (!localCoreStarted) {
            registerUserUnlockedReceiver();
        }
        flavor.start(
                this,
                localCoreStarted,
                card -> dispatchShowCard(card, true),
                cue -> executor.execute(() -> speakTts(cue)),
                () -> localCoreStarted,
                this::handlePhoneCallState);
        audio = new AudioEngine(this, executor, 70);
        registerStageEmptyReceiver();
        if (FlavorBridge.forceInitialVolume()) {
            audio.applySpeakerVolume(audio.getTargetVolumePct(), true);
        }
        connectMesh();
        sendLed("idle");
        Log.i(TAG, "Service started (flavor=" + FlavorBridge.displayName() + " nodeId=" + nodeId + " baseUrl=" + baseUrl + ")");
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (!localCoreStarted && ConfigStore.isUserUnlocked(this)) {
            ensureLocalCoreStarted(true);
        }
        if (intent != null) {
            String action = intent.getStringExtra("action");
            if ("toggle_voice".equals(action)) {
                executor.execute(this::toggleVoiceSession);
            } else if ("broadcast_state".equals(action)) {
                broadcastVoiceState(currentLedState);
            } else if ("led".equals(action)) {
                String state = intent.getStringExtra("state");
                if (state != null && !state.isEmpty()) sendLed(state);
            } else if ("incoming_sms".equals(action)) {
                final String sender = intent.getStringExtra("sender");
                final String body = intent.getStringExtra("body");
                final long ts = intent.getLongExtra("timestamp", System.currentTimeMillis());
                handleIncomingSms(sender, body, ts);
            } else if ("call_active".equals(action)) {
                final String number = intent.getStringExtra("number");
                final String direction = intent.getStringExtra("direction");
                final String purpose = intent.getStringExtra("purpose");
                executor.execute(() -> startCallVoiceSession(number, direction, purpose));
            } else if ("call_ended".equals(action)) {
                if (callVoiceMode) {
                    stopVoiceSession();
                }
            }
        }
        return START_STICKY;
    }

    @Override
    public void onDestroy() {
        running = false;
        try {
            unregisterReceiver(stageEmptyReceiver);
        } catch (Throwable ignored) {
        }
        unregisterUserUnlockedReceiver();
        stopVoiceSession();
        if (meshWs != null) {
            meshWs.close();
            meshWs = null;
        }
        NativeCore.setToolHandler(null);
        if (tcpServer != null) {
            try {
                tcpServer.close();
            } catch (Throwable ignored) {
            }
        }
        flavor.stop();
        releaseScreenWakeLock();
        if (wakeLock != null && wakeLock.isHeld()) {
            wakeLock.release();
        }
        sendLed("idle");
        executor.shutdownNow();
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    private void startAsForeground(boolean withMic) {
        Notification notif = new Notification.Builder(this, CHANNEL_ID)
                .setContentTitle("Mayphus")
                .setContentText(FlavorBridge.notificationText())
                .setSmallIcon(android.R.drawable.ic_btn_speak_now)
                .setOngoing(true)
                .build();
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            int fgsType = ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK;
            if (withMic && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
                    && checkSelfPermission(android.Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
                fgsType |= ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE;
            }
            if (FlavorBridge.allowCameraFgs()
                    && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
                    && checkSelfPermission(android.Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) {
                fgsType |= ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA;
            }
            try {
                startForeground(NOTIF_ID, notif, fgsType);
            } catch (SecurityException se) {
                Log.w(TAG, "FGS mic type fallback to mediaPlayback: " + se.getMessage());
                startForeground(NOTIF_ID, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK);
            }
        } else {
            startForeground(NOTIF_ID, notif);
        }
    }

    private void createNotificationChannel() {
        NotificationManager nm = getSystemService(NotificationManager.class);
        if (nm != null) {
            NotificationChannel ch = new NotificationChannel(
                    CHANNEL_ID, "Mayphus", NotificationManager.IMPORTANCE_MIN);
            ch.setShowBadge(false);
            ch.setSound(null, null);
            nm.createNotificationChannel(ch);
        }
    }

    private void syncLocationModeWithTrip() {
        flavor.syncLocationModeWithTrip();
    }

    private void loadConfig() {
        ConfigStore cfg = ConfigStore.load(this, FlavorBridge.defaultNodeId());
        baseUrl = cfg.baseUrl;
        token = cfg.token;
        nodeId = cfg.nodeId;
        geminiApiKey = cfg.geminiApiKey;
        llmApiKey = cfg.llmApiKey;
        amapKey = cfg.amapKey;
        phoneWhitelist = cfg.phoneWhitelist;
        flavor.configureWhitelist(phoneWhitelist);
    }

    private boolean isLoopbackBaseUrl(String url) {
        if (url == null) return true;
        String u = url.trim().toLowerCase();
        return u.isEmpty() || u.contains("127.0.0.1:9123") || u.contains("localhost:9123");
    }

    private void broadcastVoiceState(String state) {
        Intent b = new Intent(ACTION_VOICE_STATE);
        b.setPackage(getPackageName());
        b.putExtra(EXTRA_STATE, state);
        sendBroadcast(b);
    }

    private void sendLed(String state) {
        currentLedState = state;
        broadcastVoiceState(state);
        if (!FlavorBridge.isAppliance()) {
            return;
        }
        executor.execute(() -> {
            try (DatagramSocket ds = new DatagramSocket()) {
                byte[] data = state.getBytes(StandardCharsets.UTF_8);
                InetAddress lo = InetAddress.getByAddress(new byte[]{127, 0, 0, 1});
                DatagramPacket pkt = new DatagramPacket(data, data.length, lo, UDP_LED_PORT);
                ds.send(pkt);
            } catch (Throwable err) {
                Log.w(TAG, "sendLed(" + state + ") failed: " + err.getMessage());
            }
        });
    }

    private void startTcpButtonListener() {
        Thread t = new Thread(() -> {
            try {
                InetAddress lo = InetAddress.getByAddress(new byte[]{127, 0, 0, 1});
                tcpServer = new ServerSocket(TCP_BUTTON_PORT, 8, lo);
                while (running) {
                    Socket client = tcpServer.accept();
                    executor.execute(() -> handleTcpClient(client));
                }
            } catch (Throwable err) {
                if (running) Log.w(TAG, "TCP button listener ended: " + err.getMessage());
            }
        }, "mayphus-btn-tcp");
        t.setDaemon(true);
        t.start();
    }

    private void handleTcpClient(Socket client) {
        try (Socket s = client;
             BufferedReader br = new BufferedReader(
                     new InputStreamReader(s.getInputStream(), StandardCharsets.UTF_8))) {
            String line = br.readLine();
            if (line != null && "toggle".equals(line.trim())) {
                toggleVoiceSession();
            }
        } catch (Throwable ignored) {
        }
    }

    private void startHeartbeatLoop() {
        Thread t = new Thread(() -> {
            while (running) {
                try {
                    Thread.sleep(30_000L);
                    SimpleWebSocket ws = meshWs;
                    if (ws != null && ws.isOpen()) {
                        JSONObject hb = new JSONObject();
                        hb.put("type", "node.heartbeat");
                        hb.put("nodeId", nodeId);
                        ws.sendText(hb.toString());
                    }
                } catch (InterruptedException ie) {
                    break;
                } catch (Throwable ignored) {
                }
            }
        }, "mayphus-hb");
        t.setDaemon(true);
        t.start();
    }

    private void startVoiceWatchdogLoop() {
        Thread t = new Thread(() -> {
            while (running) {
                try {
                    Thread.sleep(3_000L);
                    SimpleWebSocket vw = voiceWs;
                    if (vw != null && !voiceSpeaking
                            && System.currentTimeMillis() - voiceLastActivityMs > VOICE_IDLE_TIMEOUT_MS) {
                        Log.i(TAG, "Voice session idle timeout; returning to idle");
                        stopVoiceSession();
                    }
                } catch (InterruptedException ie) {
                    break;
                } catch (Throwable ignored) {
                }
            }
        }, "mayphus-wd");
        t.setDaemon(true);
        t.start();
    }

    private String primaryBaseUrl() {
        String s = baseUrl == null ? "" : baseUrl.trim();
        int pipe = s.indexOf('|');
        if (pipe > 0) {
            s = s.substring(0, pipe).trim();
        }
        return s.replaceAll("/+$", "");
    }

    private URI toWsUri(String path) throws Exception {
        String base = primaryBaseUrl();
        String wsBase = base.startsWith("https://")
                ? "wss://" + base.substring("https://".length())
                : base.startsWith("http://")
                    ? "ws://" + base.substring("http://".length())
                    : base;
        return URI.create(wsBase + path);
    }

    private Map<String, String> authHeaders() {
        Map<String, String> headers = new HashMap<>();
        if (!token.isEmpty()) {
            headers.put("Authorization", "Bearer " + token);
        }
        return headers;
    }

    private void connectMesh() {
        if (!running) return;
        meshReconnectScheduled.set(false);
        SimpleWebSocket old = meshWs;
        if (old != null) {
            meshWs = null;
            old.close();
        }
        if (localCoreStarted) {
            // Embedded Rust core owns the single mesh identity and dispatches tools via JNI.
            return;
        }
        loadConfig();
        try {
            URI uri = toWsUri("/mesh/ws");
            SimpleWebSocket ws = new SimpleWebSocket(uri, authHeaders(), new SimpleWebSocket.Listener() {
                @Override
                public void onOpen() {
                    meshBackoffMs = 3_000L;
                    Log.i(TAG, "Mesh WS connected to " + uri);
                    sendMeshRegistration(meshWs);
                }

                @Override
                public void onText(String text) {
                    handleMeshMessage(meshWs, text);
                }

                @Override
                public void onBinary(byte[] data) {
                }

                @Override
                public void onClosed(int code, String reason) {
                    Log.w(TAG, "Mesh WS closed (" + code + "): " + reason);
                    scheduleMeshReconnect();
                }

                @Override
                public void onError(Throwable error) {
                    Log.w(TAG, "Mesh WS error: " + error.getMessage());
                    scheduleMeshReconnect();
                }
            });
            meshWs = ws;
            ws.connectAsync();
        } catch (Throwable err) {
            Log.w(TAG, "Mesh connect error: " + err.getMessage());
            scheduleMeshReconnect();
        }
    }

    private void scheduleMeshReconnect() {
        if (!running || localCoreStarted) return;
        if (!meshReconnectScheduled.compareAndSet(false, true)) return;
        long waitMs = meshBackoffMs;
        meshBackoffMs = Math.min(15_000L, Math.round(meshBackoffMs * 1.5));
        executor.execute(() -> {
            try {
                Thread.sleep(waitMs);
                if (running) connectMesh();
            } catch (InterruptedException ignored) {
                meshReconnectScheduled.set(false);
            }
        });
    }

    private JSONObject buildLocalManifest() {
        JSONObject manifest = new JSONObject();
        try {
            JSONArray caps = new JSONArray();
            caps.put("mic");
            caps.put("speaker");
            caps.put("display");
            caps.put("android");
            if (FlavorBridge.hasCameraCapability(this)) {
                caps.put("camera");
            }

            JSONArray tools = new JSONArray();
            tools.put(makeTool(
                    "speaker_speak",
                    "Speak a phrase aloud through this node's speaker.",
                    new String[]{"text"},
                    new JSONObject().put("text", new JSONObject().put("type", "string"))));
            tools.put(makeTool(
                    "device_status",
                    "Report device status (battery, voice session state, volume).",
                    new String[]{},
                    new JSONObject()));
            tools.put(makeTool(
                    "speaker_volume",
                    "Get or set speaker volume percentage (0-100).",
                    new String[]{"percent"},
                    new JSONObject().put("percent", new JSONObject().put("type", "number"))));
            tools.put(makeTool(
                    "display_show_card",
                    "Show an ephemeral pure A2UI v1.0 surface on this node's #000000 screen (auto-dismisses unless sticky).",
                    new String[]{"a2ui"},
                    new JSONObject()
                            .put("kind", new JSONObject().put("type", "string"))
                            .put("a2ui", new JSONObject().put("type", "object"))
                            .put("sticky", new JSONObject().put("type", "boolean"))
                            .put("ttlSecs", new JSONObject().put("type", "number"))));
            tools.put(makeTool(
                    "display_clear_card",
                    "Dismiss any active card on this node's screen and return to pure black.",
                    new String[]{},
                    new JSONObject()));
            flavor.appendCapabilitiesAndTools(caps, tools);
            manifest.put("features", caps);
            manifest.put("tools", tools);
        } catch (Throwable err) {
            Log.w(TAG, "Failed building local manifest: " + err.getMessage());
        }
        return manifest;
    }

    private void sendMeshRegistration(SimpleWebSocket ws) {
        if (ws == null || !ws.isOpen()) return;
        try {
            JSONObject manifest = buildLocalManifest();
            JSONArray caps = manifest.optJSONArray("features");
            JSONArray tools = manifest.optJSONArray("tools");
            if (caps == null) caps = new JSONArray();
            if (tools == null) tools = new JSONArray();
            JSONObject reg = new JSONObject();
            reg.put("type", "node.register");
            reg.put("nodeId", nodeId);
            reg.put("displayName", FlavorBridge.displayName());
            reg.put("kind", FlavorBridge.nodeKind());
            reg.put("features", caps);
            reg.put("capabilities", caps);
            reg.put("tools", tools);
            ws.sendText(reg.toString());
        } catch (Throwable err) {
            Log.w(TAG, "Failed sending registration: " + err.getMessage());
        }
    }

    static JSONObject makeTool(
            String name, String desc, String[] reqFields, JSONObject props) throws Exception {
        JSONObject params = new JSONObject();
        params.put("type", "object");
        params.put("properties", props);
        if (reqFields.length > 0) {
            JSONArray req = new JSONArray();
            for (String f : reqFields) req.put(f);
            params.put("required", req);
        }
        JSONObject tool = new JSONObject();
        tool.put("name", name);
        tool.put("description", desc);
        tool.put("gated", false);
        tool.put("voice", false);
        tool.put("parameters", params);
        return tool;
    }

    private void handleMeshMessage(SimpleWebSocket ws, String raw) {
        try {
            JSONObject frame = new JSONObject(raw);
            String type = frame.optString("type", "");
            if ("tool.call".equals(type)) {
                String callId = frame.optString("callId", "");
                String toolName = frame.optString("toolName", "");
                JSONObject args = frame.optJSONObject("args");
                if (args == null) args = new JSONObject();
                handleToolCall(ws, callId, toolName, args);
            }
        } catch (Throwable err) {
            Log.w(TAG, "Mesh message parse error: " + err.getMessage());
        }
    }

    private String executeLocalToolJson(String toolName, JSONObject args) {
        boolean ok = true;
        String output;
        try {
            if ("speaker_speak".equals(toolName)) {
                String text = args.optString("text", "").trim();
                if (phoneCallActive) {
                    ok = false;
                    output = "Skipped: phone call active";
                } else if (text.isEmpty()) {
                    ok = false;
                    output = "text is required";
                } else {
                    speakTts(text);
                    output = "Spoke on " + nodeId;
                }
            } else if ("device_status".equals(toolName)) {
                BatteryManager bm = getSystemService(BatteryManager.class);
                int level = bm != null ? bm.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY) : -1;
                JSONObject st = new JSONObject();
                st.put("nodeId", nodeId);
                st.put("batteryPct", level);
                st.put("voiceActive", voiceWs != null);
                st.put("phoneCallActive", phoneCallActive);
                st.put("ledState", currentLedState);
                st.put("volumePct", audio.getSpeakerVolumePct());
                st.put("wakeWord", false);
                output = st.toString();
            } else if ("speaker_volume".equals(toolName)) {
                int pct = args.optInt("percent", audio.getTargetVolumePct());
                if (pct < 0) pct = 0;
                if (pct > 100) pct = 100;
                audio.setTargetVolumePct(pct);
                int appliedPct = audio.applySpeakerVolume(pct, true);
                output = "Speaker volume set to " + appliedPct + "%";
            } else if ("display_show_card".equals(toolName)) {
                dispatchShowCard(args, !localCoreStarted);
                output = "Shown card on " + nodeId;
            } else if ("display_clear_card".equals(toolName)) {
                dispatchClearCard(!localCoreStarted);
                output = "Cleared card on " + nodeId;
            } else {
                String[] outcome = flavor.handleToolCall(toolName, args, this::sendLed);
                if (outcome != null) {
                    ok = "ok".equals(outcome[0]);
                    output = outcome[1];
                } else {
                    ok = false;
                    output = "Unknown tool: " + toolName;
                }
            }
        } catch (Throwable err) {
            ok = false;
            output = err.getMessage() != null ? err.getMessage() : "tool error";
        }
        try {
            JSONObject res = new JSONObject();
            res.put("ok", ok);
            if (ok) res.put("output", output);
            else res.put("error", output);
            return res.toString();
        } catch (Throwable ignored) {
            return "{\"ok\":false,\"error\":\"json encode failed\"}";
        }
    }

    private void handleToolCall(SimpleWebSocket ws, String callId, String toolName, JSONObject args) {
        executor.execute(() -> {
            String raw = executeLocalToolJson(toolName, args);
            try {
                JSONObject res = new JSONObject(raw);
                boolean ok = res.optBoolean("ok", false);
                String output = ok ? res.optString("output", "") : res.optString("error", "tool error");
                sendToolResult(ws, callId, ok, output);
            } catch (Throwable ignored) {
                sendToolResult(ws, callId, false, "tool error");
            }
        });
    }

    private void sendToolResult(SimpleWebSocket ws, String callId, boolean ok, String output) {
        if (ws == null || !ws.isOpen()) return;
        try {
            JSONObject res = new JSONObject();
            res.put("type", "tool.result");
            res.put("callId", callId);
            res.put("ok", ok);
            if (ok) res.put("output", output);
            else res.put("error", output);
            ws.sendText(res.toString());
        } catch (Throwable ignored) {
        }
    }

    private void speakTts(String text) {
        if (phoneCallActive) {
            Log.i(TAG, "Skipping TTS while phone call is active");
            return;
        }
        sendLed("speaking");
        try {
            String ttsUrl = (localCoreStarted && !geminiApiKey.isEmpty())
                    ? "http://127.0.0.1:9123/api/voice/tts"
                    : (primaryBaseUrl() + "/api/voice/tts");
            HttpURLConnection conn = (HttpURLConnection) URI.create(ttsUrl).toURL().openConnection();
            conn.setRequestMethod("POST");
            conn.setConnectTimeout(6000);
            conn.setReadTimeout(15000);
            conn.setDoOutput(true);
            conn.setRequestProperty("Content-Type", "application/json");
            if (!token.isEmpty()) conn.setRequestProperty("Authorization", "Bearer " + token);

            JSONObject body = new JSONObject();
            body.put("text", text);
            body.put("format", "wav");
            try (OutputStream os = conn.getOutputStream()) {
                os.write(body.toString().getBytes(StandardCharsets.UTF_8));
            }
            if (conn.getResponseCode() >= 200 && conn.getResponseCode() < 300) {
                ByteArrayOutputStream bos = new ByteArrayOutputStream();
                try (InputStream is = conn.getInputStream()) {
                    byte[] buf = new byte[4096];
                    int n;
                    while ((n = is.read(buf)) >= 0) bos.write(buf, 0, n);
                }
                audio.playWavBytes(bos.toByteArray());
            }
        } catch (Throwable err) {
            Log.w(TAG, "speakTts failed: " + err.getMessage());
        } finally {
            if (voiceWs == null) sendLed("idle");
        }
    }

    private void toggleVoiceSession() {
        synchronized (voiceLock) {
            if (phoneCallActive) {
                Log.i(TAG, "Ignoring voice session toggle while phone call is active");
                return;
            }
            if (voiceWs != null) {
                Log.i(TAG, "Physical button pressed: finishing voice session quietly");
                finishVoiceSessionQuietly();
                return;
            }
            startVoiceSession();
        }
    }

    private void handlePhoneCallState(boolean active, boolean ringing) {
        phoneCallActive = active;
        Log.i(TAG, "Phone call state changed: active=" + active + " ringing=" + ringing + " callVoiceMode=" + callVoiceMode);
        if (active) {
            if (!callVoiceMode) {
                stopVoiceSession();
                sendLed(ringing ? "alert" : "idle");
            }
        } else if (voiceWs == null) {
            sendLed("idle");
        }
        reportPhoneCallState(active);
    }

    private void reportPhoneCallState(boolean active) {
        executor.execute(() -> {
            JSONObject body = new JSONObject();
            try {
                body.put("active", active);
            } catch (Throwable ignored) {
                return;
            }
            if (localCoreStarted) {
                postJson("http://127.0.0.1:9123/api/diagnostics/phone-call", body);
            }
            String trimmedBase = primaryBaseUrl();
            if (!trimmedBase.isEmpty()
                    && !trimmedBase.contains("127.0.0.1:9123")
                    && !trimmedBase.contains("localhost:9123")) {
                postJson(trimmedBase + "/api/diagnostics/phone-call", body);
            }
        });
    }

    private void postJson(String url, JSONObject body) {
        HttpURLConnection conn = null;
        try {
            conn = (HttpURLConnection) URI.create(url).toURL().openConnection();
            conn.setRequestMethod("POST");
            conn.setDoOutput(true);
            conn.setConnectTimeout(4000);
            conn.setReadTimeout(6000);
            conn.setRequestProperty("Content-Type", "application/json");
            for (Map.Entry<String, String> h : authHeaders().entrySet()) {
                conn.setRequestProperty(h.getKey(), h.getValue());
            }
            byte[] bytes = body.toString().getBytes(StandardCharsets.UTF_8);
            try (OutputStream out = conn.getOutputStream()) {
                out.write(bytes);
            }
            conn.getResponseCode();
        } catch (Throwable err) {
            Log.w(TAG, "postJson failed (" + url + "): " + err.getMessage());
        } finally {
            if (conn != null) conn.disconnect();
        }
    }

    private void handleIncomingSms(String sender, String body, long timestampMs) {
        final String cleanSender = (sender == null || sender.trim().isEmpty()) ? "Unknown" : sender.trim();
        final String cleanBody = body == null ? "" : body.trim();
        final long ts = timestampMs > 0L ? timestampMs : System.currentTimeMillis();
        executor.execute(() -> {
            flavor.recordIncomingSms(cleanSender, cleanBody, ts);
            if (!phoneCallActive) {
                if (voiceWs == null) {
                    sendLed("pulse");
                }
                JSONObject card = buildSmsCard(cleanSender, cleanBody);
                if (card != null) {
                    dispatchShowCard(card, true);
                }
            } else {
                Log.i(TAG, "Stored incoming SMS from " + cleanSender + " without waking screen (phone call active)");
            }
            if (FlavorBridge.isAppliance() && flavor.isNumberAllowed(cleanSender)) {
                dispatchAutonomousSmsAgent(cleanSender, cleanBody);
            } else {
                Log.i(TAG, "Ignoring non-whitelisted SMS sender for autonomous agent: " + cleanSender);
            }
        });
    }

    private void dispatchAutonomousSmsAgent(String sender, String body) {
        long now = System.currentTimeMillis();
        String key = sender + "\n" + body;
        synchronized (smsAgentLock) {
            if (key.equals(lastSmsAgentKey) && (now - lastSmsAgentAtMs) < 10_000L) {
                Log.i(TAG, "Deduplicated incoming SMS agent trigger from " + sender);
                return;
            }
            long cutoff = now - 3_600_000L;
            while (!smsAgentTimestamps.isEmpty() && smsAgentTimestamps.peekFirst() < cutoff) {
                smsAgentTimestamps.pollFirst();
            }
            if (smsAgentTimestamps.size() >= 10) {
                Log.w(TAG, "SMS agent hourly rate limit (10/h) reached; skipping " + sender);
                return;
            }
            lastSmsAgentKey = key;
            lastSmsAgentAtMs = now;
            smsAgentTimestamps.addLast(now);
        }
        try {
            String senderLabel = flavor.isPrimaryNumber(sender)
                    ? ("owner (" + sender + ")")
                    : ("whitelisted contact (" + sender + ", check your memories to identify them)");
            String task = "You just received an SMS from " + senderLabel + ":\n"
                    + body + "\n\n"
                    + "Handle this SMS directly as the owner's personal assistant (call tools for information, smart home control, reminders, or memory as needed). "
                    + "Then reply by calling `sms_send` to " + sender + " with a concise plain-text message in the same language as the SMS (no Markdown, <= 140 chars / single SMS segment when possible).";
            JSONObject payload = new JSONObject();
            payload.put("task", task);
            String targetUrl = localCoreStarted
                    ? "http://127.0.0.1:9123/api/agent"
                    : (primaryBaseUrl() + "/api/agent");
            Log.i(TAG, "Triggering autonomous SMS agent for whitelisted sender " + sender);
            postJson(targetUrl, payload);
        } catch (Throwable err) {
            Log.w(TAG, "dispatchAutonomousSmsAgent failed: " + err.getMessage());
        }
    }

    private JSONObject buildSmsCard(String sender, String body) {
        try {
            String displayBody = body.length() > 240 ? (body.substring(0, 237) + "...") : body;
            JSONObject eyebrow = new JSONObject()
                    .put("id", "eyebrow")
                    .put("component", "Text")
                    .put("text", "SMS")
                    .put("variant", "caption")
                    .put("color", "#9CA3AF");
            JSONObject title = new JSONObject()
                    .put("id", "title")
                    .put("component", "Text")
                    .put("text", sender)
                    .put("variant", "h1")
                    .put("color", "#FFFFFF");
            JSONObject bodyComp = new JSONObject()
                    .put("id", "body")
                    .put("component", "Text")
                    .put("text", displayBody)
                    .put("variant", "body")
                    .put("color", "#D1D5DB");
            JSONArray rootChildren = new JSONArray().put("eyebrow").put("title");
            JSONArray components = new JSONArray().put(eyebrow).put(title);
            if (!displayBody.isEmpty()) {
                components.put(bodyComp);
                rootChildren.put("body");
            }
            JSONObject rootCol = new JSONObject()
                    .put("id", "root")
                    .put("component", "Column")
                    .put("children", rootChildren)
                    .put("gap", "sm");
            components.put(rootCol);

            JSONObject createSurface = new JSONObject()
                    .put("surfaceId", "main")
                    .put("catalogId", "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json")
                    .put("dataModel", new JSONObject().put("accent", "#22C55E"))
                    .put("components", components);

            JSONObject a2ui = new JSONObject()
                    .put("version", "1.0")
                    .put("createSurface", createSurface);

            return new JSONObject()
                    .put("type", "show_card")
                    .put("kind", "sms")
                    .put("sticky", false)
                    .put("ttlSecs", 25)
                    .put("a2ui", a2ui);
        } catch (Throwable err) {
            Log.w(TAG, "buildSmsCard failed: " + err.getMessage());
            return null;
        }
    }

    private void startVoiceSession() {
        startAsForeground(true);
        sendLed("connecting");
        voiceSpeaking = false;
        voiceEndSessionPending = false;
        voiceLastActivityMs = System.currentTimeMillis();
        audio.setTtsSampleRate(24000);
        audio.clearPrebufAndNotReady();
        flavor.refreshSingleLocation();

        try {
            URI uri = !geminiApiKey.isEmpty()
                    ? URI.create("ws://127.0.0.1:9123/voice/stream")
                    : toWsUri("/voice/stream");
            Map<String, String> headers = authHeaders();
            final AtomicReference<SimpleWebSocket> selfRef = new AtomicReference<>();
            SimpleWebSocket ws = new SimpleWebSocket(uri, headers, new SimpleWebSocket.Listener() {
                @Override
                public void onOpen() {
                    try {
                        JSONObject start = new JSONObject();
                        start.put("type", "start");
                        start.put("mode", "duplex");
                        start.put("threadId", "general");
                        start.put("sampleRate", 16000);
                        start.put("ttsSampleRate", 24000);
                        start.put("vad", true);
                        start.put("ambient", false);
                        if (FlavorBridge.hasCameraCapability(MayphusVoiceService.this)) {
                            JSONArray caps = new JSONArray();
                            caps.put("camera");
                            start.put("capabilities", caps);
                        }
                        SimpleWebSocket cur = selfRef.get();
                        if (cur != null && voiceWs == cur) cur.sendText(start.toString());
                    } catch (Throwable ignored) {
                    }
                }

                @Override
                public void onText(String text) {
                    if (voiceWs != selfRef.get()) return;
                    handleVoiceFrame(text);
                }

                @Override
                public void onBinary(byte[] data) {
                    SimpleWebSocket cur = selfRef.get();
                    if (cur == null || voiceWs != cur) return;
                    if (callVoiceMode) {
                        audio.writeCallTxPcm(data, audio.getTtsSampleRate());
                    } else {
                        audio.writePcmPlayback(data, true);
                    }
                }

                @Override
                public void onClosed(int code, String reason) {
                    if (voiceWs != selfRef.get()) return;
                    stopVoiceSession();
                }

                @Override
                public void onError(Throwable error) {
                    if (voiceWs != selfRef.get()) return;
                    Log.w(TAG, "Voice WS error: " + error.getMessage());
                    sendLed("error");
                    stopVoiceSession();
                }
            });
            selfRef.set(ws);
            voiceWs = ws;
            ws.connectAsync();
            // Start mic capture immediately so first spoken words are buffered during connect.
            audio.startMicCapture(() -> running, () -> voiceWs, this::sendLed, this::stopVoiceSession);
        } catch (Throwable err) {
            Log.w(TAG, "startVoiceSession failed: " + err.getMessage());
            sendLed("error");
            stopVoiceSession();
        }
    }

    private void startCallVoiceSession(String number, String direction, String purpose) {
        synchronized (voiceLock) {
            if (voiceWs != null) {
                stopVoiceSession();
            }
            callVoiceMode = true;
            phoneCallActive = true;
            voiceSpeaking = false;
            voiceEndSessionPending = false;
            voiceLastActivityMs = System.currentTimeMillis();
            audio.clearPrebufAndNotReady();
            sendLed("connecting");

            final String dir = (direction == null || direction.trim().isEmpty()) ? "inbound" : direction.trim();
            final String num = (number == null || number.trim().isEmpty()) ? flavor.primaryAllowedNumber() : number.trim();
            final boolean isOwner = flavor.isPrimaryNumber(num);
            final String cleanPurpose = purpose == null ? "" : purpose.trim();
            final String peerLabel = isOwner
                    ? "owner"
                    : ("whitelisted contact (not the owner; check your memories to identify who " + num + " is)");

            final String contextHint = "You are currently on a live cellular phone call via Xiaomi Mi 8 "
                    + "(direction=" + dir + ", peer=" + num + ", " + peerLabel + "). "
                    + (cleanPurpose.isEmpty() ? "" : ("Outbound call purpose: " + cleanPurpose + ". "))
                    + "Speak concisely and naturally in the caller's language as the owner's personal assistant. "
                    + "You can use delegate or tools for home control, reminders, memory, weather, or search during the call. "
                    + "When the conversation is complete or the caller says goodbye, call `end_session` to hang up the phone.";
            final String initialPrompt = "outbound".equals(dir) && !cleanPurpose.isEmpty()
                    ? (isOwner
                        ? "System event: Your owner just picked up your outbound phone call. State your purpose naturally and concisely right now: " + cleanPurpose
                        : "System event: A whitelisted contact (" + num + ", check your memories to identify them) just picked up your outbound phone call. State your purpose naturally and concisely right now: " + cleanPurpose)
                    : (isOwner
                        ? "System event: Your owner just called you and the call is now connected. Greet them briefly and naturally."
                        : "System event: A whitelisted contact (" + num + ", check your memories to identify them) just called you and the call is now connected. Greet them politely and naturally.");

            try {
                URI uri = !geminiApiKey.isEmpty()
                        ? URI.create("ws://127.0.0.1:9123/voice/stream")
                        : toWsUri("/voice/stream");
                Map<String, String> headers = authHeaders();
                final AtomicReference<SimpleWebSocket> selfRef = new AtomicReference<>();
                SimpleWebSocket ws = new SimpleWebSocket(uri, headers, new SimpleWebSocket.Listener() {
                    @Override
                    public void onOpen() {
                        try {
                            JSONObject start = new JSONObject();
                            start.put("type", "start");
                            start.put("mode", "duplex");
                            start.put("threadId", "general");
                            start.put("sampleRate", 16000);
                            start.put("ttsSampleRate", 24000);
                            start.put("vad", true);
                            start.put("ambient", false);
                            start.put("suppressMediaDuck", true);
                            start.put("contextHint", contextHint);
                            start.put("initialPrompt", initialPrompt);
                            if (FlavorBridge.hasCameraCapability(MayphusVoiceService.this)) {
                                JSONArray caps = new JSONArray();
                                caps.put("camera");
                                start.put("capabilities", caps);
                            }
                            SimpleWebSocket cur = selfRef.get();
                            if (cur != null && voiceWs == cur) cur.sendText(start.toString());
                        } catch (Throwable ignored) {
                        }
                    }

                    @Override
                    public void onText(String text) {
                        if (voiceWs != selfRef.get()) return;
                        handleVoiceFrame(text);
                    }

                    @Override
                    public void onBinary(byte[] data) {
                        SimpleWebSocket cur = selfRef.get();
                        if (cur == null || voiceWs != cur) return;
                        if (callVoiceMode) {
                            audio.writeCallTxPcm(data, audio.getTtsSampleRate());
                        } else {
                            audio.writePcmPlayback(data, true);
                        }
                    }

                    @Override
                    public void onClosed(int code, String reason) {
                        if (voiceWs != selfRef.get()) return;
                        stopVoiceSession();
                    }

                    @Override
                    public void onError(Throwable error) {
                        if (voiceWs != selfRef.get()) return;
                        Log.w(TAG, "Call voice WS error: " + error.getMessage());
                        sendLed("error");
                        stopVoiceSession();
                    }
                });
                selfRef.set(ws);
                voiceWs = ws;
                ws.connectAsync();
                audio.startCallBridge(
                        () -> running && callVoiceMode,
                        () -> voiceWs,
                        this::handleCallDtmf,
                        this::stopVoiceSession);
                Log.i(TAG, "Started call voice session (dir=" + dir + " peer=" + num + ")");
            } catch (Throwable err) {
                Log.w(TAG, "startCallVoiceSession failed: " + err.getMessage());
                sendLed("error");
                stopVoiceSession();
            }
        }
    }

    private void handleCallDtmf(char digit) {
        Log.i(TAG, "Call DTMF detected: " + digit);
        if (digit == '1') {
            audio.flushCallTx();
            SimpleWebSocket ws = voiceWs;
            if (ws != null && ws.isOpen()) {
                try {
                    JSONObject frame = new JSONObject();
                    frame.put("type", "persona");
                    frame.put("role", "shaniu");
                    ws.sendText(frame.toString());
                    Log.i(TAG, "Call DTMF '1' -> switching persona to shaniu");
                } catch (Throwable err) {
                    Log.w(TAG, "Call DTMF persona switch failed: " + err.getMessage());
                }
            }
        }
    }

    private void handleVoiceFrame(String raw) {
        try {
            JSONObject frame = new JSONObject(raw);
            String type = frame.optString("type", "");
            voiceLastActivityMs = System.currentTimeMillis();
            if ("ready".equals(type)) {
                if (frame.has("volume")) {
                    int srvVol = Math.max(0, Math.min(100, frame.optInt("volume", audio.getTargetVolumePct())));
                    if (srvVol != audio.getTargetVolumePct()) {
                        audio.setTargetVolumePct(srvVol);
                        audio.applySpeakerVolume(srvVol, true);
                    }
                }
                audio.markReadyAndFlushPrebuf(voiceWs);
                sendLed("listening");
            } else if ("speech_started".equals(type) || "transcript_interim".equals(type)) {
                sendLed("listening");
            } else if ("transcript_final".equals(type)) {
                if (!voiceSpeaking) sendLed("thinking");
            } else if ("tts_start".equals(type)) {
                audio.setTtsSampleRate(frame.optInt("sampleRate", 24000));
                voiceSpeaking = true;
                sendLed("speaking");
            } else if ("tts_end".equals(type)) {
                voiceSpeaking = false;
                if (frame.optBoolean("interrupted", false)) {
                    voiceEndSessionPending = false;
                    if (callVoiceMode) {
                        audio.flushCallTx();
                    } else {
                        audio.resetAudioTrack();
                    }
                }
                if (voiceWs != null) sendLed("listening");
            } else if ("end_session".equals(type)) {
                voiceEndSessionPending = true;
            } else if ("turn_done".equals(type)) {
                voiceSpeaking = false;
                syncLocationModeWithTrip();
                if (voiceEndSessionPending) {
                    boolean wasCall = callVoiceMode;
                    voiceEndSessionPending = false;
                    Log.i(TAG, "Voice session closed by assistant (end_session, call=" + wasCall + ")");
                    stopVoiceSession();
                    if (wasCall) {
                        flavor.hangupActiveCall();
                    }
                    return;
                }
                String err = frame.optString("error", "").trim();
                if (!err.isEmpty()) sendLed("error");
                else if (voiceWs != null) sendLed("listening");
            } else if ("show_card".equals(type)) {
                dispatchShowCard(frame, !localCoreStarted);
                syncLocationModeWithTrip();
            } else if ("clear_card".equals(type)) {
                dispatchClearCard(!localCoreStarted);
                syncLocationModeWithTrip();
            } else if ("capture_image".equals(type)) {
                final String reqId = frame.optString("id", "");
                final String facing = frame.optString("facing", "back");
                final float zoom = (float) frame.optDouble("zoom", 1.0);
                sendLed("pulse");
                executor.submit(() -> FlavorBridge.captureAndSendImage(
                        MayphusVoiceService.this,
                        voiceWs,
                        reqId,
                        facing,
                        zoom,
                        dataUri -> {
                            JSONObject preview = buildCameraPreviewCard(dataUri);
                            if (preview != null) {
                                dispatchShowCard(preview, true);
                            }
                        }));
            } else if ("error".equals(type)) {
                sendLed("error");
                stopVoiceSession();
            }
        } catch (Throwable ignored) {
        }
    }

    private void releaseScreenWakeLock() {
        synchronized (screenWlLock) {
            if (screenWakeLock != null && screenWakeLock.isHeld()) {
                try {
                    screenWakeLock.release();
                } catch (Throwable ignored) {
                }
            }
        }
    }

    @SuppressWarnings("deprecation")
    static JSONObject buildCameraPreviewCard(String imageDataUri) {
        if (imageDataUri == null || imageDataUri.trim().isEmpty()) {
            return null;
        }
        try {
            JSONArray components = new JSONArray();
            components.put(new JSONObject()
                    .put("id", "image")
                    .put("component", "Image")
                    .put("src", imageDataUri)
                    .put("alt", "Camera snapshot"));
            components.put(new JSONObject()
                    .put("id", "root")
                    .put("component", "Column")
                    .put("align", "center")
                    .put("gap", "sm")
                    .put("children", new JSONArray().put("image")));

            JSONObject createSurface = new JSONObject()
                    .put("surfaceId", "main")
                    .put("catalogId", "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json")
                    .put("dataModel", new JSONObject().put("accent", "#38BDF8"))
                    .put("components", components);

            JSONObject a2ui = new JSONObject()
                    .put("version", "1.0")
                    .put("createSurface", createSurface);

            JSONObject picture = new JSONObject()
                    .put("title", "")
                    .put("subtitle", "")
                    .put("imageSrc", imageDataUri)
                    .put("alt", "Camera snapshot")
                    .put("loading", false);

            return new JSONObject()
                    .put("type", "show_card")
                    .put("kind", "picture")
                    .put("cardId", "camera-look-" + System.currentTimeMillis())
                    .put("sticky", false)
                    .put("ttlSecs", 30)
                    .put("picture", picture)
                    .put("a2ui", a2ui);
        } catch (Throwable err) {
            Log.w(TAG, "buildCameraPreviewCard failed: " + err.getMessage());
            return null;
        }
    }

    private void dispatchShowCard(JSONObject card, boolean pushToLocalDisplay) {
        try {
            if (FlavorBridge.wakeActivityOnCard()) {
                boolean sticky = card.optBoolean("sticky", false);
                int ttlSecs = sticky ? 0 : Math.max(3, Math.min(120, card.optInt("ttlSecs", 20)));
                PowerManager pm = getSystemService(PowerManager.class);
                if (pm != null) {
                    synchronized (screenWlLock) {
                        if (screenWakeLock == null) {
                            screenWakeLock = pm.newWakeLock(
                                    PowerManager.SCREEN_BRIGHT_WAKE_LOCK | PowerManager.ACQUIRE_CAUSES_WAKEUP,
                                    "mayphus:card");
                            screenWakeLock.setReferenceCounted(false);
                        } else if (screenWakeLock.isHeld()) {
                            try {
                                screenWakeLock.release();
                            } catch (Throwable ignored) {
                            }
                        }
                        screenWakeLock.acquire(sticky ? 30 * 60 * 1000L : ttlSecs * 1000L);
                    }
                }
                Intent act = FlavorBridge.createMainActivityIntent(this);
                act.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_SINGLE_TOP);
                startActivity(act);
            }
            Log.i(TAG, "dispatchShowCard: pushLocal=" + pushToLocalDisplay);

            if (pushToLocalDisplay) {
                postLocalDisplay("/api/display/card?local=1", card);
            }
        } catch (Throwable err) {
            Log.w(TAG, "dispatchShowCard failed: " + err.getMessage());
        }
    }

    private synchronized void ensureLocalCoreStarted(boolean reconnectMesh) {
        if (localCoreStarted) {
            return;
        }
        if (!ConfigStore.isUserUnlocked(this)) {
            Log.i(TAG, "Deferring NativeCore.start until user storage unlocks");
            return;
        }
        loadConfig();
        try {
            JSONObject manifest = buildLocalManifest();
            JSONArray features = manifest.optJSONArray("features");
            JSONArray tools = manifest.optJSONArray("tools");
            NativeCore.setToolHandler((toolName, argsJson) -> {
                JSONObject args;
                try {
                    args = new JSONObject(argsJson != null && !argsJson.trim().isEmpty() ? argsJson : "{}");
                } catch (Throwable ignored) {
                    args = new JSONObject();
                }
                return executeLocalToolJson(toolName, args);
            });
            NativeCore.start(
                    getFilesDir().getAbsolutePath(),
                    geminiApiKey,
                    llmApiKey,
                    baseUrl,
                    amapKey,
                    token,
                    nodeId,
                    features != null ? features.toString() : "[]",
                    tools != null ? tools.toString() : "[]");
            localCoreStarted = true;
            unregisterUserUnlockedReceiver();
            Log.i(TAG, "Started unified embedded Rust core on 127.0.0.1:9123");
            if (reconnectMesh) {
                SimpleWebSocket old = meshWs;
                if (old != null) {
                    meshWs = null;
                    old.close();
                }
            }
        } catch (Throwable err) {
            localCoreStarted = false;
            NativeCore.setToolHandler(null);
            Log.w(TAG, "NativeCore.start failed: " + err.getMessage());
        }
    }

    private void registerUserUnlockedReceiver() {
        if (userUnlockedReceiverRegistered) {
            return;
        }
        android.content.IntentFilter filter =
                new android.content.IntentFilter(Intent.ACTION_USER_UNLOCKED);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            registerReceiver(userUnlockedReceiver, filter, android.content.Context.RECEIVER_NOT_EXPORTED);
        } else {
            registerReceiver(userUnlockedReceiver, filter);
        }
        userUnlockedReceiverRegistered = true;
    }

    private void unregisterUserUnlockedReceiver() {
        if (!userUnlockedReceiverRegistered) {
            return;
        }
        try {
            unregisterReceiver(userUnlockedReceiver);
        } catch (Throwable ignored) {
        }
        userUnlockedReceiverRegistered = false;
    }

    private void registerStageEmptyReceiver() {
        android.content.IntentFilter filter =
                new android.content.IntentFilter(ACTION_STAGE_EMPTY);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            registerReceiver(stageEmptyReceiver, filter, android.content.Context.RECEIVER_NOT_EXPORTED);
        } else {
            registerReceiver(stageEmptyReceiver, filter);
        }
    }

    private void postLocalDisplay(String path, JSONObject body) {
        executor.submit(() -> {
            java.net.HttpURLConnection conn = null;
            try {
                String url = "http://127.0.0.1:9123" + path;
                conn = (java.net.HttpURLConnection) new java.net.URL(url).openConnection();
                conn.setRequestMethod("POST");
                conn.setDoOutput(true);
                conn.setConnectTimeout(4000);
                conn.setReadTimeout(6000);
                conn.setRequestProperty("Content-Type", "application/json");
                for (Map.Entry<String, String> h : authHeaders().entrySet()) {
                    conn.setRequestProperty(h.getKey(), h.getValue());
                }
                byte[] bytes = body.toString().getBytes(java.nio.charset.StandardCharsets.UTF_8);
                try (java.io.OutputStream out = conn.getOutputStream()) {
                    out.write(bytes);
                }
                conn.getResponseCode();
            } catch (Throwable err) {
                Log.w(TAG, "postLocalDisplay failed (" + path + "): " + err.getMessage());
            } finally {
                if (conn != null) conn.disconnect();
            }
        });
    }

    private void dispatchClearCard(boolean pushToLocalDisplay) {
        releaseScreenWakeLock();
        syncLocationModeWithTrip();
        if (pushToLocalDisplay) {
            postLocalDisplay("/api/display/clear?local=1", new JSONObject());
        }
    }

    private void finishVoiceSessionQuietly() {
        final SimpleWebSocket ws;
        synchronized (voiceLock) {
            voiceSpeaking = false;
            voiceEndSessionPending = false;
            ws = voiceWs;
            voiceWs = null;
            if (audio != null) audio.stopAll();
            if (!"error".equals(currentLedState)) sendLed("idle");
        }
        if (ws != null) {
            executor.submit(() -> {
                try {
                    if (ws.isOpen()) {
                        ws.sendText("{\"type\":\"finish_quietly\"}");
                        Thread.sleep(150);
                    }
                } catch (Throwable ignored) {
                }
                ws.close();
            });
        }
    }

    private void stopVoiceSession() {
        synchronized (voiceLock) {
            voiceSpeaking = false;
            voiceEndSessionPending = false;
            callVoiceMode = false;
            SimpleWebSocket ws = voiceWs;
            voiceWs = null;
            if (ws != null) {
                try {
                    if (ws.isOpen()) ws.sendText("{\"type\":\"stop\"}");
                } catch (Throwable ignored) {
                }
                ws.close();
            }
            if (audio != null) audio.stopAll();
            if (!"error".equals(currentLedState)) sendLed("idle");
        }
    }
}
