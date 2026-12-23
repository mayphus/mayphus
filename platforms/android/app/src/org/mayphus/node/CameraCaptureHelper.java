package org.mayphus.node;

import android.content.Context;
import android.content.pm.PackageManager;
import android.graphics.ImageFormat;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.media.Image;
import android.media.ImageReader;
import android.os.Handler;
import android.os.HandlerThread;
import android.util.Base64;
import android.util.Log;
import java.nio.ByteBuffer;
import java.util.Collections;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import org.json.JSONObject;

final class CameraCaptureHelper {
    private static final String TAG = "MayphusNode";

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
            Context ctx, SimpleWebSocket ws, String reqId, String facing) {
        if (ctx.checkSelfPermission(android.Manifest.permission.CAMERA)
                != PackageManager.PERMISSION_GRANTED) {
            sendCameraError(ws, reqId, "camera permission not granted");
            return;
        }
        CameraManager cm = ctx.getSystemService(CameraManager.class);
        if (cm == null) {
            sendCameraError(ws, reqId, "camera service unavailable");
            return;
        }
        HandlerThread camThread = null;
        ImageReader reader = null;
        final CameraDevice[] devHolder = new CameraDevice[1];
        final CameraCaptureSession[] sessHolder = new CameraCaptureSession[1];
        final byte[][] jpegHolder = new byte[1][];
        final String[] errHolder = new String[1];
        try {
            int wantFacing = "front".equalsIgnoreCase(facing)
                    ? CameraCharacteristics.LENS_FACING_FRONT
                    : CameraCharacteristics.LENS_FACING_BACK;
            String selectedId = null;
            for (String cid : cm.getCameraIdList()) {
                CameraCharacteristics cc = cm.getCameraCharacteristics(cid);
                Integer lens = cc.get(CameraCharacteristics.LENS_FACING);
                if (lens != null && lens == wantFacing) {
                    selectedId = cid;
                    break;
                }
            }
            if (selectedId == null) {
                String[] all = cm.getCameraIdList();
                if (all.length == 0) {
                    sendCameraError(ws, reqId, "no camera available");
                    return;
                }
                selectedId = all[0];
            }

            camThread = new HandlerThread("mayphus-cam");
            camThread.start();
            final Handler handler = new Handler(camThread.getLooper());
            reader = ImageReader.newInstance(640, 480, ImageFormat.JPEG, 2);
            final CountDownLatch openLatch = new CountDownLatch(1);
            final CountDownLatch imgLatch = new CountDownLatch(1);

            reader.setOnImageAvailableListener(r -> {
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

            final ImageReader finalReader = reader;
            cm.openCamera(selectedId, new CameraDevice.StateCallback() {
                @Override
                public void onOpened(CameraDevice camera) {
                    devHolder[0] = camera;
                    try {
                        camera.createCaptureSession(
                                Collections.singletonList(finalReader.getSurface()),
                                new CameraCaptureSession.StateCallback() {
                                    @Override
                                    public void onConfigured(CameraCaptureSession session) {
                                        sessHolder[0] = session;
                                        try {
                                            CaptureRequest.Builder req = camera.createCaptureRequest(
                                                    CameraDevice.TEMPLATE_STILL_CAPTURE);
                                            req.addTarget(finalReader.getSurface());
                                            req.set(CaptureRequest.CONTROL_AF_MODE,
                                                    CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE);
                                            req.set(CaptureRequest.JPEG_QUALITY, (byte) 75);
                                            session.capture(req.build(), null, handler);
                                        } catch (Throwable t) {
                                            errHolder[0] = t.getMessage();
                                            imgLatch.countDown();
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
                sendCameraError(ws, reqId, "camera open timed out");
                return;
            }
            if (!imgLatch.await(4, TimeUnit.SECONDS) || jpegHolder[0] == null) {
                sendCameraError(
                        ws, reqId, errHolder[0] != null ? errHolder[0] : "camera capture timed out");
                return;
            }
            String b64 = Base64.encodeToString(jpegHolder[0], Base64.NO_WRAP);
            if (ws != null && ws.isOpen()) {
                JSONObject frame = new JSONObject();
                frame.put("type", "image");
                if (reqId != null && !reqId.isEmpty()) frame.put("id", reqId);
                frame.put("mimeType", "image/jpeg");
                frame.put("data", b64);
                ws.sendText(frame.toString());
                Log.i(TAG, "Sent camera snapshot bytes=" + jpegHolder[0].length);
            }
        } catch (Throwable t) {
            sendCameraError(ws, reqId, t.getMessage() != null ? t.getMessage() : "camera error");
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
                if (reader != null) reader.close();
            } catch (Throwable ignored) {
            }
            if (camThread != null) {
                camThread.quitSafely();
            }
        }
    }
}
