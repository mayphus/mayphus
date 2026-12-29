package org.mayphus.node;

import android.Manifest;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.net.Uri;
import android.os.Build;
import android.provider.ContactsContract;
import android.provider.Telephony;
import android.telephony.SmsManager;
import android.telephony.TelephonyCallback;
import android.telephony.TelephonyManager;
import android.util.Log;
import java.io.BufferedReader;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Comparator;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Locale;
import java.util.Set;
import org.json.JSONArray;
import org.json.JSONObject;

/** Cellular call state monitor, dialer/SMS actions, and rolling local SMS inbox. */
final class TelephonyHelper {
    private static final String TAG = "MayphusNode";
    private static final String SMS_INBOX_FILE = "sms_inbox.jsonl";
    private static final int MAX_STORED_SMS = 50;
    private static final long DEDUPE_WINDOW_MS = 10_000L;
    private static final long OUTBOUND_PURPOSE_TTL_MS = 90_000L;

    private static volatile Set<String> allowedNumbers = Collections.emptySet();
    private static volatile String primaryAllowedNumber = "";
    private static volatile String pendingOutboundPurpose = "";
    private static volatile long pendingOutboundSetAtMs = 0L;

    interface CallStateHandler {
        void onCallStateChanged(int state, boolean active);
    }

    private final Context context;
    private final CallStateHandler handler;
    private final Object inboxLock = new Object();
    private volatile boolean callActive = false;

    private TelephonyManager telephonyManager;
    private Object callStateCallback; // TelephonyCallback (API 31+) or PhoneStateListener (API < 31)

    TelephonyHelper(Context context, CallStateHandler handler) {
        this.context = context.getApplicationContext();
        this.handler = handler;
    }

    static String normalizeNumber(String raw) {
        if (raw == null) {
            return "";
        }
        StringBuilder sb = new StringBuilder(raw.length());
        for (int i = 0; i < raw.length(); i++) {
            char c = raw.charAt(i);
            if (c == ' ' || c == '-' || c == '(' || c == ')' || c == '.') {
                continue;
            }
            sb.append(c);
        }
        String clean = sb.toString();
        if (clean.startsWith("+86") && clean.length() == 14 && clean.charAt(3) == '1') {
            return clean.substring(3);
        }
        if (clean.startsWith("0086") && clean.length() == 15 && clean.charAt(4) == '1') {
            return clean.substring(4);
        }
        if (clean.startsWith("86") && clean.length() == 13 && clean.charAt(2) == '1') {
            return clean.substring(2);
        }
        return clean;
    }

    static void setWhitelist(String csv) {
        Set<String> next = new LinkedHashSet<>();
        String first = "";
        if (csv != null && !csv.trim().isEmpty()) {
            String[] parts = csv.split("[,;\\s]+");
            for (String p : parts) {
                String norm = normalizeNumber(p);
                if (!norm.isEmpty()) {
                    if (first.isEmpty()) {
                        first = norm;
                    }
                    next.add(norm);
                }
            }
        }
        allowedNumbers = Collections.unmodifiableSet(next);
        primaryAllowedNumber = first;
        Log.i(TAG, "Telephony whitelist updated (count=" + next.size() + ", primary=" + first + ")");
    }

    static boolean isWhitelistLoaded() {
        return !allowedNumbers.isEmpty();
    }

    static boolean isNumberAllowedStatic(String raw) {
        Set<String> set = allowedNumbers;
        if (set.isEmpty()) {
            return false;
        }
        String norm = normalizeNumber(raw);
        return !norm.isEmpty() && set.contains(norm);
    }

    static String getPrimaryAllowedNumber() {
        return primaryAllowedNumber;
    }

    static void setPendingOutboundPurposeStatic(String purpose) {
        pendingOutboundPurpose = purpose == null ? "" : purpose.trim();
        pendingOutboundSetAtMs = System.currentTimeMillis();
    }

    static String consumePendingOutboundPurposeStatic() {
        long ts = pendingOutboundSetAtMs;
        String purpose = pendingOutboundPurpose;
        pendingOutboundPurpose = "";
        pendingOutboundSetAtMs = 0L;
        if (purpose.isEmpty() || System.currentTimeMillis() - ts > OUTBOUND_PURPOSE_TTL_MS) {
            return "";
        }
        return purpose;
    }

