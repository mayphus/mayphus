package org.mayphus.node;

import android.content.Context;
import android.content.Intent;
import android.telephony.TelephonyManager;
import android.util.Base64;
import android.util.Log;
import java.util.function.BiConsumer;
import java.util.function.BooleanSupplier;
import java.util.function.Consumer;
import org.json.JSONArray;
import org.json.JSONObject;

/** Appliance (Xiaomi Mi 8 headless) flavor hooks. */
final class FlavorBridge {
    private static final String TAG = "MayphusNode";

    private Context appContext;
    private Consumer<JSONObject> onCardHandler;
    private LocationCopilotHelper locationHelper;
    private TelephonyHelper telephonyHelper;
    private TailscaleWifiHelper tailscaleHelper;

    static boolean isAppliance() {
        return true;
    }

    static String defaultNodeId() {
        return "mi8";
    }

    static String displayName() {
        return "Mi 8";
    }

    static String nodeKind() {
        return "android";
    }

    static String notificationText() {
        return "Headless node active";
    }

    static boolean keepIdleWakeLock() {
        return true;
    }

    static boolean forceInitialVolume() {
        return true;
    }

    static boolean allowCameraFgs() {
        return true;
    }

    static boolean wakeActivityOnCard() {
        return true;
    }

    static Intent createMainActivityIntent(Context ctx) {
        return new Intent(ctx, BlackHomeActivity.class);
    }

    static boolean hasCameraCapability(Context ctx) {
        return CameraCaptureHelper.hasCameraCapability(ctx);
    }

    static void captureAndSendImage(
            Context ctx,
            SimpleWebSocket ws,
            String reqId,
            String facing,
            float zoom,
            Consumer<String> onPreviewDataUri) {
        CameraCaptureHelper.captureAndSendImage(ctx, ws, reqId, facing, zoom, onPreviewDataUri);
    }

    void start(
            Context ctx,
            boolean localCoreStarted,
            Consumer<JSONObject> onCard,
            Consumer<String> onCue,
            BooleanSupplier isCoreReady,
            BiConsumer<Boolean, Boolean> onCallState) {
        this.appContext = ctx.getApplicationContext();
        this.onCardHandler = onCard;
        if (localCoreStarted && NativeCore.isNavigationConfigured()) {
            locationHelper = new LocationCopilotHelper(ctx, onCard, onCue, isCoreReady);
            locationHelper.start();
        } else {
            locationHelper = null;
            Log.i(TAG, "LocationCopilotHelper disabled (AMAP_KEY not configured)");
        }
        telephonyHelper = new TelephonyHelper(
                ctx,
                (state, active) -> onCallState.accept(active, state == TelephonyManager.CALL_STATE_RINGING));
        telephonyHelper.start();
        tailscaleHelper = new TailscaleWifiHelper(ctx);
        tailscaleHelper.start();
    }

    void stop() {
        if (tailscaleHelper != null) {
            tailscaleHelper.stop();
            tailscaleHelper = null;
        }
        if (locationHelper != null) {
            locationHelper.stop();
            locationHelper = null;
        }
        if (telephonyHelper != null) {
            telephonyHelper.stop();
            telephonyHelper = null;
        }
    }

    void syncLocationModeWithTrip() {
        if (locationHelper != null) {
            locationHelper.syncModeWithTrip();
        }
    }

    void refreshSingleLocation() {
        if (locationHelper != null) {
            locationHelper.refreshSingleLocation();
        }
    }

    void recordIncomingSms(String sender, String body, long timestampMs) {
        if (telephonyHelper != null) {
            telephonyHelper.recordIncomingSms(sender, body, timestampMs);
        }
    }

    void configureWhitelist(String whitelist) {
        TelephonyHelper.setWhitelist(whitelist);
    }

    boolean isNumberAllowed(String number) {
        return TelephonyHelper.isNumberAllowedStatic(number);
    }

    String primaryAllowedNumber() {
        return TelephonyHelper.getPrimaryAllowedNumber();
    }

    boolean isPrimaryNumber(String number) {
        String primary = TelephonyHelper.getPrimaryAllowedNumber();
        return !primary.isEmpty() && primary.equals(TelephonyHelper.normalizeNumber(number));
    }

    boolean hangupActiveCall() {
        return MayphusInCallService.hangupActiveCall();
    }

