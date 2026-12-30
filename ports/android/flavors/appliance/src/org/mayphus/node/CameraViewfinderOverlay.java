package org.mayphus.node;

import android.app.Activity;
import android.content.Context;
import android.content.pm.PackageManager;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.Rect;
import android.graphics.RectF;
import android.graphics.SurfaceTexture;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.Looper;
import android.util.Log;
import android.util.Size;
import android.view.Gravity;
import android.view.MotionEvent;
import android.view.Surface;
import android.view.TextureView;
import android.view.View;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import org.json.JSONArray;
import org.json.JSONObject;

/**
 * Minimal #000000 OLED live Camera2 viewfinder overlay for Mi 8 with real-time
 * on-device YOLO11n detection + IoU tracking (via NativeCore JNI), tap-box
 * smart-crop VLM identification, and hot <80ms frame capture for voice `camera_look`.
 */
final class CameraViewfinderOverlay {
    private static final String TAG = "MayphusNode";
    private static final int DETECT_W = 240;
    private static final int DETECT_H = 320;
    private static final long DETECT_MIN_INTERVAL_MS = 110L;

    static final class TrackBox {
        final int id;
        final String label;
        final String labelZh;
        final boolean isAnimal;
        final float score;
        final float x1, y1, x2, y2;
        final int hits;

        TrackBox(int id, String label, String labelZh, boolean isAnimal, float score,
                 float x1, float y1, float x2, float y2, int hits) {
            this.id = id;
            this.label = label;
            this.labelZh = labelZh;
            this.isAnimal = isAnimal;
            this.score = score;
            this.x1 = x1;
            this.y1 = y1;
            this.x2 = x2;
            this.y2 = y2;
            this.hits = hits;
        }
    }

    private static volatile CameraViewfinderOverlay activeInstance;
    private static final AtomicBoolean modelInitAttempted = new AtomicBoolean(false);
    private static volatile boolean modelReady = false;

    private final Activity activity;
    private final FrameLayout parentContainer;
    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private final ExecutorService detectExec = Executors.newSingleThreadExecutor();
    private final ExecutorService netExec = Executors.newSingleThreadExecutor();

    private FrameLayout overlayRoot;
    private TextureView textureView;
    private BoxOverlayView boxOverlay;
    private TextView statusPill;
    private TextView captionBanner;
    private TextView zoomBtn;
    private TextView askBtn;
    private TextView flipBtn;

    private HandlerThread camThread;
    private Handler camHandler;
    private CameraDevice cameraDevice;
    private CameraCaptureSession captureSession;
    private CaptureRequest.Builder previewBuilder;
    private CameraCharacteristics activeChars;

    private volatile boolean open = false;
    private volatile String currentFacing = "back";
    private volatile float currentZoom = 1.0f;
    private volatile int selectedTrackId = -1;
    private volatile List<TrackBox> latestBoxes = Collections.emptyList();
    private volatile long lastDetectMs = 0L;
    private volatile long lastInferenceCostMs = 0L;
    private final AtomicBoolean detectInFlight = new AtomicBoolean(false);
    private final AtomicBoolean identifyInFlight = new AtomicBoolean(false);

    CameraViewfinderOverlay(Activity activity, FrameLayout parentContainer) {
        this.activity = activity;
        this.parentContainer = parentContainer;
    }

    static boolean isActive() {
        CameraViewfinderOverlay inst = activeInstance;
        return inst != null && inst.open && inst.textureView != null && inst.textureView.isAvailable();
    }

    static String activeFacing() {
        CameraViewfinderOverlay inst = activeInstance;
        return inst != null ? inst.currentFacing : "back";
    }

    static JSONArray latestDetectionsJson() {
        JSONArray arr = new JSONArray();
        CameraViewfinderOverlay inst = activeInstance;
        if (inst == null || !inst.open) {
            return arr;
        }
        List<TrackBox> boxes = inst.latestBoxes;
        for (TrackBox b : boxes) {
            try {
                JSONObject o = new JSONObject();
                o.put("id", b.id);
                o.put("label", b.label);
                o.put("labelZh", b.labelZh);
                o.put("isAnimal", b.isAnimal);
                o.put("score", Math.round(b.score * 100.0) / 100.0);
                o.put("x1", Math.round(b.x1 * 1000.0) / 1000.0);
                o.put("y1", Math.round(b.y1 * 1000.0) / 1000.0);
                o.put("x2", Math.round(b.x2 * 1000.0) / 1000.0);
                o.put("y2", Math.round(b.y2 * 1000.0) / 1000.0);
                arr.put(o);
            } catch (Throwable ignored) {
            }
        }
        return arr;
    }

