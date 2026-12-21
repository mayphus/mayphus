package org.mayphus.node;

import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;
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
    private TextView kindView;
    private TextView titleView;
    private TextView bodyView;
    private LinearLayout itemsView;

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

        cardView = buildCardView();
        cardView.setVisibility(View.GONE);
        FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.CENTER);
        int margin = dp(28);
        lp.setMargins(margin, margin, margin, margin);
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
        LinearLayout box = new LinearLayout(this);
        box.setOrientation(LinearLayout.VERTICAL);
        int pad = dp(24);
        box.setPadding(pad, pad, pad, pad);

        GradientDrawable bg = new GradientDrawable();
        bg.setColor(Color.parseColor("#141416"));
        bg.setCornerRadius(dp(20));
        bg.setStroke(dp(1), Color.parseColor("#2A2A2E"));
        box.setBackground(bg);

        kindView = new TextView(this);
        kindView.setTextColor(Color.parseColor("#8A8A94"));
        kindView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        kindView.setAllCaps(true);
        kindView.setLetterSpacing(0.12f);
        box.addView(kindView);

        titleView = new TextView(this);
        titleView.setTextColor(Color.parseColor("#F2F2F5"));
        titleView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 26);
        titleView.setTypeface(Typeface.create(Typeface.SANS_SERIF, Typeface.BOLD));
        titleView.setPadding(0, dp(8), 0, 0);
        box.addView(titleView);

        bodyView = new TextView(this);
        bodyView.setTextColor(Color.parseColor("#C7C7CF"));
        bodyView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 17);
        bodyView.setLineSpacing(dp(4), 1.0f);
        bodyView.setPadding(0, dp(10), 0, 0);
        box.addView(bodyView);

        itemsView = new LinearLayout(this);
        itemsView.setOrientation(LinearLayout.VERTICAL);
        itemsView.setPadding(0, dp(10), 0, 0);
        box.addView(itemsView);

        return box;
    }

    private void showCardJson(String raw) {
        try {
            JSONObject obj = new JSONObject(raw);
            String kind = obj.optString("kind", "").trim();
            String title = obj.optString("title", "").trim();
            String body = obj.optString("body", "").trim();
            JSONArray items = obj.optJSONArray("items");
            boolean sticky = obj.optBoolean("sticky", false);
            int ttlSecs = obj.optInt("ttlSecs", 15);
            if (!sticky) {
                if (ttlSecs < 3) ttlSecs = 3;
                if (ttlSecs > 120) ttlSecs = 120;
            }
            if ("nav".equals(kind)) {
                titleView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 32);
            } else {
                titleView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 26);
            }

            kindView.setText(kind);
            kindView.setVisibility(kind.isEmpty() ? View.GONE : View.VISIBLE);

            titleView.setText(title);
            titleView.setVisibility(title.isEmpty() ? View.GONE : View.VISIBLE);

            bodyView.setText(body);
            bodyView.setVisibility(body.isEmpty() ? View.GONE : View.VISIBLE);

            itemsView.removeAllViews();
            if (items != null && items.length() > 0) {
                itemsView.setVisibility(View.VISIBLE);
                for (int i = 0; i < items.length() && i < 12; i++) {
                    String line = items.optString(i, "").trim();
                    if (line.isEmpty()) continue;
                    TextView tv = new TextView(this);
                    tv.setText("• " + line);
                    tv.setTextColor(Color.parseColor("#D8D8DF"));
                    tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 16);
                    tv.setPadding(0, dp(4), 0, dp(4));
                    itemsView.addView(tv);
                }
            } else {
                itemsView.setVisibility(View.GONE);
            }

            cardView.setVisibility(View.VISIBLE);
            handler.removeCallbacks(hideCardRunnable);
            if (!sticky && ttlSecs > 0) {
                handler.postDelayed(hideCardRunnable, ttlSecs * 1000L);
            }
        } catch (Throwable ignored) {
        }
    }

    private void hideCard() {
        handler.removeCallbacks(hideCardRunnable);
        if (cardView != null) {
            cardView.setVisibility(View.GONE);
        }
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
