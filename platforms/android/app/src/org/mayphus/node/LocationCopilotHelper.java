package org.mayphus.node;

import android.content.Context;
import android.location.Location;
import android.location.LocationListener;
import android.location.LocationManager;
import android.util.Log;
import java.util.Locale;
import java.util.function.BooleanSupplier;
import java.util.function.Consumer;
import org.json.JSONObject;

final class LocationCopilotHelper {
    private static final String TAG = "MayphusNode";

    private final Context ctx;
    private final Object locationLock = new Object();
    private final Consumer<JSONObject> onShowCard;
    private final Consumer<String> onSpeakCue;
    private final BooleanSupplier isLocalCoreStarted;

    private volatile boolean highAccuracyGps = false;
    private LocationListener locationListener;

    LocationCopilotHelper(
            Context ctx,
            Consumer<JSONObject> onShowCard,
            Consumer<String> onSpeakCue,
            BooleanSupplier isLocalCoreStarted) {
        this.ctx = ctx;
        this.onShowCard = onShowCard;
        this.onSpeakCue = onSpeakCue;
        this.isLocalCoreStarted = isLocalCoreStarted;
    }

    void start() {
        try {
            LocationManager lm = ctx.getSystemService(LocationManager.class);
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
            Log.w(TAG, "LocationCopilotHelper.start failed: " + err.getMessage());
        }
    }

    void stop() {
        synchronized (locationLock) {
            if (locationListener != null) {
                try {
                    LocationManager lm = ctx.getSystemService(LocationManager.class);
                    if (lm != null) lm.removeUpdates(locationListener);
                } catch (Throwable ignored) {
                }
                locationListener = null;
            }
            highAccuracyGps = false;
        }
    }

    void syncModeWithTrip() {
        boolean active = false;
        if (isLocalCoreStarted.getAsBoolean()) {
            try {
                active = NativeCore.hasActiveTrip();
            } catch (Throwable ignored) {
            }
        }
        if (active != highAccuracyGps) {
            applyLocationMode(active);
        }
    }

    void refreshSingleLocation() {
        try {
            LocationManager lm = ctx.getSystemService(LocationManager.class);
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
                                ctx.getMainLooper());
                    }
                } catch (SecurityException ignored) {
                } catch (Throwable ignored) {
                }
            }
        } catch (Throwable err) {
            Log.w(TAG, "refreshSingleLocation failed: " + err.getMessage());
        }
    }

    private void applyLocationMode(boolean activeTrip) {
        synchronized (locationLock) {
            if (locationListener == null) return;
            if (activeTrip == highAccuracyGps && activeTrip) return;
            try {
                LocationManager lm = ctx.getSystemService(LocationManager.class);
                if (lm == null) return;
                try {
                    lm.removeUpdates(locationListener);
                } catch (Throwable ignored) {
                }
                if (activeTrip) {
                    for (String p : new String[]{LocationManager.GPS_PROVIDER, LocationManager.NETWORK_PROVIDER}) {
                        try {
                            if (lm.isProviderEnabled(p)) {
                                lm.requestLocationUpdates(p, 5_000L, 5f, locationListener, ctx.getMainLooper());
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
                                ctx.getMainLooper());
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

    private void pushLocation(Location loc) {
        try {
            String lonLat = String.format(Locale.US, "%.6f,%.6f", loc.getLongitude(), loc.getLatitude());
            String update = NativeCore.setLocation(lonLat);
            Log.i(TAG, "location pushed: " + lonLat + " provider=" + loc.getProvider());
            if (update != null && !update.isEmpty()) {
                JSONObject obj = new JSONObject(update);
                JSONObject card = obj.optJSONObject("card");
                if (card != null) {
                    onShowCard.accept(card);
                }
                String cue = obj.optString("cue", "").trim();
                if (!cue.isEmpty() && !"null".equals(cue)) {
                    Log.i(TAG, "copilot cue: " + cue);
                    onSpeakCue.accept(cue);
                }
            }
            syncModeWithTrip();
        } catch (Throwable err) {
            Log.w(TAG, "pushLocation failed: " + err.getMessage());
        }
    }
}