    /**
     * Grab an instant (<80ms) upright JPEG directly from the warm live Camera2 TextureView.
     * Supports optional normalized cropBox `[x1, y1, x2, y2]` (or currently selected tracked box).
     */
    static CameraCaptureHelper.Snapshot captureWarmSnapshot(
            Context ctx, String requestedFacing, float requestedZoom, float[] cropBoxNorm) {
        CameraViewfinderOverlay inst = activeInstance;
        if (inst == null || !inst.open || inst.textureView == null || !inst.textureView.isAvailable()) {
            return null;
        }
        String normReq = (requestedFacing != null && "front".equalsIgnoreCase(requestedFacing.trim()))
                ? "front" : "back";
        // If caller explicitly asks for the opposite lens, fall back to cold capture after closing or skip.
        if (requestedFacing != null && !requestedFacing.trim().isEmpty()
                && !normReq.equals(inst.currentFacing)) {
            return null;
        }
        final long t0 = System.currentTimeMillis();
        if (requestedZoom > 1.05f && Math.abs(requestedZoom - inst.currentZoom) > 0.25f) {
            inst.mainHandler.post(() -> inst.applyZoom(requestedZoom));
            try {
                Thread.sleep(160);
            } catch (InterruptedException ignored) {
            }
        }

        // If no explicit cropBox was passed, use the user's currently selected track box if valid.
        float[] effCrop = cropBoxNorm;
        if (effCrop == null && inst.selectedTrackId > 0) {
            for (TrackBox b : inst.latestBoxes) {
                if (b.id == inst.selectedTrackId) {
                    effCrop = new float[]{b.x1, b.y1, b.x2, b.y2};
                    break;
                }
            }
        }

        final Bitmap[] bmpHolder = new Bitmap[1];
        final CountDownLatch latch = new CountDownLatch(1);
        inst.mainHandler.post(() -> {
            try {
                if (inst.textureView != null && inst.textureView.isAvailable()) {
                    bmpHolder[0] = inst.textureView.getBitmap(960, 1280);
                }
            } catch (Throwable t) {
                Log.w(TAG, "warm TextureView getBitmap failed: " + t.getMessage());
            } finally {
                latch.countDown();
            }
        });
        try {
            if (!latch.await(1500, TimeUnit.MILLISECONDS) || bmpHolder[0] == null) {
                return null;
            }
        } catch (InterruptedException ignored) {
            return null;
        }

        Bitmap src = bmpHolder[0];
        Bitmap outBmp = src;
        try {
            if (effCrop != null && effCrop.length == 4) {
                int sw = src.getWidth();
                int sh = src.getHeight();
                float bw = Math.max(0.05f, effCrop[2] - effCrop[0]);
                float bh = Math.max(0.05f, effCrop[3] - effCrop[1]);
                float marginX = bw * 0.25f;
                float marginY = bh * 0.25f;
                int x1 = Math.max(0, Math.round((effCrop[0] - marginX) * sw));
                int y1 = Math.max(0, Math.round((effCrop[1] - marginY) * sh));
                int x2 = Math.min(sw, Math.round((effCrop[2] + marginX) * sw));
                int y2 = Math.min(sh, Math.round((effCrop[3] + marginY) * sh));
                int cw = x2 - x1;
                int ch = y2 - y1;
                if (cw >= 160 && ch >= 160 && (cw < sw - 20 || ch < sh - 20)) {
                    outBmp = Bitmap.createBitmap(src, x1, y1, cw, ch);
                }
            }
            ByteArrayOutputStream baos = new ByteArrayOutputStream(160 * 1024);
            outBmp.compress(Bitmap.CompressFormat.JPEG, 80, baos);
            byte[] jpeg = baos.toByteArray();
            int w = outBmp.getWidth();
            int h = outBmp.getHeight();
            long elapsed = System.currentTimeMillis() - t0;
            try {
                File f = new File(ctx.getFilesDir(), "last_camera.jpg");
                try (FileOutputStream fos = new FileOutputStream(f)) {
                    fos.write(jpeg);
                }
            } catch (Throwable ignored) {
            }
            Log.i(TAG, "Warm viewfinder snapshot: " + w + "x" + h
                    + " zoom=" + inst.currentZoom
                    + " cropped=" + (outBmp != src)
                    + " bytes=" + jpeg.length + " ms=" + elapsed);
            return new CameraCaptureHelper.Snapshot(
                    jpeg, w, h, 0, inst.currentZoom, 0, elapsed, inst.currentFacing);
        } finally {
            if (outBmp != src && outBmp != null) {
                outBmp.recycle();
            }
            src.recycle();
        }
    }

