# Disk space

Ctrl+Shift+D, the tray icon's menu, or `dizzy-spell --disk-space` opens a window that shows what
takes up the room in the folders the index covers: a map with one box per file, coloured by type, a
list to open folder by folder, the largest files, and totals by type. Its search bar is the main
window's and weighs only what it matches, such as `ext:iso` or `dm:<2024-01`. Right-click a folder
in any results list for "Show disk space".

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/disk-dark.png">
  <img alt="The disk space window: a map of a home folder with one box per file, coloured by type, over a list of its folders" src="../images/disk-light.png" width="1240">
</picture>

- **Delete deletes nothing yet.** It sets the selected file or folder aside, in a list to look over
  and then move to the Recycle Bin (Trash on Linux) in one go. What changed meanwhile stays, and
  anything the bin would not hold is asked about first.
- **"Clean up" lists what can likely go**, by why. Usually safe: build output, the caches of package
  managers, `node_modules` beside a lock file, and old temporary files. To check first: old
  installers in Downloads, crash dumps and large logs, and, once asked to look, large files whose
  contents are the same as another's. Nothing in a cloud service's folder that the app knows of is
  suggested.
- **Skipped folders count too.** What searches skip in your folders, such as `node_modules` and
  `.git`, is added up in the background when the window opens, at most once a day.
- **"Measure the rest"** adds up what lies outside the indexed folders, for its size only: it shows
  in the map and the lists, is not searched and cannot be set aside. It is measured again when the
  window opens, at most once a day, and the window says how old it is.
- **On Windows**, files that OneDrive or another cloud service keeps online only take up no space, so
  they are left out of the sizes, with a line that says how much they are. With Settings >
  Background work > "Use administrator access" on, measuring reads the drive's own list of files,
  which also counts the folders only an administrator can open: each shows how much is in it, and
  nothing of what that is. Windows asks you for it each time, so the app does not repeat such a
  measure by itself. When you choose other folders to index or bring something back from the bin, it
  measures without those rights, and what it cannot open is missing again until you measure once
  more.
