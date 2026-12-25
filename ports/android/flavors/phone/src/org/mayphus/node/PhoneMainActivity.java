package org.mayphus.node;

import android.Manifest;
import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.graphics.drawable.GradientDrawable;
import android.os.Build;
import android.os.Bundle;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;

/** Normal non-root Android phone activity: full-screen #000000 stage + minimal voice & setup controls. */
public final class PhoneMainActivity extends Activity {
    private static final int REQ_RECORD_AUDIO = 1001;

    private DisplayStageView stageView;
    private TextView voiceDot;
    private TextView voiceLabel;
    private TextView settingsBtn;
    private boolean pendingVoiceToggle = false;
    private boolean receiverRegistered = false;

    private final BroadcastReceiver voiceStateReceiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            if (intent == null || !MayphusVoiceService.ACTION_VOICE_STATE.equals(intent.getAction())) {
                return;
            }
            updateVoiceState(intent.getStringExtra(MayphusVoiceService.EXTRA_STATE));
        }
    };

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(Color.BLACK);
        setContentView(root);

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            getWindow().setDecorFitsSystemWindows(false);
        }
        hideSystemBars();

        ConfigStore cfg = ConfigStore.load(this, FlavorBridge.defaultNodeId());
        stageView = new DisplayStageView(this, "touch");
        stageView.attach(root, cfg.token);

        LinearLayout controls = new LinearLayout(this);
        controls.setOrientation(LinearLayout.HORIZONTAL);
        controls.setGravity(Gravity.CENTER_VERTICAL);

        LinearLayout voicePill = makePill();
        voiceDot = new TextView(this);
        voiceDot.setText("\u25CF");
        voiceDot.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11);
        voiceDot.setTextColor(Color.parseColor("#6B7280"));
        voiceDot.setPadding(0, 0, dp(8), 0);

        voiceLabel = new TextView(this);
        voiceLabel.setText("Mayphus");
        voiceLabel.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13);
        voiceLabel.setTextColor(Color.parseColor("#E5E7EB"));

        voicePill.addView(voiceDot);
        voicePill.addView(voiceLabel);
        voicePill.setOnClickListener(v -> toggleVoiceWithPermission());

        settingsBtn = new TextView(this);
        settingsBtn.setText(cfg.isConfigured() ? "\u2699" : "Setup");
        settingsBtn.setTextSize(TypedValue.COMPLEX_UNIT_SP, cfg.isConfigured() ? 15 : 13);
        settingsBtn.setTextColor(Color.parseColor(cfg.isConfigured() ? "#D1D5DB" : "#60A5FA"));
        settingsBtn.setGravity(Gravity.CENTER);
        settingsBtn.setPadding(dp(14), dp(9), dp(14), dp(9));
        settingsBtn.setBackground(makePillBackground(cfg.isConfigured() ? "#331F2937" : "#441D4ED8"));
        settingsBtn.setOnClickListener(v -> SettingsDialog.show(this, FlavorBridge.defaultNodeId()));

        LinearLayout.LayoutParams lpSettings = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT,
                LinearLayout.LayoutParams.WRAP_CONTENT);
        lpSettings.leftMargin = dp(8);
        controls.addView(voicePill);
        controls.addView(settingsBtn, lpSettings);

        FrameLayout.LayoutParams lpControls = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM | Gravity.END);
        lpControls.rightMargin = dp(18);
        lpControls.bottomMargin = dp(20);
        root.addView(controls, lpControls);

        startServiceAction(null);
    }

    @Override
    protected void onResume() {
        super.onResume();
        hideSystemBars();
        if (!receiverRegistered) {
            IntentFilter filter = new IntentFilter(MayphusVoiceService.ACTION_VOICE_STATE);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                registerReceiver(voiceStateReceiver, filter, Context.RECEIVER_NOT_EXPORTED);
            } else {
                registerReceiver(voiceStateReceiver, filter);
            }
            receiverRegistered = true;
        }
        ConfigStore cfg = ConfigStore.load(this, FlavorBridge.defaultNodeId());
        if (settingsBtn != null) {
            settingsBtn.setText(cfg.isConfigured() ? "\u2699" : "Setup");
            settingsBtn.setTextColor(Color.parseColor(cfg.isConfigured() ? "#D1D5DB" : "#60A5FA"));
            settingsBtn.setBackground(makePillBackground(cfg.isConfigured() ? "#331F2937" : "#441D4ED8"));
        }
        startServiceAction("broadcast_state");
    }

    @Override
    protected void onPause() {
        if (receiverRegistered) {
            try {
                unregisterReceiver(voiceStateReceiver);
            } catch (Throwable ignored) {
            }
            receiverRegistered = false;
        }
        super.onPause();
    }

    @Override
    protected void onDestroy() {
        if (stageView != null) {
            stageView.destroy();
            stageView = null;
        }
        super.onDestroy();
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus) {
            hideSystemBars();
        }
    }

    @Override
    public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        if (requestCode == REQ_RECORD_AUDIO && pendingVoiceToggle) {
            pendingVoiceToggle = false;
            if (grantResults.length > 0 && grantResults[0] == PackageManager.PERMISSION_GRANTED) {
                startServiceAction("toggle_voice");
            }
        }
    }

    private void toggleVoiceWithPermission() {
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            pendingVoiceToggle = true;
            requestPermissions(new String[]{Manifest.permission.RECORD_AUDIO}, REQ_RECORD_AUDIO);
            return;
        }
        startServiceAction("toggle_voice");
    }

    private void startServiceAction(String action) {
        Intent svc = new Intent(this, MayphusVoiceService.class);
        if (action != null) {
            svc.putExtra("action", action);
        }
        try {
            startForegroundService(svc);
        } catch (Throwable ignored) {
            try {
                startService(svc);
            } catch (Throwable ignored2) {
            }
        }
    }

    private void updateVoiceState(String state) {
        String s = state == null ? "idle" : state;
        final String label;
        final String dotColor;
        if ("connecting".equals(s)) {
            label = "Connecting";
            dotColor = "#F59E0B";
        } else if ("listening".equals(s)) {
            label = "Listening";
            dotColor = "#22C55E";
        } else if ("thinking".equals(s)) {
            label = "Thinking";
            dotColor = "#60A5FA";
        } else if ("speaking".equals(s)) {
            label = "Speaking";
            dotColor = "#38BDF8";
        } else if ("error".equals(s)) {
            label = "Error";
            dotColor = "#EF4444";
        } else {
            label = "Mayphus";
            dotColor = "#6B7280";
        }
        if (voiceLabel != null) voiceLabel.setText(label);
        if (voiceDot != null) voiceDot.setTextColor(Color.parseColor(dotColor));
    }

    private LinearLayout makePill() {
        LinearLayout ll = new LinearLayout(this);
        ll.setOrientation(LinearLayout.HORIZONTAL);
        ll.setGravity(Gravity.CENTER_VERTICAL);
        ll.setPadding(dp(14), dp(9), dp(16), dp(9));
        ll.setBackground(makePillBackground("#CC111827"));
        ll.setClickable(true);
        ll.setFocusable(true);
        return ll;
    }

    private GradientDrawable makePillBackground(String fillHex) {
        GradientDrawable d = new GradientDrawable();
        d.setColor(Color.parseColor(fillHex));
        d.setCornerRadius(dp(999));
        d.setStroke(dp(1), Color.parseColor("#33FFFFFF"));
        return d;
    }

    private void hideSystemBars() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            WindowInsetsController ctrl = getWindow().getInsetsController();
            if (ctrl != null) {
                ctrl.hide(WindowInsets.Type.statusBars() | WindowInsets.Type.navigationBars());
                ctrl.setSystemBarsBehavior(
                        WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
            }
        } else {
            getWindow().getDecorView().setSystemUiVisibility(
                    View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                            | View.SYSTEM_UI_FLAG_FULLSCREEN
                            | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION);
        }
    }

    private int dp(int value) {
        return Math.round(TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP, value, getResources().getDisplayMetrics()));
    }
}
