package org.mayphus.node;

import android.content.Context;
import android.media.AudioAttributes;
import android.media.AudioDeviceInfo;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioRecord;
import android.media.AudioTrack;
import android.media.MediaRecorder;
import android.media.audiofx.AcousticEchoCanceler;
import android.media.audiofx.NoiseSuppressor;
import android.util.Log;
import java.io.DataInputStream;
import java.io.EOFException;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.util.ArrayDeque;
import java.util.concurrent.ExecutorService;
import java.util.function.BooleanSupplier;
import java.util.function.Consumer;
import java.util.function.Supplier;

/** Encapsulates Android mic capture (with AEC/NS), prebuffering, and speaker PCM/WAV playback. */
final class AudioEngine {
    private static final String TAG = "MayphusNode";
    private static final int MIC_PREBUF_MAX_BYTES = 80_000;
    private static final int CALL_AUDIO_TCP_PORT = 9142;
    private static final int CALL_AUDIO_SAMPLE_RATE = 16000;
    private static final int CALL_AUDIO_MSG_PCM = 1;
    private static final int CALL_AUDIO_MSG_FLUSH_TX = 2;

    private final Context context;
    private final ExecutorService executor;
    private final Object micPrebufLock = new Object();
    private final ArrayDeque<byte[]> micPrebuf = new ArrayDeque<>();
    private int micPrebufBytes = 0;

    private final Object callTxLock = new Object();
    private volatile Socket callSocket;
    private volatile OutputStream callOut;
    private volatile boolean callBridgeRunning = false;

    private volatile int targetVolumePct;
    private volatile int ttsSampleRate = 24000;
    private volatile boolean voiceReady = false;
    private volatile AudioRecord audioRecord;
    private volatile AudioTrack audioTrack;
    private AcousticEchoCanceler aec;
    private NoiseSuppressor ns;

    AudioEngine(Context context, ExecutorService executor, int initialVolumePct) {
        this.context = context;
        this.executor = executor;
        this.targetVolumePct = initialVolumePct;
    }

    int getTargetVolumePct() {
        return targetVolumePct;
    }

    void setTargetVolumePct(int pct) {
        this.targetVolumePct = Math.max(0, Math.min(100, pct));
    }

    int getTtsSampleRate() {
        return ttsSampleRate;
    }

    void setTtsSampleRate(int sr) {
        if (sr >= 8000 && sr <= 48000 && sr != this.ttsSampleRate) {
            this.ttsSampleRate = sr;
            resetAudioTrack();
        }
    }

    void clearPrebufAndNotReady() {
        synchronized (micPrebufLock) {
            voiceReady = false;
            micPrebuf.clear();
            micPrebufBytes = 0;
        }
    }

    void markReadyAndFlushPrebuf(SimpleWebSocket ws) {
        synchronized (micPrebufLock) {
            voiceReady = true;
            while (!micPrebuf.isEmpty()) {
                byte[] chunk = micPrebuf.pollFirst();
                if (chunk != null) {
                    micPrebufBytes = Math.max(0, micPrebufBytes - chunk.length);
                    if (ws != null && ws.isOpen()) {
                        ws.sendBinary(chunk, 0, chunk.length);
                    }
                }
            }
            micPrebufBytes = 0;
        }
    }

    private void pushUplinkPcm(byte[] buf, int n, Supplier<SimpleWebSocket> wsSupplier) {
        if (n <= 0) return;
        synchronized (micPrebufLock) {
            if (!voiceReady) {
                byte[] copy = new byte[n];
                System.arraycopy(buf, 0, copy, 0, n);
                while (!micPrebuf.isEmpty() && micPrebufBytes + n > MIC_PREBUF_MAX_BYTES) {
                    byte[] dropped = micPrebuf.pollFirst();
                    if (dropped != null) {
                        micPrebufBytes = Math.max(0, micPrebufBytes - dropped.length);
                    }
                }
                micPrebuf.addLast(copy);
                micPrebufBytes += n;
            } else {
                SimpleWebSocket ws = wsSupplier.get();
                if (ws != null && ws.isOpen()) {
                    ws.sendBinary(buf, 0, n);
                }
            }
        }
    }

