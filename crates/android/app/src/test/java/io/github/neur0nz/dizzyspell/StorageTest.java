package io.github.neur0nz.dizzyspell;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertNull;
import static org.junit.Assume.assumeTrue;

import org.junit.Test;

import java.io.File;
import java.util.Locale;

public class StorageTest {
    private static final String PRIMARY = "/storage/emulated/0";

    @Test
    public void anExtensionIsTheSameInEveryLanguage() {
        Locale own = Locale.getDefault();
        try {
            Locale.setDefault(Locale.forLanguageTag("tr"));
            assertEquals("heic", Storage.extension("IMG_1234.HEIC"));
        } finally {
            Locale.setDefault(own);
        }
        assertEquals("gz", Storage.extension("a.tar.gz"));
        assertEquals("", Storage.extension("README"));
    }

    @Test
    public void documentsAndPathsNameEachOther() {
        String[][] pairs = {
            {"primary:", PRIMARY},
            {"primary:Download/a:b", PRIMARY + "/Download/a:b"},
            {"1234-ABCD:", "/storage/1234-ABCD"},
            {"1234-ABCD:Music", "/storage/1234-ABCD/Music"},
        };
        for (String[] p : pairs) {
            assertEquals(p[1], Storage.pathOf(p[0], PRIMARY));
            assertEquals(p[0], Storage.idOf(p[1], PRIMARY));
        }
        assertNull(Storage.pathOf("Download", PRIMARY));
        for (String path : new String[] {
            "/data/data/app", "/storage", "/storage/", "/storage/emulated/10/x", "/storage/self/x",
        }) {
            assertNull(path, Storage.idOf(path, PRIMARY));
        }
    }

    /** What another app names is never this app's private files, however it is written. */
    @Test
    public void onlySharedStorageIsReal() {
        // Where a path has a drive, there is no /storage to look in.
        assumeTrue(File.separatorChar == '/');
        assertEquals("/storage/1234-ABCD/b", Storage.real("/storage/1234-ABCD/a/../b").getPath());
        for (String path : new String[] {
            null, "", "storage/x", "/storage", "/storagex/a", "/data/data/app/files/x",
            "/storage/../data/data/app/files/x", "/storage/emulated/0/../../../data/x",
        }) {
            assertNull(path, Storage.real(path));
        }
    }
}
