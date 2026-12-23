package org.mayphus.node;

import android.app.Activity;
import android.content.Intent;
import android.content.res.Configuration;
import android.graphics.Color;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.webkit.JavascriptInterface;
import android.webkit.WebResourceError;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;
import java.io.File;
import java.io.FileInputStream;
import java.util.Properties;
import org.json.JSONObject;

public final class BlackHomeActivity extends Activity {
    public static final String ACTION_STAGE_EMPTY = "org.mayphus.node.STAGE_EMPTY";
    private static final String DISPLAY_URL = "http://127.0.0.1:9123/";

    private final Handler handler = new Handler(Looper.getMainLooper());
    private WebView a2uiView;
    private String authToken = "";
    private final Runnable retryLoadRunnable = () -> {
        if (a2uiView != null) {
            a2uiView.loadUrl(DISPLAY_URL);
        }
    };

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
                if (request != null && request.isForMainFrame()) {
                    handler.removeCallbacks(retryLoadRunnable);
                    handler.postDelayed(retryLoadRunnable, 1000L);
                }
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                String tokLiteral = JSONObject.quote(authToken == null ? "" : authToken);
                String js = "(function(){"
                        + "var tok=" + tokLiteral + ";"
                        + "if(tok){try{"
                        + "if(localStorage.getItem('mayphus_token')!==tok){"
                        + "localStorage.setItem('mayphus_token',tok);"
                        + "if(!sessionStorage.getItem('mayphus_tok_reloaded')){"
                        + "sessionStorage.setItem('mayphus_tok_reloaded','1');"
                        + "location.reload();return;}"
                        + "}}catch(e){}}"
                        + "var c=document.getElementById('corner');if(c)c.style.display='none';"
                        + "var s=document.getElementById('stage');"
                        + "if(s&&window.MutationObserver&&!window.__mayphusStageObs){"
                        + "window.__mayphusStageObs=true;"
                        + "var had=s.childNodes.length>0;"
                        + "new MutationObserver(function(){"
                        + "var now=s.childNodes.length>0;"
                        + "if(had&&!now&&window.MayphusDisplay){window.MayphusDisplay.onStageEmpty();}"
                        + "had=now;"
                        + "}).observe(s,{childList:true});}"
                        + "})();";
                view.evaluateJavascript(js, null);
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
        a2uiView.loadUrl(DISPLAY_URL);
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

    @Override
    protected void onDestroy() {
        handler.removeCallbacks(retryLoadRunnable);
        super.onDestroy();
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
