package io.github.neur0nz.dizzyspell;

import android.animation.ValueAnimator;
import android.app.UiModeManager;
import android.content.ActivityNotFoundException;
import android.content.ClipData;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.content.res.Configuration;
import android.graphics.Color;
import android.graphics.Rect;
import android.graphics.drawable.ColorDrawable;
import android.graphics.drawable.Drawable;
import android.graphics.drawable.LayerDrawable;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Looper;
import android.os.Process;
import android.os.SystemClock;
import android.provider.DocumentsContract;
import android.provider.Settings;
import android.util.DisplayMetrics;
import android.util.Log;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.HapticFeedbackConstants;
import android.view.KeyEvent;
import android.view.SurfaceHolder;
import android.view.View;
import android.view.ViewTreeObserver;

import androidx.activity.BackEventCompat;
import androidx.activity.OnBackPressedCallback;
import androidx.core.graphics.ColorUtils;
import androidx.core.graphics.Insets;
import androidx.core.view.ViewCompat;
import androidx.core.view.WindowCompat;
import androidx.core.view.WindowInsetsCompat;
import androidx.core.view.WindowInsetsControllerCompat;

import com.google.androidgamesdk.GameActivity;

import java.io.File;
import java.util.Locale;
import java.util.concurrent.Callable;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.FutureTask;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;

/**
 * The window runs in Rust (libdizzy_android.so, crates/android); this activity is what it asks
 * of the system: all-files access, opening a file with another app, opening a link, showing a
 * folder, and picking a folder to index. Rust calls these over JNI from its own threads, so
 * each one hands the work to the main thread and answers with an error message, or null.
 * The other way, it hands the window what other apps and the launcher ask for: a search
 * ({@link #SEARCH}), a place to show ({@link #SHOW}), a file to choose ({@link #PICK}).
 */
public class MainActivity extends GameActivity {
    private static final String TAG = "dizzy-spell";
    /** The type of a file whose type is not known: every app is offered. */
    private static final String ANY = "*/*";
    /** The request codes of folder picks: this and the 255 after it. */
    private static final int PICK_FOLDER = 0x100;

    /** A folder pick that Rust waits for: its request code, then its answer. */
    private static final class Pick {
        final int code;
        final CountDownLatch done = new CountDownLatch(1);
        volatile String path;

        Pick(int code) {
            this.code = code;
        }
    }

    private final Object picking = new Object();
    /** The pick that waits for the picker's answer, or null; guarded by `picking`. */
    private Pick pending;
    private int picks;

    /**
     * The action that opens the window on a search: the Quick Settings tile
     * ({@link SearchTile}), and through {@link AskActivity} the launcher icon's shortcuts
     * (res/xml/shortcuts.xml) and the searches other apps ask for. The query is the extra
     * {@link #QUERY}, in the query line's own words; none, or an empty one, is a fresh search
     * with the keyboard up.
     */
    static final String SEARCH = "io.github.neur0nz.dizzyspell.SEARCH";
    static final String QUERY = "query";

    /**
     * The action that opens the window at a place, for another app's "Show in folder"
     * ({@link AskActivity}): the extra {@link #PATH} is the file's or folder's path.
     */
    static final String SHOW = "io.github.neur0nz.dizzyspell.SHOW";
    static final String PATH = "path";

    /**
     * The action that has the window choose a file for the app whose request
     * {@link PickActivity} holds: the extra {@link #PICK_ID} says which request.
     */
    static final String PICK = "io.github.neur0nz.dizzyspell.PICK";
    static final String PICK_ID = "pick";

    /** An intent that opens the window on a search for `query` ({@link #SEARCH}). */
    static Intent searchIntent(Context from, String query) {
        return new Intent(from, MainActivity.class)
                .setAction(SEARCH)
                .putExtra(QUERY, query)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
    }

    /** Hand the window a search (crates/android, `ask`): from any thread, at any time. */
    private static native void nativeAsk(String query, boolean keyboard);

