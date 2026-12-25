package io.github.neur0nz.dizzyspell;

import android.app.DownloadManager;
import android.content.Intent;
import android.net.Uri;
import android.os.Environment;

import java.io.File;
import java.util.List;

/**
 * The file or folder that another app's intent points at (its "Show in folder"), as a path in
 * shared storage. Android has no one way to say it, so this reads the ones in use: a document
 * of the system's storage or downloads provider, a file link, and the path extra that file
 * managers take.
 */
final class Place {
    /** The system's provider of downloads, whose ids may be paths ("raw:/storage/..."). */
    private static final String DOWNLOADS = "com.android.providers.downloads.documents";
    /** The path beside a folder's link, a convention of file managers (OpenIntents). */
    private static final String ABSOLUTE_PATH = "org.openintents.extra.ABSOLUTE_PATH";

    private Place() {}

    /** Where `intent` points, or null when it names no file or folder there is. */
    static File of(Intent intent, String ownPackage) {
        if (DownloadManager.ACTION_VIEW_DOWNLOADS.equals(intent.getAction())) {
            return existing(downloads());
        }
        File at = existing(pathOf(intent.getData(), ownPackage));
        return at != null ? at : existing(intent.getStringExtra(ABSOLUTE_PATH));
    }

    private static String downloads() {
        return Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS)
                .getPath();
    }

    private static String pathOf(Uri uri, String ownPackage) {
        if (uri == null) {
            return null;
        }
        if ("file".equals(uri.getScheme())) {
            return uri.getPath();
        }
        String id = documentId(uri.getPathSegments());
        if (id == null || uri.getAuthority() == null) {
            return null;
        }
        if (uri.getAuthority().equals(ownPackage + ".search")) {
            return id;
        }
        switch (uri.getAuthority()) {
            case Storage.PROVIDER:
                return Storage.pathOf(id, Storage.primary());
            case DOWNLOADS:
                return id.startsWith("raw:") ? id.substring("raw:".length())
                        : id.equals("downloads") ? downloads() : null;
            default:
                return null;
        }
    }

    /**
     * The document a provider's link names: .../document/ID, .../tree/ID, or
     * .../tree/ID/document/ID, whose last is the one meant. (DocumentsContract asks the
     * package manager first, which hides other packages from the app.)
     */
    static String documentId(List<String> parts) {
        int n = parts.size();
        if (n != 2 && n != 4) {
            return null;
        }
        String kind = parts.get(n - 2);
        return kind.equals("document") || kind.equals("tree") ? parts.get(n - 1) : null;
    }

    /** The file or folder `path` in shared storage ({@link Storage#real}), or null if none. */
    static File existing(String path) {
        File real = Storage.real(path);
        return real != null && real.exists() ? real : null;
    }
}
