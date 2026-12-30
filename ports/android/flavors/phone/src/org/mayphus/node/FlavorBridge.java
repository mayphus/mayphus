package org.mayphus.node;

import android.content.Context;
import android.content.Intent;
import java.util.function.BiConsumer;
import java.util.function.BooleanSupplier;
import java.util.function.Consumer;
import org.json.JSONArray;
import org.json.JSONObject;

/** Normal non-root Android phone app flavor hooks. */
final class FlavorBridge {
    static boolean isAppliance() {
        return false;
    }

    static String defaultNodeId() {
        return "android-phone";
    }

    static String displayName() {
        return "Android Phone";
    }

    static String nodeKind() {
        return "android";
    }

    static String notificationText() {
        return "Connected";
    }

    static boolean keepIdleWakeLock() {
        return false;
    }

    static boolean forceInitialVolume() {
        return false;
    }

    static boolean allowCameraFgs() {
        return false;
    }

    static boolean wakeActivityOnCard() {
        return false;
    }

    static Intent createMainActivityIntent(Context ctx) {
        return new Intent(ctx, PhoneMainActivity.class);
    }

    static boolean hasCameraCapability(Context ctx) {
        return false;
    }

    static void captureAndSendImage(
            Context ctx,
            SimpleWebSocket ws,
            String reqId,
            String facing,
            float zoom,
            Consumer<String> onPreviewDataUri) {
    }

    void start(
            Context ctx,
            boolean localCoreStarted,
            Consumer<JSONObject> onCard,
            Consumer<String> onCue,
            BooleanSupplier isCoreReady,
            BiConsumer<Boolean, Boolean> onCallState) {
    }

    void stop() {
    }

    void syncLocationModeWithTrip() {
    }

    void refreshSingleLocation() {
    }

    void recordIncomingSms(String sender, String body, long timestampMs) {
    }

    void configureWhitelist(String whitelist) {
    }

    boolean isNumberAllowed(String number) {
        return false;
    }

    String primaryAllowedNumber() {
        return "";
    }

    boolean isPrimaryNumber(String number) {
        return false;
    }

    boolean hangupActiveCall() {
        return false;
    }

    void appendCapabilitiesAndTools(JSONArray caps, JSONArray tools) {
    }

    String[] handleToolCall(String toolName, JSONObject args, Consumer<String> sendLed) {
        return null;
    }
}
