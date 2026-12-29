# Search syntax

The same in the window and the command line:

| Write | Finds |
|---|---|
| `report 2024` | names containing every word, in any order, ignoring case and accents |
| `"q 3"`, `!draft` | a phrase with spaces; names without a word |
| `ext:pdf`, `*.rs`, `*.tar.gz` | an extension |
| `rep*.txt`, `a?c` | whole names with wildcards |
| `*.pdf\|*.docx`, `report <draft\|final>` | either of several, grouped with `< >` |
| `file:`, `folder:`, `type:code\|doc\|image\|other\|folder\|app` | a kind |
| `size:>10mb`, `size:1k..2k` | a size range |
| `dm:today`, `dm:7d`, `dm:2024-05`, `dm:>2024-01` | modified recently, in, after or before (UTC) |
| `in:"C:\Some Path"` | beneath a folder |
| `in:docs`, `in:projects\app` | beneath every folder named `docs`, or every `app` folder inside a `projects` folder, wherever they are; on Windows a folder's shown name works too (`in:הורדות` for Downloads on a Hebrew Windows) |
| `docs\report`, `docs/report`, `docs/` | `report` in the name, beneath a folder with `docs` in its name (`\` on Windows only); everything beneath such folders |
| `content:budget`, `content:"net total"` | files whose text holds it: plain text, PDF, Word, Excel, PowerPoint and OpenDocument (in the window only) |
| `content: net total` | the same for all the words: files whose text holds "net" and "total" |
| `case:Report`, `ww:port` | a word with its case, or as a whole word |
| `startwith:rep`, `endwith:.txt`, `regex:^\d{4}-` | how the name starts or ends, or a regular expression |
| `path:docs/*.pdf` | a pattern tested on the whole path |
| `dc:7d` | created: kept in the index unless Settings turns it off |
| `da:today`, `owner:alice`, `attrib:h` | last opened, owner, hidden or read-only: once Settings keeps them in the index |
| `ps:`, `ps:chrome`, `kill:chrome` | what is running, in place of files: at the start of the search, in the window only (`proc:` is the same as `ps:`) |
| `settings:`, `settings:sound` | [pages of the system's settings](system-settings.md), in place of files: at the start of the search, in the window only |
| `using:"/a/file.txt"` | what has that file open, in the window only; the file's menu writes it |
| `accents: résumé`, `noaccents: resume` | make accents count for this search, or not |