    /** Show the folder `folder`, or the file `name` in it (null for the folder itself). */
    private static native void nativeShow(String folder, String name);

    /** Choose a file for the request `id` of `app` (or null), of `types`, one a line. */
    private static native void nativePick(int id, String app, String types);

    /** The request `id` ended, with a file or without. */
    private static native void nativePickOver(int id);

    static void pickOver(int id) {
        try {
            nativePickOver(id);
        } catch (UnsatisfiedLinkError e) {
            Log.i(TAG, "a request for a file ended before the window started");
        }
    }

    /** Hand the window what `intent` asks for: {@link #SEARCH}, {@link #SHOW}, {@link #PICK}. */
    private void takeAsk(Intent intent) {
        if (intent == null || intent.getAction() == null) {
            return;
        }
        // Opened again from Recents, the activity gets the intent it last started with: what
        // it asked was done then.
        if ((intent.getFlags() & Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0) {
            return;
        }
        try {
            switch (intent.getAction()) {
                case SEARCH: {
                    String query = intent.getStringExtra(QUERY);
                    query = query == null ? "" : query.trim();
                    nativeAsk(query, query.isEmpty());
                    break;
                }
                case SHOW: {
                    // Checked here too: any app may start this activity.
                    File at = Place.existing(intent.getStringExtra(PATH));
                    if (at == null) {
                        break;
                    }
                    if (at.isDirectory()) {
                        nativeShow(at.getPath(), null);
                    } else {
                        nativeShow(at.getParent(), at.getName());
                    }
                    break;
                }
                case PICK: {
                    PickActivity pick = PickActivity.waiting(intent.getIntExtra(PICK_ID, 0));
                    if (pick != null) {
                        nativePick(pick.id, pick.app, String.join("\n", pick.types));
                    }
                    break;
                }
                default:
                    break;
            }
        } catch (UnsatisfiedLinkError e) {
            Log.e(TAG, "the window's library is not loaded", e);
        }
    }

    /** singleTask: what is asked while the activity runs comes here, not to onCreate. */
    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        takeAsk(intent);
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Memory.watch(this);
        // GameActivity's onCreate loaded the window's library, so nativeAsk is there; the
        // window takes the search once it runs. Recreated after the system ended the process
        // in the background (savedInstanceState), the activity has the intent it first
        // started with: that search was done then.
        if (savedInstanceState == null) {
            takeAsk(getIntent());
        }
        filesAtStart = hasFiles();
        keepClearOfBars();
        // Keep the saved index fresh while the app is closed (re-armed after each run).
        CatchUpJob.schedule(this);
        getOnBackPressedDispatcher().addCallback(this, new OnBackPressedCallback(true) {
            // The predictive back gesture's steps (Android 14 and later): the window draws
            // its preview page aside, or an open sheet down, as the finger goes. Back itself
            // still comes as the key that backToWindow hands over.
            @Override
            public void handleOnBackStarted(BackEventCompat e) {
                backGesture(0, 0f, e.getSwipeEdge());
            }

            @Override
            public void handleOnBackProgressed(BackEventCompat e) {
                backGesture(1, e.getProgress(), e.getSwipeEdge());
            }

            @Override
            public void handleOnBackCancelled() {
                backGesture(2, 0f, 0);
            }

            @Override
            public void handleOnBackPressed() {
                backGesture(3, 1f, 0);
                backToWindow();
            }
        });
    }

    /**
     * A step of the back gesture, for the window (the app library's
     * Java_io_github_neur0nz_dizzyspell_MainActivity_backGesture): `phase` 0 started, 1 moved,
     * 2 cancelled, 3 completed; `edge` is BackEventCompat's EDGE_LEFT (0) or EDGE_RIGHT (1).
     */
    private static native void backGesture(int phase, float progress, int edge);

    /** Set while Back is handed to the window, so that it cannot come round again. */
    private boolean handingBack;
    /**
     * Set when a Back key went down to the window and its key-up has not said that the window
     * dealt with it: with predictive back the system cancels the key-up and calls the back
     * callback as well, which must then not hand the window a second Back.
     */
    private boolean backKeyReachedWindow;

