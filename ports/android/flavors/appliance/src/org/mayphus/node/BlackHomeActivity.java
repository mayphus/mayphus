package org.mayphus.node;

import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.res.Configuration;
import android.graphics.Color;
import android.os.Build;
import android.os.Bundle;
import android.view.GestureDetector;
import android.view.MotionEvent;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.widget.FrameLayout;

public final class BlackHomeActivity extends Activity {
    public static final String ACTION_STAGE_EMPTY = MayphusVoiceService.ACTION_STAGE_EMPTY;
    public static final String ACTION_VIEWFINDER = "org.mayphus.node.ACTION_VIEWFINDER";

    private FrameLayout rootLayout;
    private DisplayStageView stageView;
    private CameraViewfinderOverlay viewfinder;
    private GestureDetector doubleTapDetector;
    private BroadcastReceiver unlockReceiver;
    private BroadcastReceiver viewfinderReceiver;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        rootLayout = new FrameLayout(this);
        rootLayout.setBackgroundColor(Color.BLACK);
        setContentView(rootLayout);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            WindowManager.LayoutParams lp = getWindow().getAttributes();
            lp.layoutInDisplayCutoutMode =
                    WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
            getWindow().setAttributes(lp);
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            getWindow().setDecorFitsSystemWindows(false);
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O_MR1) {
            setShowWhenLocked(true);
            setTurnScreenOn(true);
        }
        hideSystemBars();
        startMayphusService();

        viewfinder = new CameraViewfinderOverlay(this, rootLayout);
        doubleTapDetector = new GestureDetector(this, new GestureDetector.SimpleOnGestureListener() {
            @Override
            public boolean onDoubleTap(MotionEvent e) {
                if (viewfinder != null && !viewfinder.isOpen()) {
                    viewfinder.open("back", 1.0f);
                    return true;
                }
                return false;
            }
        });
        registerViewfinderReceiver();

        stageView = new DisplayStageView(this, "touch");
        if (ConfigStore.isUserUnlocked(this)) {
            initStageIfNeeded();
        } else {
            unlockReceiver = new BroadcastReceiver() {
                @Override
                public void onReceive(Context context, Intent intent) {
                    if (intent == null || !Intent.ACTION_USER_UNLOCKED.equals(intent.getAction())) {
                        return;
                    }
                    unregisterUnlockReceiver();
                    initStageIfNeeded();
                }
            };
            IntentFilter filter = new IntentFilter(Intent.ACTION_USER_UNLOCKED);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                registerReceiver(unlockReceiver, filter, Context.RECEIVER_NOT_EXPORTED);
            } else {
                registerReceiver(unlockReceiver, filter);
            }
        }
        handleViewfinderIntent(getIntent());
    }

    private void registerViewfinderReceiver() {
        viewfinderReceiver = new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent intent) {
                handleViewfinderIntent(intent);
            }
        };
        IntentFilter vfFilter = new IntentFilter(ACTION_VIEWFINDER);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            registerReceiver(viewfinderReceiver, vfFilter, Context.RECEIVER_NOT_EXPORTED);
        } else {
            registerReceiver(viewfinderReceiver, vfFilter);
        }
    }

    private void handleViewfinderIntent(Intent intent) {
        if (intent == null || viewfinder == null) return;
        String action = intent.getStringExtra("viewfinder_action");
        if (action == null || action.isEmpty()) return;
        if ("close".equalsIgnoreCase(action)) {
            viewfinder.close();
        } else if ("open".equalsIgnoreCase(action) || "preview".equalsIgnoreCase(action)) {
            String facing = intent.getStringExtra("facing");
            float zoom = intent.getFloatExtra("zoom", 1.0f);
            viewfinder.open(facing != null ? facing : "back", zoom);
        }
    }

    @Override
    public boolean dispatchTouchEvent(MotionEvent ev) {
        if (doubleTapDetector != null && (viewfinder == null || !viewfinder.isOpen())) {
            doubleTapDetector.onTouchEvent(ev);
        }
        return super.dispatchTouchEvent(ev);
    }

    private void unregisterUnlockReceiver() {
        if (unlockReceiver != null) {
            try {
                unregisterReceiver(unlockReceiver);
            } catch (Throwable ignored) {
            }
            unlockReceiver = null;
        }
    }

    private void initStageIfNeeded() {
        if (stageView == null || stageView.isAttached() || rootLayout == null
                || isDestroyed() || isFinishing() || !ConfigStore.isUserUnlocked(this)) {
            return;
        }
        ConfigStore cfg = ConfigStore.load(this, FlavorBridge.defaultNodeId());
        stageView.attach(rootLayout, cfg.token);
    }

    @Override
    protected void onPause() {
        if (viewfinder != null && viewfinder.isOpen()) {
            viewfinder.close();
        }
        super.onPause();
    }

    @Override
    protected void onDestroy() {
        unregisterUnlockReceiver();
        if (viewfinderReceiver != null) {
            try {
                unregisterReceiver(viewfinderReceiver);
            } catch (Throwable ignored) {
            }
            viewfinderReceiver = null;
        }
        if (viewfinder != null) {
            viewfinder.close();
            viewfinder = null;
        }
        if (stageView != null) {
            stageView.destroy();
            stageView = null;
        }
        super.onDestroy();
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        hideSystemBars();
        handleViewfinderIntent(intent);
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        hideSystemBars();
    }

    @Override
    protected void onResume() {
        super.onResume();
        hideSystemBars();
        startMayphusService();
        if (ConfigStore.isUserUnlocked(this)) {
            initStageIfNeeded();
        }
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus) {
            hideSystemBars();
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
        }
    }

    private void startMayphusService() {
        try {
            Intent svc = new Intent(this, MayphusVoiceService.class);
            startForegroundService(svc);
        } catch (Throwable ignored) {
        }
    }
}
