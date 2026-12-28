# Search inside files

`content:budget` reads the files that match the rest of the search and lists those whose text holds
the word. The preview of a file found this way (Ctrl+I) opens at the first match, with every match
marked: in text, code, Markdown, documents, spreadsheets and PDFs.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/inside-dark.png">
  <img alt="content:budget typed: six files with the line that holds the word, and the text of the first one beside them" src="../images/inside-light.png" width="1240">
</picture>

Settings > Inside files keeps folders ready for this: their files are read ahead in the background,
and the ones that hold your words show under the names as you type. Turn on Documents, a share, or
any folder you add (its right-click menu does it too), and choose the types and the folders in it to
leave out. Only which words each file holds is kept, not its text: under 2% of the documents' size,
encrypted on Windows.

## In the previewed file

F3, or the magnifier beside the file's name, opens a line over the preview to find words in it. It
counts the matches, marks them all and puts a ring round the current one. Enter or F3 goes to the
next, Shift+Enter or Shift+F3 to the one before, and Esc closes the line. It stays open as you move
through the results, so the same words can be looked for in one file after another; over a file
found with `content:` it starts with those words.

- It works in text, code, Markdown, Word files, slides, spreadsheets and PDFs. Text files and PDFs
  are looked through whole, but for what is past the 2,000 characters shown of a line; of the
  others, as much as the preview shows, and of a workbook the sheet on show. Scanned pages have no text to find.
- A folder's preview has **Search inside its files** instead, which starts a `content:` search of
  that folder.

## Copy from the previewed file

Drag over the text of a preview to select it, and Ctrl+C copies it. A double click selects a word, a
third click the line or paragraph, and Shift with a click goes on to there. Dragging past the edge
scrolls. It works with a mouse in text, code, Markdown, Word files, slides, PDFs and spreadsheets.
With nothing selected Ctrl+C copies the file's path.

A text file is copied as it is: with its tabs, its line ends and all of a line that the preview
shows cut.
From Markdown and documents it is the words alone, a line for each paragraph, with tabs between the
cells of a Word file's table. From a PDF each line on the page is one; a scan without a text layer has
nothing to select.

In a spreadsheet a click selects a cell and a drag a block of them, which pastes into Excel, Google
Sheets or a text as a table. A number is copied as it shows, a formula as its result, and a
very long text in a cell only as far as the preview reads it (about 1,000 letters).

## Scanned pages

A PDF from a scanner holds pictures of pages, with no text to search. With **Read scanned pages** on
(Settings > Inside files, off at first), Dizzy Spell reads those pages with
[Tesseract](https://github.com/tesseract-ocr/tesseract) in the folders you keep, and finds such a
PDF by the words on them, marked "On a scanned page". It works on this device and sends nothing
anywhere, in the background after all other files, at about a second a page.

- Choose the languages your documents are in. It starts with those of your keyboards. After a change
  the pages are read again. Each is
  downloaded once, from GitHub, 0.4 to 8 MB. With no internet, put its file (the folder and names are in
  [the design notes](../design/search-inside-files.md#scanned-pages)) in place by hand.
- A few misread words are normal: on clean test pages it got 97 to 99% of the words right, and
  a poor scan does worse.
- Not read: photos and screenshots, pages lying on their side, pages past the first 300 of a file, and
  Chinese, Japanese and Thai.

Hebrew is read with [heb_rivok](https://github.com/RivoksLab/tesseract-heb-rivok) by Rivok Labs
(CC BY-SA 4.0).
