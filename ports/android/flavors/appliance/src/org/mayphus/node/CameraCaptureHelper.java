package org.mayphus.node;

import android.content.Context;
import android.content.pm.PackageManager;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.ImageFormat;
import android.graphics.Matrix;
import android.graphics.Rect;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.CaptureResult;
import android.hardware.camera2.TotalCaptureResult;
import android.hardware.camera2.params.StreamConfigurationMap;
import android.media.Image;
import android.media.ImageReader;
import android.os.Handler;
import android.os.HandlerThread;
import android.util.Base64;
import android.util.Log;
import android.util.Size;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.nio.ByteBuffer;
import java.util.Arrays;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.function.Consumer;
import org.json.JSONObject;

/**
 * Headless Camera2 still capture with short 3A (AE/AWB/AF) preview warmup,
 * upright JPEG orientation, smart ~1280px sizing, and optional digital zoom.
 */
final class CameraCaptureHelper {
    private static final String TAG = "MayphusNode";
    private static final int TARGET_LONG_EDGE = 1280;
    private static final int MAX_LONG_EDGE = 1600;
    private static final int MIN_WARMUP_FRAMES = 6;
    private static final int MAX_WARMUP_FRAMES = 25;
    private static final long MAX_WARMUP_MS = 900L;
    private static final int REENCODE_JPEG_QUALITY = 78;

    static final class Snapshot {
        final byte[] jpeg;
        final int width;
        final int height;
        final int orientation;
        final float appliedZoom;
        final int warmupFrames;
        final long elapsedMs;
        final String facing;

        Snapshot(byte[] jpeg, int width, int height, int orientation,
                 float appliedZoom, int warmupFrames, long elapsedMs, String facing) {
            this.jpeg = jpeg;
            this.width = width;
            this.height = height;
            this.orientation = orientation;
            this.appliedZoom = appliedZoom;
            this.warmupFrames = warmupFrames;
            this.elapsedMs = elapsedMs;
            this.facing = facing;
        }
    }

    private CameraCaptureHelper() {}

    static boolean hasCameraCapability(Context ctx) {
        try {
            if (ctx.checkSelfPermission(android.Manifest.permission.CAMERA)
                    != PackageManager.PERMISSION_GRANTED) {
                return false;
            }
            CameraManager cm = ctx.getSystemService(CameraManager.class);
            return cm != null && cm.getCameraIdList().length > 0;
        } catch (Throwable ignored) {
            return false;
        }
    }