    /**
     * Hand Back to the window as its key: it closes a preview page or a menu, then clears the
     * search, and calls {@link #leave} when nothing is left. With predictive back (on by
     * default from target SDK 36) a back gesture sends the app no key at all, and Back
     * finished the activity, which ends the process (onDestroy). A Back key (a three-button
     * bar, a keyboard) still reaches the window first, and is not handed over again. Should
     * the window not take the key, Activity.onKeyUp would call back here; `handingBack` stops
     * that.
     */
    private void backToWindow() {
        if (handingBack) {
            return;
        }
        if (backKeyReachedWindow) {
            backKeyReachedWindow = false;
            return;
        }
        handingBack = true;
        try {
            long now = SystemClock.uptimeMillis();
            dispatchKeyEvent(new KeyEvent(now, now, KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_BACK, 0));
            dispatchKeyEvent(new KeyEvent(now, now, KeyEvent.ACTION_UP, KeyEvent.KEYCODE_BACK, 0));
        } finally {
            handingBack = false;
        }
    }

    /**
     * A Back key whose key-up never came (the app left the screen in between, as Back with
     * nothing left to close makes it) must not swallow the next back gesture.
     */
    @Override
    protected void onPause() {
        backKeyReachedWindow = false;
        super.onPause();
    }

    @Override
    public boolean dispatchKeyEvent(KeyEvent event) {
        if (event.getKeyCode() == KeyEvent.KEYCODE_BACK && !handingBack) {
            if (event.getAction() == KeyEvent.ACTION_DOWN) {
                backKeyReachedWindow = true;
            } else if (event.getAction() == KeyEvent.ACTION_UP && !event.isCanceled()) {
                // Not cancelled: no back callback follows (no predictive back).
                backKeyReachedWindow = false;
            }
        }
        return super.dispatchKeyEvent(event);
    }

    /** Back with nothing left to close: go to the home screen, as Back does elsewhere. */
    public void leave() {
        runOnUiThread(() -> moveTaskToBack(true));
    }

    /**
     * Lay the window out between the system's bars and the screen's cutout, and tell it how
     * much of its bottom the keyboard covers.
     * From Android 15 an app draws under its bars (edge to edge), and the window cannot tell
     * where they are (winit 0.30 drops the insets), so the footer sat under the gesture bar and
     * the keyboard covered the results. The content view is padded instead: the window's
     * surface is the space left, and the bars show the window's background (`paintBars`).
     *
     * The keyboard is left to the window (`keyboardHeight`), which lays its page out above it:
     * padding for it too resized the surface each time the keyboard came or went, and the
     * screen jumped for a fraction of a second, the last frame stretched to the new size until
     * the window drew at it.
     */
    private void keepClearOfBars() {
        // Edge to edge before Android 15 too: there the system resized the window for the
        // keyboard itself (adjustResize), and its surface with it.
        WindowCompat.setDecorFitsSystemWindows(getWindow(), false);
        View content = findViewById(android.R.id.content);
        ViewCompat.setOnApplyWindowInsetsListener(content, (view, insets) -> {
            Insets clear = insets.getInsets(WindowInsetsCompat.Type.systemBars()
                    | WindowInsetsCompat.Type.displayCutout());
            view.setPadding(clear.left, clear.top, clear.right, clear.bottom);
            strips.setLayerHeight(1, clear.bottom);
            // Its layers are laid out anew only as its bounds change.
            Rect bounds = strips.copyBounds();
            strips.setBounds(0, 0, 0, 0);
            strips.setBounds(bounds);
            // The keyboard's inset is from the screen's bottom, the gesture bar under it
            // included, which the padding already keeps clear.
            int ime = insets.getInsets(WindowInsetsCompat.Type.ime()).bottom;
            int covered = Math.max(0, ime - clear.bottom);
            if (covered != keyboardPx) {
                keyboardPx = covered;
                try {
                    keyboardHeight(covered / getResources().getDisplayMetrics().density);
                } catch (UnsatisfiedLinkError e) {
                    Log.w(TAG, "keyboard height before the window's library", e);
                }
            }
            return insets;
        });
        // Until the window starts and tells its colour.
        paintBars(isNight(), getColor(R.color.surface_dizzy));
    }

