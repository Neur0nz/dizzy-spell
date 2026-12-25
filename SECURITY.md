# Security policy

Dizzy Spell reads file names, sizes and times across your disks and network shares, keeps an
index of them on disk, and can open files. A bug that lets something it reads (a crafted file
name, a saved index, a share's replies) crash it, run code, or leak paths to somewhere else is a
security bug.

## Reporting a vulnerability

Please do not open a public issue. Report it privately through GitHub's
[private vulnerability reporting](../../security/advisories/new) (Security tab > Report a
vulnerability). Include what you ran, on which system, and what happened; a file tree or saved
index that triggers it helps most.

You should get an answer within a week. Once a fix is released, the advisory is published with
credit to you unless you ask otherwise.

## Supported versions

Only the latest release gets security fixes.