    private static boolean isOwnerAlias(String raw) {
        if (raw == null) return true;
        String t = raw.trim().toLowerCase(Locale.ROOT);
        return t.isEmpty() || "owner".equals(t) || "me".equals(t) || "主人".equals(t) || "我".equals(t);
    }

    boolean isCallActive() {
        return callActive;
    }

    void start() {
        if (context.checkSelfPermission(Manifest.permission.READ_PHONE_STATE)
                != PackageManager.PERMISSION_GRANTED) {
            Log.w(TAG, "READ_PHONE_STATE not granted; call state monitor disabled");
            return;
        }
        telephonyManager = context.getSystemService(TelephonyManager.class);
        if (telephonyManager == null) {
            Log.w(TAG, "TelephonyManager unavailable");
            return;
        }
        try {
            int initialState = readInitialCallState(telephonyManager);
            dispatchCallState(initialState);
        } catch (SecurityException se) {
            Log.w(TAG, "Initial call state read failed: " + se.getMessage());
        } catch (Throwable err) {
            Log.w(TAG, "Initial call state read error: " + err.getMessage());
        }

        try {
            CallStateCallbackApi31 cb = new CallStateCallbackApi31();
            telephonyManager.registerTelephonyCallback(context.getMainExecutor(), cb);
            callStateCallback = cb;
            Log.i(TAG, "Registered TelephonyCallback call state listener");
        } catch (Throwable err) {
            Log.w(TAG, "Failed registering TelephonyCallback: " + err.getMessage());
        }
    }

    @SuppressWarnings("deprecation")
    private int readInitialCallState(TelephonyManager tm) {
        return tm.getCallState();
    }

    void stop() {
        if (telephonyManager == null || callStateCallback == null) {
            return;
        }
        try {
            if (callStateCallback instanceof TelephonyCallback) {
                telephonyManager.unregisterTelephonyCallback((TelephonyCallback) callStateCallback);
            }
        } catch (Throwable ignored) {
        } finally {
            callStateCallback = null;
        }
    }

    private void dispatchCallState(int state) {
        boolean active = state == TelephonyManager.CALL_STATE_RINGING
                || state == TelephonyManager.CALL_STATE_OFFHOOK;
        callActive = active;
        if (handler != null) {
            handler.onCallStateChanged(state, active);
        }
    }

    private final class CallStateCallbackApi31 extends TelephonyCallback
            implements TelephonyCallback.CallStateListener {
        @Override
        public void onCallStateChanged(int state) {
            dispatchCallState(state);
        }
    }

    String resolveNumber(String target) {
        if (target == null) {
            return "";
        }
        String trimmed = target.trim();
        if (trimmed.isEmpty()) {
            return "";
        }
        boolean hasDigit = false;
        boolean allDialChars = true;
        for (int i = 0; i < trimmed.length(); i++) {
            char c = trimmed.charAt(i);
            if (c >= '0' && c <= '9') {
                hasDigit = true;
            } else if (c != '+' && c != '*' && c != '#' && c != ' ' && c != '-' && c != '(' && c != ')') {
                allDialChars = false;
                break;
            }
        }
        if (hasDigit && allDialChars) {
            StringBuilder clean = new StringBuilder(trimmed.length());
            for (int i = 0; i < trimmed.length(); i++) {
                char c = trimmed.charAt(i);
                if (c != ' ' && c != '-' && c != '(' && c != ')') {
                    clean.append(c);
                }
            }
            return clean.toString();
        }
        if (context.checkSelfPermission(Manifest.permission.READ_CONTACTS)
                != PackageManager.PERMISSION_GRANTED) {
            return "";
        }
        Cursor cursor = null;
        try {
            cursor = context.getContentResolver().query(
                    ContactsContract.CommonDataKinds.Phone.CONTENT_URI,
                    new String[] { ContactsContract.CommonDataKinds.Phone.NUMBER },
                    ContactsContract.CommonDataKinds.Phone.DISPLAY_NAME + " LIKE ?",
                    new String[] { "%" + trimmed + "%" },
                    null);
            if (cursor != null && cursor.moveToFirst()) {
                String num = cursor.getString(0);
                if (num != null) {
                    return num.trim();
                }
            }
        } catch (Throwable err) {
            Log.w(TAG, "Contact lookup failed: " + err.getMessage());
        } finally {
            if (cursor != null) {
                cursor.close();
            }
        }
        return "";
    }