    static byte[] resampleMonoPcm16(byte[] pcm, int srcRate, int dstRate) {
        int srcSamples = pcm.length / 2;
        if (srcSamples == 0 || srcRate <= 0 || dstRate <= 0 || srcRate == dstRate) {
            return pcm;
        }
        int dstSamples = (int) (((long) srcSamples * dstRate) / srcRate);
        if (dstSamples <= 0) {
            return new byte[0];
        }
        byte[] out = new byte[dstSamples * 2];
        double ratio = (double) srcRate / (double) dstRate;
        for (int i = 0; i < dstSamples; i++) {
            double pos = i * ratio;
            int idx0 = (int) pos;
            if (idx0 >= srcSamples) idx0 = srcSamples - 1;
            int idx1 = Math.min(idx0 + 1, srcSamples - 1);
            double frac = pos - idx0;
            short s0 = (short) ((pcm[idx0 * 2] & 0xFF) | (pcm[idx0 * 2 + 1] << 8));
            short s1 = (short) ((pcm[idx1 * 2] & 0xFF) | (pcm[idx1 * 2 + 1] << 8));
            int val = (int) Math.round(s0 + (s1 - s0) * frac);
            if (val > 32767) val = 32767;
            else if (val < -32768) val = -32768;
            out[i * 2] = (byte) (val & 0xFF);
            out[i * 2 + 1] = (byte) ((val >> 8) & 0xFF);
        }
        return out;
    }

    void startCallBridge(
            BooleanSupplier keepRunning,
            Supplier<SimpleWebSocket> wsSupplier,
            Consumer<Character> onDtmf,
            Runnable onFatalError) {
        stopCallBridge();
        callBridgeRunning = true;
        executor.execute(() -> {
            Socket sock = null;
            try {
                sock = new Socket();
                sock.setTcpNoDelay(true);
                sock.connect(new InetSocketAddress("127.0.0.1", CALL_AUDIO_TCP_PORT), 3000);
                synchronized (callTxLock) {
                    if (!callBridgeRunning) {
                        sock.close();
                        return;
                    }
                    callSocket = sock;
                    callOut = sock.getOutputStream();
                }
                Log.i(TAG, "Call audio bridge connected to 127.0.0.1:" + CALL_AUDIO_TCP_PORT);
                DataInputStream in = new DataInputStream(sock.getInputStream());
                DtmfDetector dtmf = new DtmfDetector(CALL_AUDIO_SAMPLE_RATE);
                byte[] hdr = new byte[4];
                byte[] pcm = new byte[4096];
                byte[] silence = new byte[4096];
                while (callBridgeRunning && keepRunning.getAsBoolean() && wsSupplier.get() != null) {
                    in.readFully(hdr);
                    int type = hdr[0] & 0xFF;
                    int len = (hdr[2] & 0xFF) | ((hdr[3] & 0xFF) << 8);
                    if (len > pcm.length) {
                        pcm = new byte[len];
                        silence = new byte[len];
                    }
                    if (len > 0) {
                        in.readFully(pcm, 0, len);
                    }
                    if (type == CALL_AUDIO_MSG_PCM && len > 0) {
                        dtmf.feed(pcm, len, onDtmf);
                        if (dtmf.isToneActive()) {
                            pushUplinkPcm(silence, len, wsSupplier);
                        } else {
                            pushUplinkPcm(pcm, len, wsSupplier);
                        }
                    }
                }
            } catch (EOFException ignored) {
                Log.i(TAG, "Call audio bridge EOF");
            } catch (Throwable err) {
                if (callBridgeRunning) {
                    Log.w(TAG, "Call audio bridge error: " + err.getMessage());
                    if (onFatalError != null) {
                        onFatalError.run();
                    }
                }
            } finally {
                stopCallBridge();
            }
        });
    }

    void writeCallTxPcm(byte[] pcm, int sampleRate) {
        if (pcm == null || pcm.length == 0) return;
        byte[] sendPcm = resampleMonoPcm16(pcm, sampleRate, CALL_AUDIO_SAMPLE_RATE);
        if (sendPcm.length == 0) return;
        synchronized (callTxLock) {
            OutputStream out = callOut;
            if (out == null || !callBridgeRunning) return;
            try {
                int off = 0;
                while (off < sendPcm.length) {
                    int chunk = Math.min(32768, sendPcm.length - off);
                    byte[] hdr = new byte[4];
                    hdr[0] = (byte) CALL_AUDIO_MSG_PCM;
                    hdr[1] = 0;
                    hdr[2] = (byte) (chunk & 0xFF);
                    hdr[3] = (byte) ((chunk >> 8) & 0xFF);
                    out.write(hdr);
                    out.write(sendPcm, off, chunk);
                    off += chunk;
                }
                out.flush();
            } catch (Throwable err) {
                Log.w(TAG, "writeCallTxPcm failed: " + err.getMessage());
            }
        }
    }

