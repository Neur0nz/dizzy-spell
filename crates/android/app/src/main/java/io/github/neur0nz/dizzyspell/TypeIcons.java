package io.github.neur0nz.dizzyspell;

import android.content.Context;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.drawable.Drawable;
import android.os.Build;
import android.provider.DocumentsContract;
import android.util.Log;
import android.webkit.MimeTypeMap;

/**
 * The icons the phone itself shows for files, drawn to pixels for the window's rows
 * (crates/ui/src/fileicons.rs): each type's from the system (the Files app's own, from
 * Android 10), and an app package's own launcher icon. Each answer is {@code px * px} ARGB
 * pixels, or null where the system has none and the window keeps its own.
 */
final class TypeIcons {
    private static final String TAG = "dizzy-spell";

    private TypeIcons() {}

    /**
     * The icon of a type: a folder when {@code dir}, else a file with extension {@code ext}
     * (lowercase, no dot, empty for none). Null before Android 10, which has no such icons.
     */
    static int[] ofType(Context context, String ext, boolean dir, int px) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
            return null;
        }
        String mime = dir ? DocumentsContract.Document.MIME_TYPE_DIR
                : MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext);
        if (mime == null) {
            mime = "application/octet-stream";
        }
        try {
            Drawable d = context.getContentResolver().getTypeInfo(mime).getIcon()
                    .loadDrawable(context);
            return pixels(d, px);
        } catch (RuntimeException e) {
            Log.w(TAG, "type icon for " + mime + ": " + e);
            return null;
        }
    }

    /** An app package's own icon, read from the file without installing it. */
    static int[] ofPackage(Context context, String path, int px) {
        try {
            PackageManager pm = context.getPackageManager();
            PackageInfo info = pm.getPackageArchiveInfo(path, 0);
            ApplicationInfo app = info == null ? null : info.applicationInfo;
            if (app == null) {
                return null;
            }
            // Its resources are read from where these point.
            app.sourceDir = path;
            app.publicSourceDir = path;
            return pixels(app.loadIcon(pm), px);
        } catch (RuntimeException e) {
            Log.w(TAG, "package icon: " + e);
            return null;
        }
    }

    private static int[] pixels(Drawable d, int px) {
        if (d == null || px <= 0) {
            return null;
        }
        Bitmap b = Bitmap.createBitmap(px, px, Bitmap.Config.ARGB_8888);
        d.setBounds(0, 0, px, px);
        d.draw(new Canvas(b));
        int[] out = new int[px * px];
        b.getPixels(out, 0, px, 0, 0, px, px);
        b.recycle();
        return out;
    }
}
