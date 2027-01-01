# Network shares

A share is indexed only if you choose it, whole or just some folders inside it, in Settings >
Folders. Its folders are listed many at a time, so a slow link costs far less. A share that is
offline keeps its entries in the index and is picked up again when it comes back. Shares are read
again on a schedule you set: never, every 6 hours, daily or weekly.

When Dizzy Spell starts, it checks your shares for changes once your own drives are done, and reads
only the folders that changed. Sometimes it has to read a share in full, for instance when the
settings changed or the last full reading was over two weeks ago. The status panel says when it
does, and why. On Windows, shares are not checked at all if Dizzy Spell was closed for less than 5
minutes: a file that another computer changed in that time shows up at the next scheduled reading,
or once its folder changes again.

On Windows, "Fast share listing" uses Dizzy Spell's own network client. When a NAS drops it, stops
answering it or refuses what it asks, Windows' own client takes over for a while by itself.

## Several computers on one share

Reading a large share takes minutes, and every computer that indexes it has to do so. With "Share
listings with your other computers" on (Settings > Folders > Network shares, or
`share_listings = true` in `indexing.conf`), one of them reads it and the others take its list:

- A computer that indexes the share for the first time starts from the last list, so its search
  works at once, and then asks for a newer one.
- A computer that is about to read the share again asks the one that wrote the list, which answers
  within a minute if it is on and running Dizzy Spell, and mostly within seconds. If nobody
  answers, the computer that asked reads the share itself, and the others take its list from then
  on.

Each computer still keeps an index of its own, so search stays as fast and works while the share is
offline. The status panel says when a share was taken from another computer's list.

It is off until you turn it on, at each computer. **The list is a file on the share, so anyone who
can open the share can read the names, sizes and dates of everything you can see there**, also in
folders they cannot open themselves. It is in the hidden folder `.dizzy-spell-shared`. The computer
that wrote it takes it away when you turn the setting off there or stop indexing the share, or, if
the share is out of reach then, when Dizzy Spell next starts with the share there. You need to be
allowed to write on the share. Where you can only read, another computer's list still gives you the
first index, and after that your computer reads the share itself.

Computers share a list only when theirs would be the same: both on Windows or both on Linux, with
the same names left out, the same switches under "Leave out" and the same extra attributes. The
folders you chose may differ. With the owner indexed, or with folders you cannot open left out, a
computer reads the share itself. With the tiny memory profile it uses others' lists and writes none.
