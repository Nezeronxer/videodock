package app.videodock;

import android.app.*;
import android.app.job.*;
import android.content.*;
import android.content.pm.*;
import android.net.Uri;
import android.os.*;
import android.provider.Settings;
import android.widget.Toast;
import java.io.*;
import java.net.*;
import java.security.MessageDigest;
import java.util.*;
import java.util.concurrent.atomic.AtomicBoolean;
import javax.net.ssl.HttpsURLConnection;
import org.json.*;

public class Updates extends JobService {
    private static final String REPO = "Nezeronxer/videodock", ASSET = "VideoDock-Android-arm64.apk";
    private static final int JOB = 210;
    private static final long PERIOD = 30 * 60 * 1000L;
    private static final AtomicBoolean busy = new AtomicBoolean();
    private static final Handler UI = new Handler(Looper.getMainLooper());
    static Main visible;
    private static SharedPreferences prefs(Context c) {
        return c.getSharedPreferences("updates", 0);
    }
    static boolean enabled(Context c) {
        return prefs(c).getBoolean("auto", true);
    }
    static void schedule(Context c, boolean enable) {
        prefs(c).edit().putBoolean("auto", enable).apply();
        JobScheduler jobs = c.getSystemService(JobScheduler.class);
        JobInfo current = jobs.getPendingJob(JOB);
        if (!enable)
            jobs.cancel(JOB);
        else if (current == null || current.getIntervalMillis() != PERIOD)
            jobs.schedule(new JobInfo.Builder(JOB, new ComponentName(c, Updates.class))
                    .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
                    .setPeriodic(PERIOD)
                    .setPersisted(true)
                    .build());
    }
    static void resume(Main a) {
        visible = a;
        schedule(a, enabled(a));
        if (prefs(a).getBoolean("permission", false)) {
            String version = prefs(a).getString("approved", null);
            prefs(a).edit().remove("permission").remove("approved").apply();
            if (a.getPackageManager().canRequestPackageInstalls())
                check(a, true, null, version);
            return;
        }
        long elapsed = System.currentTimeMillis() - prefs(a).getLong("checked", 0);
        if (enabled(a) && (elapsed < 0 || elapsed >= PERIOD))
            check(a, false, null);
    }
    @Override
    public boolean onStartJob(JobParameters p) {
        check(this, false, () -> jobFinished(p, false));
        return true;
    }
    @Override
    public boolean onStopJob(JobParameters p) {
        return false;
    }
    static void check(Context context, boolean manual, Runnable done) {
        check(context, manual, done, null);
    }
    private static void check(Context context, boolean manual, Runnable done, String approved) {
        Context c = context.getApplicationContext();
        if (!busy.compareAndSet(false, true)) {
            if (manual)
                message(c, "Проверка уже идёт");
            if (done != null)
                UI.post(done);
            return;
        }
        if (manual)
            message(c, "Проверяю обновления…");
        new Thread(() -> {
            try {
                if (!manual && !enabled(c))
                    return;
                String status = fetch(c, manual, approved);
                if (manual && status != null)
                    message(c, status);
            } catch (Exception e) {
                if (manual)
                    message(c, "Не удалось проверить или установить обновление");
            } finally {
                busy.set(false);
                if (done != null)
                    UI.post(done);
            }
        }, "VideoDock updates").start();
    }
    static void message(Context c, String s) {
        UI.post(() -> Toast.makeText(c, s, Toast.LENGTH_LONG).show());
    }
    private static String fetch(Context c, boolean manual, String approved) throws Exception {
        PackageManager pm = c.getPackageManager();
        PackageInfo installed =
            pm.getPackageInfo(c.getPackageName(), PackageManager.GET_SIGNING_CERTIFICATES);
        File meta = new File(c.getCacheDir(), "releases.json");
        JSONArray releases;
        try {
            download("https://api.github.com/repos/" + REPO + "/releases?per_page=20", meta, 2097152);
            releases = new JSONArray(new String(java.nio.file.Files.readAllBytes(meta.toPath()), "UTF-8"));
        } finally {
            meta.delete();
        }
        long highest = installed.getLongVersionCode();
        JSONObject asset = null;
        String selected = null;
        for (int i = 0; i < releases.length(); i++) {
            JSONObject r = releases.getJSONObject(i);
            String tag = r.optString("tag_name");
            if (r.optBoolean("draft", true) || r.optBoolean("prerelease", true)
                || !tag.matches("android-v[0-9]{1,3}\\.[0-9]{1,2}\\.[0-9]{1,2}"))
                continue;
            String[] v = tag.substring(9).split("\\.");
            long code = Long.parseLong(v[0]) * 1000000 + Long.parseLong(v[1]) * 10000
                + Long.parseLong(v[2]) * 100 + 2;
            if (code <= highest)
                continue;
            JSONArray assets = r.getJSONArray("assets");
            for (int j = 0; j < assets.length(); j++) {
                JSONObject a = assets.getJSONObject(j);
                if (ASSET.equals(a.optString("name")) && "uploaded".equals(a.optString("state"))) {
                    asset = a;
                    selected = tag;
                    highest = code;
                }
            }
        }
        if (asset == null) {
            prefs(c).edit().putLong("checked", System.currentTimeMillis()).apply();
            return "Установлена актуальная версия";
        }
        String version = selected.substring(9);
        if (!version.equals(approved)) {
            UI.post(() -> {
                if (visible == null || (!manual && !enabled(c)))
                    return;
                long now = System.currentTimeMillis();
                long elapsed = now - prefs(c).getLong("shownAt", 0);
                prefs(c).edit().putLong("checked", now).apply();
                if (!manual && (version.equals(prefs(c).getString("skipped", ""))
                    || (version.equals(prefs(c).getString("shown", "")) && elapsed >= 0 && elapsed < 86400000L)))
                    return;
                prefs(c).edit().putString("shown", version).putLong("shownAt", now).apply();
                new AlertDialog.Builder(visible)
                    .setTitle("Доступна новая версия VideoDock " + version)
                    .setItems(new String[]{"Установить обновление", "Напомнить позже", "Пропустить эту версию"},
                        (dialog, choice) -> {
                            if (choice == 2) {
                                prefs(c).edit().putString("skipped", version).apply();
                                return;
                            }
                            prefs(c).edit().remove("skipped").apply();
                            if (choice == 0)
                                check(c, true, null, version);
                        })
                    .show();
            });
            return null;
        }
        if (!pm.canRequestPackageInstalls()) {
            UI.post(() -> {
                if (visible == null)
                    return;
                new AlertDialog.Builder(visible)
                    .setTitle("Обновление VideoDock " + version)
                    .setMessage("Разрешите VideoDock устанавливать обновления из GitHub. Android может "
                                + "попросить подтвердить установку.")
                    .setNegativeButton("Позже", null)
                    .setPositiveButton("Настройки",
                        (d, i) -> {
                            if (visible == null)
                                return;
                            prefs(c).edit().putBoolean("permission", true).putString("approved", version).apply();
                            try {
                                visible.startActivity(new Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                                    Uri.parse("package:" + c.getPackageName())));
                            } catch (ActivityNotFoundException e) {
                                message(c, "Откройте настройки установки приложений Android");
                            }
                        })
                    .show();
            });
            return null;
        }
        File file = new File(c.getCacheDir(), "update.apk");
        try {
            String url = "https://github.com/" + REPO + "/releases/download/" + selected + "/" + ASSET;
            if (!url.equals(asset.getString("browser_download_url")))
                throw new IOException();
            long size = asset.getLong("size");
            if (size <= 0 || size > 128 * 1024 * 1024)
                throw new IOException();
            String digest = download(url, file, size);
            if (file.length() != size || !digest.equals(asset.getString("digest")))
                throw new IOException();
            PackageInfo candidate =
                pm.getPackageArchiveInfo(file.toString(), PackageManager.GET_SIGNING_CERTIFICATES);
            if (candidate == null || !installed.packageName.equals(candidate.packageName)
                || candidate.getLongVersionCode() != highest
                || !selected.equals("android-v" + candidate.versionName)
                || !Arrays.equals(installed.signingInfo.getApkContentsSigners(),
                    candidate.signingInfo.getApkContentsSigners()))
                throw new SecurityException();
            if (Downloads.activeNow)
                return "Обновление отложено до завершения загрузок";
            install(c, file);
            return "Обновление передано Android";
        } finally {
            file.delete();
        }
    }
    private static String download(String address, File target, long limit) throws Exception {
        URL url = new URL(address);
        for (int hop = 0; hop < 5; hop++) {
            if (!url.getProtocol().equals("https") || url.getUserInfo() != null || url.getPort() != -1
                || !Arrays
                    .asList("api.github.com", "github.com", "release-assets.githubusercontent.com",
                        "objects.githubusercontent.com", "github-releases.githubusercontent.com")
                    .contains(url.getHost()))
                throw new IOException();
            HttpsURLConnection conn = (HttpsURLConnection) url.openConnection(Proxy.NO_PROXY);
            try {
                conn.setInstanceFollowRedirects(false);
                conn.setConnectTimeout(15000);
                conn.setReadTimeout(30000);
                conn.setRequestProperty("User-Agent", "VideoDock-Android");
                int status = conn.getResponseCode();
                if (status >= 300 && status < 400) {
                    url = new URL(url, conn.getHeaderField("Location"));
                    continue;
                }
                if (status != 200)
                    throw new IOException();
                MessageDigest hash = MessageDigest.getInstance("SHA-256");
                try (InputStream in = conn.getInputStream();
                    OutputStream out = new FileOutputStream(target)) {
                    byte[] buf = new byte[65536];
                    int n;
                    while ((n = in.read(buf)) != -1) {
                        if ((limit -= n) < 0)
                            throw new IOException();
                        hash.update(buf, 0, n);
                        out.write(buf, 0, n);
                    }
                }
                StringBuilder result = new StringBuilder("sha256:");
                for (byte b : hash.digest()) result.append(String.format(Locale.ROOT, "%02x", b));
                return result.toString();
            } finally {
                conn.disconnect();
            }
        }
        throw new IOException();
    }
    private static void install(Context c, File file) throws Exception {
        PackageInstaller pi = c.getPackageManager().getPackageInstaller();
        PackageInstaller.SessionParams params =
            new PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL);
        params.setAppPackageName(c.getPackageName());
        params.setSize(file.length());
        if (Build.VERSION.SDK_INT >= 31)
            params.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED);
        int id = pi.createSession(params);
        try (PackageInstaller.Session session = pi.openSession(id)) {
            try (InputStream in = new FileInputStream(file);
                OutputStream out = session.openWrite("base.apk", 0, file.length())) {
                byte[] buf = new byte[65536];
                int n;
                while ((n = in.read(buf)) != -1) out.write(buf, 0, n);
                session.fsync(out);
            }
            PendingIntent callback = PendingIntent.getBroadcast(c, id, new Intent(c, Result.class),
                PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_MUTABLE);
            session.commit(callback.getIntentSender());
        } catch (Exception e) {
            pi.abandonSession(id);
            throw e;
        }
    }
    public static class Result extends BroadcastReceiver {
        public void onReceive(Context c, Intent intent) {
            int status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE);
            if (status == PackageInstaller.STATUS_PENDING_USER_ACTION) {
                Intent prompt = intent.getParcelableExtra(Intent.EXTRA_INTENT);
                if (prompt != null && visible != null) {
                    visible.startActivity(prompt);
                    return;
                }
                int id = intent.getIntExtra(PackageInstaller.EXTRA_SESSION_ID, -1);
                if (id >= 0)
                    c.getPackageManager().getPackageInstaller().abandonSession(id);
                prefs(c).edit().remove("checked").apply();
            } else if (status != PackageInstaller.STATUS_SUCCESS && visible != null) {
                message(c, "Android не установил обновление");
            }
        }
    }
}
