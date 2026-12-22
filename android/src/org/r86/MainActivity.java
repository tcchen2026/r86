package org.r86;

import android.annotation.SuppressLint;
import android.app.Activity;
import android.app.AlertDialog;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.res.Configuration;
import android.database.Cursor;
import android.graphics.Color;
import android.graphics.drawable.GradientDrawable;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.provider.OpenableColumns;
import android.view.Gravity;
import android.view.HapticFeedbackConstants;
import android.view.KeyEvent;
import android.view.Menu;
import android.view.SubMenu;
import android.view.View;
import android.view.ViewGroup;
import android.view.ViewOutlineProvider;
import android.view.WindowManager;
import android.widget.FrameLayout;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.PopupMenu;
import android.widget.ProgressBar;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.List;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.function.Consumer;

/**
 * The app is the machine on screen; the name at the top switches machines
 * (as on the iPhone). Tall windows show the guest above a key row, a
 * trackpad and the controls; wide windows give the guest the whole screen
 * under a floating bar. One machine runs at a time.
 */
public final class MainActivity extends Activity implements GuestView.Host {
    static final int PICK_CD = 1, PICK_WIZARD_CD = 2, PICK_WIZARD_DISK = 3;
    private static final int STARTING = -1;

    final ExecutorService worker = Executors.newSingleThreadExecutor();
    final Handler handler = new Handler(Looper.getMainLooper());
    final Keys keys = new Keys();
    SharedPreferences prefs;
    Library library;
    NewMachine wizard;

