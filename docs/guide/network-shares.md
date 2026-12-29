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
