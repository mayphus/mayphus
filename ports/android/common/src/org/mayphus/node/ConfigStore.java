package org.mayphus.node;

import android.content.Context;
import android.os.UserManager;
import android.util.Log;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.nio.charset.StandardCharsets;
import java.util.Properties;

/** Shared reader/writer for {@code config.properties} across all Android flavors. */
public final class ConfigStore {
    private static final String TAG = "MayphusNode";
    private static final String FILE_NAME = "config.properties";
    public static final String DEFAULT_BASE_URL = "http://127.0.0.1:9123";

    public final String baseUrl;
    public final String token;
    public final String nodeId;
    public final String geminiApiKey;
    public final String llmApiKey;
    public final String amapKey;
    public final String phoneWhitelist;

    public ConfigStore(
            String baseUrl,
            String token,
            String nodeId,
            String geminiApiKey,
            String llmApiKey,
            String amapKey) {
        this(baseUrl, token, nodeId, geminiApiKey, llmApiKey, amapKey, "");
    }

    public ConfigStore(
            String baseUrl,
            String token,
            String nodeId,
            String geminiApiKey,
            String llmApiKey,
            String amapKey,
            String phoneWhitelist) {
        this.baseUrl = cleanBaseUrl(baseUrl);
        this.token = trim(token);
        this.nodeId = trim(nodeId);
        this.geminiApiKey = trim(geminiApiKey);
        this.llmApiKey = trim(llmApiKey);
        this.amapKey = trim(amapKey);
        this.phoneWhitelist = trim(phoneWhitelist);
    }

    public boolean isConfigured() {
        return !token.isEmpty() || !geminiApiKey.isEmpty() || !llmApiKey.isEmpty();
    }

    public static ConfigStore load(Context ctx, String defaultNodeId) {
        String baseUrl = DEFAULT_BASE_URL;
        String token = "";
        String nodeId = trim(defaultNodeId);
        String geminiApiKey = "";
        String llmApiKey = "";
        String amapKey = "";
        String phoneWhitelist = "";

        boolean unlocked = isUserUnlocked(ctx);
        File[] candidates = unlocked
                ? new File[] {
                        new File(ctx.getFilesDir(), FILE_NAME),
                        new File(ctx.createDeviceProtectedStorageContext().getFilesDir(), FILE_NAME)
                }
                : new File[] {
                        new File(ctx.createDeviceProtectedStorageContext().getFilesDir(), FILE_NAME)
                };

        for (File f : candidates) {
            if (!f.isFile()) continue;
            try (FileInputStream fis = new FileInputStream(f)) {
                Properties props = new Properties();
                props.load(fis);
                String u = props.getProperty("BASE_URL");
                String t = props.getProperty("TOKEN");
                String n = props.getProperty("NODE_ID");
                String k = props.getProperty("GEMINI_API_KEY");
                String l = props.getProperty("LLM_API_KEY");
                String a = props.getProperty("AMAP_KEY");
                String w = props.getProperty("PHONE_WHITELIST");
                if (u != null && !u.trim().isEmpty()) baseUrl = cleanBaseUrl(u);
                if (t != null && !t.trim().isEmpty()) token = t.trim();
                if (n != null && !n.trim().isEmpty()) nodeId = n.trim();
                if (k != null && !k.trim().isEmpty()) geminiApiKey = k.trim();
                if (l != null && !l.trim().isEmpty()) llmApiKey = l.trim();
                if (a != null && !a.trim().isEmpty()) amapKey = a.trim();
                if (w != null && !w.trim().isEmpty()) phoneWhitelist = w.trim();
                break;
            } catch (Throwable err) {
                Log.w(TAG, "Failed reading config " + f + ": " + err.getMessage());
            }
        }
        return new ConfigStore(baseUrl, token, nodeId, geminiApiKey, llmApiKey, amapKey, phoneWhitelist);
    }

    /** Writes plain KEY=VALUE lines so both Properties.load() and shell scripts parse cleanly. */
    public static void save(Context ctx, ConfigStore cfg) throws Exception {
        File dir = ctx.getFilesDir();
        if (!dir.exists() && !dir.mkdirs()) {
            throw new IllegalStateException("Cannot create files dir: " + dir);
        }
        StringBuilder sb = new StringBuilder();
        sb.append("BASE_URL=").append(stripNewlines(cfg.baseUrl)).append('\n');
        sb.append("TOKEN=").append(stripNewlines(cfg.token)).append('\n');
        sb.append("NODE_ID=").append(stripNewlines(cfg.nodeId)).append('\n');
        sb.append("GEMINI_API_KEY=").append(stripNewlines(cfg.geminiApiKey)).append('\n');
        sb.append("LLM_API_KEY=").append(stripNewlines(cfg.llmApiKey)).append('\n');
        sb.append("AMAP_KEY=").append(stripNewlines(cfg.amapKey)).append('\n');
        sb.append("PHONE_WHITELIST=").append(stripNewlines(cfg.phoneWhitelist)).append('\n');

        File tmp = new File(dir, FILE_NAME + ".tmp");
        File target = new File(dir, FILE_NAME);
        try (FileOutputStream fos = new FileOutputStream(tmp)) {
            fos.write(sb.toString().getBytes(StandardCharsets.UTF_8));
            fos.getFD().sync();
        }
        if (!tmp.renameTo(target)) {
            try (FileOutputStream fos = new FileOutputStream(target)) {
                fos.write(sb.toString().getBytes(StandardCharsets.UTF_8));
                fos.getFD().sync();
            }
            //noinspection ResultOfMethodCallIgnored
            tmp.delete();
        }
    }

    public static boolean isUserUnlocked(Context ctx) {
        UserManager um = ctx.getSystemService(UserManager.class);
        return um == null || um.isUserUnlocked();
    }

    private static String cleanBaseUrl(String value) {
        String s = trim(value).replaceAll("/+$", "");
        return s.isEmpty() ? DEFAULT_BASE_URL : s;
    }

    private static String trim(String value) {
        return value == null ? "" : value.trim();
    }

    private static String stripNewlines(String value) {
        return trim(value).replace("\r", "").replace("\n", "");
    }
}
