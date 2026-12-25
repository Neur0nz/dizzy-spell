package io.github.neur0nz.dizzyspell;

import android.content.Context;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.os.CancellationSignal;
import android.os.ParcelFileDescriptor;
import android.provider.DocumentsContract.Document;
import android.provider.DocumentsContract.Root;
import android.provider.DocumentsProvider;
import android.util.Log;

import java.io.File;
import java.io.FileNotFoundException;

/**
 * Dizzy Spell in the system's file picker: a root named after the app whose search box is
 * answered by the index (Headless.search), so a file can be found by name from any app's Open
 * dialog. Browsing the root lists shared storage as it is on disk.
 *
 * A document's id is its canonical path. Only files under /storage are served, never the app's
 * own folders, and only for reading: the picker grants the calling app access to the one file
 * the person chose. The root takes no folder picks (no FLAG_SUPPORTS_IS_CHILD): a tree grant
 * on it would hand any app this app's access to all of shared storage, Download and
 * Android/data included, which the system's own storage provider refuses.
 */
public final class SearchProvider extends DocumentsProvider {
    private static final String TAG = "dizzy-spell";
    private static final String ROOT = "dizzy-spell";
    /** The matches one search shows: more than anyone scrolls through in a picker. */
    private static final int MOST = 200;

    private static final String[] ROOT_COLUMNS = {
        Root.COLUMN_ROOT_ID, Root.COLUMN_FLAGS, Root.COLUMN_TITLE, Root.COLUMN_SUMMARY,
        Root.COLUMN_DOCUMENT_ID, Root.COLUMN_ICON,
    };
    private static final String[] DOCUMENT_COLUMNS = {
        Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE,
        Document.COLUMN_SIZE, Document.COLUMN_LAST_MODIFIED, Document.COLUMN_FLAGS,
        Document.COLUMN_SUMMARY,
    };

    @Override
    public boolean onCreate() {
        // The library loads on the first search, not with the process: a process started for
        // something else should not pay for it.
        return true;
    }

    /** Whether the app may read shared storage, as the index needs. */
    private boolean hasFiles() {
        Context context = getContext();
        return context != null && Storage.allowed(context);
    }

    @Override
    public Cursor queryRoots(String[] projection) {
        MatrixCursor out = new MatrixCursor(projection != null ? projection : ROOT_COLUMNS);
        // Without access there is no index and nothing could be opened: no root at all.
        if (!hasFiles()) {
            return out;
        }
        out.newRow()
            .add(Root.COLUMN_ROOT_ID, ROOT)
            .add(Root.COLUMN_FLAGS,
                Root.FLAG_SUPPORTS_SEARCH | Root.FLAG_LOCAL_ONLY)
            .add(Root.COLUMN_TITLE, "Dizzy Spell")
            .add(Root.COLUMN_SUMMARY, "Search every file")
            .add(Root.COLUMN_DOCUMENT_ID, Storage.primary())
            .add(Root.COLUMN_ICON, R.mipmap.ic_launcher);
        return out;
    }

    @Override
    public Cursor queryDocument(String documentId, String[] projection)
            throws FileNotFoundException {
        MatrixCursor out = new MatrixCursor(columns(projection));
        File f = file(documentId);
        if (!f.exists()) {
            throw new FileNotFoundException(documentId);
        }
        add(out, f, false);
        return out;
    }

    @Override
    public Cursor queryChildDocuments(String parentDocumentId, String[] projection,
            String sortOrder) throws FileNotFoundException {
        MatrixCursor out = new MatrixCursor(columns(projection));
        File[] children = file(parentDocumentId).listFiles();
        if (children != null) {
            for (File c : children) {
                add(out, c, false);
            }
        }
        return out;
    }

    @Override
    public Cursor querySearchDocuments(String rootId, String query, String[] projection)
            throws FileNotFoundException {
        MatrixCursor out = new MatrixCursor(columns(projection));
        if (!ROOT.equals(rootId) || query == null || query.trim().isEmpty() || !hasFiles()) {
            return out;
        }
        Headless.ready(getContext());
        String[] paths;
        try {
            paths = Headless.search(query, MOST);
        } catch (RuntimeException e) {
            Log.e(TAG, "picker search", e);
            return out;
        }
        for (String p : paths) {
            File f = Storage.real(p);
            // The index may be behind the disk: a file deleted since is left out.
            if (f != null && f.exists()) {
                add(out, f, true);
            }
        }
        return out;
    }

    @Override
    public ParcelFileDescriptor openDocument(String documentId, String mode,
            CancellationSignal signal) throws FileNotFoundException {
        if (!"r".equals(mode)) {
            throw new FileNotFoundException("Dizzy Spell opens files for reading only");
        }
        File f = file(documentId);
        if (f.isDirectory()) {
            throw new FileNotFoundException(documentId + " is a folder");
        }
        return ParcelFileDescriptor.open(f, ParcelFileDescriptor.MODE_READ_ONLY);
    }

    /**
     * The file a document id names, with links and ".." resolved, refused unless it is under
     * /storage: never the app's private folders, which this process may read. The resolved
     * file is the one opened, so what was checked is what is served.
     */
    private static File file(String documentId) throws FileNotFoundException {
        File real = Storage.real(documentId);
        if (real == null) {
            throw new FileNotFoundException(documentId);
        }
        return real;
    }

    private static String[] columns(String[] projection) {
        return projection != null ? projection : DOCUMENT_COLUMNS;
    }

    /**
     * One row for {@code f}. A search's rows say which folder each is in, since two files of
     * one name are otherwise alike in the picker.
     */
    private static void add(MatrixCursor out, File f, boolean withFolder) {
        boolean dir = f.isDirectory();
        String name = f.getName();
        MatrixCursor.RowBuilder row = out.newRow()
            .add(Document.COLUMN_DOCUMENT_ID, f.getAbsolutePath())
            .add(Document.COLUMN_DISPLAY_NAME, name)
            .add(Document.COLUMN_MIME_TYPE, dir ? Document.MIME_TYPE_DIR
                : Storage.mimeOf(name, "application/octet-stream"))
            .add(Document.COLUMN_SIZE, dir ? null : f.length())
            .add(Document.COLUMN_LAST_MODIFIED, f.lastModified())
            .add(Document.COLUMN_FLAGS, 0);
        if (withFolder) {
            row.add(Document.COLUMN_SUMMARY, shown(f.getParentFile()));
        }
    }

    /** A folder as a person knows it: below shared storage, without its path there. */
    private static String shown(File folder) {
        if (folder == null) {
            return "";
        }
        String root = Storage.primary();
        String p = folder.getAbsolutePath();
        if (p.equals(root)) {
            return "Internal storage";
        }
        if (p.startsWith(root + "/")) {
            return p.substring(root.length() + 1);
        }
        return p;
    }
}
