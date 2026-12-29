package org.mayphus.node;

public final class NativeCore {
    static {
        System.loadLibrary("mayphus_android");
    }

    public static native void start(
            String dataDir,
            String apiKey,
            String llmApiKey,
            String peerUrl,
            String amapKey,
            String token,
            String nodeId);

    public static native String setLocation(String lonLat);

    public static native boolean hasActiveTrip();

    public static native boolean isNavigationConfigured();
}