    String placeCall(String rawTarget, String purpose) {
        String target = isOwnerAlias(rawTarget) ? getPrimaryAllowedNumber() : rawTarget;
        String number = resolveNumber(target);
        if (number.isEmpty()) {
            throw new IllegalArgumentException("Could not resolve phone number for: " + rawTarget);
        }
        if (!isNumberAllowedStatic(number)) {
            throw new SecurityException("Phone number not allowed by whitelist: " + number);
        }
        if (context.checkSelfPermission(Manifest.permission.CALL_PHONE)
                != PackageManager.PERMISSION_GRANTED) {
            throw new SecurityException("CALL_PHONE permission not granted");
        }
        String cleanPurpose = (purpose == null || purpose.trim().isEmpty())
                ? "Assistant call"
                : purpose.trim();
        setPendingOutboundPurposeStatic(cleanPurpose);
        String norm = normalizeNumber(number);
        Intent callIntent = new Intent(Intent.ACTION_CALL, Uri.parse("tel:" + Uri.encode(norm)));
        callIntent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        context.startActivity(callIntent);
        return norm;
    }

    String sendSms(String rawTarget, String body) {
        String target = isOwnerAlias(rawTarget) ? getPrimaryAllowedNumber() : rawTarget;
        String number = resolveNumber(target);
        if (number.isEmpty()) {
            throw new IllegalArgumentException("Could not resolve phone number for: " + rawTarget);
        }
        if (!isNumberAllowedStatic(number)) {
            throw new SecurityException("SMS recipient not allowed by whitelist: " + number);
        }
        String text = body == null ? "" : body.trim();
        if (text.isEmpty()) {
            throw new IllegalArgumentException("SMS text is required");
        }
        if (context.checkSelfPermission(Manifest.permission.SEND_SMS)
                != PackageManager.PERMISSION_GRANTED) {
            throw new SecurityException("SEND_SMS permission not granted");
        }
        SmsManager smsManager = getSmsManager();
        if (smsManager == null) {
            throw new IllegalStateException("SmsManager unavailable");
        }
        String norm = normalizeNumber(number);
        ArrayList<String> parts = smsManager.divideMessage(text);
        if (parts != null && parts.size() > 1) {
            smsManager.sendMultipartTextMessage(norm, null, parts, null, null);
        } else {
            smsManager.sendTextMessage(norm, null, text, null, null);
        }
        return norm;
    }

