package org.mayphus.node;

import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.res.Configuration;
import android.graphics.Color;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.UserManager;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.webkit.JavascriptInterface;
import android.webkit.WebResourceError;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;
import java.util.Properties;

public final class BlackHomeActivity extends Activity {
    public static final String ACTION_STAGE_EMPTY = "org.mayphus.node.STAGE_EMPTY";
    private static final String DISPLAY_URL = "http://127.0.0.1:9123/display?mode=touch";
    private static final int MAX_LOAD_RETRIES = 3;

    private FrameLayout rootLayout;
    private WebView a2uiView;
    private BroadcastReceiver unlockReceiver;
    private String authToken = "";
    private int loadRetries = 0;
    private boolean usingFallbackHtml = false;
    private final Handler mainHandler = new Handler(Looper.getMainLooper());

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

        if (isUserUnlocked()) {
            initWebViewIfNeeded();
        } else {
            unlockReceiver = new BroadcastReceiver() {
                @Override
                public void onReceive(Context context, Intent intent) {
                    if (intent == null || !Intent.ACTION_USER_UNLOCKED.equals(intent.getAction())) {
                        return;
                    }
                    unregisterUnlockReceiver();
                    initWebViewIfNeeded();
                }
            };
            IntentFilter filter = new IntentFilter(Intent.ACTION_USER_UNLOCKED);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                registerReceiver(unlockReceiver, filter, Context.RECEIVER_NOT_EXPORTED);
            } else {
                registerReceiver(unlockReceiver, filter);
            }
        }
    }

    private boolean isUserUnlocked() {
        UserManager um = getSystemService(UserManager.class);
        return um == null || um.isUserUnlocked();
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

    private void initWebViewIfNeeded() {
        if (a2uiView != null || rootLayout == null || isDestroyed() || isFinishing() || !isUserUnlocked()) {
            return;
        }
        authToken = loadAuthToken();

        a2uiView = new WebView(this);
        a2uiView.setBackgroundColor(Color.BLACK);
        a2uiView.setVerticalScrollBarEnabled(false);
        a2uiView.setHorizontalScrollBarEnabled(false);
        WebSettings ws = a2uiView.getSettings();
        ws.setJavaScriptEnabled(true);
        ws.setDomStorageEnabled(true);
        ws.setAllowFileAccess(false);
        ws.setAllowContentAccess(false);
        a2uiView.addJavascriptInterface(new Object() {
            @JavascriptInterface
            public void onStageEmpty() {
                Intent b = new Intent(ACTION_STAGE_EMPTY);
                b.setPackage(getPackageName());
                sendBroadcast(b);
            }

            @JavascriptInterface
            public String getToken() {
                return authToken == null ? "" : authToken;
            }
        }, "MayphusDisplay");
        a2uiView.setWebViewClient(new WebViewClient() {
            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                Uri uri = request != null ? request.getUrl() : null;
                String host = uri != null ? uri.getHost() : null;
                return !"127.0.0.1".equals(host);
            }

            @Override
            public void onReceivedError(WebView view, WebResourceRequest request, WebResourceError error) {
                if (request == null || !request.isForMainFrame() || usingFallbackHtml) {
                    return;
                }
                if (loadRetries < MAX_LOAD_RETRIES) {
                    loadRetries++;
                    mainHandler.postDelayed(() -> {
                        if (a2uiView != null && !isDestroyed()) {
                            a2uiView.loadUrl(DISPLAY_URL);
                        }
                    }, 1500);
                } else {
                    usingFallbackHtml = true;
                    a2uiView.loadDataWithBaseURL(
                            "http://127.0.0.1:9123/",
                            loadDisplayHtml(),
                            "text/html",
                            "utf-8",
                            null);
                }
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                if (url != null && url.startsWith("http://127.0.0.1:9123/display")) {
                    loadRetries = 0;
                }
            }
        });
        rootLayout.addView(a2uiView, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));
        a2uiView.loadUrl(DISPLAY_URL);
    }

    @Override
    protected void onDestroy() {
        unregisterUnlockReceiver();
        mainHandler.removeCallbacksAndMessages(null);
        super.onDestroy();
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        hideSystemBars();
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
        if (isUserUnlocked()) {
            initWebViewIfNeeded();
        }
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus) {
            hideSystemBars();
        }
    }

    private String loadDisplayHtml() {
        try (InputStream in = getResources().openRawResource(R.raw.display);
             ByteArrayOutputStream out = new ByteArrayOutputStream()) {
            byte[] buf = new byte[4096];
            int n;
            while ((n = in.read(buf)) != -1) {
                out.write(buf, 0, n);
            }
            return new String(out.toByteArray(), StandardCharsets.UTF_8);
        } catch (Throwable ignored) {
            return "<!doctype html><html><body style='margin:0;background:#000'></body></html>";
        }
    }

    private String loadAuthToken() {
        File[] candidates = isUserUnlocked()
                ? new File[] {
                        new File(getFilesDir(), "config.properties"),
                        new File(createDeviceProtectedStorageContext().getFilesDir(), "config.properties")
                }
                : new File[] {
                        new File(createDeviceProtectedStorageContext().getFilesDir(), "config.properties")
                };
        for (File f : candidates) {
            if (!f.isFile()) continue;
            try (FileInputStream fis = new FileInputStream(f)) {
                Properties props = new Properties();
                props.load(fis);
                String t = props.getProperty("TOKEN");
                if (t != null && !t.trim().isEmpty()) {
                    return t.trim();
                }
            } catch (Throwable ignored) {
            }
        }
        return "";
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