    /** The keyboard's height last told to the window, in pixels. */
    private int keyboardPx;

    /**
     * How much of the window's bottom the keyboard covers, in dp, 0 once it is gone, for the
     * window (the app library's Java_io_github_neur0nz_dizzyspell_MainActivity_keyboardHeight).
     */
    private static native void keyboardHeight(float dp);

    /** Whether the system is in its dark theme. */
    public boolean isNight() {
        int night = getResources().getConfiguration().uiMode & Configuration.UI_MODE_NIGHT_MASK;
        return night == Configuration.UI_MODE_NIGHT_YES;
    }

    /** The window's theme changed: `surface` is its surface colour, as ARGB. */
    public void setDark(boolean dark, int surface) {
        runOnUiThread(() -> paintBars(dark, surface));
    }

    /**
     * The theme chosen in the window's Settings: 0 light, 1 dark, -1 the system's. The system
     * keeps it for the app and starts it so: the start screen shows before any code here runs,
     * and in a light system it was a flash of white before a dark window. Before Android 12 an
     * app cannot say it, and the start screen follows the system. `ground` names the look whose
     * colour is behind it (the styles in values/themes.xml), which the system keeps as well.
     */
    public void chooseTheme(int choice, String ground) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) {
            return;
        }
        int mode = choice < 0 ? UiModeManager.MODE_NIGHT_AUTO
                : choice == 0 ? UiModeManager.MODE_NIGHT_NO : UiModeManager.MODE_NIGHT_YES;
        // 0, the activity's own theme, where there is none by that name.
        int style = getResources().getIdentifier(
                "Theme.DizzySpell." + ground, "style", getPackageName());
        runOnUiThread(() -> {
            getSystemService(UiModeManager.class).setApplicationNightMode(mode);
            getSplashScreen().setSplashScreenTheme(style);
        });
    }

    /**
     * What the system says of the look of apps, as the window reads it (`System::parse` in
     * crates/appcore/src/themes.rs): the accent colour it took from the wallpaper (Android 12)
     * and whether its contrast is raised (Android 14), such as "1850b8,contrast". Once is
     * enough: when either changes, the system starts the activity anew.
     */
    public String systemLook() {
        String look = "";
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            int accent = getColor(android.R.color.system_accent1_600);
            look = String.format(Locale.ROOT, "%06x", accent & 0xffffff);
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE
                && getSystemService(UiModeManager.class).getContrast() >= 0.5f) {
            look += ",contrast";
        }
        return look;
    }

    /** Whether the keyboard, asked for before the window had the focus, waits for it. */
    private boolean keyboardWaits;

    /**
     * The window asked for the keyboard. The system shows it only for the window with the focus,
     * and drops the ask otherwise: a start by the tile or the Search shortcut asks before its
     * first frame, and the focus comes after that ({@link #holdUntilDrawn}).
     */
    public void keyboardAsked() {
        runOnUiThread(() -> keyboardWaits = !hasWindowFocus());
    }

    @Override
    public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        if (focused && keyboardWaits) {
            keyboardWaits = false;
            // Once the system has taken note of the focus, which it does after this call.
            getWindow().getDecorView().post(MainActivity::showKeyboard);
        }
    }

    /** Ask for the keyboard again (crates/android, `show_keyboard`). */
    private static native void showKeyboard();

    /** Whether the window has drawn nothing yet on the surface it has, or has none. */
    private volatile boolean blank = true;
    /** Whether {@link #holdUntilDrawn} holds the activity's first draw; on the main thread. */
    private boolean holding;
    /** The longest that draw is held, in ms, should the window not start. */
    private static final long LONGEST_HOLD = 3000;
    /** When it ends at the latest, by SystemClock.uptimeMillis. */
    private long holdEnds;

    /** The window's first frame is on its surface; from the window's own thread. */
    public void drawn() {
        blank = false;
    }

    /**
     * Keep what the system shows as the app opens (its start screen, or a picture of the app as
     * it was left) until the window has drawn. The system takes it away once the activity's
     * views have drawn, which they do long before the window's first frame, and the surface was
     * bare in between. Holding the views' draw does not hold the surface: it is made, and the
     * window draws on it, meanwhile.
     */
    private void holdUntilDrawn() {
        if (!blank) {
            return;
        }
        holdEnds = SystemClock.uptimeMillis() + LONGEST_HOLD;
        if (holding) {
            return; // Left before the window drew, and back.
        }
        holding = true;
        View content = findViewById(android.R.id.content);
        content.getViewTreeObserver().addOnPreDrawListener(new ViewTreeObserver.OnPreDrawListener() {
            @Override
            public boolean onPreDraw() {
                // Asked again at the next frame as long as the answer is no.
                if (blank && SystemClock.uptimeMillis() < holdEnds) {
                    return false;
                }
                content.getViewTreeObserver().removeOnPreDrawListener(this);
                holding = false;
                return true;
            }
        });
    }

    @Override
    protected void onStart() {
        super.onStart();
        holdUntilDrawn();
    }

    @Override
    protected void onStop() {
        // Left before the keyboard came: it stays down on the way back.
        keyboardWaits = false;
        super.onStop();
    }

    @Override
    public void surfaceDestroyed(SurfaceHolder holder) {
        super.surfaceDestroyed(holder);
        blank = true;
    }

    /** What shows behind the system's bars and beside the cutout, and over it the lower strip. */
    private final ColorDrawable around = new ColorDrawable();
    private final ColorDrawable under = new ColorDrawable();
    private final LayerDrawable strips = new LayerDrawable(new Drawable[] {around, under});

    {
        strips.setLayerGravity(1, Gravity.BOTTOM);
    }

    /** The window's surface colour, how much a sheet dims it, and the sheet over the lower strip. */
    private int surface;
    private float dim;
    private int sheet;

    /**
     * A bottom sheet dims the window by `dim` (black, 0 to 1), and `sheet` is its colour, as
     * opaque as much of it shows: the bars' strips go with the window, and the sheet reaches the
     * screen's edge.
     */
    public void shade(float dim, int sheet) {
        runOnUiThread(() -> {
            this.dim = dim;
            this.sheet = sheet;
            paintStrips();
        });
    }

    private void paintStrips() {
        int dimmed = ColorUtils.blendARGB(surface, Color.BLACK, dim);
        around.setColor(dimmed);
        under.setColor(ColorUtils.compositeColors(sheet, dimmed));
    }

    /** Whether animations are on: not with "Remove animations", nor with their scale at 0. */
    public boolean animates() {
        return ValueAnimator.areAnimatorsEnabled();
    }

    /** Paint `surface` behind the system's bars, with icons to match. */
    private void paintBars(boolean dark, int surface) {
        this.surface = surface;
        paintStrips();
        if (getWindow().getDecorView().getBackground() != strips) {
            getWindow().getDecorView().setBackground(strips);
        }
        WindowInsetsControllerCompat bars =
                WindowCompat.getInsetsController(getWindow(), getWindow().getDecorView());
        bars.setAppearanceLightStatusBars(!dark);
        bars.setAppearanceLightNavigationBars(!dark);
    }

    /**
     * End the process with the activity. GameActivity's onDestroy waits for android_main to
     * return, and it never does: winit 0.30 does not pass the destroy on, so iced's event loop
     * keeps running and the system would kill the app as not responding. Nor could it start
     * again in this process: winit makes one event loop per process, and the Rust side keeps
     * this activity in statics. So whether the activity finishes (swiped away, or finish())
     * or the system recreates it (a configuration change the manifest does not list, "Don't
     * keep activities"), the process goes, and the next start, or the system's restart of a
     * recreated activity, runs the window fresh in a new process. This skips what the window
     * does when it quits (the index's last checkpoint), as Android's own killing of an app in
     * the background does, so on Android the window cannot count on that step anyway. Back
     * does not finish the activity (backToWindow, leave); should it, this ends it too.
     */
    @Override
    protected void onDestroy() {
        Log.i(TAG, (isFinishing() ? "finishing" : "recreated") + ": ending the process");
        Process.killProcess(Process.myPid());
        super.onDestroy();
    }

    /**
     * A text size in sp as dp, with the person's text size (Settings > Display > Font size):
     * the system's own conversion, which from Android 14 grows small text more than large.
     */
    public float textDp(float sp) {
        DisplayMetrics m = getResources().getDisplayMetrics();
        return TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, sp, m) / m.density;
    }

    /** Whether the app could read every file when it started (see onResume). */
    private boolean filesAtStart;
    private static final int READ_FILES = 0x200;

    /** Whether the app may read the person's files, for the window. */
    public boolean hasFiles() {
        return Storage.allowed(this);
    }

    /**
     * Ask for access to the files, when the person taps Allow access in the window: the
     * system's page for it (Android 11 on), or the permission dialog. Not on its own at start:
     * landing on a system page before the app said why lost people.
     */
    public void askForFiles() {
        runOnUiThread(() -> {
            if (hasFiles()) {
                return;
            }
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
                requestPermissions(
                        new String[] {android.Manifest.permission.READ_EXTERNAL_STORAGE},
                        READ_FILES);
                return;
            }
            try {
                startActivity(new Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION,
                        Uri.parse("package:" + getPackageName())));
            } catch (ActivityNotFoundException e) {
                startActivity(new Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION));
            }
        });
    }

    @Override
    protected void onResume() {
        super.onResume();
        startAgainOnceFilesAllowed();
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(code, permissions, results);
        if (code == READ_FILES) {
            startAgainOnceFilesAllowed();
        }
    }

    /**
     * Access was just allowed: start the app again, so that it indexes the files it could not
     * see. The run without access kept its (next to empty) index in memory only
     * (crates/android, DIZZY_NO_SAVE), so the new run walks them all; nothing else is lost.
     */
    private void startAgainOnceFilesAllowed() {
        if (filesAtStart || !hasFiles()) {
            return;
        }
        Log.i(TAG, "files access allowed: starting again to index them");
        Intent launch = getPackageManager().getLaunchIntentForPackage(getPackageName());
        if (launch == null || launch.getComponent() == null) {
            return;
        }
        startActivity(Intent.makeRestartActivityTask(launch.getComponent()));
        Runtime.getRuntime().exit(0);
    }

    /**
     * Open `path`: a file with the app that opens its type (the system asks which when there
     * are several and none is the default), a folder in the Files app.
     */
    public String openPath(String path) {
        File file = new File(path);
        if (!file.exists()) {
            return path + " no longer exists";
        }
        if (file.isDirectory()) {
            return openFolder(file);
        }
        String type = Storage.mimeOf(path, ANY);
        return start(() -> {
            Intent view = new Intent(Intent.ACTION_VIEW)
                    .setDataAndType(Storage.link(this, file), type)
                    .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION
                            | Intent.FLAG_ACTIVITY_NEW_TASK);
            // A file of no known type goes to every app that shows anything, this one too.
            return type.equals(ANY) ? others(view) : view;
        }, "No app on this phone opens " + type + " files");
    }

    /** Open the file `path` with an app the person picks now, even when a default is set. */
    public String openWith(String path) {
        String type = Storage.mimeOf(path, ANY);
        return start(() -> {
            Intent view = new Intent(Intent.ACTION_VIEW)
                    .setDataAndType(Storage.link(this, new File(path)), type)
                    .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
            return Intent.createChooser(view, "Open with")
                    .putExtra(Intent.EXTRA_EXCLUDE_COMPONENTS, new ComponentName[] {askName()})
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        }, "No app on this phone opens " + type + " files");
    }

    /** Offer the file `path` to another app through the share sheet. */
    public String sharePath(String path) {
        return start(() -> {
            File file = new File(path);
            Uri uri = Storage.link(this, file);
            Intent send = new Intent(Intent.ACTION_SEND)
                    .setType(Storage.mimeOf(path, ANY))
                    .putExtra(Intent.EXTRA_STREAM, uri)
                    .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
            // The link's read grant goes with its clip, to the app chosen in the sheet.
            // (setClipData returns void, so it cannot be chained.)
            send.setClipData(ClipData.newRawUri(file.getName(), uri));
            return Intent.createChooser(send, null).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        }, "No app on this phone takes shared files");
    }

    /** The buzz a long press gives when it opens an item's menu. */
    public void haptic() {
        runOnUiThread(() -> getWindow().getDecorView()
                .performHapticFeedback(HapticFeedbackConstants.LONG_PRESS));
    }

    /**
     * The phone's icon for a folder or a file type, {@code dp} square, as pixels (see
     * {@link TypeIcons#ofType}). Called from the window's icon thread; touches no view.
     */
    public int[] typeIcon(String ext, boolean dir, float dp) {
        return TypeIcons.ofType(this, ext, dir, px(dp));
    }

    /** An app package's own icon, {@code dp} square, as pixels (see {@link TypeIcons}). */
    public int[] packageIcon(String path, float dp) {
        return TypeIcons.ofPackage(this, path, px(dp));
    }

    private int px(float dp) {
        return Math.round(dp * getResources().getDisplayMetrics().density);
    }

    /** Show the folder that holds `path` in the Files app. */
    public String revealPath(String path) {
        File file = new File(path);
        File parent = file.getParentFile();
        return openFolder(parent == null ? file : parent);
    }

    /** Open a web or mail link. */
    public String openLink(String url) {
        return start(() -> new Intent(Intent.ACTION_VIEW, Uri.parse(url))
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK), "No app on this phone opens " + url);
    }

    /**
     * Show `dir` in the system's Files app, as the document of the shared-storage provider it
     * is: file managers do not take a folder as a FileProvider link, and the Files app takes
     * only its own providers' folders.
     */
    private String openFolder(File dir) {
        String id = Storage.idOf(Storage.canonical(dir), Storage.primary());
        if (id == null) {
            return dir.getPath() + " is not in the phone's storage, which is all Files shows";
        }
        Uri uri = DocumentsContract.buildDocumentUri(Storage.PROVIDER, id);
        Intent view = new Intent(Intent.ACTION_VIEW)
                .setDataAndType(uri, DocumentsContract.Document.MIME_TYPE_DIR)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        return start(() -> others(view), "No app on this phone shows folders");
    }

    private ComponentName askName() {
        return new ComponentName(this, AskActivity.class);
    }

    /**
     * `view` for the other apps that take it. This app takes folders itself
     * ({@link AskActivity}), and must not be offered, or start, when it sends one away. The
     * person's default app or the only other one opens at once; between several they choose.
     */
    private Intent others(Intent view) {
        PackageManager pm = getPackageManager();
        ResolveInfo best = pm.resolveActivity(view, PackageManager.MATCH_DEFAULT_ONLY);
        ActivityInfo only = null;
        int count = 0;
        for (ResolveInfo r : pm.queryIntentActivities(view, PackageManager.MATCH_DEFAULT_ONLY)) {
            ActivityInfo a = r.activityInfo;
            if (a.packageName.equals(getPackageName())) {
                continue;
            }
            if (best != null && a.packageName.equals(best.activityInfo.packageName)
                    && a.name.equals(best.activityInfo.name)) {
                return view;
            }
            only = a;
            count++;
        }
        if (count == 1) {
            return new Intent(view).setClassName(only.packageName, only.name);
        }
        return Intent.createChooser(view, null)
                .putExtra(Intent.EXTRA_EXCLUDE_COMPONENTS, new ComponentName[] {askName()})
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK
                        | Intent.FLAG_GRANT_READ_URI_PERMISSION);
    }

    /**
     * Give the file `path` to the app whose request `id` the window chooses for, and go back
     * to that app: null once done, else why it does not get the file.
     */
    public String choosePath(int id, String path) {
        return onMain(() -> {
            PickActivity pick = PickActivity.waiting(id);
            if (pick == null) {
                return "The app that asked for a file no longer waits for it";
            }
            String trouble = pick.answer(new File(path));
            if (trouble == null) {
                moveTaskToBack(true);
            }
            return trouble;
        });
    }

    /** Go back to the app whose request `id` the window chooses for, with no file. */
    public void giveUp(int id) {
        runOnUiThread(() -> {
            PickActivity pick = PickActivity.waiting(id);
            if (pick != null) {
                pick.finish();
            }
            moveTaskToBack(true);
        });
    }

    /**
     * Start the intent `make` answers with on the main thread and wait for it: null once it
     * started, else `none` when no app takes it, or what went wrong.
     */
    private String start(Callable<Intent> make, String none) {
        Intent intent;
        try {
            intent = make.call();
        } catch (Exception e) {
            return String.valueOf(e.getMessage());
        }
        return onMain(() -> {
            try {
                startActivity(intent);
                return null;
            } catch (ActivityNotFoundException e) {
                return none;
            } catch (RuntimeException e) {
                return String.valueOf(e.getMessage());
            }
        });
    }

    /**
     * Do `work` on the main thread and wait for its answer. Rust calls in from its own
     * threads, never from android_main's (which the main thread may be waiting for) or the
     * main thread.
     */
    private String onMain(Callable<String> work) {
        FutureTask<String> started = new FutureTask<>(work);
        if (Looper.myLooper() == Looper.getMainLooper()) {
            started.run();
        } else {
            runOnUiThread(started);
        }
        try {
            return started.get(10, TimeUnit.SECONDS);
        } catch (TimeoutException e) {
            // The main thread is busy for that long only while the activity changes state;
            // the work stays queued and runs after.
            return null;
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            return "Interrupted";
        } catch (ExecutionException e) {
            return String.valueOf(e.getCause());
        }
    }

    /**
     * Ask for a folder with the system's picker and wait for the answer: the folder's path in
     * shared storage, or null when the person cancels or picks a folder elsewhere (a cloud
     * drive). Called off the main thread. A call while an earlier pick still waits answers
     * that one null: its picker's answer was lost, since the picker covers the window that
     * asks.
     */
    public String pickFolder(String title) {
        Pick pick;
        synchronized (picking) {
            if (pending != null) {
                pending.done.countDown();
            }
            picks = (picks + 1) & 0xff;
            pick = new Pick(PICK_FOLDER + picks);
            pending = pick;
        }
        runOnUiThread(() -> {
            try {
                startActivityForResult(new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE), pick.code);
            } catch (RuntimeException e) {
                Log.e(TAG, "folder picker", e);
                answer(pick.code, null);
            }
        });
        try {
            pick.done.await();
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            return null;
        }
        return pick.path;
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode < PICK_FOLDER || requestCode > PICK_FOLDER + 0xff) {
            return;
        }
        String path = null;
        try {
            if (resultCode == RESULT_OK && data != null) {
                path = pathOf(data.getData());
            }
        } catch (RuntimeException e) {
            Log.e(TAG, "folder picker's answer", e);
        } finally {
            answer(requestCode, path);
        }
    }

    /** Hand `path` to the pick with request code `code`, if it still waits. */
    private void answer(int code, String path) {
        synchronized (picking) {
            if (pending == null || pending.code != code) {
                return;
            }
            pending.path = path;
            pending.done.countDown();
            pending = null;
        }
    }

    /** The path of a folder the picker gave; null for one of another provider, which has none. */
    private static String pathOf(Uri tree) {
        if (tree == null || !Storage.PROVIDER.equals(tree.getAuthority())) {
            return null;
        }
        return Storage.pathOf(DocumentsContract.getTreeDocumentId(tree), Storage.primary());
    }
}
