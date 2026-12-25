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
import android.view.KeyEvent;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.widget.FrameLayout;
import android.widget.TextView;

/** Non-root Android TV activity: pure #000000 /display?mode=tv stage with D-pad/remote control. */
public final class TvMainActivity extends Activity {
    private static final int REQ_RECORD_AUDIO = 1002;

    private DisplayStageView stageView;
    private TextView statusPill;
    private boolean pendingVoiceToggle = false;
    private boolean receiverRegistered = false;
    private boolean configured = false;
    private String currentState = "idle";

    private final BroadcastReceiver voiceStateReceiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            if (intent == null || !MayphusVoiceService.ACTION_VOICE_STATE.equals(intent.getAction())) {
                return;
            }
            currentState = intent.getStringExtra(MayphusVoiceService.EXTRA_STATE);
            if (currentState == null) currentState = "idle";
            refreshStatusPill();
        }
    };

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);

        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(Color.BLACK);
        setContentView(root);

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            getWindow().setDecorFitsSystemWindows(false);
        }
        hideSystemBars();

        ConfigStore cfg = ConfigStore.load(this, FlavorBridge.defaultNodeId());
        configured = cfg.isConfigured();

        stageView = new DisplayStageView(this, "tv");
        stageView.attach(root, cfg.token);

        statusPill = new TextView(this);
        statusPill.setTextSize(TypedValue.COMPLEX_UNIT_SP, 15);
        statusPill.setTextColor(Color.parseColor("#E5E7EB"));
        statusPill.setPadding(dp(18), dp(10), dp(18), dp(10));
        GradientDrawable bg = new GradientDrawable();
        bg.setColor(Color.parseColor("#CC111827"));
        bg.setCornerRadius(dp(999));
        bg.setStroke(dp(1), Color.parseColor("#33FFFFFF"));
        statusPill.setBackground(bg);

        FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM | Gravity.END);
        lp.rightMargin = dp(40);
        lp.bottomMargin = dp(32);
        root.addView(statusPill, lp);

        refreshStatusPill();
        startServiceAction(null);
    }

    @Override
    protected void onResume() {
        super.onResume();
        hideSystemBars();
        configured = ConfigStore.load(this, FlavorBridge.defaultNodeId()).isConfigured();
        refreshStatusPill();
        if (!receiverRegistered) {
            IntentFilter filter = new IntentFilter(MayphusVoiceService.ACTION_VOICE_STATE);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                registerReceiver(voiceStateReceiver, filter, Context.RECEIVER_NOT_EXPORTED);
            } else {
                registerReceiver(voiceStateReceiver, filter);
            }
            receiverRegistered = true;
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
    public boolean onKeyDown(int keyCode, KeyEvent event) {
        if (keyCode == KeyEvent.KEYCODE_DPAD_CENTER
                || keyCode == KeyEvent.KEYCODE_ENTER
                || keyCode == KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE
                || keyCode == KeyEvent.KEYCODE_SEARCH
                || keyCode == KeyEvent.KEYCODE_VOICE_ASSIST) {
            toggleVoiceWithPermission();
            return true;
        }
        if (keyCode == KeyEvent.KEYCODE_MENU
                || keyCode == KeyEvent.KEYCODE_SETTINGS
                || keyCode == KeyEvent.KEYCODE_INFO
                || keyCode == KeyEvent.KEYCODE_BOOKMARK) {
            SettingsDialog.show(this, FlavorBridge.defaultNodeId());
            return true;
        }
        if (keyCode == KeyEvent.KEYCODE_BACK && stageView != null) {
            stageView.clearActiveCard(cleared -> {
                if (!cleared) {
                    runOnUiThread(this::finish);
                }
            });
            return true;
        }
        return super.onKeyDown(keyCode, event);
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

    private void refreshStatusPill() {
        if (statusPill == null) return;
        if ("idle".equals(currentState)) {
            if (configured) {
                statusPill.setVisibility(View.GONE);
            } else {
                statusPill.setVisibility(View.VISIBLE);
                statusPill.setText("OK: Speak \u00B7 Menu: Setup");
                statusPill.setTextColor(Color.parseColor("#93C5FD"));
            }
            return;
        }
        statusPill.setVisibility(View.VISIBLE);
        if ("connecting".equals(currentState)) {
            statusPill.setText("\u25CF Connecting...");
            statusPill.setTextColor(Color.parseColor("#F59E0B"));
        } else if ("listening".equals(currentState)) {
            statusPill.setText("\u25CF Listening...");
            statusPill.setTextColor(Color.parseColor("#22C55E"));
        } else if ("thinking".equals(currentState)) {
            statusPill.setText("\u25CF Thinking...");
            statusPill.setTextColor(Color.parseColor("#60A5FA"));
        } else if ("speaking".equals(currentState)) {
            statusPill.setText("\u25CF Speaking");
            statusPill.setTextColor(Color.parseColor("#38BDF8"));
        } else if ("error".equals(currentState)) {
            statusPill.setText("\u25CF Error");
            statusPill.setTextColor(Color.parseColor("#EF4444"));
        } else {
            statusPill.setText("\u25CF " + currentState);
            statusPill.setTextColor(Color.parseColor("#E5E7EB"));
        }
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
