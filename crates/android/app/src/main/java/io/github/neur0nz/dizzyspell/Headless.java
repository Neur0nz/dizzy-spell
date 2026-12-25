package io.github.neur0nz.dizzyspell;

import android.content.Context;

/**
 * The engine without the window (crates/android/src/headless.rs): what the picker's
 * provider and the catch-up job call, from any thread. Android may start the process for the provider alone, before or
 * without the activity, so the library is loaded here too (loading it twice is a no-op).
 */
final class Headless {
    static {
        System.loadLibrary("dizzy_android");
    }

    private static volatile boolean ready;

    private Headless() {}

    /** Point the engine at the app's folders, once per process; cheap after the first call. */
    static void ready(Context context) {
        if (ready) {
            return;
        }
        synchronized (Headless.class) {
            if (!ready) {
                init(context.getFilesDir().getAbsolutePath());
                ready = true;
            }
        }
    }

    private static native void init(String filesDir);

    /**
     * The paths of the first {@code limit} matches of {@code query} (Dizzy Spell's own query
     * syntax), from the window's index while it runs, else from the saved index. None when
     * nothing is saved yet or the query does not parse. Blocks while the save opens.
     */
    static native String[] search(String query, int limit);

    /**
     * Bring the saved index up to date from MediaStore's change counter, save it and let it
     * go; blocks until saved. Never walks: does nothing once the window has started in this
     * process, when nothing is saved yet, or when catching up would walk a folder tree whole
     * (the window's next start does that). Says what it did, for the log.
     */
    static native String catchUp(Context context);

    /** Stop a running catch-up: it saves what it applied and catchUp returns. Returns at once. */
    static native void stopJob();
}
