package org.mayphus.node;

import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkRequest;
import android.net.TransportInfo;
import android.net.wifi.WifiInfo;
import android.net.wifi.WifiManager;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import java.io.File;
import java.io.FileInputStream;
import java.util.HashSet;
import java.util.Properties;
import java.util.Set;

/**
 * Automatically disconnects Tailscale VPN when Mi 8 is on the trusted home Wi-Fi
 * (default SSID "echo", overridable via HOME_WIFI_SSID in config.properties) and
 * reconnects Tailscale (using its configured home "router" exit node) whenever Mi 8
 * moves onto cellular 4G/5G or any external Wi-Fi network.
 */
final class TailscaleWifiHelper {
    private static final String TAG = "MayphusNode";
    private static final String TAILSCALE_PKG = "com.tailscale.ipn";
    private static final String TAILSCALE_RECEIVER = "com.tailscale.ipn.IPNReceiver";
    private static final String ACTION_CONNECT = "com.tailscale.ipn.CONNECT_VPN";
    private static final String ACTION_DISCONNECT = "com.tailscale.ipn.DISCONNECT_VPN";
    private static final String DEFAULT_HOME_SSID = "echo";
    private static final long DEBOUNCE_MS = 2000L;

    private final Context ctx;
    private final Handler handler = new Handler(Looper.getMainLooper());
    private final Set<String> homeSsids = new HashSet<>();
    private ConnectivityManager cm;
    private ConnectivityManager.NetworkCallback callback;
    private Boolean lastDesiredConnected = null;
    private final Runnable evaluateTask = this::evaluateNow;

    TailscaleWifiHelper(Context ctx) {
        this.ctx = ctx.getApplicationContext();
        loadHomeSsids();
    }

    private void loadHomeSsids() {
        homeSsids.clear();
        String raw = "";
        try {
            File f = new File(ctx.getFilesDir(), "config.properties");
            if (f.isFile()) {
                Properties p = new Properties();
                try (FileInputStream fis = new FileInputStream(f)) {
                    p.load(fis);
                }
                raw = p.getProperty("HOME_WIFI_SSID", "").trim();
            }
        } catch (Throwable ignored) {
        }
        if (raw.isEmpty()) {
            raw = DEFAULT_HOME_SSID;
        }
        for (String part : raw.split(",")) {
            String s = stripQuotes(part);
            if (!s.isEmpty()) {
                homeSsids.add(s);
            }
        }
    }

    void start() {
        if (!isTailscaleInstalled()) {
            Log.i(TAG, "TailscaleWifiHelper: com.tailscale.ipn not installed; inactive");
            return;
        }
        cm = ctx.getSystemService(ConnectivityManager.class);
        if (cm == null) {
            return;
        }
        callback = new ConnectivityManager.NetworkCallback(
                ConnectivityManager.NetworkCallback.FLAG_INCLUDE_LOCATION_INFO) {
            @Override
            public void onAvailable(Network network) {
                scheduleEvaluate();
            }

            @Override
            public void onLost(Network network) {
                scheduleEvaluate();
            }

            @Override
            public void onCapabilitiesChanged(Network network, NetworkCapabilities caps) {
                scheduleEvaluate();
            }
        };
        try {
            cm.registerNetworkCallback(
                    new NetworkRequest.Builder()
                            .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                            .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                            .build(),
                    callback);
            Log.i(TAG, "TailscaleWifiHelper active (skip home Wi-Fi SSIDs=" + homeSsids + ")");
        } catch (Throwable t) {
            Log.w(TAG, "TailscaleWifiHelper registerNetworkCallback failed: " + t.getMessage());
            callback = null;
        }
        scheduleEvaluate();
    }

    void stop() {
        handler.removeCallbacks(evaluateTask);
        if (cm != null && callback != null) {
            try {
                cm.unregisterNetworkCallback(callback);
            } catch (Throwable ignored) {
            }
        }
        callback = null;
        lastDesiredConnected = null;
    }

    private void scheduleEvaluate() {
        handler.removeCallbacks(evaluateTask);
        handler.postDelayed(evaluateTask, DEBOUNCE_MS);
    }

    private boolean isTailscaleInstalled() {
        try {
            ctx.getPackageManager().getPackageInfo(TAILSCALE_PKG, 0);
            return true;
        } catch (Throwable ignored) {
            return false;
        }
    }

    private static String stripQuotes(String raw) {
        if (raw == null) return "";
        String s = raw.trim();
        if (s.length() >= 2 && s.startsWith("\"") && s.endsWith("\"")) {
            s = s.substring(1, s.length() - 1).trim();
        }
        if ("<unknown ssid>".equalsIgnoreCase(s)) {
            return "";
        }
        return s;
    }

    private String readWifiSsid(NetworkCapabilities caps) {
        if (caps != null) {
            TransportInfo ti = caps.getTransportInfo();
            if (ti instanceof WifiInfo) {
                String s = stripQuotes(((WifiInfo) ti).getSSID());
                if (!s.isEmpty()) return s;
            }
        }
        try {
            WifiManager wm = ctx.getSystemService(WifiManager.class);
            if (wm != null) {
                WifiInfo info = wm.getConnectionInfo();
                if (info != null) {
                    return stripQuotes(info.getSSID());
                }
            }
        } catch (Throwable ignored) {
        }
        return "";
    }

    private void evaluateNow() {
        if (cm == null || !isTailscaleInstalled()) {
            return;
        }
        boolean onHomeWifi = false;
        boolean hasOtherInternet = false;
        String detectedSsid = "";

        try {
            for (Network net : cm.getAllNetworks()) {
                NetworkCapabilities caps = cm.getNetworkCapabilities(net);
                if (caps == null) continue;
                if (caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)) continue;
                if (!caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)) continue;

                if (caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)) {
                    String ssid = readWifiSsid(caps);
                    if (!ssid.isEmpty()) {
                        detectedSsid = ssid;
                    }
                    if (!ssid.isEmpty() && homeSsids.contains(ssid)) {
                        onHomeWifi = true;
                    } else {
                        hasOtherInternet = true;
                    }
                } else if (caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR)
                        || caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)) {
                    hasOtherInternet = true;
                }
            }
        } catch (Throwable t) {
            Log.w(TAG, "TailscaleWifiHelper inspect networks failed: " + t.getMessage());
            return;
        }

        if (!onHomeWifi && !hasOtherInternet) {
            // No active internet transport (e.g. mid-handoff or offline); wait for next callback.
            return;
        }

        boolean wantConnected = !onHomeWifi;
        if (lastDesiredConnected != null && lastDesiredConnected == wantConnected) {
            return;
        }
        lastDesiredConnected = wantConnected;

        String action = wantConnected ? ACTION_CONNECT : ACTION_DISCONNECT;
        try {
            Intent intent = new Intent(action);
            intent.setComponent(new ComponentName(TAILSCALE_PKG, TAILSCALE_RECEIVER));
            intent.addFlags(Intent.FLAG_INCLUDE_STOPPED_PACKAGES);
            ctx.sendBroadcast(intent);
            Log.i(TAG, "Tailscale auto-toggle: " + (wantConnected ? "CONNECT" : "DISCONNECT")
                    + " (onHomeWifi=" + onHomeWifi
                    + ", ssid=" + (detectedSsid.isEmpty() ? "<none>" : detectedSsid)
                    + ", otherNet=" + hasOtherInternet + ")");
        } catch (Throwable t) {
            Log.w(TAG, "Tailscale broadcast failed: " + t.getMessage());
        }
    }
}