    boolean isOpen() {
        return open;
    }

    void toggle() {
        if (open) {
            close();
        } else {
            open("back", 1.0f);
        }
    }

    void open(String facing, float zoom) {
        mainHandler.post(() -> {
            String nextFacing = "front".equalsIgnoreCase(facing) ? "front" : "back";
            float nextZoom = Math.max(1.0f, Math.min(4.0f, zoom));
            if (open) {
                boolean lensChanged = !nextFacing.equals(currentFacing);
                currentFacing = nextFacing;
                currentZoom = nextZoom;
                if (lensChanged) {
                    closeCameraOnly();
                    NativeCore.visionResetTracker();
                    selectedTrackId = -1;
                    latestBoxes = Collections.emptyList();
                    if (textureView != null && textureView.isAvailable()) {
                        openCamera(textureView.getSurfaceTexture());
                    }
                } else {
                    applyZoom(currentZoom);
                }
                updateControlLabels();
                return;
            }
            if (activity.checkSelfPermission(android.Manifest.permission.CAMERA)
                    != PackageManager.PERMISSION_GRANTED) {
                Log.w(TAG, "Cannot open viewfinder: CAMERA permission missing");
                return;
            }
            open = true;
            currentFacing = nextFacing;
            currentZoom = nextZoom;
            selectedTrackId = -1;
            latestBoxes = Collections.emptyList();
            activeInstance = this;
            ensureVisionModelLoadedAsync();
            buildOverlayViews();
        });
    }

    void close() {
        mainHandler.post(() -> {
            if (!open) {
                return;
            }
            open = false;
            if (activeInstance == this) {
                activeInstance = null;
            }
            closeCameraOnly();
            NativeCore.visionResetTracker();
            latestBoxes = Collections.emptyList();
            selectedTrackId = -1;
            if (overlayRoot != null && parentContainer != null) {
                try {
                    parentContainer.removeView(overlayRoot);
                } catch (Throwable ignored) {
                }
            }
            overlayRoot = null;
            textureView = null;
            boxOverlay = null;
        });
    }

    private void ensureVisionModelLoadedAsync() {
        if (modelReady || !modelInitAttempted.compareAndSet(false, true)) {
            return;
        }
        detectExec.submit(() -> {
            File modelFile = new File(activity.getFilesDir(), "vision/detector.onnx");
            if (!modelFile.isFile() || modelFile.length() < 100_000) {
                Log.i(TAG, "No local ONNX vision model at " + modelFile.getAbsolutePath());
                modelInitAttempted.set(false);
                return;
            }
            boolean ok = NativeCore.visionInit(modelFile.getAbsolutePath());
            modelReady = ok;
            if (!ok) {
                modelInitAttempted.set(false);
            }
            mainHandler.post(this::updateStatusPill);
        });
    }

    private int dp(int v) {
        return Math.round(v * activity.getResources().getDisplayMetrics().density);
    }

    private GradientDrawable pillBg(int argb, int radiusDp, int strokeArgb) {
        GradientDrawable d = new GradientDrawable();
        d.setColor(argb);
        d.setCornerRadius(dp(radiusDp));
        if (strokeArgb != 0) {
            d.setStroke(dp(1), strokeArgb);
        }
        return d;
    }

    private void buildOverlayViews() {
        if (parentContainer == null) {
            return;
        }
        overlayRoot = new FrameLayout(activity);
        overlayRoot.setBackgroundColor(Color.BLACK);
        overlayRoot.setClickable(true);
        overlayRoot.setFocusable(true);

        // 3:4 upright container centered on the OLED screen so Camera2 4:3 frames never stretch.
        int screenW = activity.getResources().getDisplayMetrics().widthPixels;
        int screenH = activity.getResources().getDisplayMetrics().heightPixels;
        int previewW = screenW;
        int previewH = Math.min(screenH, Math.round(screenW * 4f / 3f));

        FrameLayout previewFrame = new FrameLayout(activity);
        FrameLayout.LayoutParams pfLp = new FrameLayout.LayoutParams(previewW, previewH);
        pfLp.gravity = Gravity.CENTER;
        overlayRoot.addView(previewFrame, pfLp);

        textureView = new TextureView(activity);
        textureView.setSurfaceTextureListener(new TextureView.SurfaceTextureListener() {
            @Override
            public void onSurfaceTextureAvailable(SurfaceTexture surface, int width, int height) {
                if (open) {
                    openCamera(surface);
                }
            }

            @Override
            public void onSurfaceTextureSizeChanged(SurfaceTexture surface, int width, int height) {}

            @Override
            public boolean onSurfaceTextureDestroyed(SurfaceTexture surface) {
                closeCameraOnly();
                return true;
            }

            @Override
            public void onSurfaceTextureUpdated(SurfaceTexture surface) {
                scheduleDetectionIfDue();
            }
        });
        previewFrame.addView(textureView, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));

