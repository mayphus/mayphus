package org.mayphus.node;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.Intent;
import android.graphics.Color;
import android.os.Handler;
import android.os.Looper;
import android.os.Process;
import android.text.InputType;
import android.util.TypedValue;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;

/** Clean dark settings dialog shared by the {@code phone} and {@code tv} flavors. */
public final class SettingsDialog {
    private SettingsDialog() {}

    public static void show(Activity activity, String defaultNodeId) {
        if (activity == null || activity.isFinishing() || activity.isDestroyed()) {
            return;
        }
        ConfigStore existing = ConfigStore.load(activity, defaultNodeId);

        ScrollView scroll = new ScrollView(activity);
        LinearLayout form = new LinearLayout(activity);
        form.setOrientation(LinearLayout.VERTICAL);
        int padH = dp(activity, 20);
        int padV = dp(activity, 12);
        form.setPadding(padH, padV, padH, padV);
        scroll.addView(form);

        EditText urlInput = addField(
                activity,
                form,
                "Hub URL",
                "http://192.168.1.10:9123",
                existing.baseUrl,
                InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        EditText tokenInput = addField(
                activity,
                form,
                "Device / Admin Token",
                "Optional if Gemini key is set",
                existing.token,
                InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD);
        EditText nodeIdInput = addField(
                activity,
                form,
                "Node ID",
                defaultNodeId,
                existing.nodeId.isEmpty() ? defaultNodeId : existing.nodeId,
                InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        EditText geminiInput = addField(
                activity,
                form,
                "Gemini API Key (optional, standalone voice)",
                "AIza...",
                existing.geminiApiKey,
                InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD);

        AlertDialog dialog = new AlertDialog.Builder(activity, android.R.style.Theme_DeviceDefault_Dialog_Alert)
                .setTitle("Mayphus Setup")
                .setView(scroll)
                .setNegativeButton("Cancel", null)
                .setPositiveButton("Save & Restart", (d, which) -> {
                    String nodeId = nodeIdInput.getText().toString().trim();
                    if (nodeId.isEmpty()) nodeId = defaultNodeId;
                    ConfigStore updated = new ConfigStore(
                            urlInput.getText().toString(),
                            tokenInput.getText().toString(),
                            nodeId,
                            geminiInput.getText().toString(),
                            existing.llmApiKey,
                            existing.amapKey,
                            existing.phoneWhitelist);
                    try {
                        ConfigStore.save(activity, updated);
                        restartApp(activity);
                    } catch (Throwable err) {
                        Toast.makeText(
                                activity,
                                "Save failed: " + err.getMessage(),
                                Toast.LENGTH_LONG).show();
                    }
                })
                .create();
        dialog.show();
    }

    private static EditText addField(
            Activity activity,
            LinearLayout parent,
            String label,
            String hint,
            String value,
            int inputType) {
        TextView tv = new TextView(activity);
        tv.setText(label);
        tv.setTextColor(Color.parseColor("#D1D5DB"));
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        LinearLayout.LayoutParams lpLabel = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT);
        lpLabel.topMargin = dp(activity, 10);
        parent.addView(tv, lpLabel);

        EditText et = new EditText(activity);
        et.setHint(hint);
        et.setHintTextColor(Color.parseColor("#6B7280"));
        et.setTextColor(Color.WHITE);
        et.setSingleLine(true);
        et.setInputType(inputType);
        et.setFocusable(true);
        et.setFocusableInTouchMode(true);
        if (value != null && !value.isEmpty()) {
            et.setText(value);
            et.setSelection(value.length());
        }
        parent.addView(et, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT));
        return et;
    }

    private static void restartApp(Activity activity) {
        try {
            activity.stopService(new Intent(activity, MayphusVoiceService.class));
        } catch (Throwable ignored) {
        }
        Intent launch = activity.getPackageManager().getLaunchIntentForPackage(activity.getPackageName());
        if (launch != null) {
            launch.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TASK);
            activity.startActivity(launch);
        }
        // NativeCore uses OnceLock, so exit cleanly to let the relaunched activity boot with new config.
        new Handler(Looper.getMainLooper()).postDelayed(
                () -> Process.killProcess(Process.myPid()),
                150L);
    }

    private static int dp(Activity activity, int value) {
        return Math.round(TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP, value, activity.getResources().getDisplayMetrics()));
    }
}