    void flushCallTx() {
        synchronized (callTxLock) {
            OutputStream out = callOut;
            if (out == null || !callBridgeRunning) return;
            try {
                byte[] hdr = new byte[4];
                hdr[0] = (byte) CALL_AUDIO_MSG_FLUSH_TX;
                out.write(hdr);
                out.flush();
            } catch (Throwable err) {
                Log.w(TAG, "flushCallTx failed: " + err.getMessage());
            }
        }
    }

    void stopCallBridge() {
        callBridgeRunning = false;
        Socket sock;
        synchronized (callTxLock) {
            sock = callSocket;
            callSocket = null;
            callOut = null;
        }
        if (sock != null) {
            try {
                sock.close();
            } catch (Throwable ignored) {
            }
        }
    }

    void startMicCapture(
            BooleanSupplier keepRunning,
            Supplier<SimpleWebSocket> wsSupplier,
            Consumer<String> onLed,
            Runnable onFatalError) {
        executor.execute(() -> {
            int sampleRate = 16000;
            int minBuf = AudioRecord.getMinBufferSize(
                    sampleRate, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
            AudioRecord rec = null;
            try {
                rec = new AudioRecord(
                        MediaRecorder.AudioSource.VOICE_COMMUNICATION,
                        sampleRate,
                        AudioFormat.CHANNEL_IN_MONO,
                        AudioFormat.ENCODING_PCM_16BIT,
                        Math.max(minBuf, 6400));
                if (rec.getState() != AudioRecord.STATE_INITIALIZED) {
                    rec.release();
                    rec = new AudioRecord(
                            MediaRecorder.AudioSource.MIC,
                            sampleRate,
                            AudioFormat.CHANNEL_IN_MONO,
                            AudioFormat.ENCODING_PCM_16BIT,
                            Math.max(minBuf, 6400));
                }
                if (rec.getState() != AudioRecord.STATE_INITIALIZED) {
                    Log.e(TAG, "AudioRecord init failed");
                    onLed.accept("error");
                    onFatalError.run();
                    return;
                }
                int sessionId = rec.getAudioSessionId();
                if (AcousticEchoCanceler.isAvailable()) {
                    aec = AcousticEchoCanceler.create(sessionId);
                    if (aec != null) aec.setEnabled(true);
                }
                if (NoiseSuppressor.isAvailable()) {
                    ns = NoiseSuppressor.create(sessionId);
                    if (ns != null) ns.setEnabled(true);
                }
                audioRecord = rec;
                rec.startRecording();
                byte[] buf = new byte[1280]; // 40ms @ 16kHz mono PCM16
                while (keepRunning.getAsBoolean() && wsSupplier.get() != null) {
                    int n = rec.read(buf, 0, buf.length);
                    if (n > 0) {
                        pushUplinkPcm(buf, n, wsSupplier);
                    } else if (n < 0) {
                        break;
                    }
                }
            } catch (Throwable err) {
                Log.w(TAG, "Mic capture error: " + err.getMessage());
                onLed.accept("error");
            } finally {
                if (rec != null) {
                    try {
                        rec.stop();
                    } catch (Throwable ignored) {
                    }
                    try {
                        rec.release();
                    } catch (Throwable ignored) {
                    }
                }
            }
        });
    }

    synchronized void writePcmPlayback(byte[] pcm, boolean active) {
        if (pcm.length == 0 || !active) return;
        try {
            if (audioTrack == null) {
                ensureSpeakerVolume();
                int minBuf = AudioTrack.getMinBufferSize(
                        ttsSampleRate, AudioFormat.CHANNEL_OUT_MONO, AudioFormat.ENCODING_PCM_16BIT);
                audioTrack = new AudioTrack.Builder()
                        .setAudioAttributes(new AudioAttributes.Builder()
                                .setUsage(AudioAttributes.USAGE_MEDIA)
                                .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                                .build())
                        .setAudioFormat(new AudioFormat.Builder()
                                .setSampleRate(ttsSampleRate)
                                .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                                .build())
                        .setTransferMode(AudioTrack.MODE_STREAM)
                        .setBufferSizeInBytes(Math.max(minBuf, 16384))
                        .build();
                preferBuiltInSpeaker(audioTrack);
                audioTrack.play();
            }
            audioTrack.write(pcm, 0, pcm.length);
        } catch (Throwable err) {
            Log.w(TAG, "AudioTrack write error: " + err.getMessage());
        }
    }

    synchronized void resetAudioTrack() {
        if (audioTrack != null) {
            try {
                audioTrack.pause();
                audioTrack.flush();
                audioTrack.release();
            } catch (Throwable ignored) {
            }
            audioTrack = null;
        }
    }

    void stopAll() {
        clearPrebufAndNotReady();
        stopCallBridge();
        if (audioRecord != null) {
            try {
                audioRecord.stop();
            } catch (Throwable ignored) {
            }
            audioRecord = null;
        }
        if (aec != null) {
            try {
                aec.release();
            } catch (Throwable ignored) {
            }
            aec = null;
        }
        if (ns != null) {
            try {
                ns.release();
            } catch (Throwable ignored) {
            }
            ns = null;
        }
        resetAudioTrack();
    }

    void playWavBytes(byte[] wav) {
        if (wav.length <= 44) return;
        int sampleRate = 24000;
        if (wav[0] == 'R' && wav[1] == 'I' && wav[2] == 'F' && wav[3] == 'F') {
            sampleRate = (wav[24] & 0xFF)
                    | ((wav[25] & 0xFF) << 8)
                    | ((wav[26] & 0xFF) << 16)
                    | ((wav[27] & 0xFF) << 24);
            if (sampleRate < 8000 || sampleRate > 48000) sampleRate = 24000;
        }
        ensureSpeakerVolume();
        int minBuf = AudioTrack.getMinBufferSize(
                sampleRate, AudioFormat.CHANNEL_OUT_MONO, AudioFormat.ENCODING_PCM_16BIT);
        AudioTrack track = new AudioTrack.Builder()
                .setAudioAttributes(new AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                        .build())
                .setAudioFormat(new AudioFormat.Builder()
                        .setSampleRate(sampleRate)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .build())
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setBufferSizeInBytes(Math.max(minBuf, 8192))
                .build();
        preferBuiltInSpeaker(track);
        try {
            track.play();
            track.write(wav, 44, wav.length - 44);
            long baseDurationMs = ((long) (wav.length - 44) * 1000L) / (sampleRate * 2L);
            Thread.sleep(Math.max(150L, baseDurationMs + 150L));
        } catch (Throwable ignored) {
        } finally {
            try {
                track.stop();
                track.release();
            } catch (Throwable ignored) {
            }
        }
    }

    int getSpeakerVolumePct() {
        try {
            AudioManager am = context.getSystemService(AudioManager.class);
            if (am != null) {
                int cur = am.getStreamVolume(AudioManager.STREAM_MUSIC);
                int max = am.getStreamMaxVolume(AudioManager.STREAM_MUSIC);
                if (max > 0) return Math.round((cur * 100.0f) / max);
            }
        } catch (Throwable ignored) {
        }
        return targetVolumePct;
    }

    int applySpeakerVolume(int pct, boolean force) {
        try {
            AudioManager am = context.getSystemService(AudioManager.class);
            if (am != null) {
                am.adjustStreamVolume(AudioManager.STREAM_MUSIC, AudioManager.ADJUST_UNMUTE, 0);
                int cur = am.getStreamVolume(AudioManager.STREAM_MUSIC);
                int max = am.getStreamMaxVolume(AudioManager.STREAM_MUSIC);
                if (max > 0) {
                    int desired = Math.max(0, Math.min(max, Math.round((max * pct) / 100.0f)));
                    if (force || cur < desired) {
                        am.setStreamVolume(AudioManager.STREAM_MUSIC, desired, 0);
                        cur = am.getStreamVolume(AudioManager.STREAM_MUSIC);
                    }
                    return Math.round((cur * 100.0f) / max);
                }
            }
        } catch (Throwable ignored) {
        }
        return pct;
    }

    private void ensureSpeakerVolume() {
        applySpeakerVolume(targetVolumePct, false);
    }

    private void preferBuiltInSpeaker(AudioTrack track) {
        try {
            AudioManager am = context.getSystemService(AudioManager.class);
            if (am != null) {
                for (AudioDeviceInfo dev : am.getDevices(AudioManager.GET_DEVICES_OUTPUTS)) {
                    if (dev.getType() == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER) {
                        track.setPreferredDevice(dev);
                        break;
                    }
                }
            }
        } catch (Throwable ignored) {
        }
    }
}
