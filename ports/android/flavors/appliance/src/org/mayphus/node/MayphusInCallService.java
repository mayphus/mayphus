package org.mayphus.node;

import android.content.Intent;
import android.net.Uri;
import android.os.Handler;
import android.os.Looper;
import android.telecom.Call;
import android.telecom.CallAudioState;
import android.telecom.InCallService;
import android.telecom.VideoProfile;
import android.util.Log;

/** Headless default dialer InCallService enforcing whitelist and routing call lifecycle to MayphusVoiceService. */
public final class MayphusInCallService extends InCallService {
    private static final String TAG = "MayphusNode";
    private static final long AUTO_ANSWER_DELAY_MS = 400L;
    private static final long MAX_CALL_DURATION_MS = 10L * 60L * 1000L;
    private static final long DTMF_ON_MS = 150L;
    private static final long DTMF_GAP_MS = 100L;

    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static volatile Call activeCall = null;
    private static volatile String activeDirection = "";
    private static volatile String activeNumber = "";
    private static volatile boolean callActiveNotified = false;
    private static Runnable pendingAutoHangup = null;

    private final Call.Callback callCallback = new Call.Callback() {
        @Override
        public void onStateChanged(Call call, int state) {
            handleStateChanged(call, state);
        }
    };

    private void ensureWhitelistLoaded() {
        if (!TelephonyHelper.isWhitelistLoaded()) {
            ConfigStore cfg = ConfigStore.load(this, "mi8");
            TelephonyHelper.setWhitelist(cfg.phoneWhitelist);
        }
    }

    private static String extractNumber(Call call) {
        if (call == null || call.getDetails() == null) {
            return "";
        }
        Uri handle = call.getDetails().getHandle();
        if (handle == null) {
            return "";
        }
        String raw = handle.getSchemeSpecificPart();
        return raw == null ? "" : raw.trim();
    }

    @Override
    public void onCallAdded(Call call) {
        super.onCallAdded(call);
        if (call == null) {
            return;
        }
        ensureWhitelistLoaded();
        String rawNumber = extractNumber(call);
        String normNumber = TelephonyHelper.normalizeNumber(rawNumber);
        int state = call.getDetails() != null ? call.getDetails().getState() : Call.STATE_NEW;
        Log.i(TAG, "InCallService onCallAdded: number=" + rawNumber + " state=" + state);

        call.registerCallback(callCallback);

        if (state == Call.STATE_RINGING) {
            if (!TelephonyHelper.isNumberAllowedStatic(rawNumber)) {
                Log.w(TAG, "Rejecting non-whitelisted incoming call from " + rawNumber);
                call.reject(false, null);
                return;
            }
            activeCall = call;
            activeDirection = "inbound";
            activeNumber = normNumber;
            callActiveNotified = false;
            MAIN.postDelayed(() -> {
                if (activeCall == call && call.getDetails() != null
                        && call.getDetails().getState() == Call.STATE_RINGING) {
                    Log.i(TAG, "Auto-answering whitelisted inbound call from " + normNumber);
                    call.answer(VideoProfile.STATE_AUDIO_ONLY);
                }
            }, AUTO_ANSWER_DELAY_MS);
        } else {
            if (!TelephonyHelper.isNumberAllowedStatic(rawNumber)) {
                Log.w(TAG, "Disconnecting non-whitelisted outbound call to " + rawNumber);
                call.disconnect();
                return;
            }
            activeCall = call;
            activeDirection = "outbound";
            activeNumber = normNumber;
            callActiveNotified = false;
            if (state == Call.STATE_ACTIVE) {
                handleStateChanged(call, state);
            }
        }
    }

    @Override
    public void onCallRemoved(Call call) {
        super.onCallRemoved(call);
        if (call != null) {
            try {
                call.unregisterCallback(callCallback);
            } catch (Throwable ignored) {
            }
        }
        if (call == activeCall) {
            clearActiveCallAndNotify();
        }
    }

