package org.mayphus.node;

import android.annotation.SuppressLint;
import android.content.Context;
import android.content.Intent;
import android.graphics.Color;
import android.net.Uri;
import android.os.Handler;
import android.os.Looper;
import android.webkit.JavascriptInterface;
import android.webkit.WebResourceError;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;
import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;
import java.util.function.Consumer;

/** Shared pure-#000000 A2UI WebView stage serving {@code /display?mode=<touch|tv>}. */
public final class DisplayStageView {
    private static final String BASE_ORIGIN = "http://127.0.0.1:9123";
    private static final int MAX_LOAD_RETRIES = 3;

    private final Context context;
    private final String mode;
    private final String displayUrl;
    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private WebView webView;
    private String authToken = "";
    private int loadRetries = 0;
    private boolean usingFallbackHtml = false;
    private boolean destroyed = false;

    public DisplayStageView(Context context, String mode) {
        this.context = context;
        this.mode = "tv".equals(mode) ? "tv" : "touch";
        this.displayUrl = BASE_ORIGIN + "/display?mode=" + this.mode;
    }

    @SuppressLint("SetJavaScriptEnabled")
    public void attach(FrameLayout container, String token) {
        if (webView != null || container == null || destroyed) {
            return;
        }
        this.authToken = token == null ? "" : token;

        webView = new WebView(context);
        webView.setBackgroundColor(Color.BLACK);
        webView.setVerticalScrollBarEnabled(false);
        webView.setHorizontalScrollBarEnabled(false);
        webView.setFocusable(false);
        webView.setFocusableInTouchMode(false);
        WebSettings ws = webView.getSettings();
        ws.setJavaScriptEnabled(true);
        ws.setDomStorageEnabled(true);
        ws.setAllowFileAccess(false);
        ws.setAllowContentAccess(false);
        webView.addJavascriptInterface(new Object() {
            @JavascriptInterface
            public void onStageEmpty() {
                Intent b = new Intent(MayphusVoiceService.ACTION_STAGE_EMPTY);
                b.setPackage(context.getPackageName());
                context.sendBroadcast(b);
            }

            @JavascriptInterface
            public String getToken() {
                return authToken;
            }
        }, "MayphusDisplay");
        webView.setWebViewClient(new WebViewClient() {
            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                Uri uri = request != null ? request.getUrl() : null;
                String host = uri != null ? uri.getHost() : null;
                return !"127.0.0.1".equals(host);
            }

            @Override
            public void onReceivedError(WebView view, WebResourceRequest request, WebResourceError error) {
                if (request == null || !request.isForMainFrame() || usingFallbackHtml || destroyed) {
                    return;
                }
                if (loadRetries < MAX_LOAD_RETRIES) {
                    loadRetries++;
                    mainHandler.postDelayed(() -> {
                        if (webView != null && !destroyed) {
                            webView.loadUrl(displayUrl);
                        }
                    }, 1500);
                } else {
                    usingFallbackHtml = true;
                    webView.loadDataWithBaseURL(
                            BASE_ORIGIN + "/",
                            loadDisplayHtml(),
                            "text/html",
                            "utf-8",
                            null);
                }
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                if (url != null && url.startsWith(BASE_ORIGIN + "/display")) {
                    loadRetries = 0;
                }
            }
        });

        container.addView(webView, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));
        webView.loadUrl(displayUrl);
    }

    public boolean isAttached() {
        return webView != null;
    }

    public void reload() {
        if (webView != null && !destroyed) {
            usingFallbackHtml = false;
            loadRetries = 0;
            webView.loadUrl(displayUrl);
        }
    }

    /** Clears an active card via Escape keydown; passes {@code true} if a card was visible. */
    public void clearActiveCard(Consumer<Boolean> onResult) {
        if (webView == null || destroyed) {
            onResult.accept(false);
            return;
        }
        String js = "(function(){"
                + "var s=document.getElementById('stage');"
                + "var had=!!(s&&s.childNodes&&s.childNodes.length>0);"
                + "if(had){document.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape'}));}"
                + "return had;"
                + "})()";
        webView.evaluateJavascript(js, value -> onResult.accept("true".equals(value)));
    }

    public void destroy() {
        destroyed = true;
        mainHandler.removeCallbacksAndMessages(null);
        if (webView != null) {
            webView.destroy();
            webView = null;
        }
    }

    private String loadDisplayHtml() {
        int resId = context.getResources().getIdentifier("display", "raw", context.getPackageName());
        if (resId == 0) {
            return "<!doctype html><html><body style='margin:0;background:#000'></body></html>";
        }
        try (InputStream in = context.getResources().openRawResource(resId);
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
}
