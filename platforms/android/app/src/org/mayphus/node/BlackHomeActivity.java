package org.mayphus.node;

import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.graphics.Color;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.webkit.JavascriptInterface;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;
import org.json.JSONObject;

public final class BlackHomeActivity extends Activity {
    public static final String ACTION_SHOW_CARD = "org.mayphus.node.SHOW_CARD";
    public static final String ACTION_CLEAR_CARD = "org.mayphus.node.CLEAR_CARD";
    public static final String ACTION_A2UI_ACTION = "org.mayphus.node.A2UI_ACTION";
    public static final String EXTRA_CARD_JSON = "card_json";
    public static final String EXTRA_ACTION_JSON = "action_json";

    private static final String A2UI_RENDERER_HTML =
            "<!doctype html><html><head><meta charset='utf-8'>"
            + "<meta name='viewport' content='width=device-width,initial-scale=1,user-scalable=no'>"
            + "<style>"
            + "*{box-sizing:border-box;-webkit-tap-highlight-color:transparent;}"
            + "html,body{margin:0;padding:0;width:100%;height:100%;background:#000;color:#fff;"
            + "font-family:sans-serif;overflow:hidden;}"
            + "#stage{width:100%;height:100%;display:flex;align-items:center;justify-content:center;padding:28px;}"
            + ".col{display:flex;flex-direction:column;width:100%;}"
            + ".row{display:flex;flex-direction:row;align-items:center;}"
            + ".row.wrap{flex-wrap:wrap;}"
            + ".gap-sm{gap:10px;}.gap-md{gap:18px;}.gap-lg{gap:28px;}"
            + ".card{width:100%;border-left:5px solid #4E8FD9;padding:8px 0 8px 22px;}"
            + ".hero{font-size:68px;font-weight:700;line-height:1.05;letter-spacing:-1.5px;}"
            + ".h1{font-size:34px;font-weight:600;line-height:1.2;}"
            + ".h2{font-size:24px;font-weight:500;line-height:1.3;}"
            + ".h3{font-size:20px;font-weight:500;line-height:1.3;}"
            + ".body{font-size:21px;font-weight:400;line-height:1.45;}"
            + ".caption{font-size:16px;font-weight:500;letter-spacing:0.6px;}"
            + ".badge{display:inline-block;padding:6px 12px;border-radius:999px;font-size:13px;"
            + "font-weight:600;letter-spacing:0.6px;background:#1A1A1A;border:1px solid #333;color:#E5E7EB;}"
            + ".divider{height:1px;width:100%;background:#262626;margin:4px 0;}"
            + ".img{max-width:100%;max-height:45vh;border-radius:12px;object-fit:contain;}"
            + ".btn{border:1px solid #3A3A3C;background:#1C1C1E;color:#fff;font-size:18px;font-weight:600;"
            + "padding:14px 24px;border-radius:14px;min-width:110px;text-align:center;}"
            + ".btn:active{opacity:0.75;}"
            + ".btn-primary{background:#2563EB;border-color:#3B82F6;}"
            + ".btn-danger{background:#7F1D1D;border-color:#DC2626;}"
            + "</style></head><body><div id='stage'></div><script>"
            + "function renderA2UI(surface){"
            + "var stage=document.getElementById('stage');stage.textContent='';"
            + "if(!surface||!surface.components){return;}"
            + "var map={};for(var i=0;i<surface.components.length;i++){var c=surface.components[i];if(c&&c.id)map[c.id]=c.component||{};}"
            + "var primary=(surface.styles&&surface.styles.primaryColor)||'#4E8FD9';"
            + "function mk(id){var def=map[id];if(!def)return null;"
            + "if(def.Column){var el=document.createElement('div');el.className='col gap-'+(def.Column.gap||'md');"
            + "var kids=def.Column.children||[];for(var i=0;i<kids.length;i++){var ch=mk(kids[i]);if(ch)el.appendChild(ch);}return el;}"
            + "if(def.Row){var el=document.createElement('div');el.className='row gap-'+(def.Row.gap||'md')+(def.Row.wrap?' wrap':'');"
            + "var kids=def.Row.children||[];for(var i=0;i<kids.length;i++){var ch=mk(kids[i]);if(ch)el.appendChild(ch);}return el;}"
            + "if(def.Card){var el=document.createElement('div');el.className='card';el.style.borderLeftColor=def.Card.accent||primary;"
            + "var ch=mk(def.Card.child);if(ch)el.appendChild(ch);return el;}"
            + "if(def.Text){var el=document.createElement('div');el.className=def.Text.usageHint||'body';"
            + "if(def.Text.color)el.style.color=def.Text.color;el.textContent=def.Text.text||'';return el;}"
            + "if(def.Badge){var el=document.createElement('span');el.className='badge';"
            + "if(def.Badge.color){el.style.borderColor=def.Badge.color;el.style.color=def.Badge.color;}"
            + "el.textContent=def.Badge.text||'';return el;}"
            + "if(def.Divider){var el=document.createElement('div');el.className='divider';return el;}"
            + "if(def.Image){var el=document.createElement('img');el.className='img';el.src=def.Image.url||'';el.alt=def.Image.alt||'';return el;}"
            + "if(def.Button){var el=document.createElement('button');el.type='button';"
            + "var v=def.Button.variant||'secondary';el.className='btn btn-'+v;el.textContent=def.Button.label||'OK';"
            + "el.addEventListener('click',function(ev){ev.stopPropagation();"
            + "if(window.MayphusA2UI&&def.Button.action){window.MayphusA2UI.onAction(JSON.stringify(def.Button.action));}});"
            + "return el;}return null;}"
            + "stage.addEventListener('click',function(){if(window.MayphusA2UI){window.MayphusA2UI.onAction(JSON.stringify({name:'dismiss',context:{}}));}});"
            + "var root=mk(surface.root||'root');if(root)stage.appendChild(root);"
            + "}"
            + "</script></body></html>";