    private void handleStateChanged(Call call, int state) {
        Log.i(TAG, "InCallService onStateChanged: state=" + state + " dir=" + activeDirection + " num=" + activeNumber);
        if (call != activeCall) {
            return;
        }
        if (state == Call.STATE_ACTIVE) {
            if (!callActiveNotified) {
                callActiveNotified = true;
                forceEarpieceRoute();
                scheduleMaxDurationHangup(call);
                String purpose = "outbound".equals(activeDirection)
                        ? TelephonyHelper.consumePendingOutboundPurposeStatic()
                        : "";
                Intent svc = new Intent(this, MayphusVoiceService.class);
                svc.putExtra("action", "call_active");
                svc.putExtra("number", activeNumber);
                svc.putExtra("direction", activeDirection);
                svc.putExtra("purpose", purpose);
                startServiceSafe(svc);
            }
        } else if (state == Call.STATE_DISCONNECTED || state == Call.STATE_DISCONNECTING) {
            clearActiveCallAndNotify();
        }
    }

    @SuppressWarnings("deprecation")
    private void forceEarpieceRoute() {
        try {
            setAudioRoute(CallAudioState.ROUTE_EARPIECE);
        } catch (Throwable err) {
            Log.w(TAG, "setAudioRoute(ROUTE_EARPIECE) failed: " + err.getMessage());
        }
    }

    private void scheduleMaxDurationHangup(Call call) {
        cancelMaxDurationHangup();
        pendingAutoHangup = () -> {
            if (activeCall == call) {
                Log.w(TAG, "Max call duration (10 min) reached; hanging up");
                try {
                    call.disconnect();
                } catch (Throwable err) {
                    Log.w(TAG, "Auto-hangup failed: " + err.getMessage());
                }
            }
        };
        MAIN.postDelayed(pendingAutoHangup, MAX_CALL_DURATION_MS);
    }

    private static void cancelMaxDurationHangup() {
        Runnable r = pendingAutoHangup;
        if (r != null) {
            MAIN.removeCallbacks(r);
            pendingAutoHangup = null;
        }
    }

    private void clearActiveCallAndNotify() {
        cancelMaxDurationHangup();
        boolean wasActive = callActiveNotified;
        activeCall = null;
        activeDirection = "";
        activeNumber = "";
        callActiveNotified = false;
        if (wasActive) {
            Intent svc = new Intent(this, MayphusVoiceService.class);
            svc.putExtra("action", "call_ended");
            startServiceSafe(svc);
        }
    }

    private void startServiceSafe(Intent svc) {
        try {
            startForegroundService(svc);
        } catch (Throwable err) {
            Log.w(TAG, "startForegroundService failed in InCallService: " + err.getMessage());
            try {
                startService(svc);
            } catch (Throwable ignored) {
            }
        }
    }

    static boolean hangupActiveCall() {
        Call call = activeCall;
        if (call == null) {
            return false;
        }
        MAIN.post(() -> {
            try {
                call.disconnect();
            } catch (Throwable err) {
                Log.w(TAG, "hangupActiveCall failed: " + err.getMessage());
            }
        });
        return true;
    }

    static boolean sendDtmf(String digits) {
        Call call = activeCall;
        if (call == null || digits == null || digits.trim().isEmpty()) {
            return false;
        }
        final String clean = digits.trim();
        Thread t = new Thread(() -> {
            for (int i = 0; i < clean.length(); i++) {
                char ch = clean.charAt(i);
                if (!((ch >= '0' && ch <= '9') || ch == '*' || ch == '#')) {
                    continue;
                }
                if (activeCall != call) {
                    break;
                }
                try {
                    call.playDtmfTone(ch);
                    Thread.sleep(DTMF_ON_MS);
                    call.stopDtmfTone();
                    Thread.sleep(DTMF_GAP_MS);
                } catch (InterruptedException ie) {
                    try {
                        call.stopDtmfTone();
                    } catch (Throwable ignored) {
                    }
                    break;
                } catch (Throwable err) {
                    Log.w(TAG, "sendDtmf failed: " + err.getMessage());
                    break;
                }
            }
        }, "mayphus-dtmf");
        t.setDaemon(true);
        t.start();
        return true;
    }
}
