package app.videodock.tests;

import android.app.Instrumentation;
import android.os.Bundle;
import android.os.SystemClock;
import java.io.*;
import java.nio.file.Files;
import java.util.concurrent.*;
import java.util.concurrent.atomic.AtomicBoolean;
import org.json.*;

public class CatalogTest extends Instrumentation {
    String filter;
    public void onCreate(Bundle args) {
        super.onCreate(args);
        filter = args.getString("filter", ".*");
        start();
    }
    public void onStart() {
        ExecutorService pool = Executors.newFixedThreadPool(3);
        try (BufferedReader in =
                 new BufferedReader(new InputStreamReader(getContext().getAssets().open("samples.tsv")))) {
            String line;
            while ((line = in.readLine()) != null) {
                String[] row = line.split("\t");
                if (row[0].matches(filter))
                    pool.submit(() -> check(row));
            }
            pool.shutdown();
            if (!pool.awaitTermination(40, TimeUnit.MINUTES))
                throw new IOException("Test timeout");
            finish(-1, new Bundle());
        } catch (Exception e) {
            throw new IllegalStateException(e);
        }
    }
    void check(String[] row) {
        long started = SystemClock.elapsedRealtime();
        String status = "FAIL no result";
        long received = 0;
        AtomicBoolean timeout = new AtomicBoolean();
        File work = null;
        java.lang.Process child = null;
        try {
            work = Files.createTempDirectory(getTargetContext().getCacheDir().toPath(), "catalog").toFile();
            String dir = getTargetContext().getApplicationInfo().nativeLibraryDir;
            ProcessBuilder pb =
                new ProcessBuilder(dir + "/libdock.so").directory(work).redirectError(new File("/dev/null"));
            pb.environment().put("LD_LIBRARY_PATH", dir);
            pb.environment().put("TMPDIR", work.toString());
            child = pb.start();
            boolean youtube = row[0].startsWith("YouTube");
            JSONObject spec = new JSONObject()
                                  .put("url", row[2])
                                  .put("selection",
                                      new JSONObject()
                                          .put("media_type", row[1].equals("mp4") ? "video" : "audio")
                                          .put("quality", youtube ? 0 : 720)
                                          .put("container", row[1]));
            String request = app.videodock.Google.request(getTargetContext(), spec.toString());
            child.getOutputStream().write((request + "\n").getBytes("UTF-8"));
            child.getOutputStream().flush();
            java.lang.Process proc = child;
            ScheduledExecutorService timer = Executors.newSingleThreadScheduledExecutor();
            boolean film = row[0].equals("Kinopoisk") || row[0].equals("Netflix");
            timer.schedule(() -> {
                timeout.set(true);
                proc.destroyForcibly();
            }, film ? 1200 : youtube ? 420 : 150, TimeUnit.SECONDS);
            try (BufferedReader in = new BufferedReader(new InputStreamReader(child.getInputStream()))) {
                String line;
                while ((line = in.readLine()) != null) {
                    JSONObject result = new JSONObject(line);
                    received = Math.max(received, result.optLong("bytes"));
                    if (result.has("error"))
                        status = "FAIL "
                            + result.getString("error").split("\n")[0].replaceAll("https?://\\S+", "[url]");
                    if (result.has("entries"))
                        status = "COLLECTION";
                    if (result.has("file")) {
                        long size = result.getLong("size");
                        double duration = result.optDouble("duration", 0);
                        String tracks = result.getJSONArray("tracks").toString();
                        boolean ok = size > 0
                            && new File(result.getString("file")).length() == size && duration > 0
                            && tracks.contains("audio")
                            && (!row[1].equals("mp4") || tracks.contains("video"));
                        if (row.length > 3)
                            ok &= Math.abs(duration - Double.parseDouble(row[3])) <= 3;
                        if (row.length > 4)
                            ok &= row[4].equals(result.optString("resolution"));
                        status = (ok ? "PASS " : "PARTIAL ") + size + " " + duration + " " + tracks + " " + result.optString("resolution");
                    }
                }
                if (child.waitFor() != 0 && !status.startsWith("FAIL"))
                    status = "FAIL worker exit";
            } finally {
                timer.shutdownNow();
            }
        } catch (Exception e) {
            status = "FAIL " + e.getClass().getSimpleName();
        } finally {
            long elapsed = SystemClock.elapsedRealtime() - started;
            if (timeout.get())
                status = "FAIL timeout bytes=" + received;
            if (child != null)
                child.destroy();
            if (work != null)
                clear(work);
            Bundle out = new Bundle();
            out.putString("sample", row[0] + " " + status + " elapsed_ms=" + elapsed);
            sendStatus(0, out);
        }
    }
    static void clear(File dir) {
        File[] entries = dir.listFiles();
        if (entries != null)
            for (File f : entries) clear(f);
        dir.delete();
    }
}