    private final Handler handler = new Handler(Looper.getMainLooper());
    private final Runnable hideCardRunnable = this::hideCard;

    private WebView a2uiView;

    private final BroadcastReceiver cardReceiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            if (intent == null) return;
            String action = intent.getAction();
            if (ACTION_CLEAR_CARD.equals(action)) {
                hideCard();
            } else if (ACTION_SHOW_CARD.equals(action)) {
                String raw = intent.getStringExtra(EXTRA_CARD_JSON);
                if (raw != null && !raw.trim().isEmpty()) {
                    showCardJson(raw);
                }
            }
        }
    };

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(Color.BLACK);
        root.setOnClickListener(v -> hideCard());

        a2uiView = new WebView(this);
        a2uiView.setBackgroundColor(Color.BLACK);
        a2uiView.setVerticalScrollBarEnabled(false);
        a2uiView.setHorizontalScrollBarEnabled(false);
        WebSettings ws = a2uiView.getSettings();
        ws.setJavaScriptEnabled(true);
        ws.setAllowFileAccess(false);
        ws.setAllowContentAccess(false);
        ws.setDomStorageEnabled(false);
        a2uiView.setWebViewClient(new WebViewClient() {
            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                return true;
            }
        });
        a2uiView.addJavascriptInterface(new Object() {
            @JavascriptInterface
            public void onAction(String actionJson) {
                if (actionJson == null || actionJson.trim().isEmpty()) return;
                try {
                    JSONObject act = new JSONObject(actionJson);
                    String name = act.optString("name", "").trim();
                    if ("dismiss".equals(name)) {
                        handler.post(BlackHomeActivity.this::hideCard);
                    }
                    Intent b = new Intent(ACTION_A2UI_ACTION);
                    b.setPackage(getPackageName());
                    b.putExtra(EXTRA_ACTION_JSON, actionJson);
                    sendBroadcast(b);
                } catch (Throwable ignored) {
                }
            }
        }, "MayphusA2UI");
        a2uiView.setVisibility(View.GONE);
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
        registerCardReceiver();
        handleCardIntent(getIntent());
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        hideSystemBars();
        handleCardIntent(intent);
    }

    private void handleCardIntent(Intent intent) {
        if (intent == null) return;
        if (ACTION_CLEAR_CARD.equals(intent.getAction())) {
            hideCard();
        } else {
            String raw = intent.getStringExtra(EXTRA_CARD_JSON);
            if (raw != null && !raw.trim().isEmpty()) {
                showCardJson(raw);
            }
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        hideSystemBars();
        startMayphusService();
    }

    @Override
    protected void onDestroy() {
        handler.removeCallbacks(hideCardRunnable);
        try {
            unregisterReceiver(cardReceiver);
        } catch (Throwable ignored) {
        }
        super.onDestroy();
    }

    private void showCardJson(String raw) {
        try {
            JSONObject obj = new JSONObject(raw);
            JSONObject a2ui = obj.optJSONObject("a2ui");
            if (a2ui == null) {
                return;
            }
            boolean sticky = obj.optBoolean("sticky", false);
            int ttlSecs = obj.optInt("ttlSecs", 15);
            if (!sticky) {
                if (ttlSecs < 3) ttlSecs = 3;
                if (ttlSecs > 120) ttlSecs = 120;
            }

            final String a2uiJson = a2ui.toString();
            a2uiView.setWebViewClient(new WebViewClient() {
                @Override
                public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                    return true;
                }

                @Override
                public void onPageFinished(WebView view, String url) {
                    String safeArg = JSONObject.quote(a2uiJson);
                    view.evaluateJavascript(
                            "try{renderA2UI(JSON.parse(" + safeArg + "));}catch(e){}",
                            null);
                }
            });
            a2uiView.loadDataWithBaseURL(null, A2UI_RENDERER_HTML, "text/html", "UTF-8", null);
            a2uiView.setVisibility(View.VISIBLE);

            handler.removeCallbacks(hideCardRunnable);
            if (!sticky && ttlSecs > 0) {
                handler.postDelayed(hideCardRunnable, ttlSecs * 1000L);
            }
        } catch (Throwable ignored) {
        }
    }

    private void hideCard() {
        handler.removeCallbacks(hideCardRunnable);
        if (a2uiView != null) {
            a2uiView.loadUrl("about:blank");
            a2uiView.setVisibility(View.GONE);
        }
    }

    private void registerCardReceiver() {
        IntentFilter filter = new IntentFilter();
        filter.addAction(ACTION_SHOW_CARD);
        filter.addAction(ACTION_CLEAR_CARD);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            registerReceiver(cardReceiver, filter, Context.RECEIVER_NOT_EXPORTED);
        } else {
            registerReceiver(cardReceiver, filter);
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
