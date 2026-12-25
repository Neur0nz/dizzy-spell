package io.github.neur0nz.dizzyspell;

import android.app.Activity;
import android.content.ClipData;
import android.content.ClipDescription;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.net.Uri;
import android.os.Bundle;
import android.util.Log;

import java.io.File;
import java.io.FileNotFoundException;
import java.util.ArrayList;
import java.util.List;

/**
 * Dizzy Spell as a file chooser: takes another app's request for a file (ACTION_GET_CONTENT,
 * what an attach button sends) and answers it with the file chosen in the window.
 *
 * <p>The window runs in {@link MainActivity} alone, in a task of its own, and an activity in
 * another task cannot give an app its result. So this one, which shows nothing, stays in the
 * asking app's task to hold the request, and brings the window forward to choose
 * ({@link MainActivity#PICK}). The window answers through {@link #answer}, or the person
 * comes back here without choosing, which cancels the request.
 */
public class PickActivity extends Activity {
    private static final String TAG = "dizzy-spell";
    private static final String LEFT = "left";

    /** The request the window chooses a file for: the last one made. Main thread only. */
    private static PickActivity waiting;
    private static int picks;

    int id;
    /** The asking app's name, or null where the system does not tell it. */
    String app;
    /** The types it takes; empty for any. */
    final List<String> types = new ArrayList<>();
    /** The window came up over this: resumed again, the person came back with no file. */
    private boolean left;

    /** The request `id`, while it waits. */
    static PickActivity waiting(int id) {
        return waiting != null && waiting.id == id ? waiting : null;
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setResult(RESULT_CANCELED);
        if (savedInstanceState != null) {
            // Made again on the way back to it (the process ended while the window was up):
            // the window no longer knows of the request, and onResume cancels it.
            left = savedInstanceState.getBoolean(LEFT, true);
            return;
        }
        id = ++picks;
        waiting = this;
        app = nameOf(getCallingPackage());
        String[] several = getIntent().getStringArrayExtra(Intent.EXTRA_MIME_TYPES);
        if (several != null && several.length > 0) {
            for (String type : several) {
                if (type != null) {
                    types.add(type);
                }
            }
        } else if (getIntent().getType() != null) {
            types.add(getIntent().getType());
        }
        startActivity(new Intent(this, MainActivity.class)
                .setAction(MainActivity.PICK)
                .putExtra(MainActivity.PICK_ID, id)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
    }

    @Override
    protected void onSaveInstanceState(Bundle out) {
        super.onSaveInstanceState(out);
        out.putBoolean(LEFT, left);
    }

    @Override
    protected void onPause() {
        left = true;
        super.onPause();
    }

    @Override
    protected void onResume() {
        super.onResume();
        // Side by side with the window, this is resumed while the person still chooses.
        if (left && !isInMultiWindowMode()) {
            finish();
        }
    }

    @Override
    protected void onDestroy() {
        if (waiting == this) {
            waiting = null;
        }
        if (id != 0) {
            MainActivity.pickOver(id);
        }
        super.onDestroy();
    }

    /**
     * Give the asking app `file`: null once it has it, else why it does not. The app gets a
     * link to this one file, to read.
     */
    String answer(File file) {
        String type = Storage.mimeOf(file.getName(), "application/octet-stream");
        if (!takes(type)) {
            return (app == null ? "The app that asked" : app)
                    + " does not take this kind of file";
        }
        Uri uri;
        try {
            uri = Storage.link(this, file);
        } catch (FileNotFoundException | IllegalArgumentException e) {
            return String.valueOf(e.getMessage());
        }
        Intent result = new Intent()
                .setDataAndType(uri, type)
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
        // Apps that allow several files read them from the clip.
        result.setClipData(new ClipData(file.getName(), new String[] {type},
                new ClipData.Item(uri)));
        setResult(RESULT_OK, result);
        finish();
        return null;
    }

    private boolean takes(String type) {
        if (types.isEmpty()) {
            return true;
        }
        for (String wanted : types) {
            if (ClipDescription.compareMimeTypes(type, wanted)) {
                return true;
            }
        }
        return false;
    }

    private String nameOf(String caller) {
        if (caller == null) {
            return null;
        }
        try {
            PackageManager pm = getPackageManager();
            return pm.getApplicationLabel(pm.getApplicationInfo(caller, 0)).toString();
        } catch (PackageManager.NameNotFoundException e) {
            Log.i(TAG, "no name for the app that asks for a file");
            return null;
        }
    }
}
