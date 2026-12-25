package io.github.neur0nz.dizzyspell;

import android.app.job.JobInfo;
import android.app.job.JobParameters;
import android.app.job.JobScheduler;
import android.app.job.JobService;
import android.content.ComponentName;
import android.content.Context;
import android.os.Build;
import android.provider.MediaStore;
import android.util.Log;

/**
 * Keeps the saved index fresh while the app is closed: JobScheduler starts this when
 * MediaStore's files change (a content-URI trigger, batched), and it catches the save up from
 * MediaStore's change counter (Headless.catchUp) and ends, so no process stays resident and
 * the next open, and the picker's searches meanwhile, start from fresh results. It never
 * walks: when MediaStore cannot say what changed (a copy of a large tree, a new database), the
 * save stays as it was and the window's next start catches it up.
 *
 * A content-triggered job fires once and cannot be persisted across a reboot, so it is
 * scheduled again after each run and at every start of the app. Android 11 and later only:
 * before that MediaStore keeps no change counter, and a background walk of the whole of
 * shared storage costs too much.
 */
public final class CatchUpJob extends JobService {
    private static final String TAG = "dizzy-spell";
    private static final int ID = 0x5c;
    /** Changes are gathered this long after the last one before the job runs... */
    private static final long GATHER_MS = 30_000;
    /** ...and it runs at most this long after the first. */
    private static final long LATEST_MS = 10 * 60_000;

    private volatile Thread running;

    /** Ask to be started at the next change to shared storage; replaces any earlier ask. */
    static void schedule(Context context) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
            return;
        }
        JobScheduler js = context.getSystemService(JobScheduler.class);
        if (js == null) {
            return;
        }
        JobInfo job = new JobInfo.Builder(ID, new ComponentName(context, CatchUpJob.class))
            .addTriggerContentUri(new JobInfo.TriggerContentUri(
                MediaStore.Files.getContentUri("external"),
                JobInfo.TriggerContentUri.FLAG_NOTIFY_FOR_DESCENDANTS))
            .setTriggerContentUpdateDelay(GATHER_MS)
            .setTriggerContentMaxDelay(LATEST_MS)
            .setRequiresBatteryNotLow(true)
            .build();
        try {
            js.schedule(job);
        } catch (RuntimeException e) {
            Log.w(TAG, "catch-up job not scheduled", e);
        }
    }

    @Override
    public boolean onStartJob(JobParameters params) {
        // Without access there is nothing to catch up, and the job stays off until the app's
        // next start schedules it again (once access is granted, the app restarts).
        if (!Storage.allowed(this)) {
            return false;
        }
        Thread t = new Thread(() -> {
            try {
                Headless.ready(this);
                Log.i(TAG, "catch-up job: " + Headless.catchUp(this));
            } catch (RuntimeException e) {
                Log.e(TAG, "catch-up job", e);
            } finally {
                running = null;
                jobFinished(params, false);
                // After jobFinished: scheduling this job's id while it runs would stop it.
                schedule(this);
            }
        }, "dizzy-catch-up");
        running = t;
        t.start();
        return true;
    }

    @Override
    public boolean onStopJob(JobParameters params) {
        // The system wants its time back: stop at the next step, saving what was applied.
        // The thread schedules the job again once it ends, so no retry is asked for here.
        if (running != null) {
            Headless.stopJob();
        }
        return false;
    }
}
