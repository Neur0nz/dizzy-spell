package io.github.neur0nz.dizzyspell;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertNull;

import org.junit.Test;

import java.util.Arrays;
import java.util.Collections;

/** What the text and links of other apps' intents are read as. */
public class IntentTextTest {
    @Test
    public void sharedTextIsOneLineOfTheQuery() {
        assertEquals("two words", AskActivity.oneLine("\n \r\n  two \t words \nmore"));
        assertEquals("", AskActivity.oneLine(" \n"));
        String word = String.join("", Collections.nCopies(150, "a"));
        assertEquals("cut between words", word, AskActivity.oneLine(word + " " + word));
        assertEquals("a word too long is cut", 200, AskActivity.oneLine(word + word).length());
    }

    @Test
    public void aLinkNamesItsLastDocument() {
        assertEquals("primary:a", id("document", "primary:a"));
        assertEquals("primary:a", id("tree", "primary:a"));
        assertEquals("primary:a/b", id("tree", "primary:a", "document", "primary:a/b"));
        assertNull(id("root", "primary"));
        assertNull(id("document"));
        assertNull(id("tree", "primary:a", "document", "primary:a", "children"));
    }

    private static String id(String... parts) {
        return Place.documentId(Arrays.asList(parts));
    }
}
