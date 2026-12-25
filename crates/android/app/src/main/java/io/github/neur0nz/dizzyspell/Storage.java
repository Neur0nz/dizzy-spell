package io.github.neur0nz.dizzyspell;

import android.Manifest;
import android.content.Context;
import android.content.pm.PackageManager;
import android.net.Uri;
import android.os.Build;
import android.os.Environment;
import android.webkit.MimeTypeMap;

import androidx.core.content.FileProvider;

import java.io.File;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.util.Locale;

/**
 * Shared storage (/storage/emulated/0, an SD card's /storage/1234-ABCD): whether the app may
 * read it, which paths are in it, and what the system's own provider calls them.
 */
final class Storage {
    /** The system's provider of shared storage, whose documents the Files app shows. */
    static final String PROVIDER = "com.android.externalstorage.documents";

    private Storage() {}

    /**
     * Whether the app may read every file in shared storage, which the index needs: "All
     * files access" from Android 11, the storage permission before.
     */
    static boolean allowed(Context context) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            return Environment.isExternalStorageManager();
        }
        return context.checkSelfPermission(Manifest.permission.READ_EXTERNAL_STORAGE)
                == PackageManager.PERMISSION_GRANTED;
    }

    /** The phone's own shared storage, links resolved: /storage/emulated/0. */
    static String primary() {
        return canonical(Environment.getExternalStorageDirectory());
    }

    /** `file`'s path with links (/sdcard) resolved, or as it is when that fails. */
    static String canonical(File file) {
        try {
            return file.getCanonicalPath();
        } catch (IOException e) {
            return file.getAbsolutePath();
        }
    }

    /**
     * The app's link to `file` for another app to read. Fails with words for the person where
     * there is none.
     */
    static Uri link(Context context, File file) throws FileNotFoundException {
        if (!file.isFile()) {
            throw new FileNotFoundException(file.getPath() + " is not a file on this phone");
        }
        return FileProvider.getUriForFile(context, context.getPackageName() + ".files", file);
    }

    /**
     * `path` with links and ".." resolved, or null when that is not in shared storage: another
     * app may name any path, this app's private files too. What is there may be gone.
     */
    static File real(String path) {
        if (path == null || !path.startsWith("/")) {
            return null;
        }
        try {
            File real = new File(path).getCanonicalFile();
            return inside(real.getPath()) ? real : null;
        } catch (IOException e) {
            return null;
        }
    }

    /** Whether `path`, its links resolved, is in shared storage. */
    static boolean inside(String path) {
        return path.startsWith("/storage/");
    }

    /**
     * The path of the provider's document `id`, or null: "primary:Download" is
     * /storage/emulated/0/Download, "1234-ABCD:Music" is /storage/1234-ABCD/Music (an SD card).
     * `primary` is {@link #primary}.
     */
    static String pathOf(String id, String primary) {
        int colon = id.indexOf(':');
        if (colon < 0) {
            return null;
        }
        String volume = id.substring(0, colon);
        String rest = id.substring(colon + 1);
        String base = volume.equals("primary") ? primary : "/storage/" + volume;
        return rest.isEmpty() ? base : base + "/" + rest;
    }

    /**
     * The provider's document id of `path`, its links resolved: the reverse of
     * {@link #pathOf}. Null outside shared storage.
     */
    static String idOf(String path, String primary) {
        if (path.equals(primary)) {
            return "primary:";
        }
        if (path.startsWith(primary + "/")) {
            return "primary:" + path.substring(primary.length() + 1);
        }
        if (!inside(path)) {
            return null;
        }
        String rest = path.substring("/storage/".length());
        int slash = rest.indexOf('/');
        String volume = slash < 0 ? rest : rest.substring(0, slash);
        if (volume.isEmpty() || volume.equals("emulated") || volume.equals("self")) {
            return null;
        }
        return volume + ":" + (slash < 0 ? "" : rest.substring(slash + 1));
    }

    /** The MIME type of the file `name`, or `unknown`. */
    static String mimeOf(String name, String unknown) {
        String type = MimeTypeMap.getSingleton().getMimeTypeFromExtension(extension(name));
        return type == null ? unknown : type;
    }

    /** The extension of the file `name` in lower case, empty for none. */
    static String extension(String name) {
        int dot = name.lastIndexOf('.');
        // Not the phone's own rules: Turkish has "HEIC" become "heıc".
        return dot < 0 ? "" : name.substring(dot + 1).toLowerCase(Locale.ROOT);
    }
}
