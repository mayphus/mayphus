package org.mayphus.node;

public final class NativeCore {
    static {
        System.loadLibrary("mayphus_core");
    }

    public static native void start(String dataDir, String apiKey, String peerUrl, String amapKey);
    public static native String setLocation(String lonLat);
}