    void appendCapabilitiesAndTools(JSONArray caps, JSONArray tools) throws Exception {
        caps.put("led");
        caps.put("phone");
        caps.put("sms");

        tools.put(MayphusVoiceService.makeTool(
                "camera_capture",
                "Low-level camera frame capture returning base64 JPEG from Mi 8 (back or front, optional 1.0-4.0x digital zoom, optional normalized cropBox). Consumed by general camera_look.",
                new String[]{},
                new JSONObject()
                        .put("facing", new JSONObject().put("type", "string").put("description", "back (default) or front"))
                        .put("zoom", new JSONObject().put("type", "number").put("description", "Optional digital zoom 1.0-4.0"))
                        .put("showOnScreen", new JSONObject().put("type", "boolean").put("description", "Preview snapshot on Mi 8 OLED screen (default true)"))
                        .put("cropBox", new JSONObject().put("type", "array").put("description", "Optional normalized [x1,y1,x2,y2] smart-crop region"))));
        tools.put(MayphusVoiceService.makeTool(
                "camera_viewfinder",
                "Open or close Mi 8's live Camera2 OLED viewfinder with on-device YOLO11n detection and object tracking.",
                new String[]{"action"},
                new JSONObject()
                        .put("action", new JSONObject().put("type", "string").put("description", "open | close | status"))
                        .put("facing", new JSONObject().put("type", "string").put("description", "back (default) or front"))
                        .put("zoom", new JSONObject().put("type", "number").put("description", "Optional digital zoom 1.0-4.0"))));

        tools.put(MayphusVoiceService.makeTool(
                "led_set",
                "Set hardware white breath LED state (idle | connecting | listening | thinking | speaking | alert | error | pulse).",
                new String[]{"state"},
                new JSONObject().put("state", new JSONObject().put("type", "string"))));
        tools.put(MayphusVoiceService.makeTool(
                "phone_call",
                "Place a cellular phone call from Mi 8 (restricted to whitelisted owner numbers; defaults to owner if 'to' is omitted). Provide 'purpose' so the AI states why it is calling when answered.",
                new String[]{},
                new JSONObject()
                        .put("to", new JSONObject().put("type", "string").put("description", "Whitelisted phone number; omit to call owner"))
                        .put("purpose", new JSONObject().put("type", "string").put("description", "Brief reason/message to speak when answered"))));
        tools.put(MayphusVoiceService.makeTool(
                "phone_hangup",
                "Hang up the currently active cellular phone call on Mi 8.",
                new String[]{},
                new JSONObject()));
        tools.put(MayphusVoiceService.makeTool(
                "phone_dtmf",
                "Send DTMF keypad digits (0-9, *, #) during an active cellular phone call on Mi 8.",
                new String[]{"digits"},
                new JSONObject().put("digits", new JSONObject().put("type", "string"))));
        tools.put(MayphusVoiceService.makeTool(
                "sms_send",
                "Send an SMS text message from Mi 8 (restricted to whitelisted owner numbers; defaults to owner if 'to' is omitted). Keep plain-text messages concise (<= 60 Chinese chars / 1 SMS segment when possible).",
                new String[]{"text"},
                new JSONObject()
                        .put("to", new JSONObject().put("type", "string").put("description", "Whitelisted phone number; omit to text owner"))
                        .put("text", new JSONObject().put("type", "string"))));
        tools.put(MayphusVoiceService.makeTool(
                "sms_list",
                "Read recent SMS messages and verification codes received on Mi 8.",
                new String[]{},
                new JSONObject().put("limit", new JSONObject().put("type", "number"))));
    }

