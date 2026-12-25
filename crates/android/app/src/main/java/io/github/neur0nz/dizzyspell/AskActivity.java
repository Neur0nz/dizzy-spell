package io.github.neur0nz.dizzyspell;

import android.app.Activity;
import android.app.DownloadManager;
import android.app.SearchManager;
import android.content.Intent;
import android.os.Bundle;
import android.widget.Toast;

import java.io.File;

/**
 * Takes a search from another app and hands it to {@link MainActivity}: text selected in any
 * app (the "Dizzy Spell" entry of its text selection menu, ACTION_PROCESS_TEXT), text shared
 * to the app (ACTION_SEND), a search from an assistant (ACTION_SEARCH), and the launcher
 * icon's shortcuts ({@link MainActivity#SEARCH}, res/xml/shortcuts.xml). Also a file's or
 * folder's place, from an app's "Show in folder" ({@link Place}). It shows nothing and
 * finishes at once.
 *
 * <p>Its own activity, not intent filters on MainActivity: these come through
 * startActivityForResult and into the asking app's task, where a second MainActivity would
 * start a second window in the one process, which cannot run (MainActivity.onDestroy). From
 * here MainActivity starts in its own task, or comes forward with the search. The shortcuts
 * come here because the system starts them with FLAG_ACTIVITY_CLEAR_TASK, which would end the
 * running window instead.
 */
public class AskActivity extends Activity {
    /** Words past this are not a search anyone typed: a shared article, say. */
    private static final int LONGEST = 200;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        if (isPlace(getIntent())) {
            File at = Place.of(getIntent(), getPackageName());
            if (at == null) {
                Toast.makeText(this, R.string.no_place, Toast.LENGTH_LONG).show();
            } else {
                startActivity(new Intent(this, MainActivity.class)
                        .setAction(MainActivity.SHOW)
                        .putExtra(MainActivity.PATH, at.getPath())
                        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
            }
            finish();
            return;
        }
        String query = queryOf(getIntent());
        if (query != null) {
            startActivity(MainActivity.searchIntent(this, query));
        }
        finish();
    }

    private static boolean isPlace(Intent intent) {
        String action = intent == null ? null : intent.getAction();
        return Intent.ACTION_VIEW.equals(action)
                || DownloadManager.ACTION_VIEW_DOWNLOADS.equals(action);
    }

    /** The words that `intent` asks to search for, made one line; null when it has none. */
    static String queryOf(Intent intent) {
        if (intent == null || intent.getAction() == null) {
            return null;
        }
        CharSequence text;
        switch (intent.getAction()) {
            case MainActivity.SEARCH: {
                // A shortcut's query, in the query line's own words: as it is.
                String query = intent.getStringExtra(MainActivity.QUERY);
                return query == null ? "" : query.trim();
            }
            case Intent.ACTION_PROCESS_TEXT:
                text = intent.getCharSequenceExtra(Intent.EXTRA_PROCESS_TEXT);
                break;
            case Intent.ACTION_SEND:
                text = intent.getCharSequenceExtra(Intent.EXTRA_TEXT);
                if (text == null) {
                    text = intent.getStringExtra(Intent.EXTRA_SUBJECT);
                }
                break;
            case Intent.ACTION_SEARCH:
            case "com.google.android.gms.actions.SEARCH_ACTION":
                text = intent.getStringExtra(SearchManager.QUERY);
                break;
            default:
                return null;
        }
        return text == null ? null : oneLine(text.toString());
    }

    /**
     * `text` as one line of the query: its first line that is not blank, spaces made single,
     * cut at {@link #LONGEST} characters (between words where it can).
     */
    static String oneLine(String text) {
        String line = "";
        // (String.isBlank and strip are from Android 13; the app runs from Android 8.)
        for (String l : text.split("\\r\\n|\\r|\\n")) {
            if (!l.trim().isEmpty()) {
                line = l;
                break;
            }
        }
        line = line.trim().replaceAll("\\s+", " ");
        if (line.length() > LONGEST) {
            int cut = line.lastIndexOf(' ', LONGEST);
            line = line.substring(0, cut > 0 ? cut : LONGEST);
        }
        return line;
    }
}
