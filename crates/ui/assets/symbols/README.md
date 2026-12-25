# Material Symbols

The menu and button icons are Google's [Material Symbols](https://fonts.google.com/icons),
Rounded style, weight 400, grade 0, 24px, copied unchanged from
<https://github.com/google/material-design-icons>: outlined ones from
`symbols/web/<name>/materialsymbolsrounded/<name>_24px.svg`, and the filled ones our own file
icons use (`<name>_fill1.svg` here) from `.../<name>_fill1_24px.svg`.

They are licensed under the Apache License, Version 2.0, the same text as `LICENSE-APACHE`
at the top of this repository. Copyright Google LLC.

`crates/ui/src/icons.rs` reads the path out of each file and fills it with the theme's colour.
To add one, fetch its file from the path above with the same name.