    private static Size chooseJpegSize(CameraCharacteristics cc) {
        StreamConfigurationMap map = cc.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP);
        if (map == null) {
            return new Size(640, 480);
        }
        Size[] sizes = map.getOutputSizes(ImageFormat.JPEG);
        if (sizes == null || sizes.length == 0) {
            return new Size(640, 480);
        }
        Size best = null;
        int bestScore = Integer.MAX_VALUE;
        for (Size s : sizes) {
            int longEdge = Math.max(s.getWidth(), s.getHeight());
            int shortEdge = Math.min(s.getWidth(), s.getHeight());
            if (longEdge < 640 || longEdge > MAX_LONG_EDGE || shortEdge < 480) {
                continue;
            }
            int diff = Math.abs(longEdge - TARGET_LONG_EDGE);
            // Slightly prefer 4:3 / 16:9 standard aspect ratios close to 1280px.
            int score = diff * 10 + Math.abs((longEdge * 3) - (shortEdge * 4)) / 4;
            if (score < bestScore) {
                bestScore = score;
                best = s;
            }
        }
        if (best != null) {
            return best;
        }
        // Fallback: largest <= 1600 or smallest available.
        Size fallback = sizes[0];
        for (Size s : sizes) {
            int longEdge = Math.max(s.getWidth(), s.getHeight());
            int fbLong = Math.max(fallback.getWidth(), fallback.getHeight());
            if (longEdge <= MAX_LONG_EDGE && (fbLong > MAX_LONG_EDGE || longEdge > fbLong)) {
                fallback = s;
            } else if (fbLong > MAX_LONG_EDGE && longEdge < fbLong) {
                fallback = s;
            }
        }
        return fallback;
    }

    private static Size chooseWarmupSize(CameraCharacteristics cc) {
        StreamConfigurationMap map = cc.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP);
        if (map == null) {
            return new Size(320, 240);
        }
        Size[] sizes = map.getOutputSizes(ImageFormat.YUV_420_888);
        if (sizes == null || sizes.length == 0) {
            return new Size(320, 240);
        }
        Size best = sizes[0];
        int bestArea = Integer.MAX_VALUE;
        for (Size s : sizes) {
            int area = s.getWidth() * s.getHeight();
            if (area >= 160 * 120 && area < bestArea) {
                bestArea = area;
                best = s;
            }
        }
        return best;
    }

    private static Rect computeZoomCrop(CameraCharacteristics cc, float requestedZoom, float[] outApplied) {
        outApplied[0] = 1.0f;
        if (requestedZoom <= 1.05f) {
            return null;
        }
        Rect active = cc.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE);
        Float maxZoomObj = cc.get(CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM);
        if (active == null || maxZoomObj == null || maxZoomObj <= 1.05f) {
            return null;
        }
        float maxZoom = Math.min(4.0f, maxZoomObj);
        float z = Math.max(1.0f, Math.min(maxZoom, requestedZoom));
        if (z <= 1.05f) {
            return null;
        }
        int cropW = Math.max(64, Math.round(active.width() / z));
        int cropH = Math.max(64, Math.round(active.height() / z));
        int left = active.left + (active.width() - cropW) / 2;
        int top = active.top + (active.height() - cropH) / 2;
        outApplied[0] = z;
        return new Rect(left, top, left + cropW, top + cropH);
    }

    private static boolean isAeReady(Integer aeState) {
        if (aeState == null) {
            return false;
        }
        return aeState == CaptureResult.CONTROL_AE_STATE_CONVERGED
                || aeState == CaptureResult.CONTROL_AE_STATE_LOCKED
                || aeState == CaptureResult.CONTROL_AE_STATE_FLASH_REQUIRED;
    }

    private static boolean isAfReady(Integer afState) {
        if (afState == null) {
            return true;
        }
        return afState == CaptureResult.CONTROL_AF_STATE_PASSIVE_FOCUSED
                || afState == CaptureResult.CONTROL_AF_STATE_FOCUSED_LOCKED
                || afState == CaptureResult.CONTROL_AF_STATE_INACTIVE
                || afState == CaptureResult.CONTROL_AF_STATE_PASSIVE_UNFOCUSED
                || afState == CaptureResult.CONTROL_AF_STATE_NOT_FOCUSED_LOCKED;
    }

    /**
     * Re-encode the HAL JPEG cleanly with upright pixels (avoiding bloated ~800 KB HAL
     * EXIF/thumbnail payloads and EXIF orientation mismatches across vision models).
     */
    private static byte[] normalizeJpeg(byte[] raw, int orientationDeg, int[] outDims) {
        try {
            Bitmap bmp = BitmapFactory.decodeByteArray(raw, 0, raw.length);
            if (bmp == null) {
                return raw;
            }
            Bitmap upright = bmp;
            // Camera2 HAL already applies JPEG_ORIENTATION on most devices (making portrait
            // height > width). Only rotate if sensor orientation was 90/270 and pixels stayed landscape.
            int rot = ((orientationDeg % 360) + 360) % 360;
            boolean expectPortrait = (rot == 90 || rot == 270);
            if (expectPortrait && bmp.getWidth() > bmp.getHeight()) {
                Matrix m = new Matrix();
                m.postRotate(rot);
                upright = Bitmap.createBitmap(bmp, 0, 0, bmp.getWidth(), bmp.getHeight(), m, true);
                if (upright != bmp) {
                    bmp.recycle();
                }
            }
            outDims[0] = upright.getWidth();
            outDims[1] = upright.getHeight();
            ByteArrayOutputStream baos = new ByteArrayOutputStream(192 * 1024);
            upright.compress(Bitmap.CompressFormat.JPEG, REENCODE_JPEG_QUALITY, baos);
            upright.recycle();
            byte[] compact = baos.toByteArray();
            return compact.length > 0 ? compact : raw;
        } catch (Throwable t) {
            Log.w(TAG, "JPEG normalize fallback to raw: " + t.getMessage());
            return raw;
        }
    }

    static Snapshot captureSnapshot(Context ctx, String facing, float zoom) throws Exception {
        return captureSnapshot(ctx, facing, zoom, null);
    }

    static Snapshot captureSnapshot(
            Context ctx, String facing, float zoom, float[] cropBoxNorm) throws Exception {
        // Fast path: if the live Camera2 viewfinder is open, grab a warm frame in <80ms
        // without conflicting with the active CameraDevice.
        Snapshot warm = CameraViewfinderOverlay.captureWarmSnapshot(ctx, facing, zoom, cropBoxNorm);
        if (warm != null) {
            return warm;
        }
        if (ctx.checkSelfPermission(android.Manifest.permission.CAMERA)
                != PackageManager.PERMISSION_GRANTED) {
            throw new SecurityException("camera permission not granted");
        }
        CameraManager cm = ctx.getSystemService(CameraManager.class);
        if (cm == null) {
            throw new IllegalStateException("camera service unavailable");
        }

        final long t0 = System.currentTimeMillis();
        final String normFacing = "front".equalsIgnoreCase(facing) ? "front" : "back";
        int wantFacing = "front".equals(normFacing)
                ? CameraCharacteristics.LENS_FACING_FRONT
                : CameraCharacteristics.LENS_FACING_BACK;

        String selectedId = null;
        CameraCharacteristics selectedChars = null;
        for (String cid : cm.getCameraIdList()) {
            CameraCharacteristics cc = cm.getCameraCharacteristics(cid);
            Integer lens = cc.get(CameraCharacteristics.LENS_FACING);
            if (lens != null && lens == wantFacing) {
                selectedId = cid;
                selectedChars = cc;
                break;
            }
        }
        if (selectedId == null) {
            String[] all = cm.getCameraIdList();
            if (all.length == 0) {
                throw new IllegalStateException("no camera available");
            }
            selectedId = all[0];
            selectedChars = cm.getCameraCharacteristics(selectedId);
        }

        final Size jpegSize = chooseJpegSize(selectedChars);
        final Size warmupSize = chooseWarmupSize(selectedChars);
        Integer sensorOriObj = selectedChars.get(CameraCharacteristics.SENSOR_ORIENTATION);
        final int jpegOrientation = sensorOriObj != null ? (sensorOriObj % 360) : 90;
        final float[] appliedZoomHolder = new float[] { 1.0f };
        final Rect cropRegion = computeZoomCrop(selectedChars, zoom, appliedZoomHolder);

        HandlerThread camThread = null;
        ImageReader jpegReader = null;
        ImageReader warmupReader = null;
        final CameraDevice[] devHolder = new CameraDevice[1];
        final CameraCaptureSession[] sessHolder = new CameraCaptureSession[1];
        final byte[][] jpegHolder = new byte[1][];
        final String[] errHolder = new String[1];
        final AtomicInteger warmupFrames = new AtomicInteger(0);
        final AtomicBoolean stillRequested = new AtomicBoolean(false);

        try {
            camThread = new HandlerThread("mayphus-cam");
            camThread.start();
            final Handler handler = new Handler(camThread.getLooper());
            jpegReader = ImageReader.newInstance(
                    jpegSize.getWidth(), jpegSize.getHeight(), ImageFormat.JPEG, 2);
            warmupReader = ImageReader.newInstance(
                    warmupSize.getWidth(), warmupSize.getHeight(), ImageFormat.YUV_420_888, 2);

            final CountDownLatch openLatch = new CountDownLatch(1);
            final CountDownLatch imgLatch = new CountDownLatch(1);

            warmupReader.setOnImageAvailableListener(r -> {
                Image img = null;
                try {
                    img = r.acquireLatestImage();
                } catch (Throwable ignored) {
                } finally {
                    if (img != null) img.close();
                }
            }, handler);

            jpegReader.setOnImageAvailableListener(r -> {
                Image img = null;
                try {
                    img = r.acquireLatestImage();
                    if (img != null) {
                        Image.Plane[] planes = img.getPlanes();
                        if (planes != null && planes.length > 0) {
                            ByteBuffer buf = planes[0].getBuffer();
                            byte[] out = new byte[buf.remaining()];
                            buf.get(out);
                            if (jpegHolder[0] == null) {
                                jpegHolder[0] = out;
                                imgLatch.countDown();
                            }
                        }
                    }
                } catch (Throwable t) {
                    errHolder[0] = t.getMessage();
                    imgLatch.countDown();
                } finally {
                    if (img != null) img.close();
                }
            }, handler);

            final ImageReader finalJpegReader = jpegReader;
            final ImageReader finalWarmupReader = warmupReader;
            final Runnable fireStill = () -> {
                if (!stillRequested.compareAndSet(false, true)) {
                    return;
                }
                CameraDevice camera = devHolder[0];
                CameraCaptureSession session = sessHolder[0];
                if (camera == null || session == null) {
                    errHolder[0] = "camera closed before still capture";
                    imgLatch.countDown();
                    return;
                }
                try {
                    try {
                        session.stopRepeating();
                    } catch (Throwable ignored) {
                    }
                    CaptureRequest.Builder req = camera.createCaptureRequest(
                            CameraDevice.TEMPLATE_STILL_CAPTURE);
                    req.addTarget(finalJpegReader.getSurface());
                    req.set(CaptureRequest.CONTROL_MODE, CaptureRequest.CONTROL_MODE_AUTO);
                    req.set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_ON);
                    req.set(CaptureRequest.CONTROL_AWB_MODE, CaptureRequest.CONTROL_AWB_MODE_AUTO);
                    req.set(CaptureRequest.CONTROL_AF_MODE,
                            CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE);
                    req.set(CaptureRequest.JPEG_ORIENTATION, jpegOrientation);
                    req.set(CaptureRequest.JPEG_QUALITY, (byte) 82);
                    if (cropRegion != null) {
                        req.set(CaptureRequest.SCALER_CROP_REGION, cropRegion);
                    }
                    session.capture(req.build(), null, handler);
                } catch (Throwable t) {
                    errHolder[0] = t.getMessage();
                    imgLatch.countDown();
                }
            };

            cm.openCamera(selectedId, new CameraDevice.StateCallback() {
                @Override
                public void onOpened(CameraDevice camera) {
                    devHolder[0] = camera;
                    try {
                        camera.createCaptureSession(
                                Arrays.asList(
                                        finalWarmupReader.getSurface(),
                                        finalJpegReader.getSurface()),
                                new CameraCaptureSession.StateCallback() {
                                    @Override
                                    public void onConfigured(CameraCaptureSession session) {
                                        sessHolder[0] = session;
                                        try {
                                            CaptureRequest.Builder preview = camera.createCaptureRequest(
                                                    CameraDevice.TEMPLATE_PREVIEW);
                                            preview.addTarget(finalWarmupReader.getSurface());
                                            preview.set(CaptureRequest.CONTROL_MODE,
                                                    CaptureRequest.CONTROL_MODE_AUTO);
                                            preview.set(CaptureRequest.CONTROL_AE_MODE,
                                                    CaptureRequest.CONTROL_AE_MODE_ON);
                                            preview.set(CaptureRequest.CONTROL_AWB_MODE,
                                                    CaptureRequest.CONTROL_AWB_MODE_AUTO);
                                            preview.set(CaptureRequest.CONTROL_AF_MODE,
                                                    CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE);
                                            if (cropRegion != null) {
                                                preview.set(CaptureRequest.SCALER_CROP_REGION, cropRegion);
                                            }
                                            final long warmupStart = System.currentTimeMillis();
                                            handler.postDelayed(fireStill, MAX_WARMUP_MS);
                                            session.setRepeatingRequest(
                                                    preview.build(),
                                                    new CameraCaptureSession.CaptureCallback() {
                                                        @Override
                                                        public void onCaptureCompleted(
                                                                CameraCaptureSession s,
                                                                CaptureRequest r,
                                                                TotalCaptureResult res) {
                                                            if (stillRequested.get()) {
                                                                return;
                                                            }
                                                            int frames = warmupFrames.incrementAndGet();
                                                            long dt = System.currentTimeMillis() - warmupStart;
                                                            boolean aeOk = isAeReady(res.get(CaptureResult.CONTROL_AE_STATE));
                                                            boolean afOk = isAfReady(res.get(CaptureResult.CONTROL_AF_STATE));
                                                            if ((frames >= MIN_WARMUP_FRAMES && aeOk && afOk)
                                                                    || frames >= MAX_WARMUP_FRAMES
                                                                    || dt >= MAX_WARMUP_MS) {
                                                                handler.removeCallbacks(fireStill);
                                                                fireStill.run();
                                                            }
                                                        }
                                                    },
                                                    handler);
                                        } catch (Throwable t) {
                                            // Fallback to direct still capture if preview warmup fails.
                                            fireStill.run();
                                        }
                                        openLatch.countDown();
                                    }

                                    @Override
                                    public void onConfigureFailed(CameraCaptureSession session) {
                                        errHolder[0] = "camera session configure failed";
                                        openLatch.countDown();
                                        imgLatch.countDown();
                                    }
                                },
                                handler);
                    } catch (Throwable t) {
                        errHolder[0] = t.getMessage();
                        openLatch.countDown();
                        imgLatch.countDown();
                    }
                }

                @Override
                public void onDisconnected(CameraDevice camera) {
                    errHolder[0] = "camera disconnected";
                    openLatch.countDown();
                    imgLatch.countDown();
                }

                @Override
                public void onError(CameraDevice camera, int error) {
                    errHolder[0] = "camera error " + error;
                    openLatch.countDown();
                    imgLatch.countDown();
                }
            }, handler);

            if (!openLatch.await(3, TimeUnit.SECONDS)) {
                throw new IllegalStateException("camera open timed out");
            }
            if (!imgLatch.await(5, TimeUnit.SECONDS) || jpegHolder[0] == null) {
                throw new IllegalStateException(
                        errHolder[0] != null ? errHolder[0] : "camera capture timed out");
            }

            int[] outDims = new int[] { jpegSize.getWidth(), jpegSize.getHeight() };
            byte[] finalJpeg = normalizeJpeg(jpegHolder[0], jpegOrientation, outDims);
            long elapsed = System.currentTimeMillis() - t0;
            // Save latest snapshot locally for quick inspection/debugging (overwritten each shot).
            try {
                File out = new File(ctx.getFilesDir(), "last_camera.jpg");
                try (FileOutputStream fos = new FileOutputStream(out)) {
                    fos.write(finalJpeg);
                }
            } catch (Throwable ignored) {
            }

            Log.i(TAG, "Camera snapshot captured: " + outDims[0] + "x" + outDims[1]
                    + " ori=" + jpegOrientation + " zoom=" + appliedZoomHolder[0]
                    + " warmupFrames=" + warmupFrames.get()
                    + " rawBytes=" + jpegHolder[0].length + " bytes=" + finalJpeg.length
                    + " ms=" + elapsed);
            return new Snapshot(
                    finalJpeg,
                    outDims[0],
                    outDims[1],
                    jpegOrientation,
                    appliedZoomHolder[0],
                    warmupFrames.get(),
                    elapsed,
                    normFacing);
        } finally {
            try {
                if (sessHolder[0] != null) sessHolder[0].close();
            } catch (Throwable ignored) {
            }
            try {
                if (devHolder[0] != null) devHolder[0].close();
            } catch (Throwable ignored) {
            }
            try {
                if (jpegReader != null) jpegReader.close();
            } catch (Throwable ignored) {
            }
            try {
                if (warmupReader != null) warmupReader.close();
            } catch (Throwable ignored) {
            }
            if (camThread != null) {
                camThread.quitSafely();
            }
        }
    }

    private static void sendCameraError(SimpleWebSocket ws, String reqId, String message) {
        try {
            if (ws != null && ws.isOpen()) {
                JSONObject err = new JSONObject();
                err.put("type", "image");
                if (reqId != null && !reqId.isEmpty()) err.put("id", reqId);
                err.put("error", message);
                ws.sendText(err.toString());
            }
        } catch (Throwable ignored) {
        }
    }

    static void captureAndSendImage(
            Context ctx,
            SimpleWebSocket ws,
            String reqId,
            String facing,
            float zoom,
            Consumer<String> onPreviewDataUri) {
        try {
            Snapshot snap = captureSnapshot(ctx, facing, zoom);
            String b64 = Base64.encodeToString(snap.jpeg, Base64.NO_WRAP);
            if (onPreviewDataUri != null) {
                try {
                    onPreviewDataUri.accept("data:image/jpeg;base64," + b64);
                } catch (Throwable ignored) {
                }
            }
            if (ws != null && ws.isOpen()) {
                JSONObject frame = new JSONObject();
                frame.put("type", "image");
                if (reqId != null && !reqId.isEmpty()) frame.put("id", reqId);
                frame.put("mimeType", "image/jpeg");
                frame.put("data", b64);
                ws.sendText(frame.toString());
                Log.i(TAG, "Sent camera snapshot bytes=" + snap.jpeg.length);
            }
        } catch (Throwable t) {
            sendCameraError(ws, reqId, t.getMessage() != null ? t.getMessage() : "camera error");
        }
    }
}
