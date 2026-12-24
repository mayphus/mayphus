package org.mayphus.node;

import android.app.Activity;
import android.content.Intent;
import android.content.res.Configuration;
import android.graphics.Color;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.webkit.JavascriptInterface;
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

    private WebView a2uiView;
    private String authToken = "";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        authToken = loadAuthToken();

        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(Color.BLACK);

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
        });
        root.addView(a2uiView, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));

        setContentView(root);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O_MR1) {
            setShowWhenLocked(true);
            setTurnScreenOn(true);
        }
        hideSystemBars();
        startMayphusService();
        a2uiView.loadDataWithBaseURL(
                "http://127.0.0.1:9123/",
                loadDisplayHtml(),
                "text/html",
                "utf-8",
                null);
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
        File[] candidates = new File[] {
                new File(getFilesDir(), "config.properties"),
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