    private Session session;
    private String current;
    private boolean ready, starting, pausedInBackground, keyboardUp, barHidden, imeSeen;
    private int state = Native.OFF;
    private long instructions;
    private FrameLayout root, overlay;
    private GuestView guest;
    private TypingView typing;
    private KeyRow keyRow;
    private View pillDot, bar, handle;
    private TextView speed;
    private Trackpad pad;
    private final Runnable hider = this::hideBar;

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        prefs = getSharedPreferences("settings", MODE_PRIVATE);
        library = new Library(this);
        current = prefs.getString("current", null);
        getWindow().setStatusBarColor(Color.BLACK);
        getWindow().setNavigationBarColor(Color.BLACK);
        getWindow().setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE
                | WindowManager.LayoutParams.SOFT_INPUT_STATE_HIDDEN);
        root = new FrameLayout(this);
        root.setBackgroundColor(Color.BLACK);
        if (android.os.Build.VERSION.SDK_INT >= 30) {
            root.setOnApplyWindowInsetsListener((v, insets) -> {
                boolean ime = insets.isVisible(android.view.WindowInsets.Type.ime());
                if (ime) {
                    imeSeen = true;
                } else if (keyboardUp && imeSeen) {
                    // Closed by the system (back gesture or the keyboard's own key).
                    keyboardUp = imeSeen = false;
                    refresh();
                }
                return v.onApplyWindowInsets(insets);
            });
        }
        setContentView(root);
        root.addView(centered(Ui.text(this, "Preparing r86…", 17, Ui.MUTED)));
        long version;
        try {
            version = getPackageManager().getPackageInfo(getPackageName(), 0).getLongVersionCode();
        } catch (Exception e) {
            version = 0;
        }
        final long installed = version;
        worker.execute(() -> {
            String failure = null;
            try {
                library.installShare(this, installed);
            } catch (IOException e) {
                failure = e.getMessage();
            }
            String error = failure;
            runOnUiThread(() -> {
                if (error != null) {
                    alert("r86 cannot install its firmware", error);
                    return;
                }
                ready = true;
                reload();
                render();
            });
        });
        handler.post(this::tick);
    }

    @Override
    protected void onStart() {
        super.onStart();
        if (pausedInBackground && session != null) session.command(Native.RESUME);
        pausedInBackground = false;
    }

    /** Android may end a background app: pause the machine meanwhile. */
    @Override
    protected void onStop() {
        keys.releaseAll();
        if (session != null && state == Native.RUNNING) {
            session.command(Native.PAUSE);
            pausedInBackground = true;
        }
        super.onStop();
    }

    @Override
    protected void onDestroy() {
        handler.removeCallbacksAndMessages(null);
        if (isFinishing() && session != null) {
            session.free();
            session = null;
        }
        worker.shutdown();
        super.onDestroy();
    }

    @Override
    public void onConfigurationChanged(Configuration config) {
        super.onConfigurationChanged(config);
        if (ready) render();
    }

    @Override
    public void onBackPressed() {
        if (guest != null && guest.hasPointerCapture()) {
            guest.releasePointerCapture();
        } else if (keyboardUp) {
            setKeyboard(false);
        } else {
            moveTaskToBack(true);
        }
    }

    /** A hardware keyboard drives the guest while it runs. */
    @Override
    public boolean dispatchKeyEvent(KeyEvent e) {
        int usage = Keys.usage(e.getKeyCode());
        if (session != null && state == Native.RUNNING && usage != 0
                && e.getKeyCode() != KeyEvent.KEYCODE_BACK
                && e.getDevice() != null && !e.getDevice().isVirtual()) {
            if (e.getAction() == KeyEvent.ACTION_DOWN && e.getRepeatCount() == 0) {
                keys.raw(usage, true);
            } else if (e.getAction() == KeyEvent.ACTION_UP) {
                keys.raw(usage, false);
            }
            return true;
        }
        return super.dispatchKeyEvent(e);
    }

    // GuestView.Host

    @Override public Session session() { return session; }
    @Override public float speed() { return prefs.getFloat("pointerSpeed", 1f); }
    @Override public boolean touchMode() { return "touch".equals(prefs.getString("input", "touch")); }
    @Override public boolean screenTrackpad() { return wide(); }
    @Override public String scaling() { return prefs.getString("scaling", "aspect"); }
    @Override public boolean smooth() { return prefs.getBoolean("smooth", true); }

    @Override
    public void clicked() {
        if (prefs.getBoolean("haptics", true) && guest != null) {
            guest.performHapticFeedback(HapticFeedbackConstants.CONTEXT_CLICK);
        }
    }

    // Machines

    Library.Machine machine() {
        Library.Machine m = current != null ? library.find(current) : null;
        if (m == null && !library.all.isEmpty()) {
            m = library.all.get(0);
            current = m.directory;
        }
        return m;
    }

    void reload() {
        try {
            library.reload();
        } catch (RuntimeException e) {
            alert("Cannot read the machines", e.getMessage());
        }
    }

    /** Shows a machine, turning off a different running one first. */
    void select(String directory, boolean startNow) {
        Runnable show = () -> {
            current = directory;
            prefs.edit().putString("current", directory).apply();
            render();
            Library.Machine m = machine();
            if (startNow && m != null) start(m);
        };
        if (session != null && !session.directory.equals(directory)) {
            Library.Machine running = library.find(session.directory);
            String name = running != null ? running.name : "the running machine";
            boolean offline = state == Native.MANAGED_OFF;
            new AlertDialog.Builder(this)
                    .setTitle(offline ? "Stop Remote Management?" : "Turn off " + name + "?")
                    .setMessage(offline ? "Switching disconnects the web console for " + name + "."
                            : "The guest does not shut down first. Unsaved work will be lost.")
                    .setPositiveButton(offline ? "Stop and Switch" : "Turn Off and Switch", (d, w) -> stop(show))
                    .setNegativeButton("Cancel", null)
                    .show();
        } else {
            show.run();
        }
    }

    void start(Library.Machine m) {
        if (session != null && state == Native.MANAGED_OFF && session.directory.equals(m.directory)) {
            session.command(Native.POWER_ON);
            return;
        }
        if (starting || session != null) return;
        starting = true;
        refresh();
        boolean tablet = getResources().getConfiguration().smallestScreenWidthDp >= 600;
        // The mode a fresh r86 tools install sets, as on the iPhone and iPad.
        int width = tablet ? 1024 : 936, height = tablet ? 768 : 666;
        worker.execute(() -> {
            long vm = 0;
            String error = null;
            try {
                vm = Native.start(m.directory, library.share.getPath(), library.logs.getPath(),
                        width, height);
            } catch (RuntimeException e) {
                error = e.getMessage();
            }
            long handle = vm;
            String failure = error;
            runOnUiThread(() -> {
                starting = false;
                if (handle == 0) {
                    alert("Cannot start " + m.name, failure);
                } else {
                    session = new Session(m.directory, handle);
                    keys.attach(session);
                    state = Native.RUNNING;
                }
                refresh();
            });
        });
    }

    /** Turns the running machine off now; then runs `then` on the UI thread. */
    void stop(Runnable then) {
        Session s = session;
        session = null;
        keys.attach(null);
        setKeyboard(false);
        state = Native.OFF;
        refresh();
        worker.execute(() -> {
            if (s != null) s.free();
            runOnUiThread(() -> {
                refresh();
                if (then != null) then.run();
            });
        });
    }

    private void tick() {
        if (session != null) {
            long[] status = session.status();
            int now = (int) status[0];
            instructions = status[1];
            for (String m; (m = session.takeMessage()) != null; ) toast(m);
            if (now == Native.FAILED) {
                String report = session.log();
                Library.Machine m = library.find(session.directory);
                stop(() -> showReport(m != null ? m.name : "The machine", report));
            } else if (now == Native.OFF) {
                stop(null);
            } else if (now != state) {
                int previous = state;
                state = now;
                if (now == Native.MANAGED_OFF) {
                    keys.attach(null);
                    setKeyboard(false);
                } else if (previous == Native.MANAGED_OFF) {
                    keys.attach(session);
                }
                refresh();
            } else if (speed != null && prefs.getBoolean("showSpeed", false)) {
                speed.setText(mips());
            }
        }
        handler.postDelayed(this::tick, 500);
    }

    private String mips() {
        return String.format(java.util.Locale.US, "%.0f MIPS", instructions / 1e6);
    }

    // Layout

    private boolean wide() {
        return getResources().getConfiguration().orientation == Configuration.ORIENTATION_LANDSCAPE;
    }

    private static FrameLayout.LayoutParams match() {
        return new FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT);
    }

    private View centered(View child) {
        FrameLayout frame = new FrameLayout(this);
        frame.addView(child, new FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER));
        return frame;
    }

    void render() {
        root.removeAllViews();
        guest = null;
        keyRow = null;
        speed = null;
        bar = handle = pillDot = null;
        overlay = null;
        typing = new TypingView(this, keys);
        root.addView(typing, new FrameLayout.LayoutParams(1, 1));
        Library.Machine m = machine();
        if (m == null) {
            root.addView(empty(), match());
            immersive(false);
            return;
        }
        if (wide()) {
            landscape(m);
        } else {
            portrait(m);
        }
        refresh();
    }

    private View empty() {
        LinearLayout column = Ui.column(this, Gravity.CENTER);
        int pad = Ui.dp(this, 32);
        column.setPadding(pad, pad, pad, pad);
        TextView title = Ui.bold(this, "No Machines", 26);
        column.addView(title);
        TextView text = Ui.text(this, "Create one from an installation CD image, or start with "
                + "FreeDOS, which comes with r86. Machines are kept in Android › data › "
                + getPackageName() + " › files › VMs.", 16, Ui.MUTED);
        text.setGravity(Gravity.CENTER);
        LinearLayout.LayoutParams p = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        p.setMargins(0, Ui.dp(this, 12), 0, Ui.dp(this, 28));
        column.addView(text, p);
        View create = Ui.action(this, "New Machine", true);
        create.setOnClickListener(v -> newMachine());
        column.addView(create);
        View settings = Ui.action(this, "Settings", false);
        settings.setOnClickListener(v -> SettingsDialog.show(this));
        LinearLayout.LayoutParams q = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        q.setMargins(0, Ui.dp(this, 12), 0, 0);
        column.addView(settings, q);
        return column;
    }

    /** Tall: the guest at 4:3 on top, then the key row, trackpad and controls. */
    private void portrait(Library.Machine m) {
        immersive(false);
        LinearLayout column = Ui.column(this, Gravity.CENTER_HORIZONTAL);
        int margin = Ui.dp(this, 12);
        column.setPadding(margin, margin, margin, margin);
        column.addView(pill(m));

        FrameLayout screen = new FrameLayout(this) {
            @Override
            protected void onMeasure(int widthSpec, int heightSpec) {
                int w = MeasureSpec.getSize(widthSpec), h = w * 3 / 4;
                int limit = MeasureSpec.getSize(heightSpec);
                if (MeasureSpec.getMode(heightSpec) != MeasureSpec.UNSPECIFIED && h > limit) {
                    h = limit;
                    w = h * 4 / 3;
                }
                super.onMeasure(MeasureSpec.makeMeasureSpec(w, MeasureSpec.EXACTLY),
                        MeasureSpec.makeMeasureSpec(h, MeasureSpec.EXACTLY));
            }
        };
        screen.setBackground(Ui.rounded(Color.BLACK, Ui.dp(this, 16)));
        screen.setOutlineProvider(ViewOutlineProvider.BACKGROUND);
        screen.setClipToOutline(true);
        fillScreen(screen);
        LinearLayout.LayoutParams sp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        sp.setMargins(0, Ui.dp(this, 10), 0, Ui.dp(this, 10));
        column.addView(screen, sp);

        keyRow = new KeyRow(this, keys);
        column.addView(keyRow, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, Ui.dp(this, 44)));

        FrameLayout padView = new FrameLayout(this);
        GradientDrawable surface = Ui.rounded(Color.rgb(28, 28, 30), Ui.dp(this, 18));
        padView.setBackground(surface);
        TextView hint = Ui.text(this, "Trackpad", 13, Color.argb(90, 255, 255, 255));
        padView.addView(hint, new FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER));
        pad = new Trackpad(this, padView);
        padView.setOnTouchListener((v, e) -> pad.onTouch(e));
        LinearLayout.LayoutParams tp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 0, 1);
        tp.setMargins(0, Ui.dp(this, 10), 0, Ui.dp(this, 10));
        column.addView(padView, tp);

        column.addView(tools(false));
        root.addView(column, match());
    }

    /** Wide: the guest fills the screen under a floating bar that hides itself. */
    private void landscape(Library.Machine m) {
        immersive(true);
        FrameLayout screen = new FrameLayout(this);
        fillScreen(screen);
        root.addView(screen, match());

        LinearLayout top = Ui.column(this, Gravity.CENTER_HORIZONTAL);
        LinearLayout row = Ui.row(this);
        row.addView(pill(m));
        View gap = new View(this);
        row.addView(gap, new LinearLayout.LayoutParams(Ui.dp(this, 10), 1));
        row.addView(tools(true));
        bar = row;
        top.addView(row);
        keyRow = new KeyRow(this, keys);
        LinearLayout.LayoutParams kp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, Ui.dp(this, 44));
        kp.setMargins(0, Ui.dp(this, 8), 0, 0);
        top.addView(keyRow, kp);
        FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
                Gravity.TOP);
        lp.setMargins(Ui.dp(this, 12), Ui.dp(this, 8), Ui.dp(this, 12), 0);
        root.addView(top, lp);

        View grip = new View(this);
        grip.setBackground(Ui.rounded(Color.argb(140, 255, 255, 255), Ui.dp(this, 3)));
        FrameLayout handleArea = new FrameLayout(this);
        handleArea.addView(grip, new FrameLayout.LayoutParams(Ui.dp(this, 44), Ui.dp(this, 5),
                Gravity.CENTER));
        handleArea.setOnClickListener(v -> showBar());
        handle = handleArea;
        handleArea.setVisibility(View.GONE);
        root.addView(handleArea, new FrameLayout.LayoutParams(Ui.dp(this, 120), Ui.dp(this, 28),
                Gravity.TOP | Gravity.CENTER_HORIZONTAL));
        barHidden = false;
        scheduleHide();
    }

    /** The guest screen, its power overlay and the speed readout. */
    private void fillScreen(FrameLayout screen) {
        guest = new GuestView(this, this);
        screen.addView(guest, match());
        overlay = new FrameLayout(this);
        screen.addView(overlay, match());
        speed = Ui.text(this, "", 12, Color.WHITE);
        speed.setBackground(Ui.rounded(Color.argb(140, 0, 0, 0), Ui.dp(this, 8)));
        int p = Ui.dp(this, 6);
        speed.setPadding(p, p / 2, p, p / 2);
        FrameLayout.LayoutParams sp = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM | Gravity.END);
        sp.setMargins(p, p, p, p);
        screen.addView(speed, sp);
    }

    private View pill(Library.Machine m) {
        LinearLayout pill = Ui.row(this);
        Ui.pressable(pill, Ui.capsule(this));
        int p = Ui.dp(this, 14);
        pill.setPadding(p, 0, Ui.dp(this, 8), 0);
        pill.setMinimumHeight(Ui.dp(this, 40));
        pillDot = new View(this);
        pill.addView(pillDot, new LinearLayout.LayoutParams(Ui.dp(this, 9), Ui.dp(this, 9)));
        TextView name = Ui.bold(this, m.name, 16);
        name.setSingleLine(true);
        name.setMaxWidth(Ui.dp(this, 220));
        name.setEllipsize(android.text.TextUtils.TruncateAt.END);
        LinearLayout.LayoutParams np = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        np.setMargins(Ui.dp(this, 8), 0, Ui.dp(this, 2), 0);
        pill.addView(name, np);
        ImageView chevron = new ImageView(this);
        chevron.setImageDrawable(new Icon(Icon.CHEVRON, Ui.MUTED));
        pill.addView(chevron, new LinearLayout.LayoutParams(Ui.dp(this, 20), Ui.dp(this, 20)));
        pill.setOnClickListener(v -> showMachines());
        pill.setContentDescription("Machines. Current: " + m.name);
        return pill;
    }

    /** Power, keyboard, input mode and more, in one glass capsule. */
    private View tools(boolean collapsible) {
        LinearLayout capsule = Ui.row(this);
        capsule.setBackground(Ui.capsule(this));
        int p = Ui.dp(this, 4);
        capsule.setPadding(p, 0, p, 0);
        capsule.addView(tool(Icon.POWER, "Power", this::powerMenu));
        capsule.addView(tool(Icon.KEYBOARD, "Keyboard", v -> setKeyboard(!keyboardUp)));
        boolean touch = touchMode();
        capsule.addView(tool(touch ? Icon.TOUCH : Icon.TRACKPAD,
                "Input: " + (touch ? "touch" : "trackpad"), v -> {
                    prefs.edit().putString("input", touchMode() ? "trackpad" : "touch").apply();
                    toast(touchMode() ? "Touch: tap where the pointer should go"
                            : "Trackpad: drag to move, tap to click");
                    render();
                }));
        capsule.addView(tool(Icon.MORE, "More", this::moreMenu));
        if (collapsible) capsule.addView(tool(Icon.CHEVRON, "Hide controls", v -> hideBar()));
        return capsule;
    }

    private View tool(int icon, String label, View.OnClickListener action) {
        ImageView button = new ImageView(this);
        button.setImageDrawable(new Icon(icon, Color.WHITE));
        int p = Ui.dp(this, 9);
        button.setPadding(p, p, p, p);
        Ui.pressable(button, Ui.rounded(Color.TRANSPARENT, Ui.dp(this, 20)));
        button.setContentDescription(label);
        button.setOnClickListener(v -> {
            scheduleHide();
            action.onClick(v);
        });
        button.setLayoutParams(new LinearLayout.LayoutParams(Ui.dp(this, 46), Ui.dp(this, 44)));
        return button;
    }

    private void scheduleHide() {
        handler.removeCallbacks(hider);
        if (bar != null && session != null && state == Native.RUNNING) {
            handler.postDelayed(hider, 4000);
        }
    }

    private void hideBar() {
        if (bar == null || keyboardUp) return;
        barHidden = true;
        bar.setVisibility(View.GONE);
        if (handle != null) handle.setVisibility(View.VISIBLE);
    }

    private void showBar() {
        if (bar == null) return;
        barHidden = false;
        bar.setVisibility(View.VISIBLE);
        if (handle != null) handle.setVisibility(View.GONE);
        scheduleHide();
    }

    @SuppressLint("InlinedApi")
    private void immersive(boolean on) {
        View decor = getWindow().getDecorView();
        decor.setSystemUiVisibility(on ? View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                | View.SYSTEM_UI_FLAG_FULLSCREEN | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION | View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                : 0);
    }

    private void setKeyboard(boolean up) {
        boolean running = session != null && state == Native.RUNNING;
        keyboardUp = up && running;
        imeSeen = false;
        if (typing != null) typing.show(keyboardUp);
        if (keyboardUp) showBar();
        refresh();
    }

    /** Updates the controls and the screen overlay for the machine's state. */
    void refresh() {
        Library.Machine m = machine();
        boolean running = session != null && state == Native.RUNNING;
        int shown = starting ? STARTING : session != null ? state : Native.OFF;
        if (running) {
            getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        } else {
            getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        }
        if (pillDot != null) {
            GradientDrawable dot = new GradientDrawable();
            dot.setShape(GradientDrawable.OVAL);
            dot.setColor(Ui.statusColor(shown == STARTING ? Native.PAUSED : shown));
            pillDot.setBackground(dot);
        }
        if (keyRow != null) {
            boolean show = running && (!wide() || keyboardUp);
            keyRow.setVisibility(show ? View.VISIBLE : wide() ? View.GONE : View.INVISIBLE);
        }
        if (speed != null) {
            boolean show = running && prefs.getBoolean("showSpeed", false);
            speed.setVisibility(show ? View.VISIBLE : View.GONE);
            if (show) speed.setText(mips());
        }
        if (guest != null) {
            guest.setVisibility(shown == Native.MANAGED_OFF ? View.INVISIBLE : View.VISIBLE);
            guest.setAlpha(shown == Native.PAUSED ? 0.5f : 1f);
        }
        if (overlay == null || m == null) return;
        overlay.removeAllViews();
        if (running) {
            scheduleHide();
            return;
        }
        if (bar != null) showBar();
        LinearLayout column = Ui.column(this, Gravity.CENTER);
        if (shown == STARTING) {
            column.addView(new ProgressBar(this));
            column.addView(Ui.text(this, "Starting " + m.name + "…", 16, Ui.MUTED));
        } else if (shown == Native.PAUSED) {
            column.addView(Ui.bold(this, "Paused", 22));
            View resume = Ui.action(this, "Continue", true);
            resume.setOnClickListener(v -> session.command(Native.RESUME));
            column.addView(resume, gap());
        } else {
            column.addView(Ui.bold(this, m.name, 22));
            String detail = shown == Native.MANAGED_OFF ? "Off · Remote Management"
                    : m.os + " · " + Library.size(m.memoryMiB);
            column.addView(Ui.text(this, detail, 15, Ui.MUTED));
            View start = Ui.action(this, "Start", true);
            start.setOnClickListener(v -> start(m));
            column.addView(start, gap());
        }
        overlay.addView(column, new FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER));
    }

    private LinearLayout.LayoutParams gap() {
        LinearLayout.LayoutParams p = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        p.setMargins(0, Ui.dp(this, 16), 0, 0);
        return p;
    }

    // Menus

    private void powerMenu(View anchor) {
        Library.Machine m = machine();
        if (m == null) return;
        PopupMenu menu = new PopupMenu(this, anchor);
        Menu items = menu.getMenu();
        if (session == null || state == Native.MANAGED_OFF) {
            items.add("Start").setOnMenuItemClickListener(i -> { start(m); return true; });
        } else if (state == Native.PAUSED) {
            items.add("Continue").setOnMenuItemClickListener(i -> command(Native.RESUME));
            items.add("Turn Off Now").setOnMenuItemClickListener(i -> confirmTurnOff(m));
        } else {
            items.add("Restart").setOnMenuItemClickListener(i -> command(Native.RESET));
            items.add("Pause").setOnMenuItemClickListener(i -> command(Native.PAUSE));
            items.add("Shut Down").setOnMenuItemClickListener(i -> command(Native.POWER_BUTTON));
            items.add("Turn Off Now").setOnMenuItemClickListener(i -> confirmTurnOff(m));
        }
        menu.show();
    }

    private boolean command(int command) {
        if (session != null) session.command(command);
        return true;
    }

    private boolean confirmTurnOff(Library.Machine m) {
        new AlertDialog.Builder(this)
                .setTitle("Turn off " + m.name + "?")
                .setMessage("The guest does not shut down first; anything it has not saved is lost.")
                .setPositiveButton("Turn Off", (d, w) -> stop(null))
                .setNegativeButton("Cancel", null)
                .show();
        return true;
    }

    private void moreMenu(View anchor) {
        Library.Machine m = machine();
        if (m == null) return;
        PopupMenu menu = new PopupMenu(this, anchor);
        Menu items = menu.getMenu();
        if (session != null && state == Native.RUNNING) {
            items.add("Send Ctrl+Alt+Del").setOnMenuItemClickListener(
                    i -> command(Native.CTRL_ALT_DEL));
        }
        SubMenu cd = items.addSubMenu("CD");
        cd.add("Choose Image…").setOnMenuItemClickListener(i -> {
            pick(PICK_CD);
            return true;
        });
        Session active = session;
        if (active != null && active.directory.equals(m.directory) && library.hasToolsDisc()) {
            cd.add("Install r86 Tools").setOnMenuItemClickListener(i -> {
                active.changeCd(new File(library.share, "r86_tools.iso").getPath());
                return true;
            });
        }
        cd.add("Eject").setOnMenuItemClickListener(i -> {
            changeCd(m, null);
            return true;
        });
        if (session != null) {
            boolean remote = session.remoteUrl() != null;
            if (remote) {
                items.add("Web Console Address").setOnMenuItemClickListener(i -> {
                    showRemote();
                    return true;
                });
            }
            items.add(remote ? "Remote Management: On" : "Remote Management")
                    .setOnMenuItemClickListener(i -> {
                        session.setRemote(!remote);
                        if (!remote) handler.postDelayed(this::showRemote, 300);
                        return true;
                    });
        }
        items.add("Edit " + m.name + "…").setOnMenuItemClickListener(i -> {
            new EditMachine(this, m).show();
            return true;
        });
        items.add("Machines…").setOnMenuItemClickListener(i -> { showMachines(); return true; });
        items.add("New Machine…").setOnMenuItemClickListener(i -> { newMachine(); return true; });
        items.add("Settings…").setOnMenuItemClickListener(i -> {
            SettingsDialog.show(this);
            return true;
        });
        menu.show();
    }

    private void showRemote() {
        String url = session != null ? session.remoteUrl() : null;
        if (url == null) return;
        new AlertDialog.Builder(this)
                .setTitle("Remote Management")
                .setMessage("Open this address in a browser to control the machine:\n\n" + url)
                .setPositiveButton("Copy Address", (d, w) -> {
                    ClipboardManager clip = getSystemService(ClipboardManager.class);
                    clip.setPrimaryClip(ClipData.newPlainText("r86", url));
                })
                .setNegativeButton("Close", null)
                .show();
    }

    private void changeCd(Library.Machine m, String path) {
        if (session != null && session.directory.equals(m.directory)) {
            session.changeCd(path);
            return;
        }
        String error = Native.set(m.directory, "iso", path == null ? "" : path);
        if (error == null && path != null) error = Native.set(m.directory, "cdrom", "true");
        if (error != null) alert("Cannot change the CD", error);
        reload();
        refresh();
    }

    void showMachines() {
        List<Library.Machine> all = library.all;
        String[] names = new String[all.size() + 2];
        for (int i = 0; i < all.size(); i++) {
            Library.Machine m = all.get(i);
            boolean on = session != null && session.directory.equals(m.directory);
            String status = !on ? "" : state == Native.MANAGED_OFF ? " · Remote Management" : "  ●";
            names[i] = m.name + status + "\n" + m.os;
        }
        names[all.size()] = "New Machine…";
        names[all.size() + 1] = "Settings…";
        new AlertDialog.Builder(this)
                .setTitle("Machines")
                .setItems(names, (d, which) -> {
                    if (which < all.size()) {
                        select(all.get(which).directory, false);
                    } else if (which == all.size()) {
                        newMachine();
                    } else {
                        SettingsDialog.show(this);
                    }
                })
                .show();
    }

    private void newMachine() {
        wizard = new NewMachine(this);
        wizard.begin();
    }

    // Files

    void pick(int request) {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("*/*");
        try {
            startActivityForResult(intent, request);
        } catch (RuntimeException e) {
            alert("No file picker", "Android has no app to choose files with.");
        }
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        Uri uri = result == RESULT_OK && data != null ? data.getData() : null;
        if (request == PICK_CD) {
            Library.Machine m = machine();
            if (uri != null && m != null) importFile(uri, library.isos, file -> changeCd(m, file.getPath()));
        } else if (wizard != null) {
            wizard.picked(request, uri);
        }
    }

    /** Copies a picked document into `folder`, then calls `done` with the copy. */
    void importFile(Uri uri, File folder, Consumer<File> done) {
        String name = displayName(uri);
        File target = new File(folder, name);
        for (int n = 2; target.exists(); n++) {
            int dot = name.lastIndexOf('.');
            target = new File(folder, dot > 0 ? name.substring(0, dot) + " (" + n + ")" + name.substring(dot)
                    : name + " (" + n + ")");
        }
        File file = target;
        ProgressBar bar = new ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal);
        bar.setMax(1000);
        int p = Ui.dp(this, 24);
        bar.setPadding(p, p, p, p);
        long total = size(uri);
        bar.setIndeterminate(total <= 0);
        AlertDialog dialog = new AlertDialog.Builder(this)
                .setTitle("Copying " + name + "…")
                .setView(bar)
                .setCancelable(false)
                .show();
        new Thread(() -> {
            String error = null;
            File part = new File(file.getPath() + ".part");
            try (InputStream in = getContentResolver().openInputStream(uri);
                    OutputStream out = new FileOutputStream(part)) {
                if (in == null) throw new IOException("Cannot open " + name);
                byte[] buffer = new byte[1 << 20];
                long copied = 0;
                for (int n; (n = in.read(buffer)) > 0; ) {
                    out.write(buffer, 0, n);
                    copied += n;
                    if (total > 0) {
                        int progress = (int) (copied * 1000 / total);
                        runOnUiThread(() -> bar.setProgress(progress));
                    }
                }
            } catch (IOException | SecurityException e) {
                error = e.getMessage();
            }
            if (error == null && !part.renameTo(file)) error = "Cannot save " + file.getName();
            if (error != null) part.delete();
            String failure = error;
            runOnUiThread(() -> {
                dialog.dismiss();
                if (failure != null) {
                    alert("Cannot copy " + name, failure);
                } else {
                    done.accept(file);
                }
            });
        }, "r86-import").start();
    }

    private String displayName(Uri uri) {
        try (Cursor c = getContentResolver().query(uri, null, null, null, null)) {
            if (c != null && c.moveToFirst()) {
                int i = c.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                if (i >= 0 && c.getString(i) != null) {
                    return c.getString(i).replace('/', '_');
                }
            }
        } catch (RuntimeException ignored) {
            // Fall through to a generic name.
        }
        return "image";
    }

    private long size(Uri uri) {
        try (Cursor c = getContentResolver().query(uri, null, null, null, null)) {
            if (c != null && c.moveToFirst()) {
                int i = c.getColumnIndex(OpenableColumns.SIZE);
                if (i >= 0 && !c.isNull(i)) return c.getLong(i);
            }
        } catch (RuntimeException ignored) {
            // Unknown size: an indeterminate bar.
        }
        return -1;
    }

    // Messages

    void toast(String message) {
        Toast.makeText(this, message, Toast.LENGTH_SHORT).show();
    }

    void alert(String title, String message) {
        new AlertDialog.Builder(this).setTitle(title).setMessage(message)
                .setPositiveButton("OK", null).show();
    }

    private void showReport(String name, String report) {
        TextView text = Ui.text(this, report != null ? report : "No report was written.", 12,
                Color.WHITE);
        text.setTypeface(android.graphics.Typeface.MONOSPACE);
        text.setTextIsSelectable(true);
        int p = Ui.dp(this, 16);
        text.setPadding(p, p, p, p);
        ScrollView scroll = new ScrollView(this);
        scroll.addView(text);
        new AlertDialog.Builder(this)
                .setTitle(name + " stopped with an error")
                .setView(scroll)
                .setPositiveButton("Copy Report", (d, w) -> {
                    ClipboardManager clip = getSystemService(ClipboardManager.class);
                    clip.setPrimaryClip(ClipData.newPlainText("r86 report", report));
                })
                .setNegativeButton("Close", null)
                .show();
    }
}
