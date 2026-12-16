package app.videodock;

import static android.view.ViewGroup.LayoutParams.*;
import static app.videodock.Downloads.*;

import android.app.*;
import android.accounts.*;
import android.content.*;
import android.graphics.*;
import android.graphics.drawable.GradientDrawable;
import android.media.MediaMetadataRetriever;
import android.net.Uri;
import android.os.Bundle;
import android.view.*;
import android.widget.*;
import java.io.IOException;
import java.util.*;
import org.json.*;

public class Main extends Activity {
    final int ink = 0xff18261e, green = 0xff468500, muted = 0xff55655c, bg = 0xfff2f5f1, white = Color.WHITE;
    final String[] formats = {"MP4", "MKV", "M4A", "FLAC", "WAV", "MP3"};
    final String[] qualities = {"Лучшее", "2160p", "1440p", "1080p", "720p", "480p", "360p"};
    final int[] heights = {0, 2160, 1440, 1080, 720, 480, 360};
    EditText input;
    ListView list;

    int f, q, s, sort, filter;
    final String[] sorts = {"Сначала новые", "Сначала старые", "По названию", "По размеру"};
    final String[] filters = {"Все загрузки", "В очереди", "Готовые", "Видео", "Аудио"};
    final ArrayList<Job> visible = new ArrayList<>();
    final android.util.LruCache<String, Bitmap> cache = new android.util.LruCache<>(32);
    final java.util.concurrent.ExecutorService thumbs =
        java.util.concurrent.Executors.newSingleThreadExecutor();
    final HashSet<String> requested = new HashSet<>();
    final BaseAdapter adapter = new BaseAdapter() {
        public int getCount() {
            return visible.size();
        }
        public Job getItem(int n) {
            return visible.get(n);
        }
        public long getItemId(int n) {
            return n;
        }
        public View getView(int n, View recycled, ViewGroup parent) {
            return item(getItem(n));
        }
    };
    SharedPreferences prefs;
    int px(int n) {
        return Math.round(n * getResources().getDisplayMetrics().density);
    }
    GradientDrawable box(int color, int radius) {
        GradientDrawable d = new GradientDrawable();
        d.setColor(color);
        d.setCornerRadius(px(radius));
        return d;
    }
    LinearLayout panel(boolean row) {
        LinearLayout p = new LinearLayout(this);
        p.setOrientation(row ? LinearLayout.HORIZONTAL : LinearLayout.VERTICAL);
        p.setGravity(Gravity.CENTER_VERTICAL);
        return p;
    }
    void add(ViewGroup p, View v, int top) {
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT);
        lp.topMargin = px(top);
        p.addView(v, lp);
    }
    void cell(LinearLayout row, View v, int gap) {
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(0, WRAP_CONTENT, 1);
        lp.setMarginStart(px(gap));
        row.addView(v, lp);
    }
    TextView label(String value, int size, int color, boolean bold) {
        TextView t = new TextView(this);
        t.setText(value);
        t.setTextSize(size);
        t.setTextColor(color);
        if (bold)
            t.setTypeface(Typeface.DEFAULT_BOLD);
        return t;
    }
    Button button(String text, View.OnClickListener click) {
        Button b = new Button(this);
        b.setAllCaps(false);
        b.setText(text);
        b.setTextColor(green);
        b.setTextSize(15);
        b.setMinWidth(0);
        b.setMinimumWidth(0);
        b.setMinHeight(px(48));
        b.setPadding(px(10), px(10), px(10), px(10));
        b.setBackground(box(0xffe6f0e5, 14));
        b.setOnClickListener(click);
        return b;
    }
    void open(Job j, boolean share) {
        Uri uri = Uri.parse(j.uri);
        try {
            String mime = getContentResolver().getType(uri);
            if (mime == null) {
                toast("Файл перемещён или удалён");
                return;
            }
            Intent i = share ? new Intent(Intent.ACTION_SEND).setType(mime).putExtra(Intent.EXTRA_STREAM, uri)
                             : new Intent(Intent.ACTION_VIEW).setDataAndType(uri, mime);
            i.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
            startActivity(share ? Intent.createChooser(i, "Поделиться") : i);
        } catch (ActivityNotFoundException | SecurityException e) {
            toast("Не удалось открыть файл");
        }
    }
    Button tool(String icon, String description, View.OnClickListener action) {
        Button b = button(icon, action);
        b.setTextSize(24);
        b.setTextColor(white);
        b.setBackgroundColor(Color.TRANSPARENT);
        b.setContentDescription(description);
        return b;
    }
    @Override
    public void onCreate(Bundle state) {
        super.onCreate(state);
        Downloads.load(this);
        prefs = getSharedPreferences("dock", 0);
        f = prefs.getInt("f", 0);
        q = prefs.getInt("q", 3);
        s = prefs.getInt("s", 0);
        sort = prefs.getInt("sort", 0);
        LinearLayout root = panel(false);
        root.setGravity(Gravity.TOP);
        root.setBackgroundColor(0xff396f00);
        root.setOnApplyWindowInsetsListener((v, in) -> {
            v.setPadding(in.getSystemWindowInsetLeft(), in.getSystemWindowInsetTop(),
                in.getSystemWindowInsetRight(), in.getSystemWindowInsetBottom());
            return in.consumeSystemWindowInsets();
        });
        LinearLayout bar = panel(true);
        bar.setBackgroundColor(0xff579e00);
        bar.setPadding(px(18), 0, px(4), 0);
        cell(bar, label("VideoDock", 22, white, false), 0);
        bar.addView(tool("⚙", "Настройки", v -> settings()), px(52), px(58));
        bar.addView(tool("⋮", "Меню", v -> menu(v)), px(48), px(58));
        add(root, bar, 0);
        FrameLayout area = new FrameLayout(this);
        area.setBackgroundColor(white);
        list = new ListView(this);
        list.setDivider(new android.graphics.drawable.ColorDrawable(0xffeeeeee));
        list.setDividerHeight(px(1));
        list.setAdapter(adapter);
        list.setOnItemClickListener((a, v, n, id) -> {
            Job j = visible.get(n);
            if (j.state.equals("done"))
                open(j, false);
            else
                actions(j, v);
        });
        area.addView(list);
        LinearLayout empty = panel(false);
        empty.setGravity(Gravity.CENTER);
        empty.setPadding(px(32), 0, px(32), px(32));
        ImageView icon = new ImageView(this);
        icon.setImageDrawable(getApplicationInfo().loadIcon(getPackageManager()));
        empty.addView(icon, px(68), px(68));
        TextView note =
            label("Скопируйте ссылку на видео или музыку\nи нажмите «Вставить ссылку»", 17, muted, false);
        note.setGravity(Gravity.CENTER);
        note.setLineSpacing(px(4), 1);
        add(empty, note, 22);
        area.addView(empty);
        list.setEmptyView(empty);
        root.addView(area, new LinearLayout.LayoutParams(MATCH_PARENT, 0, 1));
        LinearLayout footer = panel(true);
        footer.setBackgroundColor(white);
        footer.setPadding(px(16), px(10), px(16), px(12));
        Button paste = button("＋   Вставить ссылку", v -> {
            ClipData clip = getSystemService(ClipboardManager.class).getPrimaryClip();
            String t =
                clip != null && clip.getItemCount() > 0 ? String.valueOf(clip.getItemAt(0).getText()) : "";
            if (Links.parse(t).isEmpty())
                prompt("");
            else
                enqueue(t);
        });
        paste.setBackground(box(green, 26));
        paste.setTextColor(white);
        paste.setTextSize(17);
        cell(footer, paste, 0);
        Button manual = button("✎", v -> prompt(""));
        manual.setTextSize(22);
        manual.setContentDescription("Ввести ссылку");
        manual.setBackground(box(0xffedf6e2, 26));
        footer.addView(manual, px(52), px(52));
        add(root, footer, 0);
        setContentView(root);
        if (state == null)
            receive(getIntent());
        else if (state.containsKey("draft"))
            prompt(state.getString("draft"));
    }
    @Override
    protected void onSaveInstanceState(Bundle state) {
        if (input != null)
            state.putString("draft", input.getText().toString());
        super.onSaveInstanceState(state);
    }
    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        receive(intent);
    }
    void receive(Intent i) {
        if (Intent.ACTION_SEND.equals(i.getAction()))
            prompt(i.getStringExtra(Intent.EXTRA_TEXT));
    }
    @Override
    protected void onResume() {
        super.onResume();
        Updates.resume(this);
        changed = this::render;
        render();
    }
    @Override
    protected void onPause() {
        if (Updates.visible == this) Updates.visible = null;
        changed = null;
        super.onPause();
    }
    @Override
    protected void onDestroy() {
        thumbs.shutdownNow();
        super.onDestroy();
    }
    void toast(String msg) {
        Toast.makeText(this, msg, Toast.LENGTH_SHORT).show();
    }
    void start() {
        save(this);
        startForegroundService(new Intent(this, Downloads.class));
    }
    void prompt(String value) {
        if (promptDialog != null && promptDialog.isShowing()) {
            input.append("\n" + value);
            return;
        }
        input = new EditText(this);
        input.setHint("https://…");
        input.setMaxLines(5);
        input.setInputType(android.text.InputType.TYPE_CLASS_TEXT
            | android.text.InputType.TYPE_TEXT_FLAG_MULTI_LINE
            | android.text.InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            | android.text.InputType.TYPE_TEXT_VARIATION_URI);
        input.setText(value);
        AlertDialog d = new AlertDialog.Builder(this)
                            .setTitle("Добавить ссылки")
                            .setView(input)
                            .setPositiveButton("Скачать", null)
                            .setNegativeButton("Отмена", null)
                            .setNeutralButton(formats[f] + (f < 2 ? " · " + qualities[q] : ""), null)
                            .show();
        d.getButton(-3).setOnClickListener(v -> settings());
        d.getButton(-1).setOnClickListener(v -> {
            if (enqueue(input.getText().toString()))
                d.dismiss();
            else
                input.setError("Проверьте ссылку и очередь");
        });
        d.setOnDismissListener(x -> {
            if (promptDialog == d) {
                input = null;
                promptDialog = null;
            }
        });
        promptDialog = d;
    }
    AlertDialog promptDialog;
    boolean enqueue(String value) {
        List<String> urls = Links.parse(value);
        if (urls.isEmpty())
            return false;
        try {
            JSONObject sel = new JSONObject()
                                 .put("container", formats[f].toLowerCase(Locale.ROOT))
                                 .put("quality", heights[q])
                                 .put("media_type", f < 2 ? "video" : "audio");
            if (s != 0 && f < 2)
                sel.put("subtitles", new JSONArray().put(s == 1 ? "ru" : "en"));
            if (Downloads.add(urls, sel, false) == 0) {
                toast("Уже в очереди");
                return false;
            }
            filter = 0;
            start();
            list.setSelection(0);
            return true;
        } catch (JSONException e) {
            return false;
        }
    }
    void menu(View anchor) {
        PopupMenu pop = new PopupMenu(this, anchor);
        pop.getMenu().add("Фильтр · " + filters[filter]).setOnMenuItemClickListener(x -> {
            new AlertDialog.Builder(this)
                .setTitle("Показать")
                .setSingleChoiceItems(filters, filter,
                    (d, i) -> {
                        filter = i;
                        render();
                        d.dismiss();
                    })
                .show();
            return true;
        });
        pop.getMenu().add("Сортировка").setOnMenuItemClickListener(x -> {
            new AlertDialog.Builder(this)
                .setTitle("Сортировка")
                .setSingleChoiceItems(sorts, sort,
                    (d, i) -> {
                        sort = i;
                        prefs.edit().putInt("sort", i).apply();
                        render();
                        d.dismiss();
                    })
                .show();
            return true;
        });
        queueAction(pop, "paused", "Продолжить все");
        queueAction(pop, "error", "Повторить неудачные");
        pop.show();
    }
    void queueAction(PopupMenu pop, String state, String label) {
        ArrayList<Job> batch = new ArrayList<>();
        for (Job j : jobs)
            if (state.equals(j.state))
                batch.add(j);
        if (batch.isEmpty())
            return;
        pop.getMenu().add(label + " (" + batch.size() + ")").setOnMenuItemClickListener(x -> {
            for (Job j : batch)
                if (state.equals(j.state))
                    j.state = "queue";
            start();
            return true;
        });
    }
    void choices(LinearLayout parent, String name, String[] values, int selected,
        java.util.function.IntConsumer apply) {
        add(parent, label(name, 17, ink, true), 18);
        HorizontalScrollView scroll = new HorizontalScrollView(this);
        LinearLayout row = panel(true);
        scroll.addView(row);
        add(parent, scroll, 8);
        for (int i = 0; i < values.length; i++) {
            int index = i;
            Button chip = button(values[i], v -> apply.accept(index));
            GradientDrawable border = box(i == selected ? 0xfff5ffec : bg, 24);
            if (i == selected)
                border.setStroke(px(2), green);
            else
                chip.setTextColor(muted);
            chip.setBackground(border);
            LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT);
            lp.rightMargin = px(6);
            row.addView(chip, lp);
            if (i == selected)
                scroll.post(() -> scroll.scrollTo(Math.max(0, chip.getLeft() - px(40)), 0));
        }
    }
    private static final int GOOGLE = 41;
    private LinearLayout settingsPage;

    private void chooseGoogle() {
        try {
            startActivityForResult(AccountManager.newChooseAccountIntent(null, null,
                new String[]{Google.TYPE}, "VideoDock · YouTube", null, null, null), GOOGLE);
        } catch (ActivityNotFoundException e) {
            Toast.makeText(this, "Выбор аккаунта Google недоступен", Toast.LENGTH_LONG).show();
        }
    }

    @Override protected void onActivityResult(int code, int result, Intent data) {
        super.onActivityResult(code, result, data);
        if (code != GOOGLE || result != RESULT_OK || data == null) return;
        String name = data.getStringExtra(AccountManager.KEY_ACCOUNT_NAME);
        if (name == null || !Google.TYPE.equals(data.getStringExtra(AccountManager.KEY_ACCOUNT_TYPE))) return;
        AccountManager.get(this).getAuthToken(new Account(name, Google.TYPE), Google.SCOPE, null, this, future -> {
            if (isFinishing() || isDestroyed()) return;
            try {
                String token = future.getResult().getString(AccountManager.KEY_AUTHTOKEN);
                if (token == null || token.isEmpty()) throw new IOException();
                prefs.edit().putString(Google.KEY, name).apply();
                if (settingsPage != null) populate(settingsPage);
                Toast.makeText(this, "Google подключён. Повторите загрузку.", Toast.LENGTH_LONG).show();
            } catch (OperationCanceledException ignored) {
            } catch (Exception e) {
                new AlertDialog.Builder(this).setTitle("Вход в Google")
                    .setMessage("Не удалось получить доступ к YouTube. Проверьте подключение и разрешение для VideoDock в Google.")
                    .setPositiveButton("ОК", null).show();
            }
        }, null);
    }

    void settings() {
        ScrollView scroll = new ScrollView(this);
        LinearLayout page = panel(false);
        page.setPadding(px(20), 0, px(20), px(20));
        scroll.addView(page);
        settingsPage = page;
        populate(page);
        new AlertDialog.Builder(this)
            .setTitle("Настройки")
            .setView(scroll)
            .setOnDismissListener(dialog -> settingsPage = null)
            .setPositiveButton("Готово", null)
            .show();
    }
    void populate(LinearLayout page) {
        page.removeAllViews();
        prefs.edit().putInt("f", f).putInt("q", q).putInt("s", s).apply();
        if (promptDialog != null && promptDialog.isShowing())
            promptDialog.getButton(-3).setText(formats[f] + (f < 2 ? " · " + qualities[q] : ""));
        String account = prefs.getString(Google.KEY, null);
        page.addView(button(account == null ? "Войти через Google для YouTube" : "Google · " + account,
            v -> chooseGoogle()));
        if (account != null)
            page.addView(button("Выйти из VideoDock", v -> {
                prefs.edit().remove(Google.KEY).apply();
                populate(page);
            }));
        choices(page, "Формат", formats, f, i -> {
            f = i;
            populate(page);
        });
        if (f < 2) {
            choices(page, "Качество до", qualities, q, i -> {
                q = i;
                populate(page);
            });
            choices(page, "Субтитры", new String[] {"Без субтитров", "Русские", "Английские"}, s, i -> {
                s = i;
                populate(page);
            });
        }
        add(page, label("Папка загрузок", 17, ink, true), 20);
        add(page, label("Download/VideoDock", 16, muted, false), 8);
        Switch auto = new Switch(this);
        auto.setText("Автообновление из GitHub");
        auto.setTextColor(ink);
        auto.setMinHeight(px(48));
        auto.setChecked(Updates.enabled(this));
        auto.setOnCheckedChangeListener((v,checked) -> Updates.schedule(this,checked));
        add(page,auto,16);
        add(page,button("Проверить обновления",v -> Updates.check(this,true,null)),8);
    }
    void render() {
        visible.clear();
        for (Job j : jobs) {
            boolean done = j.state.equals("done");
            boolean video = "video".equals(j.data.optJSONObject("selection").optString("media_type"));
            if (filter == 1 && done || filter == 2 && !done || filter == 3 && !video || filter == 4 && video)
                continue;
            visible.add(j);
        }
        if (sort == 0)
            Collections.reverse(visible);
        if (sort == 2)
            visible.sort((a, b) -> a.title.compareToIgnoreCase(b.title));
        if (sort == 3)
            visible.sort((a, b) -> Long.compare(b.size, a.size));
        visible.sort(Comparator.comparing(j -> j.state.equals("done")));
        adapter.notifyDataSetChanged();
    }
    static boolean dark(Bitmap image) {
        if (image.getConfig() == Bitmap.Config.HARDWARE)
            return false;
        for (int y = 1; y < 8; y++)
            for (int x = 1; x < 8; x++) {
                int pixel = image.getPixel(x * image.getWidth() / 8, y * image.getHeight() / 8);
                if (Color.red(pixel) > 20 || Color.green(pixel) > 20 || Color.blue(pixel) > 20)
                    return false;
            }
        return true;
    }
    Bitmap thumbnail(Uri uri, long seconds) throws IOException {
        Bitmap cover = getContentResolver().loadThumbnail(uri, new android.util.Size(320, 180), null);
        if (seconds < 1 || !dark(cover))
            return cover;
        // MediaStore can use the opening black frame. Try a later keyframe off the UI thread.
        MediaMetadataRetriever reader = new MediaMetadataRetriever();
        try {
            reader.setDataSource(this, uri);
            Bitmap frame = reader.getScaledFrameAtTime(seconds * 1000000L / 3,
                MediaMetadataRetriever.OPTION_CLOSEST_SYNC, 320, 180);
            return frame != null && !dark(frame) ? frame : null;
        } finally {
            reader.release();
        }
    }
    View item(Job j) {
        LinearLayout row = panel(true);
        row.setPadding(px(16), px(14), px(4), px(14));
        boolean done = j.state.equals("done");
        JSONObject sel = j.data.optJSONObject("selection");
        String type = sel.optString("container").toUpperCase(Locale.ROOT);
        FrameLayout preview = new FrameLayout(this);
        preview.setBackground(box(0xffeef4e8, 5));
        TextView mark = label(sel.optString("media_type").equals("audio") ? "♫" : "▶", 23, green, false);
        mark.setGravity(Gravity.CENTER);
        preview.addView(mark);
        row.addView(preview, px(98), px(56));
        if (done) {
            Bitmap cover = cache.get(j.uri);
            if (cover != null) {
                ImageView image = new ImageView(this);
                image.setScaleType(ImageView.ScaleType.CENTER_CROP);
                image.setImageBitmap(cover);
                preview.addView(image);
            } else if (!thumbs.isShutdown() && requested.add(j.uri))
                thumbs.execute(() -> {
                    try {
                        Bitmap bitmap = thumbnail(Uri.parse(j.uri),
                            "video".equals(sel.optString("media_type")) ? j.seconds : 0);
                        if (bitmap == null)
                            return;
                        runOnUiThread(() -> {
                            cache.put(j.uri, bitmap);
                            requested.remove(j.uri);
                            adapter.notifyDataSetChanged();
                        });
                    } catch (IOException | RuntimeException ignored) {
                    }
                });
        }
        LinearLayout center = panel(false);
        cell(row, center, 14);
        TextView title = label(j.title, 17, ink, false);
        title.setMaxLines(2);
        title.setEllipsize(android.text.TextUtils.TruncateAt.END);
        add(center, title, 0);
        String detail = done
            ? (j.seconds > 0 ? String.format(Locale.US, "%d:%02d · ", j.seconds / 60, j.seconds % 60) : "")
                + (j.size > 0 ? android.text.format.Formatter.formatShortFileSize(this, j.size) + " · " : "")
                + type
            : type + " · " + (j.state.equals("queue") ? "В очереди" : j.detail);
        add(center, label(detail, 14, j.state.equals("error") ? 0xffa42a20 : muted, false), 4);
        if (j.state.equals("active")) {
            ProgressBar progress = new ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal);
            progress.setIndeterminate(j.percent == 0);
            progress.setProgress(j.percent);
            add(center, progress, 5);
        }
        Button more = j.state.equals("active") && !j.saving
            ? tool("Ⅱ", "Пауза • " + j.title, v -> {
                  if (j.state.equals("active") && !j.saving)
                      j.pause();
              })
            : tool("⋮", "Действия • " + j.title, v -> actions(j, v));
        more.setTextColor(muted);
        more.setFocusable(false);
        row.addView(more, px(48), px(50));
        return row;
    }
    void actions(Job j, View anchor) {
        PopupMenu pop = new PopupMenu(this, anchor);
        if (j.state.equals("done")) {
            pop.getMenu().add("Открыть").setOnMenuItemClickListener(x -> {
                open(j, false);
                return true;
            });
            pop.getMenu().add("Поделиться").setOnMenuItemClickListener(x -> {
                open(j, true);
                return true;
            });
        } else if (j.state.equals("active") || j.state.equals("queue")) {
            if (j.saving) {
                toast("Сохраняю файл…");
                return;
            }
            pop.getMenu().add("Пауза").setOnMenuItemClickListener(x -> {
                if (j.state.equals("active"))
                    j.pause();
                else if (j.state.equals("queue")) {
                    j.state = "paused";
                    j.detail = "На паузе";
                    save(this);
                }
                return true;
            });
        } else
            pop.getMenu()
                .add(j.state.equals("error") ? "Повторить" : "Продолжить")
                .setOnMenuItemClickListener(x -> {
                    j.state = "queue";
                    start();
                    return true;
                });
        if (!j.state.equals("active"))
            pop.getMenu().add("Убрать из списка").setOnMenuItemClickListener(x -> {
                if (j.state.equals("active")) {
                    j.pause();
                    return true;
                }
                jobs.remove(j);
                clear(j.dir(this));
                save(this);
                if (j.state.equals("done"))
                    toast("Файл остался в загрузках");
                return true;
            });
        pop.show();
    }
}