    String[] handleToolCall(String toolName, JSONObject args, Consumer<String> sendLed) throws Exception {
        if ("camera_viewfinder".equals(toolName)) {
            if (appContext == null) {
                return new String[]{"err", "Camera context unavailable"};
            }
            String action = args.optString("action", "open").trim().toLowerCase();
            if ("status".equals(action)) {
                JSONObject st = new JSONObject();
                st.put("open", CameraViewfinderOverlay.isActive());
                st.put("facing", CameraViewfinderOverlay.activeFacing());
                st.put("detections", CameraViewfinderOverlay.latestDetectionsJson());
                return new String[]{"ok", st.toString()};
            }
            String facing = args.optString("facing", "back").trim();
            float zoom = (float) args.optDouble("zoom", 1.0);
            if ("open".equals(action) || "preview".equals(action)) {
                try {
                    Intent act = new Intent(appContext, BlackHomeActivity.class);
                    act.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_SINGLE_TOP);
                    act.putExtra("viewfinder_action", "open");
                    act.putExtra("facing", facing);
                    act.putExtra("zoom", zoom);
                    appContext.startActivity(act);
                } catch (Throwable ignored) {
                }
            }
            Intent b = new Intent(BlackHomeActivity.ACTION_VIEWFINDER);
            b.setPackage(appContext.getPackageName());
            b.putExtra("viewfinder_action", "close".equals(action) ? "close" : "open");
            b.putExtra("facing", facing);
            b.putExtra("zoom", zoom);
            appContext.sendBroadcast(b);
            return new String[]{"ok", "close".equals(action) ? "Viewfinder closed" : "Live viewfinder opened"};
        }
        if ("camera_capture".equals(toolName)) {
            if (appContext == null) {
                return new String[]{"err", "Camera context unavailable"};
            }
            String facing = args.optString("facing", "back").trim();
            float zoom = (float) args.optDouble("zoom", 1.0);
            boolean showOnScreen = args.optBoolean("showOnScreen", !CameraViewfinderOverlay.isActive());
            float[] cropBox = null;
            JSONArray cropArr = args.optJSONArray("cropBox");
            if (cropArr != null && cropArr.length() == 4) {
                cropBox = new float[]{
                        (float) cropArr.optDouble(0, 0.0),
                        (float) cropArr.optDouble(1, 0.0),
                        (float) cropArr.optDouble(2, 1.0),
                        (float) cropArr.optDouble(3, 1.0)
                };
            }
            sendLed.accept("pulse");
            CameraCaptureHelper.Snapshot snap =
                    CameraCaptureHelper.captureSnapshot(appContext, facing, zoom, cropBox);
            String b64 = Base64.encodeToString(snap.jpeg, Base64.NO_WRAP);
            if (showOnScreen && !CameraViewfinderOverlay.isActive() && onCardHandler != null) {
                JSONObject card = MayphusVoiceService.buildCameraPreviewCard("data:image/jpeg;base64," + b64);
                if (card != null) {
                    onCardHandler.accept(card);
                }
            }
            JSONObject res = new JSONObject();
            res.put("captured", true);
            res.put("mimeType", "image/jpeg");
            res.put("data", b64);
            res.put("facing", snap.facing);
            res.put("width", snap.width);
            res.put("height", snap.height);
            res.put("orientation", snap.orientation);
            res.put("zoom", snap.appliedZoom);
            res.put("warmupFrames", snap.warmupFrames);
            res.put("bytes", snap.jpeg.length);
            res.put("elapsedMs", snap.elapsedMs);
            JSONArray dets = CameraViewfinderOverlay.latestDetectionsJson();
            if (dets.length() > 0) {
                res.put("detections", dets);
            }
            return new String[]{"ok", res.toString()};
        }
        if ("led_set".equals(toolName)) {
            String state = args.optString("state", "idle").trim();
            sendLed.accept(state);
            return new String[]{"ok", "LED set to " + state};
        }
        if ("phone_call".equals(toolName)) {
            String to = args.optString("to", "").trim();
            String purpose = args.optString("purpose", "").trim();
            if (telephonyHelper == null) {
                return new String[]{"err", "Telephony unavailable"};
            }
            return new String[]{"ok", "Calling " + telephonyHelper.placeCall(to, purpose)};
        }
        if ("phone_hangup".equals(toolName)) {
            boolean hungUp = MayphusInCallService.hangupActiveCall();
            return hungUp
                    ? new String[]{"ok", "Hanging up active call"}
                    : new String[]{"err", "No active call"};
        }
        if ("phone_dtmf".equals(toolName)) {
            String digits = args.optString("digits", "").trim();
            boolean sent = MayphusInCallService.sendDtmf(digits);
            return sent
                    ? new String[]{"ok", "Sending DTMF " + digits}
                    : new String[]{"err", "No active call or empty digits"};
        }
        if ("sms_send".equals(toolName)) {
            String to = args.optString("to", "").trim();
            String text = args.optString("text", "").trim();
            if (telephonyHelper == null) {
                return new String[]{"err", "Telephony unavailable"};
            }
            return new String[]{"ok", "Sent SMS to " + telephonyHelper.sendSms(to, text)};
        }
        if ("sms_list".equals(toolName)) {
            int limit = args.optInt("limit", 10);
            JSONArray messages = telephonyHelper != null
                    ? telephonyHelper.readRecentSms(limit)
                    : new JSONArray();
            JSONObject res = new JSONObject();
            res.put("messages", messages);
            return new String[]{"ok", res.toString()};
        }
        return null;
    }
}
