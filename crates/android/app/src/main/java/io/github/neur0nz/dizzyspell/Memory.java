package io.github.neur0nz.dizzyspell;

import android.app.ActivityManager;
import android.app.ApplicationExitInfo;
import android.content.ComponentCallbacks2;
import android.content.Context;
import android.content.res.Configuration;
import android.os.Build;
import android.util.Log;

import java.util.Date;
import java.util.List;

/**
 * The app's memory as Android sees it. When the window leaves the screen, the Rust side hands
 * the allocator's freed memory back (`trimMemory`, crates/android/src/lib.rs): from Android 14
 * the process is frozen 10 seconds later and can free nothing until it returns, and on Android
 * 17 what it holds counts against its memory limit. At start, logs why the last run ended, so
 * that a run killed for memory shows in logcat.
 */
final class Memory implements ComponentCallbacks2 {
    private static final String TAG = "dizzy-spell";

    /** Start: call from the activity's onCreate, once the library is loaded. */
    static void watch(Context context) {
        logLastExit(context);
        context.getApplicationContext().registerComponentCallbacks(new Memory());
    }

    @Override
    public void onTrimMemory(int level) {
        if (level < TRIM_MEMORY_UI_HIDDEN) {
            return;
        }
        try {
            trimMemory(level);
        } catch (UnsatisfiedLinkError e) {
            Log.w(TAG, "trim memory: " + e);
        }
    }

    @Override
    public void onConfigurationChanged(Configuration configuration) {
    }

    @Override
    public void onLowMemory() {
    }

    private static native void trimMemory(int level);

    private static void logLastExit(Context context) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
            return;
        }
        try {
            ActivityManager am = context.getSystemService(ActivityManager.class);
            List<ApplicationExitInfo> exits =
                    am.getHistoricalProcessExitReasons(context.getPackageName(), 0, 1);
            if (exits.isEmpty()) {
                return;
            }
            ApplicationExitInfo last = exits.get(0);
            Log.i(TAG, "the last run ended: " + reason(last.getReason())
                    + " (" + last.getDescription() + ") at " + new Date(last.getTimestamp())
                    + ", PSS " + last.getPss() + " kB, RSS " + last.getRss() + " kB");
        } catch (RuntimeException e) {
            Log.w(TAG, "last exit: " + e);
        }
    }

    /** ApplicationExitInfo's reasons by number, newer ones included (17 is API 37.2's). */
    private static String reason(int r) {
        switch (r) {
            case 1: return "exited by itself";
            case 2: return "killed by a signal";
            case 3: return "killed for low memory";
            case 4: return "crashed";
            case 5: return "crashed in native code";
            case 6: return "not responding";
            case 7: return "failed to start";
            case 8: return "a permission changed";
            case 9: return "used too much of a resource";
            case 10: return "stopped by the person";
            case 11: return "stopped by the person (force stop)";
            case 12: return "a process it depends on died";
            case 13: return "other";
            case 14: return "killed while frozen";
            case 15: return "the package changed";
            case 16: return "the app was updated";
            case 17: return "over its memory limit";
            default: return "reason " + r;
        }
    }
}
