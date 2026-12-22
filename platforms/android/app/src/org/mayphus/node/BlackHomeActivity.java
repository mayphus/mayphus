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
import android.webkit.WebView;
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
    public static final String EXTRA_CARD_JSON = "card_json";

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
        svgView.getSettings().setJavaScriptEnabled(false);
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

            if (!svg.isEmpty()) {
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
