package org.mayphus.node;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.provider.Telephony;
import android.telephony.SmsMessage;
import android.util.Log;
import java.util.LinkedHashMap;
import java.util.Map;

/** Assembles incoming (including multipart) SMS broadcasts and forwards them to MayphusVoiceService. */
public final class SmsReceiver extends BroadcastReceiver {
    private static final String TAG = "MayphusNode";

    @Override
    public void onReceive(Context context, Intent intent) {
        if (intent == null || !Telephony.Sms.Intents.SMS_RECEIVED_ACTION.equals(intent.getAction())) {
            return;
        }
        SmsMessage[] messages = Telephony.Sms.Intents.getMessagesFromIntent(intent);
        if (messages == null || messages.length == 0) {
            return;
        }
        Map<String, StringBuilder> bodies = new LinkedHashMap<>();
        Map<String, Long> timestamps = new LinkedHashMap<>();
        for (SmsMessage msg : messages) {
            if (msg == null) continue;
            String sender = msg.getDisplayOriginatingAddress();
            if (sender == null || sender.trim().isEmpty()) {
                sender = "Unknown";
            } else {
                sender = sender.trim();
            }
            String part = msg.getDisplayMessageBody();
            if (part == null) part = "";
            long ts = msg.getTimestampMillis();
            bodies.computeIfAbsent(sender, k -> new StringBuilder()).append(part);
            long prevTs = timestamps.getOrDefault(sender, 0L);
            if (ts > prevTs) {
                timestamps.put(sender, ts);
            }
        }
        for (Map.Entry<String, StringBuilder> entry : bodies.entrySet()) {
            String sender = entry.getKey();
            String body = entry.getValue().toString();
            long ts = timestamps.getOrDefault(sender, System.currentTimeMillis());
            Intent svc = new Intent(context, MayphusVoiceService.class);
            svc.putExtra("action", "incoming_sms");
            svc.putExtra("sender", sender);
            svc.putExtra("body", body);
            svc.putExtra("timestamp", ts);
            try {
                context.startForegroundService(svc);
            } catch (Throwable err) {
                Log.w(TAG, "startForegroundService failed for SMS, retrying startService: " + err.getMessage());
                try {
                    context.startService(svc);
                } catch (Throwable ignored) {
                }
            }
        }
    }
}
