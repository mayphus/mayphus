package org.mayphus.node;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.Service;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.ServiceInfo;
import android.graphics.ImageFormat;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.media.Image;
import android.media.ImageReader;
import android.location.Location;
import android.location.LocationListener;
import android.location.LocationManager;
import android.media.AudioAttributes;
import android.media.AudioDeviceInfo;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioRecord;
import android.media.AudioTrack;
import android.media.MediaRecorder;
import android.media.PlaybackParams;
import android.media.audiofx.AcousticEchoCanceler;
import android.media.audiofx.NoiseSuppressor;
import android.os.BatteryManager;
import android.os.Build;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.PowerManager;
import android.util.Base64;
import android.util.Log;
import java.io.BufferedReader;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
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
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.Collections;
import java.util.HashMap;
import java.util.Map;
import java.util.Properties;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import org.json.JSONArray;
import org.json.JSONObject;

public final class MayphusVoiceService extends Service {
    private static final String TAG = "MayphusNode";
    private static final String CHANNEL_ID = "mayphus_headless";
    private static final int NOTIF_ID = 1001;
    private static final int TCP_BUTTON_PORT = 9140;
    private static final int UDP_LED_PORT = 9141;
    private static final long VOICE_IDLE_TIMEOUT_MS = 25_000L;
    private static final float DEFAULT_PLAYBACK_SPEED = 0.80f;

    private final ExecutorService executor = Executors.newCachedThreadPool();
    private final Object voiceLock = new Object();
    private final Object screenWlLock = new Object();
    private final Object locationLock = new Object();
    private final Object micPrebufLock = new Object();
    private final java.util.ArrayDeque<byte[]> micPrebuf = new java.util.ArrayDeque<>();
    private int micPrebufBytes = 0;
    private static final int MIC_PREBUF_MAX_BYTES = 80_000;
    private final AtomicBoolean meshReconnectScheduled = new AtomicBoolean(false);

    private volatile boolean running = false;
    private volatile boolean localCoreStarted = false;
    private volatile boolean highAccuracyGps = false;
    private volatile String baseUrl = "http://127.0.0.1:9123";
    private volatile String token = "";
    private volatile String nodeId = "mi8";
    private volatile String geminiApiKey = "";
    private volatile String amapKey = "";
    private volatile String currentLedState = "idle";
    private volatile int targetVolumePct = 70;
    private volatile float playbackSpeed = DEFAULT_PLAYBACK_SPEED;

    private PowerManager.WakeLock wakeLock;
    private PowerManager.WakeLock screenWakeLock;
    private LocationListener locationListener;
    private ServerSocket tcpServer;
    private SimpleWebSocket meshWs;
    private volatile long meshBackoffMs = 3_000L;

    private volatile SimpleWebSocket voiceWs;
    private volatile boolean voiceReady = false;
    private volatile boolean voiceSpeaking = false;
    private volatile boolean voiceEndSessionPending = false;
    private volatile long voiceLastActivityMs = 0L;
    private volatile AudioRecord audioRecord;
    private volatile AudioTrack audioTrack;
    private volatile int ttsSampleRate = 24000;
    private AcousticEchoCanceler aec;
    private NoiseSuppressor ns;

    private final android.content.BroadcastReceiver a2uiActionReceiver =
            new android.content.BroadcastReceiver() {
                @Override
                public void onReceive(android.content.Context context, Intent intent) {
                    if (intent == null || !BlackHomeActivity.ACTION_A2UI_ACTION.equals(intent.getAction())) {
                        return;
                    }
                    String raw = intent.getStringExtra(BlackHomeActivity.EXTRA_ACTION_JSON);
                    if (raw == null || raw.trim().isEmpty()) return;
                    handleA2uiAction(raw);
                }
            };

    @Override
    public void onCreate() {
        super.onCreate();
        running = true;
        loadConfig();
        createNotificationChannel();
        startAsForeground(false);

        PowerManager pm = getSystemService(PowerManager.class);
        if (pm != null) {
            wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "mayphus:headless");
            wakeLock.setReferenceCounted(false);
            wakeLock.acquire();
        }

