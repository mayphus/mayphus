package org.mayphus.node;

import org.json.JSONObject;

public final class NativeCore {
    static {
        System.loadLibrary("mayphus_android");
    }

    public interface ToolHandler {
        String execute(String toolName, String argsJson);
    }

    private static volatile ToolHandler toolHandler;

    public static void setToolHandler(ToolHandler handler) {
        toolHandler = handler;
    }

    public static String invokeJavaTool(String toolName, String argsJson) {
        ToolHandler handler = toolHandler;
        if (handler == null) {
            return errorJson("Java tool handler not registered");
        }
        try {
            String out = handler.execute(toolName, argsJson != null ? argsJson : "{}");
            return out != null ? out : errorJson("empty tool result");
        } catch (Throwable err) {
            String msg = err.getMessage();
            return errorJson(msg != null && !msg.isEmpty() ? msg : "tool execution failed");
        }
    }

    private static String errorJson(String msg) {
        try {
            return new JSONObject().put("ok", false).put("error", msg).toString();
        } catch (Throwable ignored) {
            return "{\"ok\":false,\"error\":\"tool error\"}";
        }
    }

    public static native void start(
            String dataDir,
            String apiKey,
            String llmApiKey,
            String peerUrl,
            String amapKey,
            String token,
            String nodeId,
            String featuresJson,
            String toolsJson);

    public static native String setLocation(String lonLat);

    public static native boolean hasActiveTrip();

    public static native boolean isNavigationConfigured();

    public static native boolean visionInit(String modelPath);

    public static native String visionDetect(byte[] rgb, int width, int height);

    public static native void visionResetTracker();
}
