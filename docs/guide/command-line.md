# The command line

```
dizzy                          # search as you type
dizzy report 2024              # names containing both words
dizzy -l -s size --desc ext:iso    # the biggest .iso files, with sizes and times
dizzy -c folder: node_modules  # how many node_modules folders
```

`dizzy` searches the folders the window indexes unless you name others with `-r <folder>`. It
answers from the index the window saved for the same folders, without disturbing the window, and
walks the folders itself when nothing is saved. `dizzy --help` lists every option.

## Searching in the terminal

`dizzy` alone searches as you type, and `dizzy -i report` does so starting from a word. Enter opens the selected file, Alt+E opens it in your editor (`$VISUAL` or `$EDITOR`), Alt+R shows
it in the file manager, Alt+C copies its path and Alt+G closes `dizzy` and leaves the shell in its
folder (after `dizzy init --install`, below). Ctrl+K lists everything that can be done with it,
Ctrl+F filters and Alt+O changes the order. In a terminal of 100 columns or more a preview shows
what the file holds, documents included: Alt+P hides it, Alt+Up and Alt+Down scroll it. Tab takes
the suggestion, F5 reads the folders again, and Esc clears the words, then quits. Where a command
takes the output, Enter prints the path instead: `vim "$(dizzy)"`.

<img alt="dizzy in a terminal: re typed, twelve matching files on the left and the text of the selected one on the right" src="../images/terminal.png" width="1240">

## Jumping to folders

`dz` jumps to folders the way zoxide does. `dizzy init --install` adds the jump command to your
shells (PowerShell, bash, zsh, fish); in a new terminal, `dz proj` jumps to the folder you use
most that matches `proj`, and `dzi proj` lists the matches and asks which. When your history
knows no match, `dz` takes a matching folder from the index, or the folder of a matching file.
While Dizzy Spell is running, in the tray too, `dz` asks it, so a folder made a moment ago is found
as well. Otherwise it reads the saved index itself.
`dizzy init --uninstall` takes it out again, and `dizzy init bash` (or `zsh`, `fish`,
`powershell`) prints the code to add by hand; `--cmd <name>` picks another name, such as `z`.
`dizzy import zoxide` or `dizzy import recent` brings in your existing history.
