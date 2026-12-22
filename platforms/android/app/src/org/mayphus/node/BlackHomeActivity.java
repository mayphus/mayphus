package org.mayphus.node;

import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Color;
import android.graphics.Typeface;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.webkit.JavascriptInterface;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.TextView;
import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import org.json.JSONArray;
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

    private FrameLayout root;
    private LinearLayout cardView;
    private ImageView imageView;
    private WebView svgView;
    private TextView captionView;
    private TextView titleView;
    private TextView bodyView;
    private LinearLayout itemsView;
    private int imageRequestSeq = 0;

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
        root = new FrameLayout(this);
        root.setBackgroundColor(Color.BLACK);
        root.setOnClickListener(v -> hideCard());

        imageView = new ImageView(this);
        imageView.setScaleType(ImageView.ScaleType.FIT_CENTER);
        imageView.setBackgroundColor(Color.BLACK);
        imageView.setVisibility(View.GONE);
        root.addView(imageView, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));

        svgView = new WebView(this);
        svgView.setBackgroundColor(Color.BLACK);
        svgView.setVerticalScrollBarEnabled(false);
        svgView.setHorizontalScrollBarEnabled(false);
        WebSettings ws = svgView.getSettings();
        ws.setJavaScriptEnabled(false);
        ws.setAllowFileAccess(false);
        ws.setAllowContentAccess(false);
        ws.setDomStorageEnabled(false);
        svgView.setWebViewClient(new WebViewClient() {
            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                return true;
            }
        });
        svgView.addJavascriptInterface(new Object() {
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
        svgView.setClickable(false);
        svgView.setFocusable(false);
        svgView.setVisibility(View.GONE);
        root.addView(svgView, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));

        captionView = new TextView(this);
        captionView.setTextColor(Color.parseColor("#F5F5F5"));
        captionView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 24);
        captionView.setTypeface(Typeface.create(Typeface.SANS_SERIF, Typeface.NORMAL));
        captionView.setVisibility(View.GONE);
        FrameLayout.LayoutParams capLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM | Gravity.START);
        capLp.setMargins(dp(24), dp(24), dp(24), dp(36));
        root.addView(captionView, capLp);

        cardView = buildCardView();
        cardView.setVisibility(View.GONE);
        FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.CENTER_VERTICAL | Gravity.START);
        int marginH = dp(24);
        int marginV = dp(32);
        lp.setMargins(marginH, marginV, marginH, marginV);
        root.addView(cardView, lp);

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
        String action = intent.getAction();
        if (ACTION_CLEAR_CARD.equals(action)) {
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

    private LinearLayout buildCardView() {
        LinearLayout column = new LinearLayout(this);
        column.setOrientation(LinearLayout.VERTICAL);
        column.setGravity(Gravity.START);

        titleView = new TextView(this);
        titleView.setTextColor(Color.WHITE);
        titleView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 48);
        titleView.setTypeface(Typeface.create(Typeface.SANS_SERIF, Typeface.BOLD));
        titleView.setLineSpacing(dp(2), 1.0f);
        column.addView(titleView);

        bodyView = new TextView(this);
        bodyView.setTextColor(Color.parseColor("#C8C8C8"));
        bodyView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 26);
        bodyView.setTypeface(Typeface.create(Typeface.SANS_SERIF, Typeface.NORMAL));
        bodyView.setLineSpacing(dp(6), 1.0f);
        bodyView.setPadding(0, dp(20), 0, 0);
        column.addView(bodyView);

        itemsView = new LinearLayout(this);
        itemsView.setOrientation(LinearLayout.VERTICAL);
        itemsView.setPadding(0, dp(24), 0, 0);
        column.addView(itemsView);

        return column;
    }

    private void showCardJson(String raw) {
        try {
            JSONObject obj = new JSONObject(raw);
            String kind = obj.optString("kind", "").trim();
            String title = obj.optString("title", "").trim();
            String body = obj.optString("body", "").trim();
            String svg = obj.optString("svg", "").trim();
            String image = obj.optString("image", "").trim();
            if (image.isEmpty()) image = obj.optString("imageUrl", "").trim();
            if (image.isEmpty()) image = obj.optString("image_url", "").trim();
            JSONArray items = obj.optJSONArray("items");
            boolean sticky = obj.optBoolean("sticky", false);
            int ttlSecs = obj.optInt("ttlSecs", 15);
            if (!sticky) {
                if (ttlSecs < 3) ttlSecs = 3;
                if (ttlSecs > 120) ttlSecs = 120;
            }

            // Reset layers — strictly one visual content at a time
            imageRequestSeq++;
            cardView.setVisibility(View.GONE);
            imageView.setVisibility(View.GONE);
            svgView.setVisibility(View.GONE);
            captionView.setVisibility(View.GONE);

            JSONObject a2ui = obj.optJSONObject("a2ui");
            if (a2ui != null) {
                final String a2uiJson = a2ui.toString();
                svgView.getSettings().setJavaScriptEnabled(true);
                svgView.setClickable(true);
                svgView.setFocusable(true);
                svgView.setWebViewClient(new WebViewClient() {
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
                svgView.loadDataWithBaseURL(null, A2UI_RENDERER_HTML, "text/html", "UTF-8", null);
                svgView.setVisibility(View.VISIBLE);
            } else if (!svg.isEmpty()) {
                svgView.getSettings().setJavaScriptEnabled(false);
                svgView.setClickable(false);
                svgView.setFocusable(false);
                svgView.setWebViewClient(new WebViewClient() {
                    @Override
                    public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                        return true;
                    }
                });
                String html = "<!doctype html><html><head><meta name='viewport' content='width=device-width,initial-scale=1'>"
                        + "<style>html,body{margin:0;padding:0;width:100%;height:100%;background:#000;overflow:hidden;"
                        + "display:flex;align-items:center;justify-content:center;}"
                        + "svg{width:100vw;height:100vh;object-fit:contain;}</style></head><body>"
                        + svg + "</body></html>";
                svgView.loadDataWithBaseURL(null, html, "text/html", "UTF-8", null);
                svgView.setVisibility(View.VISIBLE);
                if (!title.isEmpty()) {
                    captionView.setText(title);
                    captionView.setVisibility(View.VISIBLE);
                }
            } else if (!image.isEmpty()) {
                loadImageAsync(image, imageRequestSeq, title);
            } else {
                boolean urgent = "urgent".equals(obj.optString("urgency", ""));
                if ("nav".equals(kind)) {
                    titleView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 56);
                } else {
                    titleView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 48);
                }
                titleView.setTextColor(urgent ? Color.parseColor("#FF6B57") : Color.WHITE);

                titleView.setText(title);
                titleView.setVisibility(title.isEmpty() ? View.GONE : View.VISIBLE);

                bodyView.setText(body);
                bodyView.setVisibility(body.isEmpty() ? View.GONE : View.VISIBLE);

                itemsView.removeAllViews();
                if (items != null && items.length() > 0) {
                    itemsView.setVisibility(View.VISIBLE);
                    int added = 0;
                    for (int i = 0; i < items.length() && i < 12; i++) {
                        String line = items.optString(i, "").trim();
                        if (line.isEmpty()) continue;
                        TextView tv = new TextView(this);
                        tv.setText(line);
                        tv.setTextColor(Color.parseColor("#E8E8E8"));
                        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 24);
                        tv.setTypeface(Typeface.create(Typeface.SANS_SERIF, Typeface.NORMAL));
                        tv.setLineSpacing(dp(4), 1.0f);
                        tv.setPadding(0, dp(12), 0, dp(12));
                        itemsView.addView(tv);
                        added++;
                    }
                    if (added == 0) {
                        itemsView.setVisibility(View.GONE);
                    }
                } else {
                    itemsView.setVisibility(View.GONE);
                }
                cardView.setVisibility(View.VISIBLE);
            }

            handler.removeCallbacks(hideCardRunnable);
            if (!sticky && ttlSecs > 0) {
                handler.postDelayed(hideCardRunnable, ttlSecs * 1000L);
            }
        } catch (Throwable ignored) {
        }
    }

    private void loadImageAsync(String source, int seq, String caption) {
        new Thread(() -> {
            Bitmap bmp = null;
            HttpURLConnection conn = null;
            try {
                if (source.startsWith("http://") || source.startsWith("https://")) {
                    conn = (HttpURLConnection) new URL(source).openConnection();
                    conn.setConnectTimeout(5000);
                    conn.setReadTimeout(8000);
                    try (InputStream in = conn.getInputStream()) {
                        bmp = BitmapFactory.decodeStream(in);
                    }
                } else {
                    bmp = BitmapFactory.decodeFile(source);
                }
            } catch (Throwable ignored) {
            } finally {
                if (conn != null) conn.disconnect();
            }
            Bitmap finalBmp = bmp;
            handler.post(() -> {
                if (seq != imageRequestSeq || finalBmp == null) return;
                imageView.setImageBitmap(finalBmp);
                imageView.setVisibility(View.VISIBLE);
                if (caption != null && !caption.isEmpty()) {
                    captionView.setText(caption);
                    captionView.setVisibility(View.VISIBLE);
                }
            });
        }).start();
    }

    private void hideCard() {
        imageRequestSeq++;
        handler.removeCallbacks(hideCardRunnable);
        if (cardView != null) cardView.setVisibility(View.GONE);
        if (imageView != null) {
            imageView.setImageBitmap(null);
            imageView.setVisibility(View.GONE);
        }
        if (svgView != null) {
            svgView.loadUrl("about:blank");
            svgView.setVisibility(View.GONE);
        }
        if (captionView != null) captionView.setVisibility(View.GONE);
    }

    private int dp(int val) {
        return Math.round(TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP, val, getResources().getDisplayMetrics()));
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
