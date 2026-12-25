package org.mayphus.node;

import java.io.BufferedInputStream;
import java.io.ByteArrayOutputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.net.SocketTimeoutException;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.SecureRandom;
import java.util.Base64;
import java.util.Locale;
import java.util.Map;
import javax.net.ssl.SSLParameters;
import javax.net.ssl.SSLSocket;
import javax.net.ssl.SSLSocketFactory;

public final class SimpleWebSocket {
    public interface Listener {
        void onOpen();
        void onText(String text);
        void onBinary(byte[] data);
        void onClosed(int code, String reason);
        void onError(Throwable error);
    }

    private final URI uri;
    private final Map<String, String> headers;
    private final Listener listener;
    private final SecureRandom rng = new SecureRandom();
    private final Object writeLock = new Object();

    private volatile boolean closed = false;
    private Socket socket;
    private OutputStream out;

    public SimpleWebSocket(URI uri, Map<String, String> headers, Listener listener) {
        this.uri = uri;
        this.headers = headers;
        this.listener = listener;
    }

    public void connectAsync() {
        Thread t = new Thread(this::runLoop, "mayphus-ws");
        t.setDaemon(true);
        t.start();
    }

    public boolean isOpen() {
        return !closed && socket != null && socket.isConnected() && !socket.isClosed();
    }

    public void sendText(String text) {
        sendFrame(0x1, text.getBytes(StandardCharsets.UTF_8));
    }

    public void sendBinary(byte[] data, int offset, int length) {
        byte[] slice = new byte[length];
        System.arraycopy(data, offset, slice, 0, length);
        sendFrame(0x2, slice);
    }

    public void close() {
        synchronized (writeLock) {
            if (closed) return;
            try {
                if (out != null) sendRawFrameLocked(0x8, new byte[0]);
            } catch (Throwable ignored) {
            }
            closed = true;
        }
        try {
            if (socket != null) socket.close();
        } catch (Throwable ignored) {
        }
    }

    private void runLoop() {
        try {
            String scheme = uri.getScheme() == null ? "ws" : uri.getScheme().toLowerCase(Locale.US);
            boolean useTls = "wss".equals(scheme) || "https".equals(scheme);
            String host = uri.getHost();
            int port = uri.getPort();
            if (port <= 0) port = useTls ? 443 : 80;
            String path = uri.getRawPath();
            if (path == null || path.isEmpty()) path = "/";
            if (uri.getRawQuery() != null && !uri.getRawQuery().isEmpty()) {
                path += "?" + uri.getRawQuery();
            }

            if (useTls) {
                SSLSocketFactory factory = (SSLSocketFactory) SSLSocketFactory.getDefault();
                SSLSocket ssl = (SSLSocket) factory.createSocket();
                SSLParameters params = ssl.getSSLParameters();
                params.setEndpointIdentificationAlgorithm("HTTPS");
                ssl.setSSLParameters(params);
                ssl.connect(new InetSocketAddress(host, port), 8000);
                ssl.startHandshake();
                socket = ssl;
            } else {
                Socket plain = new Socket();
                plain.connect(new InetSocketAddress(host, port), 8000);
                socket = plain;
            }
            socket.setTcpNoDelay(true);
            socket.setSoTimeout(10_000);

            BufferedInputStream in = new BufferedInputStream(socket.getInputStream(), 16384);
            out = socket.getOutputStream();

            byte[] keyBytes = new byte[16];
            rng.nextBytes(keyBytes);
            String wsKey = Base64.getEncoder().encodeToString(keyBytes);

            StringBuilder req = new StringBuilder();
            req.append("GET ").append(path).append(" HTTP/1.1\r\n");
            req.append("Host: ").append(host);
            if ((useTls && port != 443) || (!useTls && port != 80)) {
                req.append(':').append(port);
            }
            req.append("\r\n");
            req.append("Upgrade: websocket\r\n");
            req.append("Connection: Upgrade\r\n");
            req.append("Sec-WebSocket-Key: ").append(wsKey).append("\r\n");
            req.append("Sec-WebSocket-Version: 13\r\n");
            if (headers != null) {
                for (Map.Entry<String, String> entry : headers.entrySet()) {
                    req.append(entry.getKey()).append(": ").append(entry.getValue()).append("\r\n");
                }
            }
            req.append("\r\n");
            out.write(req.toString().getBytes(StandardCharsets.US_ASCII));
            out.flush();

            String statusLine = readHttpLine(in);
            if (statusLine == null || !statusLine.contains("101")) {
                throw new IOException("WebSocket handshake failed: " + statusLine);
            }
            String acceptHeader = null;
            for (;;) {
                String line = readHttpLine(in);
                if (line == null || line.isEmpty()) break;
                int colon = line.indexOf(':');
                if (colon > 0) {
                    String k = line.substring(0, colon).trim().toLowerCase(Locale.US);
                    if ("sec-websocket-accept".equals(k)) {
                        acceptHeader = line.substring(colon + 1).trim();
                    }
                }
            }
            String expectedAccept = computeAccept(wsKey);
            if (acceptHeader == null || !expectedAccept.equals(acceptHeader)) {
                throw new IOException("Invalid Sec-WebSocket-Accept");
            }

            socket.setSoTimeout(25_000);
            listener.onOpen();
            readFrames(in);
        } catch (Throwable err) {
            if (!closed) {
                closed = true;
                listener.onError(err);
            }
        } finally {
            try {
                if (socket != null) socket.close();
            } catch (Throwable ignored) {
            }
        }
    }

