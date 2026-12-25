package io.github.neur0nz.dizzyspell;

import android.content.ContentResolver;
import android.content.Context;
import android.database.ContentObserver;
import android.database.Cursor;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.storage.StorageManager;
import android.os.storage.StorageVolume;
import android.provider.MediaStore;
import android.util.Log;

import java.io.File;

/**
 * MediaStore for the index's catch-up (crates/android/src/media.rs, crates/ingest/src/media.rs):
 * where the change counter stands, which rows changed since a counter, how many rows each
 * folder holds, and an observer that tells Rust when anything changed. Rust calls these from
 * its own threads; each answers with null (or -1) when the query failed, and Rust then walks.
 *
 * Pages: a reply holds at most {@link #PAGE} rows, so no call holds more than that in Java's
 * memory or as JNI references. Text replies are fields each ended by a NUL.
 */
public final class MediaChanges {
    private static final String TAG = "dizzy-spell";
    /** MTP's format for a folder (MtpConstants.FORMAT_ASSOCIATION). */
    private static final int ASSOCIATION = 0x3001;
    /** MediaStore's MTP format column. FileColumns.FORMAT names it but is hidden from the SDK. */
    private static final String FORMAT = "format";
    private static final int PAGE = 2000;
    /** Census pages carry one number per row, so they can be larger. */
    private static final int CENSUS_PAGE = 20000;
    private static final int API_R = 30;

    private static final Object observing = new Object();
    private static ContentObserver observer;

    private MediaChanges() {}

    /** Wakes the Rust side: something in MediaStore changed. */
    static native void nativeChanged();

    /** The MediaStore volume holding {@code path} ("external_primary"), or null. */
    public static String volumeOf(Context c, String path) {
        if (Build.VERSION.SDK_INT < API_R) {
            return null;
        }
        try {
            StorageManager sm = c.getSystemService(StorageManager.class);
            StorageVolume v = sm == null ? null : sm.getStorageVolume(new File(path));
            return v == null ? null : v.getMediaStoreVolumeName();
        } catch (RuntimeException e) {
            Log.w(TAG, "MediaStore volume of " + path, e);
            return null;
        }
    }

    /** {@code MediaStore.getVersion} of the volume: another one means the database was made again. */
    public static String version(Context c, String volume) {
        try {
            return MediaStore.getVersion(c, volume);
        } catch (RuntimeException e) {
            Log.w(TAG, "MediaStore version", e);
            return null;
        }
    }

    /** {@code MediaStore.getGeneration} of the volume, or -1. */
    public static long generation(Context c, String volume) {
        if (Build.VERSION.SDK_INT < API_R) {
            return -1;
        }
        try {
            return MediaStore.getGeneration(c, volume);
        } catch (RuntimeException e) {
            Log.w(TAG, "MediaStore generation", e);
            return -1;
        }
    }

    /** A query of the volume's files, trashed and pending ones included: they are files too. */
    private static Bundle args(String selection, String[] selectionArgs, int limit) {
        Bundle q = new Bundle();
        q.putString(ContentResolver.QUERY_ARG_SQL_SELECTION, selection);
        q.putStringArray(ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS, selectionArgs);
        q.putString(ContentResolver.QUERY_ARG_SQL_SORT_ORDER, MediaStore.Files.FileColumns._ID);
        if (limit > 0) {
            q.putInt(ContentResolver.QUERY_ARG_LIMIT, limit);
        }
        if (Build.VERSION.SDK_INT >= API_R) {
            q.putInt(MediaStore.QUERY_ARG_MATCH_PENDING, MediaStore.MATCH_INCLUDE);
            q.putInt(MediaStore.QUERY_ARG_MATCH_TRASHED, MediaStore.MATCH_INCLUDE);
        }
        return q;
    }

    private static Uri files(String volume) {
        return MediaStore.Files.getContentUri(volume);
    }

    /**
     * Rows whose GENERATION_MODIFIED is above {@code since} and whose id is above {@code after},
     * in id order, at most a page: "id\0kind\0path\0" each, kind "d" for a folder and "f" for
     * anything else. Empty when there are no more; null when the query failed.
     */
    public static String changed(Context c, String volume, long since, long after) {
        if (Build.VERSION.SDK_INT < API_R) {
            return null;
        }
        String[] projection = {
            MediaStore.Files.FileColumns._ID,
            MediaStore.Files.FileColumns.DATA,
            FORMAT,
        };
        Bundle q = args(
                MediaStore.Files.FileColumns.GENERATION_MODIFIED + ">? AND "
                        + MediaStore.Files.FileColumns._ID + ">?",
                new String[] {Long.toString(since), Long.toString(after)},
                PAGE);
        try (Cursor cur = c.getContentResolver().query(files(volume), projection, q, null)) {
            if (cur == null) {
                return null;
            }
            StringBuilder out = new StringBuilder();
            while (cur.moveToNext()) {
                // A row with no path still moves the page on: an empty page means the end.
                String path = cur.getString(1);
                boolean dir = !cur.isNull(2) && cur.getInt(2) == ASSOCIATION;
                out.append(cur.getLong(0)).append('\0')
                        .append(dir ? 'd' : 'f').append('\0')
                        .append(path == null ? "" : path).append('\0');
            }
            return out.toString();
        } catch (RuntimeException e) {
            Log.w(TAG, "MediaStore changed rows", e);
            return null;
        }
    }