        startTcpButtonListener();
        startHeartbeatLoop();
        startVoiceWatchdogLoop();
        try {
            NativeCore.start(
                    getFilesDir().getAbsolutePath(),
                    geminiApiKey,
                    baseUrl,
                    amapKey,
                    token,
                    nodeId);
            localCoreStarted = true;
            Log.i(TAG, "Started embedded Rust core on 127.0.0.1:9123");
        } catch (Throwable err) {
            localCoreStarted = false;
            Log.w(TAG, "NativeCore.start failed: " + err.getMessage());
        }
        startLocationUpdates();
        registerA2uiActionReceiver();
        applySpeakerVolume(targetVolumePct, true);
        connectMesh();
        sendLed("idle");
        Log.i(TAG, "Headless service started (nodeId=" + nodeId + " baseUrl=" + baseUrl + ")");
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent != null) {
            String action = intent.getStringExtra("action");
            if ("toggle_voice".equals(action)) {
                executor.execute(this::toggleVoiceSession);
            } else if ("led".equals(action)) {
                String state = intent.getStringExtra("state");
                if (state != null && !state.isEmpty()) sendLed(state);
            }
        }
        return START_STICKY;
    }

    @Override
    public void onDestroy() {
        running = false;
        try {
            unregisterReceiver(a2uiActionReceiver);
        } catch (Throwable ignored) {
        }
        stopVoiceSession();
        if (meshWs != null) {
            meshWs.close();
            meshWs = null;
        }
        if (tcpServer != null) {
            try {
                tcpServer.close();
            } catch (Throwable ignored) {
            }
        }
        if (locationListener != null) {
            try {
                LocationManager lm = getSystemService(LocationManager.class);
                if (lm != null) lm.removeUpdates(locationListener);
            } catch (Throwable ignored) {
            }
            locationListener = null;
        }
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
                .setContentText("Headless node active")
                .setSmallIcon(android.R.drawable.ic_btn_speak_now)
                .setOngoing(true)
                .build();
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            int fgsType = ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK;
            if (withMic && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                fgsType |= ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE;
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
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
                    CHANNEL_ID, "Mayphus Headless", NotificationManager.IMPORTANCE_MIN);
            ch.setShowBadge(false);
            ch.setSound(null, null);
            nm.createNotificationChannel(ch);
        }
    }

    private void startLocationUpdates() {
        try {
            LocationManager lm = getSystemService(LocationManager.class);
            if (lm == null) return;
            locationListener = new LocationListener() {
                @Override
                public void onLocationChanged(Location loc) {
                    if (loc != null) pushLocation(loc);
                }
            };
            refreshSingleLocation();
            applyLocationMode(false);
        } catch (Throwable err) {
            Log.w(TAG, "startLocationUpdates failed: " + err.getMessage());
        }
    }

    private void applyLocationMode(boolean activeTrip) {
        synchronized (locationLock) {
            if (locationListener == null) return;
            if (activeTrip == highAccuracyGps && activeTrip) return;
            try {
                LocationManager lm = getSystemService(LocationManager.class);
                if (lm == null) return;
                try {
                    lm.removeUpdates(locationListener);
                } catch (Throwable ignored) {
                }
                if (activeTrip) {
                    for (String p : new String[]{LocationManager.GPS_PROVIDER, LocationManager.NETWORK_PROVIDER}) {
                        try {
                            if (lm.isProviderEnabled(p)) {
                                lm.requestLocationUpdates(p, 5_000L, 5f, locationListener, getMainLooper());
                            }
                        } catch (SecurityException ignored) {
                        } catch (Throwable ignored) {
                        }
                    }
                    highAccuracyGps = true;
                    Log.i(TAG, "GPS mode: active navigation (5s)");
                } else {
                    try {
                        lm.requestLocationUpdates(
                                LocationManager.PASSIVE_PROVIDER,
                                60_000L,
                                50f,
                                locationListener,
                                getMainLooper());
                    } catch (SecurityException ignored) {
                    } catch (Throwable ignored) {
                    }
                    highAccuracyGps = false;
                    Log.i(TAG, "GPS mode: passive idle");
                }
            } catch (Throwable err) {
                Log.w(TAG, "applyLocationMode failed: " + err.getMessage());
            }
        }
    }

    private void syncLocationModeWithTrip() {
        boolean active = false;
        if (localCoreStarted) {
            try {
                active = NativeCore.hasActiveTrip();
            } catch (Throwable ignored) {
            }
        }
        if (active != highAccuracyGps) {
            applyLocationMode(active);
        }
    }

    private void refreshSingleLocation() {
        try {
            LocationManager lm = getSystemService(LocationManager.class);
            if (lm == null) return;
            Location best = null;
            for (String p : new String[]{
                    LocationManager.GPS_PROVIDER,
                    LocationManager.NETWORK_PROVIDER,
                    LocationManager.PASSIVE_PROVIDER}) {
                try {
                    Location loc = lm.getLastKnownLocation(p);
                    if (loc != null && (best == null || loc.getTime() > best.getTime())) {
                        best = loc;
                    }
                } catch (SecurityException ignored) {
                } catch (Throwable ignored) {
                }
            }
            if (best != null) {
                pushLocation(best);
            }
            if (locationListener != null && !highAccuracyGps) {
                try {
                    if (lm.isProviderEnabled(LocationManager.NETWORK_PROVIDER)) {
                        lm.requestSingleUpdate(
                                LocationManager.NETWORK_PROVIDER,
                                locationListener,
                                getMainLooper());
                    }
                } catch (SecurityException ignored) {
                } catch (Throwable ignored) {
                }
            }
        } catch (Throwable err) {
            Log.w(TAG, "refreshSingleLocation failed: " + err.getMessage());
        }
    }

    private void pushLocation(Location loc) {
        try {
            String lonLat = String.format(java.util.Locale.US, "%.6f,%.6f", loc.getLongitude(), loc.getLatitude());
            String update = NativeCore.setLocation(lonLat);
            Log.i(TAG, "location pushed: " + lonLat + " provider=" + loc.getProvider());
            if (update != null && !update.isEmpty()) {
                JSONObject obj = new JSONObject(update);
                JSONObject card = obj.optJSONObject("card");
                if (card != null) {
                    dispatchShowCard(card);
                }
                String cue = obj.optString("cue", "").trim();
                if (!cue.isEmpty() && !"null".equals(cue)) {
                    Log.i(TAG, "copilot cue: " + cue);
                    executor.execute(() -> speakTts(cue));
                }
            }
            syncLocationModeWithTrip();
        } catch (Throwable err) {
            Log.w(TAG, "pushLocation failed: " + err.getMessage());
        }
    }

    private void loadConfig() {
        File[] candidates = new File[] {
                new File(getFilesDir(), "config.properties"),
                new File(createDeviceProtectedStorageContext().getFilesDir(), "config.properties")
        };
        for (File f : candidates) {
            if (!f.isFile()) continue;
            try (FileInputStream fis = new FileInputStream(f)) {
                Properties props = new Properties();
                props.load(fis);
                String u = props.getProperty("BASE_URL");
                String t = props.getProperty("TOKEN");
                String n = props.getProperty("NODE_ID");
                String k = props.getProperty("GEMINI_API_KEY");
                String a = props.getProperty("AMAP_KEY");
                if (u != null && !u.trim().isEmpty()) baseUrl = u.trim().replaceAll("/+$", "");
                if (t != null && !t.trim().isEmpty()) token = t.trim();
                if (n != null && !n.trim().isEmpty()) nodeId = n.trim();
                if (k != null && !k.trim().isEmpty()) geminiApiKey = k.trim();
                if (a != null && !a.trim().isEmpty()) amapKey = a.trim();
                return;
            } catch (Throwable err) {
                Log.w(TAG, "Failed reading config " + f + ": " + err.getMessage());
            }
        }
    }

    private void sendLed(String state) {
        currentLedState = state;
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

    private URI toWsUri(String path) throws Exception {
        String wsBase = baseUrl.startsWith("https://")
                ? "wss://" + baseUrl.substring("https://".length())
                : baseUrl.startsWith("http://")
                    ? "ws://" + baseUrl.substring("http://".length())
                    : baseUrl;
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
        loadConfig();
        try {
            URI uri = localCoreStarted
                    ? URI.create("ws://127.0.0.1:9123/mesh/ws")
                    : toWsUri("/ws");
            SimpleWebSocket ws = new SimpleWebSocket(uri, authHeaders(), new SimpleWebSocket.Listener() {
                @Override
                public void onOpen() {
                    meshBackoffMs = 3_000L;
                    Log.i(TAG, "Mesh WS connected to " + uri);
                    sendMeshRegistration();
                }

                @Override
                public void onText(String text) {
                    handleMeshMessage(text);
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
        if (!running) return;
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

    private void sendMeshRegistration() {
        SimpleWebSocket ws = meshWs;
        if (ws == null || !ws.isOpen()) return;
        try {
            JSONArray caps = new JSONArray();
            caps.put("android");
            caps.put("headless");
            caps.put("breath-light");
            caps.put("physical-buttons");
            caps.put("mic");
            caps.put("speaker");

            JSONArray tools = new JSONArray();
            tools.put(makeTool(
                    "mi8_led",
                    "Set Mi 8 hardware white breath LED state (idle | connecting | listening | thinking | speaking | alert | error | pulse).",
                    new String[]{"state"},
                    new JSONObject().put("state", new JSONObject().put("type", "string"))));
            tools.put(makeTool(
                    "mi8_say",
                    "Speak a phrase aloud through Mi 8's speaker.",
                    new String[]{"text"},
                    new JSONObject().put("text", new JSONObject().put("type", "string"))));
            tools.put(makeTool(
                    "mi8_status",
                    "Report Mi 8 headless status (battery, voice session state, LED state, volume).",
                    new String[]{},
                    new JSONObject()));
            tools.put(makeTool(
                    "mi8_volume",
                    "Get or set Mi 8 speaker volume percentage (0-100).",
                    new String[]{"percent"},
                    new JSONObject().put("percent", new JSONObject().put("type", "number"))));
            tools.put(makeTool(
                    "mi8_show_card",
                    "Show an ephemeral minimal card on Mi 8's screen for Android interaction only (auto-dismisses to pure black).",
                    new String[]{"title"},
                    new JSONObject()
                            .put("kind", new JSONObject().put("type", "string"))
                            .put("title", new JSONObject().put("type", "string"))
                            .put("body", new JSONObject().put("type", "string"))
                            .put("items", new JSONObject().put("type", "array").put("items", new JSONObject().put("type", "string")))
                            .put("ttlSecs", new JSONObject().put("type", "number"))));
            tools.put(makeTool(
                    "mi8_clear_card",
                    "Dismiss any active card on Mi 8's screen and return to pure black.",
                    new String[]{},
                    new JSONObject()));

            String regNodeId = localCoreStarted ? (nodeId + "-hw") : nodeId;
            JSONObject reg = new JSONObject();
            reg.put("type", "node.register");
            reg.put("nodeId", regNodeId);
            reg.put("displayName", "Mi 8");
            reg.put("kind", "android");
            reg.put("features", caps);
            reg.put("capabilities", caps);
            reg.put("tools", tools);
            ws.sendText(reg.toString());
        } catch (Throwable err) {
            Log.w(TAG, "Failed sending registration: " + err.getMessage());
        }
    }

    private static JSONObject makeTool(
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
        tool.put("parameters", params);
        return tool;
    }

    private void handleMeshMessage(String raw) {
        try {
            JSONObject frame = new JSONObject(raw);
            String type = frame.optString("type", "");
            if ("output_deliver".equals(type) && "speaker".equals(frame.optString("modality"))) {
                String target = frame.optString("targetClientId", "");
                String text = frame.optString("text", "");
                if (!text.isEmpty() && (target.isEmpty() || target.equals(nodeId))) {
                    executor.execute(() -> speakTts(text));
                }
                return;
            }
            if ("device.output".equals(type) && "audio".equals(frame.optString("kind"))) {
                String target = frame.optString("target", "");
                String text = frame.optString("text", "");
                if (!text.isEmpty() && (target.isEmpty() || target.equals(nodeId))) {
                    executor.execute(() -> speakTts(text));
                }
                return;
            }
            if ("tool.call".equals(type)) {
                String callId = frame.optString("callId", "");
                String toolName = frame.optString("toolName", "");
                JSONObject args = frame.optJSONObject("args");
                if (args == null) args = new JSONObject();
                handleToolCall(callId, toolName, args);
            }
        } catch (Throwable err) {
            Log.w(TAG, "Mesh message parse error: " + err.getMessage());
        }
    }

    private void handleToolCall(String callId, String toolName, JSONObject args) {
        executor.execute(() -> {
            boolean ok = true;
            String output;
            try {
                if ("mi8_led".equals(toolName)) {
                    String state = args.optString("state", "idle").trim();
                    sendLed(state);
                    output = "Mi 8 LED set to " + state;
                } else if ("mi8_say".equals(toolName)) {
                    String text = args.optString("text", "").trim();
                    if (text.isEmpty()) {
                        ok = false;
                        output = "text is required";
                    } else {
                        speakTts(text);
                        output = "Spoke on Mi 8";
                    }
                } else if ("mi8_status".equals(toolName)) {
                    BatteryManager bm = getSystemService(BatteryManager.class);
                    int level = bm != null ? bm.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY) : -1;
                    JSONObject st = new JSONObject();
                    st.put("nodeId", nodeId);
                    st.put("batteryPct", level);
                    st.put("voiceActive", voiceWs != null);
                    st.put("ledState", currentLedState);
                    st.put("volumePct", getSpeakerVolumePct());
                    st.put("wakeWord", false);
                    output = st.toString();
                } else if ("mi8_volume".equals(toolName)) {
                    int pct = args.optInt("percent", targetVolumePct);
                    if (pct < 0) pct = 0;
                    if (pct > 100) pct = 100;
                    targetVolumePct = pct;
                    int appliedPct = applySpeakerVolume(pct, true);
                    output = "Mi 8 speaker volume set to " + appliedPct + "%";
                } else if ("mi8_show_card".equals(toolName)) {
                    dispatchShowCard(args);
                    output = "Shown card on Mi 8";
                } else if ("mi8_clear_card".equals(toolName)) {
                    dispatchClearCard();
                    output = "Cleared card on Mi 8";
                } else {
                    ok = false;
                    output = "Unknown tool: " + toolName;
                }
            } catch (Throwable err) {
                ok = false;
                output = err.getMessage() != null ? err.getMessage() : "tool error";
            }
            sendToolResult(callId, ok, output);
        });
    }

    private void sendToolResult(String callId, boolean ok, String output) {
        SimpleWebSocket ws = meshWs;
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
        sendLed("speaking");
        try {
            String ttsUrl = (localCoreStarted && !geminiApiKey.isEmpty())
                    ? "http://127.0.0.1:9123/api/voice/tts"
                    : (baseUrl + "/api/voice/tts");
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
                playWavBytes(bos.toByteArray());
            }
        } catch (Throwable err) {
            Log.w(TAG, "speakTts failed: " + err.getMessage());
        } finally {
            if (voiceWs == null) sendLed("idle");
        }
    }

    private void playWavBytes(byte[] wav) {
        if (wav.length <= 44) return;
        int sampleRate = 24000;
        if (wav[0] == 'R' && wav[1] == 'I' && wav[2] == 'F' && wav[3] == 'F') {
            sampleRate = (wav[24] & 0xFF)
                    | ((wav[25] & 0xFF) << 8)
                    | ((wav[26] & 0xFF) << 16)
                    | ((wav[27] & 0xFF) << 24);
            if (sampleRate < 8000 || sampleRate > 48000) sampleRate = 24000;
        }
        ensureSpeakerVolume();
        int minBuf = AudioTrack.getMinBufferSize(
                sampleRate, AudioFormat.CHANNEL_OUT_MONO, AudioFormat.ENCODING_PCM_16BIT);
        AudioTrack track = new AudioTrack.Builder()
                .setAudioAttributes(new AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                        .build())
                .setAudioFormat(new AudioFormat.Builder()
                        .setSampleRate(sampleRate)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .build())
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setBufferSizeInBytes(Math.max(minBuf, 8192))
                .build();
        preferBuiltInSpeaker(track);
        applyPlaybackSpeed(track);
        try {
            track.play();
            track.write(wav, 44, wav.length - 44);
            long baseDurationMs = ((long) (wav.length - 44) * 1000L) / (sampleRate * 2L);
            long scaledDurationMs = Math.round(baseDurationMs / Math.max(0.5f, playbackSpeed));
            Thread.sleep(Math.max(150L, scaledDurationMs + 150L));
        } catch (Throwable ignored) {
        } finally {
            try {
                track.stop();
                track.release();
            } catch (Throwable ignored) {
            }
        }
    }

    private void applyPlaybackSpeed(AudioTrack track) {
        try {
            float speed = Math.max(0.5f, Math.min(2.0f, playbackSpeed));
            track.setPlaybackParams(new PlaybackParams()
                    .setSpeed(speed)
                    .setPitch(1.0f));
        } catch (Throwable err) {
            Log.w(TAG, "setPlaybackParams failed: " + err.getMessage());
        }
    }

    private void preferBuiltInSpeaker(AudioTrack track) {
        try {
            AudioManager am = getSystemService(AudioManager.class);
            if (am != null) {
                for (AudioDeviceInfo dev : am.getDevices(AudioManager.GET_DEVICES_OUTPUTS)) {
                    if (dev.getType() == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER) {
                        track.setPreferredDevice(dev);
                        break;
                    }
                }
            }
        } catch (Throwable ignored) {
        }
    }

    private int getSpeakerVolumePct() {
        try {
            AudioManager am = getSystemService(AudioManager.class);
            if (am != null) {
                int cur = am.getStreamVolume(AudioManager.STREAM_MUSIC);
                int max = am.getStreamMaxVolume(AudioManager.STREAM_MUSIC);
                if (max > 0) return Math.round((cur * 100.0f) / max);
            }
        } catch (Throwable ignored) {
        }
        return targetVolumePct;
    }

    private int applySpeakerVolume(int pct, boolean force) {
        try {
            AudioManager am = getSystemService(AudioManager.class);
            if (am != null) {
                am.adjustStreamVolume(AudioManager.STREAM_MUSIC, AudioManager.ADJUST_UNMUTE, 0);
                int cur = am.getStreamVolume(AudioManager.STREAM_MUSIC);
                int max = am.getStreamMaxVolume(AudioManager.STREAM_MUSIC);
                if (max > 0) {
                    int desired = Math.max(0, Math.min(max, Math.round((max * pct) / 100.0f)));
                    if (force || cur < desired) {
                        am.setStreamVolume(AudioManager.STREAM_MUSIC, desired, 0);
                        cur = am.getStreamVolume(AudioManager.STREAM_MUSIC);
                    }
                    return Math.round((cur * 100.0f) / max);
                }
            }
        } catch (Throwable ignored) {
        }
        return pct;
    }

    private void ensureSpeakerVolume() {
        applySpeakerVolume(targetVolumePct, false);
    }

    private void toggleVoiceSession() {
        synchronized (voiceLock) {
            if (voiceWs != null) {
                Log.i(TAG, "Physical button pressed: stopping voice session");
                stopVoiceSession();
                return;
            }
            startVoiceSession();
        }
    }

    private void startVoiceSession() {
        startAsForeground(true);
        sendLed("connecting");
        voiceReady = false;
        voiceSpeaking = false;
        voiceEndSessionPending = false;
        voiceLastActivityMs = System.currentTimeMillis();
        ttsSampleRate = 24000;
        synchronized (micPrebufLock) {
            micPrebuf.clear();
            micPrebufBytes = 0;
        }
        refreshSingleLocation();

        try {
            URI uri = !geminiApiKey.isEmpty()
                    ? URI.create("ws://127.0.0.1:9123/voice/stream")
                    : toWsUri("/voice/stream");
            Map<String, String> headers = authHeaders();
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
                        if (hasCameraCapability()) {
                            JSONArray caps = new JSONArray();
                            caps.put("camera");
                            start.put("capabilities", caps);
                        }
                        SimpleWebSocket cur = voiceWs;
                        if (cur != null) cur.sendText(start.toString());
                    } catch (Throwable ignored) {
                    }
                }

                @Override
                public void onText(String text) {
                    handleVoiceFrame(text);
                }

                @Override
                public void onBinary(byte[] data) {
                    writePcmPlayback(data);
                }

                @Override
                public void onClosed(int code, String reason) {
                    stopVoiceSession();
                }

                @Override
                public void onError(Throwable error) {
                    Log.w(TAG, "Voice WS error: " + error.getMessage());
                    sendLed("error");
                    stopVoiceSession();
                }
            });
            voiceWs = ws;
            ws.connectAsync();
            // Start mic capture immediately so first spoken words are buffered during connect.
            startMicCapture();
        } catch (Throwable err) {
            Log.w(TAG, "startVoiceSession failed: " + err.getMessage());
            sendLed("error");
            stopVoiceSession();
        }
    }

    private void handleVoiceFrame(String raw) {
        try {
            JSONObject frame = new JSONObject(raw);
            String type = frame.optString("type", "");
            voiceLastActivityMs = System.currentTimeMillis();
            if ("ready".equals(type)) {
                double srvSpeed = frame.optDouble("playbackSpeed", playbackSpeed);
                if (srvSpeed >= 0.5 && srvSpeed <= 2.0) {
                    playbackSpeed = (float) srvSpeed;
                }
                if (frame.has("volume")) {
                    int srvVol = Math.max(0, Math.min(100, frame.optInt("volume", targetVolumePct)));
                    if (srvVol != targetVolumePct) {
                        targetVolumePct = srvVol;
                        applySpeakerVolume(targetVolumePct, true);
                    }
                }
                synchronized (micPrebufLock) {
                    voiceReady = true;
                    SimpleWebSocket cur = voiceWs;
                    while (!micPrebuf.isEmpty()) {
                        byte[] chunk = micPrebuf.pollFirst();
                        if (chunk != null) {
                            micPrebufBytes = Math.max(0, micPrebufBytes - chunk.length);
                            if (cur != null && cur.isOpen()) {
                                cur.sendBinary(chunk, 0, chunk.length);
                            }
                        }
                    }
                    micPrebufBytes = 0;
                }
                sendLed("listening");
            } else if ("speech_started".equals(type) || "transcript_interim".equals(type)) {
                sendLed("listening");
            } else if ("transcript_final".equals(type)) {
                if (!voiceSpeaking) sendLed("thinking");
            } else if ("tts_start".equals(type)) {
                int sr = frame.optInt("sampleRate", 24000);
                if (sr >= 8000 && sr <= 48000 && sr != ttsSampleRate) {
                    ttsSampleRate = sr;
                    resetAudioTrack();
                }
                voiceSpeaking = true;
                sendLed("speaking");
            } else if ("tts_end".equals(type)) {
                voiceSpeaking = false;
                if (frame.optBoolean("interrupted", false)) {
                    voiceEndSessionPending = false;
                    resetAudioTrack();
                }
                if (voiceWs != null) sendLed("listening");
            } else if ("end_session".equals(type)) {
                voiceEndSessionPending = true;
            } else if ("turn_done".equals(type)) {
                voiceSpeaking = false;
                syncLocationModeWithTrip();
                if (voiceEndSessionPending) {
                    voiceEndSessionPending = false;
                    Log.i(TAG, "Voice session closed by assistant (end_session)");
                    stopVoiceSession();
                    return;
                }
                String err = frame.optString("error", "").trim();
                if (!err.isEmpty()) sendLed("error");
                else if (voiceWs != null) sendLed("listening");
            } else if ("show_card".equals(type)) {
                dispatchShowCard(frame);
                syncLocationModeWithTrip();
            } else if ("clear_card".equals(type)) {
                dispatchClearCard();
                syncLocationModeWithTrip();
            } else if ("voice_config".equals(type)) {
                if (!frame.isNull("playbackSpeed")) {
                    double srvSpeed = frame.optDouble("playbackSpeed", playbackSpeed);
                    if (srvSpeed >= 0.5 && srvSpeed <= 2.0) {
                        playbackSpeed = (float) srvSpeed;
                        Log.i(TAG, "Updated playbackSpeed=" + playbackSpeed);
                    }
                }
            } else if ("capture_image".equals(type)) {
                final String reqId = frame.optString("id", "");
                final String facing = frame.optString("facing", "back");
                executor.submit(() -> captureAndSendImage(reqId, facing));
            } else if ("error".equals(type)) {
                sendLed("error");
                stopVoiceSession();
            }
        } catch (Throwable ignored) {
        }
    }

    private boolean hasCameraCapability() {
        try {
            if (checkSelfPermission(android.Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
                return false;
            }
            CameraManager cm = getSystemService(CameraManager.class);
            return cm != null && cm.getCameraIdList().length > 0;
        } catch (Throwable ignored) {
            return false;
        }
    }

    private void sendCameraError(String reqId, String message) {
        try {
            SimpleWebSocket cur = voiceWs;
            if (cur != null && cur.isOpen()) {
                JSONObject err = new JSONObject();
                err.put("type", "image");
                if (reqId != null && !reqId.isEmpty()) err.put("id", reqId);
                err.put("error", message);
                cur.sendText(err.toString());
            }
        } catch (Throwable ignored) {
        }
    }

    private void captureAndSendImage(String reqId, String facing) {
        if (checkSelfPermission(android.Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            sendCameraError(reqId, "camera permission not granted");
            return;
        }
        CameraManager cm = getSystemService(CameraManager.class);
        if (cm == null) {
            sendCameraError(reqId, "camera service unavailable");
            return;
        }
        HandlerThread camThread = null;
        ImageReader reader = null;
        final CameraDevice[] devHolder = new CameraDevice[1];
        final CameraCaptureSession[] sessHolder = new CameraCaptureSession[1];
        final byte[][] jpegHolder = new byte[1][];
        final String[] errHolder = new String[1];
        try {
            int wantFacing = "front".equalsIgnoreCase(facing)
                    ? CameraCharacteristics.LENS_FACING_FRONT
                    : CameraCharacteristics.LENS_FACING_BACK;
            String selectedId = null;
            for (String cid : cm.getCameraIdList()) {
                CameraCharacteristics cc = cm.getCameraCharacteristics(cid);
                Integer lens = cc.get(CameraCharacteristics.LENS_FACING);
                if (lens != null && lens == wantFacing) {
                    selectedId = cid;
                    break;
                }
            }
            if (selectedId == null) {
                String[] all = cm.getCameraIdList();
                if (all.length == 0) {
                    sendCameraError(reqId, "no camera available");
                    return;
                }
                selectedId = all[0];
            }

            camThread = new HandlerThread("mayphus-cam");
            camThread.start();
            final Handler handler = new Handler(camThread.getLooper());
            reader = ImageReader.newInstance(640, 480, ImageFormat.JPEG, 2);
            final CountDownLatch openLatch = new CountDownLatch(1);
            final CountDownLatch imgLatch = new CountDownLatch(1);

            reader.setOnImageAvailableListener(r -> {
                Image img = null;
                try {
                    img = r.acquireLatestImage();
                    if (img != null) {
                        Image.Plane[] planes = img.getPlanes();
                        if (planes != null && planes.length > 0) {
                            ByteBuffer buf = planes[0].getBuffer();
                            byte[] out = new byte[buf.remaining()];
                            buf.get(out);
                            if (jpegHolder[0] == null) {
                                jpegHolder[0] = out;
                                imgLatch.countDown();
                            }
                        }
                    }
                } catch (Throwable t) {
                    errHolder[0] = t.getMessage();
                    imgLatch.countDown();
                } finally {
                    if (img != null) img.close();
                }
            }, handler);

            final ImageReader finalReader = reader;
            cm.openCamera(selectedId, new CameraDevice.StateCallback() {
                @Override
                public void onOpened(CameraDevice camera) {
                    devHolder[0] = camera;
                    try {
                        camera.createCaptureSession(
                                Collections.singletonList(finalReader.getSurface()),
                                new CameraCaptureSession.StateCallback() {
                                    @Override
                                    public void onConfigured(CameraCaptureSession session) {
                                        sessHolder[0] = session;
                                        try {
                                            CaptureRequest.Builder req =
                                                    camera.createCaptureRequest(CameraDevice.TEMPLATE_STILL_CAPTURE);
                                            req.addTarget(finalReader.getSurface());
                                            req.set(CaptureRequest.CONTROL_AF_MODE,
                                                    CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE);
                                            req.set(CaptureRequest.JPEG_QUALITY, (byte) 75);
                                            session.capture(req.build(), null, handler);
                                        } catch (Throwable t) {
                                            errHolder[0] = t.getMessage();
                                            imgLatch.countDown();
                                        }
                                        openLatch.countDown();
                                    }

                                    @Override
                                    public void onConfigureFailed(CameraCaptureSession session) {
                                        errHolder[0] = "camera session configure failed";
                                        openLatch.countDown();
                                        imgLatch.countDown();
                                    }
                                },
                                handler);
                    } catch (Throwable t) {
                        errHolder[0] = t.getMessage();
                        openLatch.countDown();
                        imgLatch.countDown();
                    }
                }

                @Override
                public void onDisconnected(CameraDevice camera) {
                    errHolder[0] = "camera disconnected";
                    openLatch.countDown();
                    imgLatch.countDown();
                }

                @Override
                public void onError(CameraDevice camera, int error) {
                    errHolder[0] = "camera error " + error;
                    openLatch.countDown();
                    imgLatch.countDown();
                }
            }, handler);

            if (!openLatch.await(3, TimeUnit.SECONDS)) {
                sendCameraError(reqId, "camera open timed out");
                return;
            }
            if (!imgLatch.await(4, TimeUnit.SECONDS) || jpegHolder[0] == null) {
                sendCameraError(reqId, errHolder[0] != null ? errHolder[0] : "camera capture timed out");
                return;
            }
            String b64 = Base64.encodeToString(jpegHolder[0], Base64.NO_WRAP);
            SimpleWebSocket cur = voiceWs;
            if (cur != null && cur.isOpen()) {
                JSONObject frame = new JSONObject();
                frame.put("type", "image");
                if (reqId != null && !reqId.isEmpty()) frame.put("id", reqId);
                frame.put("mimeType", "image/jpeg");
                frame.put("data", b64);
                cur.sendText(frame.toString());
                Log.i(TAG, "Sent camera snapshot bytes=" + jpegHolder[0].length);
            }
        } catch (Throwable t) {
            sendCameraError(reqId, t.getMessage() != null ? t.getMessage() : "camera error");
        } finally {
            try {
                if (sessHolder[0] != null) sessHolder[0].close();
            } catch (Throwable ignored) {
            }
            try {
                if (devHolder[0] != null) devHolder[0].close();
            } catch (Throwable ignored) {
            }
            try {
                if (reader != null) reader.close();
            } catch (Throwable ignored) {
            }
            if (camThread != null) {
                camThread.quitSafely();
            }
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
    private void dispatchShowCard(JSONObject card) {
        try {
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
            String raw = card.toString();
            Log.i(TAG, "dispatchShowCard: " + raw);
            Intent act = new Intent(this, BlackHomeActivity.class);
            act.setAction(BlackHomeActivity.ACTION_SHOW_CARD);
            act.putExtra(BlackHomeActivity.EXTRA_CARD_JSON, raw);
            act.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_SINGLE_TOP);
            startActivity(act);

            Intent b = new Intent(BlackHomeActivity.ACTION_SHOW_CARD);
            b.setPackage(getPackageName());
            b.putExtra(BlackHomeActivity.EXTRA_CARD_JSON, raw);
            sendBroadcast(b);
        } catch (Throwable err) {
            Log.w(TAG, "dispatchShowCard failed: " + err.getMessage());
        }
    }

    private void registerA2uiActionReceiver() {
        android.content.IntentFilter filter =
                new android.content.IntentFilter(BlackHomeActivity.ACTION_A2UI_ACTION);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            registerReceiver(a2uiActionReceiver, filter, android.content.Context.RECEIVER_NOT_EXPORTED);
        } else {
            registerReceiver(a2uiActionReceiver, filter);
        }
    }

    private void handleA2uiAction(String rawActionJson) {
        try {
            JSONObject act = new JSONObject(rawActionJson);
            String name = act.optString("name", "").trim();
            JSONObject context = act.optJSONObject("context");
            if (context == null) context = new JSONObject();
            if (name.isEmpty()) return;
            if ("dismiss".equals(name)) {
                dispatchClearCard();
                return;
            }
            SimpleWebSocket cur = voiceWs;
            if (cur != null && cur.isOpen()) {
                JSONObject frame = new JSONObject();
                frame.put("type", "a2ui_action");
                frame.put("name", name);
                frame.put("context", context);
                cur.sendText(frame.toString());
                return;
            }
            final String actionName = name;
            final JSONObject actionCtx = context;
            executor.submit(() -> {
                java.net.HttpURLConnection conn = null;
                try {
                    String targetBase = localCoreStarted ? "http://127.0.0.1:9123" : baseUrl;
                    String url = targetBase.replaceAll("/+$", "") + "/api/a2ui/action";
                    conn = (java.net.HttpURLConnection) new java.net.URL(url).openConnection();
                    conn.setRequestMethod("POST");
                    conn.setDoOutput(true);
                    conn.setConnectTimeout(4000);
                    conn.setReadTimeout(6000);
                    conn.setRequestProperty("Content-Type", "application/json");
                    for (Map.Entry<String, String> h : authHeaders().entrySet()) {
                        conn.setRequestProperty(h.getKey(), h.getValue());
                    }
                    JSONObject body = new JSONObject();
                    body.put("name", actionName);
                    body.put("context", actionCtx);
                    byte[] bytes = body.toString().getBytes(java.nio.charset.StandardCharsets.UTF_8);
                    try (java.io.OutputStream out = conn.getOutputStream()) {
                        out.write(bytes);
                    }
                    java.io.InputStream in = conn.getResponseCode() >= 400
                            ? conn.getErrorStream()
                            : conn.getInputStream();
                    if (in == null) return;
                    String respStr;
                    try (java.io.BufferedReader br = new java.io.BufferedReader(
                            new java.io.InputStreamReader(in, java.nio.charset.StandardCharsets.UTF_8))) {
                        StringBuilder sb = new StringBuilder();
                        String line;
                        while ((line = br.readLine()) != null) sb.append(line);
                        respStr = sb.toString();
                    }
                    JSONObject resp = new JSONObject(respStr);
                    if (resp.optBoolean("clearCard", false)) {
                        dispatchClearCard();
                    } else if (resp.has("card") && resp.optJSONObject("card") != null) {
                        dispatchShowCard(resp.optJSONObject("card"));
                    }
                } catch (Throwable err) {
                    Log.w(TAG, "A2UI action POST failed: " + err.getMessage());
                } finally {
                    if (conn != null) conn.disconnect();
                }
            });
        } catch (Throwable err) {
            Log.w(TAG, "Invalid A2UI action JSON: " + err.getMessage());
        }
    }

    private void dispatchClearCard() {
        releaseScreenWakeLock();
        syncLocationModeWithTrip();
        try {
            Intent b = new Intent(BlackHomeActivity.ACTION_CLEAR_CARD);
            b.setPackage(getPackageName());
            sendBroadcast(b);
        } catch (Throwable ignored) {
        }
    }

    private void startMicCapture() {
        executor.execute(() -> {
            int sampleRate = 16000;
            int minBuf = AudioRecord.getMinBufferSize(
                    sampleRate, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
            AudioRecord rec = null;
            try {
                rec = new AudioRecord(
                        MediaRecorder.AudioSource.VOICE_COMMUNICATION,
                        sampleRate,
                        AudioFormat.CHANNEL_IN_MONO,
                        AudioFormat.ENCODING_PCM_16BIT,
                        Math.max(minBuf, 6400));
                if (rec.getState() != AudioRecord.STATE_INITIALIZED) {
                    rec.release();
                    rec = new AudioRecord(
                            MediaRecorder.AudioSource.MIC,
                            sampleRate,
                            AudioFormat.CHANNEL_IN_MONO,
                            AudioFormat.ENCODING_PCM_16BIT,
                            Math.max(minBuf, 6400));
                }
                if (rec.getState() != AudioRecord.STATE_INITIALIZED) {
                    Log.e(TAG, "AudioRecord init failed");
                    sendLed("error");
                    stopVoiceSession();
                    return;
                }
                int sessionId = rec.getAudioSessionId();
                if (AcousticEchoCanceler.isAvailable()) {
                    aec = AcousticEchoCanceler.create(sessionId);
                    if (aec != null) aec.setEnabled(true);
                }
                if (NoiseSuppressor.isAvailable()) {
                    ns = NoiseSuppressor.create(sessionId);
                    if (ns != null) ns.setEnabled(true);
                }
                audioRecord = rec;
                rec.startRecording();
                byte[] buf = new byte[1280]; // 40ms @ 16kHz mono PCM16
                while (running && voiceWs != null) {
                    int n = rec.read(buf, 0, buf.length);
                    if (n > 0) {
                        synchronized (micPrebufLock) {
                            if (!voiceReady) {
                                byte[] copy = new byte[n];
                                System.arraycopy(buf, 0, copy, 0, n);
                                while (!micPrebuf.isEmpty() && micPrebufBytes + n > MIC_PREBUF_MAX_BYTES) {
                                    byte[] dropped = micPrebuf.pollFirst();
                                    if (dropped != null) {
                                        micPrebufBytes = Math.max(0, micPrebufBytes - dropped.length);
                                    }
                                }
                                micPrebuf.addLast(copy);
                                micPrebufBytes += n;
                            } else {
                                SimpleWebSocket ws = voiceWs;
                                if (ws != null && ws.isOpen()) {
                                    ws.sendBinary(buf, 0, n);
                                }
                            }
                        }
                    } else if (n < 0) {
                        break;
                    }
                }
            } catch (Throwable err) {
                Log.w(TAG, "Mic capture error: " + err.getMessage());
                sendLed("error");
            } finally {
                if (rec != null) {
                    try {
                        rec.stop();
                    } catch (Throwable ignored) {
                    }
                    try {
                        rec.release();
                    } catch (Throwable ignored) {
                    }
                }
            }
        });
    }

    private synchronized void writePcmPlayback(byte[] pcm) {
        if (pcm.length == 0 || voiceWs == null) return;
        try {
            if (audioTrack == null) {
                ensureSpeakerVolume();
                int minBuf = AudioTrack.getMinBufferSize(
                        ttsSampleRate, AudioFormat.CHANNEL_OUT_MONO, AudioFormat.ENCODING_PCM_16BIT);
                audioTrack = new AudioTrack.Builder()
                        .setAudioAttributes(new AudioAttributes.Builder()
                                .setUsage(AudioAttributes.USAGE_MEDIA)
                                .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                                .build())
                        .setAudioFormat(new AudioFormat.Builder()
                                .setSampleRate(ttsSampleRate)
                                .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                                .build())
                        .setTransferMode(AudioTrack.MODE_STREAM)
                        .setBufferSizeInBytes(Math.max(minBuf, 16384))
                        .build();
                preferBuiltInSpeaker(audioTrack);
                applyPlaybackSpeed(audioTrack);
                audioTrack.play();
            }
            audioTrack.write(pcm, 0, pcm.length);
        } catch (Throwable err) {
            Log.w(TAG, "AudioTrack write error: " + err.getMessage());
        }
    }

    private synchronized void resetAudioTrack() {
        if (audioTrack != null) {
            try {
                audioTrack.pause();
                audioTrack.flush();
                audioTrack.release();
            } catch (Throwable ignored) {
            }
            audioTrack = null;
        }
    }

    private void stopVoiceSession() {
        synchronized (voiceLock) {
            voiceReady = false;
            voiceSpeaking = false;
            voiceEndSessionPending = false;
            synchronized (micPrebufLock) {
                micPrebuf.clear();
                micPrebufBytes = 0;
            }
            SimpleWebSocket ws = voiceWs;
            voiceWs = null;
            if (ws != null) {
                try {
                    if (ws.isOpen()) ws.sendText("{\"type\":\"stop\"}");
                } catch (Throwable ignored) {
                }
                ws.close();
            }
            if (audioRecord != null) {
                try {
                    audioRecord.stop();
                } catch (Throwable ignored) {
                }
                audioRecord = null;
            }
            if (aec != null) {
                try {
                    aec.release();
                } catch (Throwable ignored) {
                }
                aec = null;
            }
            if (ns != null) {
                try {
                    ns.release();
                } catch (Throwable ignored) {
                }
                ns = null;
            }
            resetAudioTrack();
            if (!"error".equals(currentLedState)) sendLed("idle");
        }
    }
}