    private void readFrames(InputStream in) throws IOException {
        ByteArrayOutputStream fragBuf = new ByteArrayOutputStream();
        int fragOpcode = -1;
        boolean awaitingPong = false;

        while (!closed) {
            int b0;
            try {
                b0 = in.read();
            } catch (SocketTimeoutException ste) {
                if (awaitingPong) {
                    throw new IOException("WebSocket ping timeout");
                }
                awaitingPong = true;
                sendRawFrame(0x9, new byte[0]);
                continue;
            }
            if (b0 < 0) break;
            awaitingPong = false;
            int b1 = in.read();
            if (b1 < 0) break;

            boolean fin = (b0 & 0x80) != 0;
            int opcode = b0 & 0x0F;
            boolean masked = (b1 & 0x80) != 0;
            long len = b1 & 0x7F;

            if (len == 126) {
                len = ((readByte(in) & 0xFF) << 8) | (readByte(in) & 0xFF);
            } else if (len == 127) {
                len = 0;
                for (int i = 0; i < 8; i++) {
                    len = (len << 8) | (readByte(in) & 0xFF);
                }
            }

            byte[] mask = null;
            if (masked) {
                mask = new byte[4];
                readFully(in, mask);
            }

            if (len < 0 || len > 16 * 1024 * 1024) {
                throw new IOException("Frame too large: " + len);
            }
            byte[] payload = new byte[(int) len];
            readFully(in, payload);
            if (mask != null) {
                for (int i = 0; i < payload.length; i++) {
                    payload[i] ^= mask[i & 3];
                }
            }

            if (opcode == 0x8) {
                int code = payload.length >= 2
                        ? (((payload[0] & 0xFF) << 8) | (payload[1] & 0xFF))
                        : 1000;
                String reason = payload.length > 2
                        ? new String(payload, 2, payload.length - 2, StandardCharsets.UTF_8)
                        : "";
                closed = true;
                listener.onClosed(code, reason);
                return;
            }
            if (opcode == 0x9) {
                sendFrame(0xA, payload);
                continue;
            }
            if (opcode == 0xA) {
                continue;
            }

            if (opcode != 0x0) {
                if (fin) {
                    dispatchMessage(opcode, payload);
                } else {
                    fragOpcode = opcode;
                    fragBuf.reset();
                    fragBuf.write(payload);
                }
            } else if (fragOpcode != -1) {
                fragBuf.write(payload);
                if (fin) {
                    byte[] merged = fragBuf.toByteArray();
                    int op = fragOpcode;
                    fragOpcode = -1;
                    fragBuf.reset();
                    dispatchMessage(op, merged);
                }
            }
        }
        if (!closed) {
            closed = true;
            listener.onClosed(1006, "EOF");
        }
    }

    private void dispatchMessage(int opcode, byte[] payload) {
        if (opcode == 0x1) {
            listener.onText(new String(payload, StandardCharsets.UTF_8));
        } else if (opcode == 0x2) {
            listener.onBinary(payload);
        }
    }

    private void sendFrame(int opcode, byte[] payload) {
        if (closed || out == null) return;
        try {
            sendRawFrame(opcode, payload);
        } catch (Throwable err) {
            if (!closed) {
                closed = true;
                listener.onError(err);
            }
        }
    }

    private void sendRawFrame(int opcode, byte[] payload) throws IOException {
        synchronized (writeLock) {
            if (closed || out == null) return;
            sendRawFrameLocked(opcode, payload);
        }
    }

    private void sendRawFrameLocked(int opcode, byte[] payload) throws IOException {
        if (out == null) return;
        int len = payload.length;
        byte[] header;
        int offset;
        if (len < 126) {
            header = new byte[6];
            header[1] = (byte) (0x80 | len);
            offset = 2;
        } else if (len <= 65535) {
            header = new byte[8];
            header[1] = (byte) (0x80 | 126);
            header[2] = (byte) ((len >> 8) & 0xFF);
            header[3] = (byte) (len & 0xFF);
            offset = 4;
        } else {
            header = new byte[14];
            header[1] = (byte) (0x80 | 127);
            long l = len;
            for (int i = 0; i < 8; i++) {
                header[2 + i] = (byte) ((l >> ((7 - i) * 8)) & 0xFF);
            }
            offset = 10;
        }
        header[0] = (byte) (0x80 | (opcode & 0x0F));

        byte[] mask = new byte[4];
        rng.nextBytes(mask);
        System.arraycopy(mask, 0, header, offset, 4);

        byte[] maskedPayload = new byte[len];
        for (int i = 0; i < len; i++) {
            maskedPayload[i] = (byte) (payload[i] ^ mask[i & 3]);
        }
        out.write(header);
        if (len > 0) out.write(maskedPayload);
        out.flush();
    }

    private static int readByte(InputStream in) throws IOException {
        int b = in.read();
        if (b < 0) throw new EOFException();
        return b;
    }

    private static void readFully(InputStream in, byte[] buf) throws IOException {
        int off = 0;
        while (off < buf.length) {
            int n = in.read(buf, off, buf.length - off);
            if (n < 0) throw new EOFException();
            off += n;
        }
    }

    private static String readHttpLine(InputStream in) throws IOException {
        ByteArrayOutputStream bos = new ByteArrayOutputStream();
        int prev = -1;
        for (;;) {
            int b = in.read();
            if (b < 0) return bos.size() == 0 ? null : bos.toString("ISO-8859-1");
            if (b == '\n') {
                byte[] bytes = bos.toByteArray();
                int len = (prev == '\r' && bytes.length > 0) ? bytes.length - 1 : bytes.length;
                return new String(bytes, 0, len, StandardCharsets.US_ASCII);
            }
            bos.write(b);
            prev = b;
        }
    }

    private static String computeAccept(String key) throws Exception {
        MessageDigest md = MessageDigest.getInstance("SHA-1");
        byte[] digest = md.digest(
                (key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").getBytes(StandardCharsets.US_ASCII));
        return Base64.getEncoder().encodeToString(digest);
    }
}