    /**
     * A page of the census: the last row id read, then the PARENT of each row with an id above
     * {@code after}, in id order. Just the last id ({@code after}) when there are no more; null
     * when the query failed.
     */
    public static long[] census(Context c, String volume, long after) {
        String[] projection = {
            MediaStore.Files.FileColumns._ID,
            MediaStore.Files.FileColumns.PARENT,
        };
        Bundle q = args(MediaStore.Files.FileColumns._ID + ">?",
                new String[] {Long.toString(after)}, CENSUS_PAGE);
        try (Cursor cur = c.getContentResolver().query(files(volume), projection, q, null)) {
            if (cur == null) {
                return null;
            }
            long[] out = new long[cur.getCount() + 1];
            long last = after;
            int n = 1;
            while (cur.moveToNext() && n < out.length) {
                last = cur.getLong(0);
                out[n++] = cur.isNull(1) ? 0 : cur.getLong(1);
            }
            out[0] = last;
            return n == out.length ? out : java.util.Arrays.copyOf(out, n);
        } catch (RuntimeException e) {
            Log.w(TAG, "MediaStore census", e);
            return null;
        }
    }

    /** The paths of the rows {@code ids}: "id\0path\0" for each still there. Null on failure. */
    public static String folders(Context c, String volume, long[] ids) {
        if (ids.length == 0) {
            return "";
        }
        StringBuilder in = new StringBuilder(MediaStore.Files.FileColumns._ID + " IN (");
        String[] args = new String[ids.length];
        for (int i = 0; i < ids.length; i++) {
            in.append(i == 0 ? "?" : ",?");
            args[i] = Long.toString(ids[i]);
        }
        in.append(')');
        String[] projection = {
            MediaStore.Files.FileColumns._ID,
            MediaStore.Files.FileColumns.DATA,
        };
        try (Cursor cur = c.getContentResolver()
                .query(files(volume), projection, args(in.toString(), args, 0), null)) {
            if (cur == null) {
                return null;
            }
            StringBuilder out = new StringBuilder();
            while (cur.moveToNext()) {
                String path = cur.getString(1);
                if (path != null) {
                    out.append(cur.getLong(0)).append('\0').append(path).append('\0');
                }
            }
            return out.toString();
        } catch (RuntimeException e) {
            Log.w(TAG, "MediaStore folders", e);
            return null;
        }
    }

    /**
     * The folder rows with an id above {@code after}, in id order, at most a page: "id\0path\0"
     * each (an empty path for a row without one). Empty when there are no more; null when the
     * query failed.
     */
    public static String allFolders(Context c, String volume, long after) {
        String[] projection = {
            MediaStore.Files.FileColumns._ID,
            MediaStore.Files.FileColumns.DATA,
        };
        Bundle q = args(FORMAT + "=? AND "
                        + MediaStore.Files.FileColumns._ID + ">?",
                new String[] {Integer.toString(ASSOCIATION), Long.toString(after)}, PAGE);
        try (Cursor cur = c.getContentResolver().query(files(volume), projection, q, null)) {
            if (cur == null) {
                return null;
            }
            StringBuilder out = new StringBuilder();
            while (cur.moveToNext()) {
                String path = cur.getString(1);
                out.append(cur.getLong(0)).append('\0')
                        .append(path == null ? "" : path).append('\0');
            }
            return out.toString();
        } catch (RuntimeException e) {
            Log.w(TAG, "MediaStore folders", e);
            return null;
        }
    }

    /**
     * Tell Rust ({@link #nativeChanged}) whenever MediaStore's files change, on a thread of its
     * own. Once per process; true when the observer is in place.
     */
    public static boolean observe(Context c) {
        synchronized (observing) {
            if (observer != null) {
                return true;
            }
            try {
                HandlerThread t = new HandlerThread("dizzy-media");
                t.start();
                ContentObserver o = new ContentObserver(new Handler(t.getLooper())) {
                    @Override
                    public void onChange(boolean selfChange) {
                        nativeChanged();
                    }
                };
                c.getContentResolver().registerContentObserver(
                        MediaStore.Files.getContentUri("external"), true, o);
                observer = o;
                return true;
            } catch (RuntimeException e) {
                Log.w(TAG, "MediaStore observer", e);
                return false;
            }
        }
    }
}