        boxOverlay = new BoxOverlayView(activity);
        previewFrame.addView(boxOverlay, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));

        // Top-left live status pill ("L0 · YOLO11n · 62ms" or "LIVE").
        statusPill = new TextView(activity);
        statusPill.setTextColor(Color.argb(230, 245, 245, 245));
        statusPill.setTextSize(12);
        statusPill.setTypeface(Typeface.MONOSPACE, Typeface.BOLD);
        statusPill.setPadding(dp(12), dp(6), dp(12), dp(6));
        statusPill.setBackground(pillBg(Color.argb(170, 0, 0, 0), 16, Color.argb(90, 255, 255, 255)));
        FrameLayout.LayoutParams stLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.WRAP_CONTENT);
        stLp.gravity = Gravity.TOP | Gravity.START;
        stLp.topMargin = dp(38);
        stLp.leftMargin = dp(16);
        overlayRoot.addView(statusPill, stLp);
        updateStatusPill();

        // Top caption banner for identification results.
        captionBanner = new TextView(activity);
        captionBanner.setTextColor(Color.WHITE);
        captionBanner.setTextSize(15);
        captionBanner.setPadding(dp(16), dp(12), dp(16), dp(12));
        captionBanner.setBackground(pillBg(Color.argb(215, 10, 10, 12), 16, Color.argb(140, 245, 158, 11)));
        captionBanner.setVisibility(View.GONE);
        captionBanner.setOnClickListener(v -> captionBanner.setVisibility(View.GONE));
        FrameLayout.LayoutParams capLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT);
        capLp.gravity = Gravity.TOP | Gravity.CENTER_HORIZONTAL;
        capLp.topMargin = dp(82);
        capLp.leftMargin = dp(16);
        capLp.rightMargin = dp(16);
        overlayRoot.addView(captionBanner, capLp);

        // Minimal bottom control bar.
        LinearLayout bar = new LinearLayout(activity);
        bar.setOrientation(LinearLayout.HORIZONTAL);
        bar.setGravity(Gravity.CENTER);
        bar.setPadding(dp(14), dp(10), dp(14), dp(10));
        bar.setBackground(pillBg(Color.argb(190, 0, 0, 0), 28, Color.argb(70, 255, 255, 255)));

        zoomBtn = makeActionChip("1x", v -> cycleZoom());
        askBtn = makeActionChip("认一认", v -> triggerTapIdentify(null));
        askBtn.setTextColor(Color.BLACK);
        askBtn.setBackground(pillBg(Color.rgb(245, 158, 11), 22, 0));
        askBtn.setPadding(dp(22), dp(12), dp(22), dp(12));
        flipBtn = makeActionChip("后摄", v -> flipLens());
        TextView closeBtn = makeActionChip("✕", v -> close());

        addChipWithMargin(bar, zoomBtn, 0);
        addChipWithMargin(bar, askBtn, dp(12));
        addChipWithMargin(bar, flipBtn, dp(12));
        addChipWithMargin(bar, closeBtn, dp(12));

        FrameLayout.LayoutParams barLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.WRAP_CONTENT);
        barLp.gravity = Gravity.BOTTOM | Gravity.CENTER_HORIZONTAL;
        barLp.bottomMargin = dp(34);
        overlayRoot.addView(bar, barLp);

        parentContainer.addView(overlayRoot, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        updateControlLabels();
    }

    private TextView makeActionChip(String text, View.OnClickListener onClick) {
        TextView tv = new TextView(activity);
        tv.setText(text);
        tv.setTextColor(Color.WHITE);
        tv.setTextSize(15);
        tv.setTypeface(Typeface.DEFAULT_BOLD);
        tv.setGravity(Gravity.CENTER);
        tv.setPadding(dp(14), dp(10), dp(14), dp(10));
        tv.setBackground(pillBg(Color.argb(140, 38, 38, 42), 20, Color.argb(80, 255, 255, 255)));
        tv.setOnClickListener(onClick);
        return tv;
    }

    private void addChipWithMargin(LinearLayout bar, View child, int leftMargin) {
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        lp.leftMargin = leftMargin;
        bar.addView(child, lp);
    }

    private void updateControlLabels() {
        if (zoomBtn != null) {
            String zStr = (Math.abs(currentZoom - Math.round(currentZoom)) < 0.05f)
                    ? (Math.round(currentZoom) + "x")
                    : String.format("%.1fx", currentZoom);
            zoomBtn.setText(zStr);
        }
        if (flipBtn != null) {
            flipBtn.setText("front".equals(currentFacing) ? "前摄" : "后摄");
        }
    }

    private void updateStatusPill() {
        if (statusPill == null) {
            return;
        }
        if (modelReady) {
            String ms = lastInferenceCostMs > 0 ? (" · " + lastInferenceCostMs + "ms") : "";
            statusPill.setText("L0 追踪" + ms);
        } else {
            statusPill.setText("LIVE 取景");
        }
    }

    private void cycleZoom() {
        float next;
        if (currentZoom < 1.5f) {
            next = 2.0f;
        } else if (currentZoom < 2.5f) {
            next = 3.0f;
        } else {
            next = 1.0f;
        }
        applyZoom(next);
    }

    private void flipLens() {
        String next = "front".equals(currentFacing) ? "back" : "front";
        open(next, 1.0f);
    }

    private void applyZoom(float zoom) {
        currentZoom = Math.max(1.0f, Math.min(4.0f, zoom));
        updateControlLabels();
        if (captureSession == null || previewBuilder == null || activeChars == null || camHandler == null) {
            return;
        }
        try {
            Rect active = activeChars.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE);
            Float maxObj = activeChars.get(CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM);
            if (active != null && maxObj != null && maxObj > 1.05f) {
                float z = Math.max(1.0f, Math.min(Math.min(4.0f, maxObj), currentZoom));
                if (z <= 1.05f) {
                    previewBuilder.set(CaptureRequest.SCALER_CROP_REGION, active);
                } else {
                    int cw = Math.max(64, Math.round(active.width() / z));
                    int ch = Math.max(64, Math.round(active.height() / z));
                    int l = active.left + (active.width() - cw) / 2;
                    int t = active.top + (active.height() - ch) / 2;
                    previewBuilder.set(CaptureRequest.SCALER_CROP_REGION, new Rect(l, t, l + cw, t + ch));
                }
                captureSession.setRepeatingRequest(previewBuilder.build(), null, camHandler);
            }
        } catch (Throwable t) {
            Log.w(TAG, "applyZoom failed: " + t.getMessage());
        }
    }

    private void openCamera(SurfaceTexture surfaceTexture) {
        try {
            CameraManager cm = activity.getSystemService(CameraManager.class);
            if (cm == null) return;
            int wantFacing = "front".equals(currentFacing)
                    ? CameraCharacteristics.LENS_FACING_FRONT
                    : CameraCharacteristics.LENS_FACING_BACK;
            String selectedId = null;
            CameraCharacteristics chars = null;
            for (String cid : cm.getCameraIdList()) {
                CameraCharacteristics cc = cm.getCameraCharacteristics(cid);
                Integer lens = cc.get(CameraCharacteristics.LENS_FACING);
                if (lens != null && lens == wantFacing) {
                    selectedId = cid;
                    chars = cc;
                    break;
                }
            }
            if (selectedId == null) {
                String[] all = cm.getCameraIdList();
                if (all.length == 0) return;
                selectedId = all[0];
                chars = cm.getCameraCharacteristics(selectedId);
            }
            activeChars = chars;
            Size previewSize = choosePreviewSize(chars);
            surfaceTexture.setDefaultBufferSize(previewSize.getWidth(), previewSize.getHeight());

            camThread = new HandlerThread("mayphus-viewfinder");
            camThread.start();
            camHandler = new Handler(camThread.getLooper());

            final Surface previewSurface = new Surface(surfaceTexture);
            cm.openCamera(selectedId, new CameraDevice.StateCallback() {
                @Override
                public void onOpened(CameraDevice camera) {
                    if (!open) {
                        camera.close();
                        return;
                    }
                    cameraDevice = camera;
                    try {
                        camera.createCaptureSession(
                                Collections.singletonList(previewSurface),
                                new CameraCaptureSession.StateCallback() {
                                    @Override
                                    public void onConfigured(CameraCaptureSession session) {
                                        if (!open) {
                                            session.close();
                                            return;
                                        }
                                        captureSession = session;
                                        try {
                                            CaptureRequest.Builder b = camera.createCaptureRequest(
                                                    CameraDevice.TEMPLATE_PREVIEW);
                                            b.addTarget(previewSurface);
                                            b.set(CaptureRequest.CONTROL_MODE, CaptureRequest.CONTROL_MODE_AUTO);
                                            b.set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_ON);
                                            b.set(CaptureRequest.CONTROL_AWB_MODE, CaptureRequest.CONTROL_AWB_MODE_AUTO);
                                            b.set(CaptureRequest.CONTROL_AF_MODE,
                                                    CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE);
                                            previewBuilder = b;
                                            if (currentZoom > 1.05f) {
                                                mainHandler.post(() -> applyZoom(currentZoom));
                                            } else {
                                                session.setRepeatingRequest(b.build(), null, camHandler);
                                            }
                                        } catch (Throwable t) {
                                            Log.w(TAG, "viewfinder preview start failed: " + t.getMessage());
                                        }
                                    }

                                    @Override
                                    public void onConfigureFailed(CameraCaptureSession session) {
                                        Log.w(TAG, "viewfinder session configure failed");
                                    }
                                },
                                camHandler);
                    } catch (Throwable t) {
                        Log.w(TAG, "viewfinder createCaptureSession failed: " + t.getMessage());
                    }
                }

                @Override
                public void onDisconnected(CameraDevice camera) {
                    camera.close();
                }

                @Override
                public void onError(CameraDevice camera, int error) {
                    Log.w(TAG, "viewfinder camera error: " + error);
                    camera.close();
                }
            }, camHandler);
        } catch (Throwable t) {
            Log.w(TAG, "openCamera viewfinder failed: " + t.getMessage());
        }
    }

    private static Size choosePreviewSize(CameraCharacteristics cc) {
        android.hardware.camera2.params.StreamConfigurationMap map =
                cc.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP);
        if (map == null) return new Size(1280, 960);
        Size[] sizes = map.getOutputSizes(SurfaceTexture.class);
        if (sizes == null || sizes.length == 0) return new Size(1280, 960);
        Size best = sizes[0];
        int bestScore = Integer.MAX_VALUE;
        for (Size s : sizes) {
            int w = s.getWidth();
            int h = s.getHeight();
            if (w < 640 || w > 1600 || h < 480) continue;
            // Prefer 4:3 close to 1280x960.
            int score = Math.abs(w - 1280) * 4 + Math.abs(w * 3 - h * 4);
            if (score < bestScore) {
                bestScore = score;
                best = s;
            }
        }
        return best;
    }

    private void closeCameraOnly() {
        try {
            if (captureSession != null) captureSession.close();
        } catch (Throwable ignored) {
        }
        captureSession = null;
        try {
            if (cameraDevice != null) cameraDevice.close();
        } catch (Throwable ignored) {
        }
        cameraDevice = null;
        previewBuilder = null;
        if (camThread != null) {
            camThread.quitSafely();
            camThread = null;
        }
        camHandler = null;
    }

    private void scheduleDetectionIfDue() {
        if (!open || !modelReady || textureView == null || !textureView.isAvailable()) {
            return;
        }
        long now = System.currentTimeMillis();
        if (now - lastDetectMs < DETECT_MIN_INTERVAL_MS || !detectInFlight.compareAndSet(false, true)) {
            return;
        }
        lastDetectMs = now;
        final Bitmap small;
        try {
            small = textureView.getBitmap(DETECT_W, DETECT_H);
        } catch (Throwable t) {
            detectInFlight.set(false);
            return;
        }
        if (small == null) {
            detectInFlight.set(false);
            return;
        }
        detectExec.submit(() -> {
            try {
                long t0 = System.currentTimeMillis();
                int w = small.getWidth();
                int h = small.getHeight();
                int[] pixels = new int[w * h];
                small.getPixels(pixels, 0, w, 0, 0, w, h);
                byte[] rgb = new byte[w * h * 3];
                for (int i = 0, j = 0; i < pixels.length; i++) {
                    int px = pixels[i];
                    rgb[j++] = (byte) ((px >> 16) & 0xFF);
                    rgb[j++] = (byte) ((px >> 8) & 0xFF);
                    rgb[j++] = (byte) (px & 0xFF);
                }
                String jsonStr = NativeCore.visionDetect(rgb, w, h);
                lastInferenceCostMs = System.currentTimeMillis() - t0;
                List<TrackBox> parsed = parseTracks(jsonStr);
                latestBoxes = parsed;
                mainHandler.post(() -> {
                    updateStatusPill();
                    if (boxOverlay != null) {
                        boxOverlay.invalidate();
                    }
                });
            } catch (Throwable t) {
                Log.w(TAG, "visionDetect loop failed: " + t.getMessage());
            } finally {
                small.recycle();
                detectInFlight.set(false);
            }
        });
    }

    private static List<TrackBox> parseTracks(String jsonStr) {
        if (jsonStr == null || jsonStr.isEmpty()) {
            return Collections.emptyList();
        }
        try {
            JSONArray arr = new JSONArray(jsonStr);
            List<TrackBox> out = new ArrayList<>(arr.length());
            for (int i = 0; i < arr.length(); i++) {
                JSONObject o = arr.getJSONObject(i);
                out.add(new TrackBox(
                        o.optInt("id", i + 1),
                        o.optString("label", "object"),
                        o.optString("labelZh", "物体"),
                        o.optBoolean("isAnimal", false),
                        (float) o.optDouble("score", 0.0),
                        (float) o.optDouble("x1", 0.0),
                        (float) o.optDouble("y1", 0.0),
                        (float) o.optDouble("x2", 1.0),
                        (float) o.optDouble("y2", 1.0),
                        o.optInt("hits", 1)));
            }
            return out;
        } catch (Throwable ignored) {
            return Collections.emptyList();
        }
    }

    private void triggerTapIdentify(TrackBox target) {
        if (!open || !identifyInFlight.compareAndSet(false, true)) {
            return;
        }
        final String hint = target != null
                ? (target.labelZh + " (" + target.label + ")")
                : "";
        mainHandler.post(() -> {
            if (captionBanner != null) {
                captionBanner.setText(hint.isEmpty() ? "正在识别画面..." : ("已锁定 " + target.labelZh + "，正在识别..."));
                captionBanner.setVisibility(View.VISIBLE);
            }
        });

        netExec.submit(() -> {
            try {
                ConfigStore cfg = ConfigStore.load(activity, FlavorBridge.defaultNodeId());
                JSONObject args = new JSONObject();
                args.put("facing", currentFacing);
                args.put("zoom", currentZoom);
                args.put("showOnScreen", false);
                if (target != null) {
                    JSONArray box = new JSONArray();
                    box.put(target.x1);
                    box.put(target.y1);
                    box.put(target.x2);
                    box.put(target.y2);
                    args.put("cropBox", box);
                    args.put("question", "画面是特写裁剪（本地检测提示：" + hint + "）。请用简单生动、适合给20个月宝宝听的中文，用一两句话说出这是什么并介绍一个有趣特点。");
                } else {
                    args.put("question", "请用简单生动、适合给20个月宝宝听的中文，用一两句话说出画面中最主要的是什么并介绍一个有趣特点。");
                }

                JSONObject call = new JSONObject();
                call.put("tool", "camera_look");
                call.put("args", args);
                JSONObject res = postLocalTool(cfg.token, call);
                String desc = res != null ? res.optString("description", "").trim() : "";
                String err = res != null ? res.optString("error", "").trim() : "识别失败";

                final String display = !desc.isEmpty() ? desc : ("识别失败：" + err);
                mainHandler.post(() -> {
                    if (captionBanner != null && open) {
                        captionBanner.setText(display);
                        captionBanner.setVisibility(View.VISIBLE);
                    }
                });

                if (!desc.isEmpty()) {
                    JSONObject speakCall = new JSONObject();
                    speakCall.put("tool", "speaker_speak");
                    speakCall.put("args", new JSONObject().put("text", desc));
                    postLocalTool(cfg.token, speakCall);
                }
            } catch (Throwable t) {
                Log.w(TAG, "tap identify failed: " + t.getMessage());
                mainHandler.post(() -> {
                    if (captionBanner != null && open) {
                        captionBanner.setText("识别出错：" + t.getMessage());
                        captionBanner.setVisibility(View.VISIBLE);
                    }
                });
            } finally {
                identifyInFlight.set(false);
            }
        });
    }

    private static JSONObject postLocalTool(String token, JSONObject body) throws Exception {
        HttpURLConnection conn = (HttpURLConnection) new URL("http://127.0.0.1:9123/api/tools/call").openConnection();
        conn.setRequestMethod("POST");
        conn.setConnectTimeout(5000);
        conn.setReadTimeout(25000);
        conn.setDoOutput(true);
        conn.setRequestProperty("Content-Type", "application/json");
        if (token != null && !token.isEmpty()) {
            conn.setRequestProperty("Authorization", "Bearer " + token);
        }
        byte[] bytes = body.toString().getBytes(StandardCharsets.UTF_8);
        try (OutputStream os = conn.getOutputStream()) {
            os.write(bytes);
        }
        int code = conn.getResponseCode();
        InputStream is = (code >= 200 && code < 300) ? conn.getInputStream() : conn.getErrorStream();
        if (is == null) return null;
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        byte[] buf = new byte[4096];
        int n;
        while ((n = is.read(buf)) > 0) baos.write(buf, 0, n);
        is.close();
        conn.disconnect();
        return new JSONObject(baos.toString(StandardCharsets.UTF_8.name()));
    }

    /** Custom minimal OLED corner-bracket bounding box overlay with tap-to-lock-and-identify. */
    private final class BoxOverlayView extends View {
        private final Paint bracketPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint badgeBgPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint textPaint = new Paint(Paint.ANTI_ALIAS_FLAG);

        BoxOverlayView(Context context) {
            super(context);
            bracketPaint.setStyle(Paint.Style.STROKE);
            bracketPaint.setStrokeCap(Paint.Cap.ROUND);
            bracketPaint.setStrokeWidth(dp(3));

            badgeBgPaint.setStyle(Paint.Style.FILL);
            badgeBgPaint.setColor(Color.argb(195, 0, 0, 0));

            textPaint.setColor(Color.WHITE);
            textPaint.setTextSize(dp(13));
            textPaint.setTypeface(Typeface.DEFAULT_BOLD);
        }

        @Override
        protected void onDraw(Canvas canvas) {
            super.onDraw(canvas);
            List<TrackBox> boxes = latestBoxes;
            if (boxes == null || boxes.isEmpty()) return;
            float w = getWidth();
            float h = getHeight();
            float corner = dp(18);
            float pad = dp(6);

            for (TrackBox b : boxes) {
                float left = b.x1 * w;
                float top = b.y1 * h;
                float right = b.x2 * w;
                float bottom = b.y2 * h;
                boolean selected = (b.id == selectedTrackId);
                int color = selected
                        ? Color.rgb(251, 191, 36)
                        : (b.isAnimal ? Color.rgb(245, 158, 11) : Color.rgb(56, 189, 248));
                bracketPaint.setColor(color);
                bracketPaint.setStrokeWidth(dp(selected ? 4 : 3));

                float c = Math.min(corner, Math.min((right - left) * 0.35f, (bottom - top) * 0.35f));
                // Top-left
                canvas.drawLine(left, top, left + c, top, bracketPaint);
                canvas.drawLine(left, top, left, top + c, bracketPaint);
                // Top-right
                canvas.drawLine(right - c, top, right, top, bracketPaint);
                canvas.drawLine(right, top, right, top + c, bracketPaint);
                // Bottom-left
                canvas.drawLine(left, bottom - c, left, bottom, bracketPaint);
                canvas.drawLine(left, bottom, left + c, bottom, bracketPaint);
                // Bottom-right
                canvas.drawLine(right - c, bottom, right, bottom, bracketPaint);
                canvas.drawLine(right, bottom - c, right, bottom, bracketPaint);

                String tag = b.labelZh + " " + Math.round(b.score * 100) + "%";
                float tw = textPaint.measureText(tag);
                float th = dp(18);
                float bx = Math.max(dp(4), Math.min(w - tw - pad * 2 - dp(4), left));
                float by = Math.max(th + dp(6), top - dp(6));
                RectF bgRect = new RectF(bx, by - th, bx + tw + pad * 2, by + dp(2));
                canvas.drawRoundRect(bgRect, dp(8), dp(8), badgeBgPaint);
                textPaint.setColor(color);
                canvas.drawText(tag, bx + pad, by - dp(3), textPaint);
            }
        }

        @Override
        public boolean onTouchEvent(MotionEvent event) {
            if (event.getAction() != MotionEvent.ACTION_UP) {
                return true;
            }
            float nx = event.getX() / Math.max(1f, getWidth());
            float ny = event.getY() / Math.max(1f, getHeight());
            TrackBox hit = null;
            float bestArea = Float.MAX_VALUE;
            for (TrackBox b : latestBoxes) {
                if (nx >= b.x1 - 0.03f && nx <= b.x2 + 0.03f
                        && ny >= b.y1 - 0.03f && ny <= b.y2 + 0.03f) {
                    float area = (b.x2 - b.x1) * (b.y2 - b.y1);
                    if (area < bestArea) {
                        bestArea = area;
                        hit = b;
                    }
                }
            }
            if (hit != null) {
                selectedTrackId = hit.id;
                invalidate();
                triggerTapIdentify(hit);
            } else {
                selectedTrackId = -1;
                invalidate();
            }
            return true;
        }
    }
}
