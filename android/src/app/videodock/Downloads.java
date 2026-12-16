package app.videodock;

import android.app.*;
import android.content.*;
import android.net.Uri;
import android.os.*;
import android.provider.MediaStore;
import android.webkit.MimeTypeMap;
import java.io.*;
import java.util.*;
import org.json.*;

public class Downloads extends Service {
    static final ArrayList<Job> jobs = new ArrayList<>();
    static Runnable changed;
    static boolean loaded;
    static volatile boolean activeNow;
    static class Job {
        final JSONObject data;
        long size, seconds;
        String state, title, detail = "", uri = "";
        int percent;
        volatile boolean stop;
        boolean saving;
        java.lang.Process process;
        Job(JSONObject data) {
            this.data = data;
            size = data.optLong("size");
            seconds = data.optLong("seconds");
            state = data.optString("state", "queue");
            title = data.optString("title", Uri.parse(data.optString("url")).getHost());
            uri = data.optString("uri");
            detail = data.optString("detail");
        }
        File dir(Context c) {
            return new File(c.getFilesDir(), data.optString("id"));
        }
        void pause() {
            stop = true;
            if (process != null)
                try {
                    process.getOutputStream().close();
                } catch (IOException ignored) {
                }
        }
    }

    static void load(Context c) {
        if (loaded)
            return;
        loaded = true;
        try {
            JSONArray a = new JSONArray(c.getSharedPreferences("dock", 0).getString("jobs", "[]"));
            for (int i = 0; i < a.length(); i++) {
                Job j = new Job(a.getJSONObject(i));
                if ("active".equals(j.state) || "queue".equals(j.state)) {
                    j.state = "paused";
                    j.detail = "На паузе";
                }
                jobs.add(j);
            }
        } catch (JSONException e) {
            throw new IllegalStateException(e);
        }
    }
    static void save(Context c) {
        JSONArray list = new JSONArray();
        try {
            for (Job j : jobs)
                list.put(j.data.put("state", j.state)
                        .put("title", j.title)
                        .put("size", j.size)
                        .put("seconds", j.seconds)
                        .put("detail", j.detail)
                        .put("uri", j.uri));
        } catch (JSONException e) {
            throw new IllegalStateException(e);
        }
        c.getSharedPreferences("dock", 0).edit().putString("jobs", list.toString()).apply();
        if (changed != null)
            changed.run();
    }
    static int add(List<String> urls, JSONObject selection, boolean nested) throws JSONException {
        Map<String, Job> pending = new HashMap<>();
        for (Job j : jobs)
            if (!j.state.equals("done"))
                pending.put(j.data.getString("url") + j.data.getJSONObject("selection"), j);
        int count = 0;
        for (String u : urls) {
            String key = u + selection;
            Job j = pending.get(key);
            if (j == null) {
                j = new Job(new JSONObject()
                        .put("id", UUID.randomUUID().toString())
                        .put("url", u)
                        .put("selection", selection)
                        .put("nested", nested));
                pending.put(key, j);
                jobs.add(j);
            } else if (!nested && "error".equals(j.state)) {
                j.state = "queue";
                j.detail = "";
            } else {
                continue;
            }
            count++;
        }
        return count;
    }
    static void clear(File file) {
        File[] children = file.listFiles();
        if (children != null)
            for (File child : children) clear(child);
        file.delete();
    }
    final Handler main = new Handler(Looper.getMainLooper());
    Job active;
    boolean destroyed;
    long lastUpdate;
    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
    Notification notice(String title, String status) {
        PendingIntent open = PendingIntent.getActivity(this, 0, new Intent(this, Main.class),
            PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        return new Notification.Builder(this, "queue")
            .setContentTitle(title)
            .setContentText(status)
            .setSmallIcon(android.R.drawable.stat_sys_download)
            .setContentIntent(open)
            .setOnlyAlertOnce(true)
            .setOngoing(true)
            .build();
    }
    @Override
    public int onStartCommand(Intent intent, int flags, int id) {
        load(this);
        getSystemService(NotificationManager.class)
            .createNotificationChannel(
                new NotificationChannel("queue", "Загрузки", NotificationManager.IMPORTANCE_LOW));
        startForeground(1, notice("VideoDock", "Очередь загрузок"));
        next();
        return START_NOT_STICKY;
    }
    @Override
    public void onTimeout(int startId, int type) {
        if (active != null)
            active.pause();
        stopSelf();
    }
    @Override
    public void onDestroy() {
        activeNow = false;
        destroyed = true;
        if (active != null)
            active.pause();
        super.onDestroy();
    }
    void next() {
        if (destroyed || active != null)
            return;
        for (Job j : jobs)
            if ("queue".equals(j.state)) {
                activeNow = true;
                active = j;
                j.state = "active";
                j.stop = false;
                j.percent = 0;
                j.detail = "Получаю данные…";
                save(this);
                String request = j.data.toString();
                new Thread(() -> runJob(j, request), "VideoDock").start();
                return;
            }
        activeNow = false;
        stopForeground(STOP_FOREGROUND_REMOVE);
        stopSelf();
    }
    void update(Job j, JSONObject msg) {
        if (active != j)
            return;
        if (msg.has("title"))
            j.title = msg.optString("title").replaceFirst("(?i)\\.(mp4|mkv|mov|webm|wav|m4a|mp3|flac)$", "");
        if (msg.has("phase")) {
            j.percent = msg.optInt("percent");
            j.detail = "downloading".equals(msg.optString("phase"))
                ? String.format(Locale.US, "%d%%   ·   %.1f МБ   ·   %.1f МБ/с", j.percent,
                      msg.optLong("bytes") / 1048576., msg.optDouble("speed", 0) / 1048576.)
                : "Обработка файла…";
        }
        if (changed != null)
            changed.run();
        getSystemService(NotificationManager.class).notify(1, notice(j.title, j.detail));
    }
    void runJob(Job j, String request) {
        java.lang.Process child = null;
        try {
            File work = j.dir(this);
            if (!work.isDirectory() && !work.mkdirs())
                throw new IOException("Нет места для загрузки");
            ProcessBuilder builder = new ProcessBuilder(getApplicationInfo().nativeLibraryDir + "/libdock.so")
                                         .directory(work)
                                         .redirectError(new File("/dev/null"));
            builder.environment().put("LD_LIBRARY_PATH", getApplicationInfo().nativeLibraryDir);
            builder.environment().put("TMPDIR", work.getAbsolutePath());
            request = Google.request(this, request);
            child = builder.start();
            java.lang.Process running = child;
            running.getOutputStream().write((request + "\n").getBytes("UTF-8"));
            running.getOutputStream().flush();
            main.post(() -> {
                j.process = running;
                if (j.stop)
                    j.pause();
            });
            JSONObject result = null;
            try (BufferedReader reader =
                     new BufferedReader(new InputStreamReader(child.getInputStream(), "UTF-8"))) {
                String line;
                while ((line = reader.readLine()) != null) {
                    JSONObject m = new JSONObject(line);
                    if (m.has("error"))
                        throw new IOException(m.getString("error"));
                    if (m.has("file") || m.has("entries"))
                        result = m;
                    else if (m.has("title") || SystemClock.elapsedRealtime() - lastUpdate > 450) {
                        lastUpdate = SystemClock.elapsedRealtime();
                        main.post(() -> update(j, m));
                    }
                }
            }
            if (child.waitFor() != 0 || result == null)
                throw new IOException("Загрузка прервана");
            if (result.has("entries")) {
                JSONArray entries = result.getJSONArray("entries");
                LinkedHashSet<String> urls = new LinkedHashSet<>();
                for (int i = 0; i < entries.length(); i++) urls.addAll(Links.parse(entries.getString(i)));
                if (urls.isEmpty())
                    throw new IOException("Плейлист пуст");
                main.post(() -> {
                    try {
                        if (!j.stop) {
                            jobs.remove(j);
                            add(new ArrayList<>(urls), j.data.getJSONObject("selection"), true);
                        }
                        finish(j, null, null);
                    } catch (JSONException e) {
                        finish(j, null, "Ошибка плейлиста");
                    }
                });
                return;
            }
            File file = new File(result.getString("file"));
            if (!file.getCanonicalFile().getParentFile().equals(new File(work, "ready").getCanonicalFile())
                || file.length() == 0 || file.length() != result.getLong("size"))
                throw new IOException("Файл не прошёл проверку");
            main.post(() -> {
                j.saving = true;
                j.detail = "Сохраняю…";
                if (changed != null)
                    changed.run();
            });
            Uri uri = publish(file, j);
            long duration = (long) result.optDouble("duration", 0);
            main.post(() -> {
                j.size = file.length();
                j.seconds = duration;
                finish(j, uri, null);
            });
        } catch (Exception e) {
            String reason = e.getMessage();
            main.post(() -> finish(j, null, reason == null ? "Не удалось скачать" : reason));
        } finally {
            if (child != null)
                child.destroy();
        }
    }
    Uri publish(File file, Job j) throws IOException {
        ContentResolver cr = getContentResolver();
        ContentValues cv = new ContentValues();
        cv.put(MediaStore.MediaColumns.DISPLAY_NAME, file.getName());
        String ext = file.getName().substring(file.getName().lastIndexOf('.') + 1);
        cv.put(MediaStore.MediaColumns.MIME_TYPE, MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext));
        cv.put(MediaStore.MediaColumns.RELATIVE_PATH, "Download/VideoDock");
        cv.put(MediaStore.MediaColumns.IS_PENDING, 1);
        Uri uri = cr.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, cv);
        if (uri == null)
            throw new IOException("Недоступна папка загрузок");
        try {
            try (InputStream in = new FileInputStream(file); OutputStream out = cr.openOutputStream(uri)) {
                byte[] buffer = new byte[131072];
                int n;
                while ((n = in.read(buffer)) != -1) {
                    if (j.stop)
                        throw new InterruptedIOException();
                    out.write(buffer, 0, n);
                }
            }
            cv.clear();
            cv.put(MediaStore.MediaColumns.IS_PENDING, 0);
            if (cr.update(uri, cv, null, null) != 1)
                throw new IOException("Не удалось сохранить файл");
            return uri;
        } catch (Exception e) {
            cr.delete(uri, null, null);
            throw e;
        }
    }
    void finish(Job j, Uri uri, String error) {
        j.process = null;
        j.saving = false;
        active = null;
        if (uri != null) {
            j.state = "done";
            j.data.remove("url");
            j.uri = uri.toString();
            j.detail = "Download/VideoDock";
            clear(j.dir(this));
        } else if (j.stop) {
            j.state = "paused";
            j.detail = "На паузе";
        } else if (error != null) {
            j.state = "error";
            j.detail = error.startsWith("FFmpeg") ? "Не удалось обработать файл. Выберите другой формат."
                : error.equals(Google.ERROR) ? error
                : error.contains("прокси")        ? "Сервис не ответил. Проверьте подключение."
                : error.matches("(?is).*(браузер|аккаунт|авторизац|вход в).*")
                  && !(error.startsWith("YouTube")
                       && error.endsWith("Проверьте аккаунт в настройках VideoDock → Google."))
                ? "Материал недоступен без входа."
                : error;
        } else
            clear(j.dir(this));
        save(this);
        next();
    }
}