    @SuppressWarnings("deprecation")
    private SmsManager getSmsManager() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            SmsManager sm = context.getSystemService(SmsManager.class);
            if (sm != null) {
                return sm;
            }
        }
        return SmsManager.getDefault();
    }

    void recordIncomingSms(String sender, String body, long timestampMs) {
        String cleanSender = sender == null ? "" : sender.trim();
        String cleanBody = body == null ? "" : body.trim();
        long ts = timestampMs > 0L ? timestampMs : System.currentTimeMillis();
        if (cleanSender.isEmpty() && cleanBody.isEmpty()) {
            return;
        }
        synchronized (inboxLock) {
            File file = new File(context.getFilesDir(), SMS_INBOX_FILE);
            List<String> lines = readFileLines(file);
            try {
                JSONObject obj = new JSONObject();
                obj.put("sender", cleanSender);
                obj.put("body", cleanBody);
                obj.put("timestampMs", ts);
                lines.add(obj.toString());
            } catch (Throwable err) {
                Log.w(TAG, "Failed encoding SMS record: " + err.getMessage());
                return;
            }
            if (lines.size() > MAX_STORED_SMS) {
                lines = new ArrayList<>(lines.subList(lines.size() - MAX_STORED_SMS, lines.size()));
            }
            StringBuilder sb = new StringBuilder();
            for (String line : lines) {
                sb.append(line).append('\n');
            }
            try (FileOutputStream fos = new FileOutputStream(file, false)) {
                fos.write(sb.toString().getBytes(StandardCharsets.UTF_8));
            } catch (Throwable err) {
                Log.w(TAG, "Failed persisting SMS inbox: " + err.getMessage());
            }
        }
    }

    JSONArray readRecentSms(int requestedLimit) {
        int limit = Math.max(1, Math.min(MAX_STORED_SMS, requestedLimit <= 0 ? 10 : requestedLimit));
        List<SmsEntry> entries = new ArrayList<>();

        synchronized (inboxLock) {
            File file = new File(context.getFilesDir(), SMS_INBOX_FILE);
            List<String> lines = readFileLines(file);
            for (int i = lines.size() - 1; i >= 0; i--) {
                try {
                    JSONObject obj = new JSONObject(lines.get(i));
                    addUnique(
                            entries,
                            obj.optString("sender", ""),
                            obj.optString("body", ""),
                            obj.optLong("timestampMs", 0L));
                } catch (Throwable ignored) {
                }
            }
        }

        if (context.checkSelfPermission(Manifest.permission.READ_SMS)
                == PackageManager.PERMISSION_GRANTED) {
            Cursor cursor = null;
            try {
                cursor = context.getContentResolver().query(
                        Telephony.Sms.Inbox.CONTENT_URI,
                        new String[] {
                                Telephony.Sms.ADDRESS,
                                Telephony.Sms.BODY,
                                Telephony.Sms.DATE
                        },
                        null,
                        null,
                        Telephony.Sms.DATE + " DESC");
                int readCount = 0;
                while (cursor != null && cursor.moveToNext() && readCount < MAX_STORED_SMS) {
                    String addr = cursor.getString(0);
                    String body = cursor.getString(1);
                    long date = cursor.getLong(2);
                    addUnique(entries, addr == null ? "" : addr, body == null ? "" : body, date);
                    readCount++;
                }
            } catch (Throwable err) {
                Log.w(TAG, "Failed querying SMS inbox provider: " + err.getMessage());
            } finally {
                if (cursor != null) {
                    cursor.close();
                }
            }
        }

        entries.sort(Comparator.comparingLong((SmsEntry e) -> e.timestampMs).reversed());
        JSONArray out = new JSONArray();
        int count = Math.min(limit, entries.size());
        for (int i = 0; i < count; i++) {
            SmsEntry e = entries.get(i);
            try {
                JSONObject obj = new JSONObject();
                obj.put("sender", e.sender);
                obj.put("body", e.body);
                obj.put("timestampMs", e.timestampMs);
                out.put(obj);
            } catch (Throwable ignored) {
            }
        }
        return out;
    }

    private static void addUnique(List<SmsEntry> list, String sender, String body, long timestampMs) {
        String s = sender == null ? "" : sender.trim();
        String b = body == null ? "" : body.trim();
        String sKey = s.toLowerCase(Locale.ROOT);
        for (SmsEntry existing : list) {
            if (existing.sender.toLowerCase(Locale.ROOT).equals(sKey)
                    && existing.body.equals(b)
                    && Math.abs(existing.timestampMs - timestampMs) <= DEDUPE_WINDOW_MS) {
                return;
            }
        }
        list.add(new SmsEntry(s, b, timestampMs));
    }

    private static List<String> readFileLines(File file) {
        List<String> lines = new ArrayList<>();
        if (!file.isFile()) {
            return lines;
        }
        try (BufferedReader br = new BufferedReader(
                new InputStreamReader(new FileInputStream(file), StandardCharsets.UTF_8))) {
            String line;
            while ((line = br.readLine()) != null) {
                String trimmed = line.trim();
                if (!trimmed.isEmpty()) {
                    lines.add(trimmed);
                }
            }
        } catch (Throwable ignored) {
        }
        return lines;
    }

    private static final class SmsEntry {
        final String sender;
        final String body;
        final long timestampMs;

        SmsEntry(String sender, String body, long timestampMs) {
            this.sender = sender;
            this.body = body;
            this.timestampMs = timestampMs;
        }
    }
}
