# Lens data

`lensfun.xml.z` holds the lens database of the [lensfun project](https://github.com/lensfun/lensfun),
commit `87f8212fb2378b23f40b02cb9c826894970ebb3a`, by its contributors. Comments in the original name some of them:
JackDesBwa, ExpPhysU, ndu2, peter-hb-1955, fheinig, Spoilerhead, Ed Gomez and Julian Rowntree.

The original is licensed under the
[Creative Commons Attribution-ShareAlike 3.0 license](https://creativecommons.org/licenses/by-sa/3.0/).
This copy was changed for Latent: all files joined into one and compressed (zlib); comments, spaces and
names in languages other than English removed. The numbers are the same.

The changed copy is offered under the
[Creative Commons Attribution-ShareAlike 4.0 license](https://creativecommons.org/licenses/by-sa/4.0/).
Section 4(b) of version 3.0 allows a later version of the same license for adaptations. The original stays
under 3.0. Both licenses come without any warranty, and the contributors of lensfun don't endorse Latent.

Made by `tools/fetch-lensfun.ps1`.

# Film data

`films.json.z` is derived from [spektrafilm](https://github.com/andreavolpato/spektrafilm) by Andrea
Volpato, commit `3bb2c2d2801ff68b92019cf1dbcbb133d60832bc`: the measured sensitivities, dyes and curves of
16 films and 3 papers. Grain, blur and edges of each film were added from the data sheets of Kodak and Fujifilm, which
`tools/make-films.py` names.

The profiles are licensed under the
[Creative Commons Attribution-ShareAlike 4.0 license](https://creativecommons.org/licenses/by-sa/4.0/)
([with a foreword](https://github.com/andreavolpato/spektrafilm/blob/main/SPEKTRAFILM_LICENSE.txt)), and so
is this copy. Modified for Latent: joined into one file and compressed (zlib), numbers rounded to four digits,
gaps at both ends filled with the nearest value, and everything left out that Latent doesn't use.

Only this data is from there. The program of spektrafilm is GPL-3.0, and nothing of it is in Latent: `src/film.rs`
follows textbooks and the papers that it names. The names of films and papers belong to their makers, who have
nothing to do with Latent.

Made by `tools/make-films.py`.

# Fonts

`fonts/HankenGrotesk.ttf` is the font of the program, under the SIL Open Font License 1.1: `fonts/OFL.txt`.

`fonts/NotoSans.ttf` has the letters that Hanken Grotesk doesn't have: Greek with its ancient accents, Cyrillic, and
the rarer Latin ones. It is made from Noto Sans, version 2.015, by the
[Noto project](https://github.com/notofonts/latin-greek-cyrillic), Copyright 2022 The Noto Project Authors. The file is
`fonts/NotoSans/unhinted/slim-variable-ttf/NotoSans[wght].ttf` of
[notofonts.github.io](https://github.com/notofonts/notofonts.github.io), commit
`e0ddd89f2ace818daaa29029b6f19374b8ce4d77`, the same as in the
[release NotoSans-v2.015](https://github.com/notofonts/latin-greek-cyrillic/releases/tag/NotoSans-v2.015). It is under
the SIL Open Font License 1.1, too, and so is this copy: `fonts/NotoSans-OFL.txt`.

Changed for Latent: 1539 letters and accents are left of about 3000, which makes 303 kB out of 712 kB. Their shapes are
the same. The license only forbids to keep the name of a changed font if its authors reserved that name. Noto's
didn't, so it still has it. Noto is a trademark of Google LLC, which has nothing to do with Latent.

Made by `tools/make-letters.py`. `fonts/keys.ttf` was drawn for Latent, by `tools/make-keys.py`.

# How this fits with the license of Latent

Latent itself is under the GPL, version 3. The lens and film data aren't: each is a file of its own that
Latent only reads, stays under its own license above, and can be replaced by building Latent with another one. They are
put into the program as they are.

Both files are under CC BY-SA 4.0, and Creative Commons has
[declared version 3 of the GPL compatible](https://creativecommons.org/share-your-work/licensing-considerations/compatible-licenses/)
with that: what is adapted from such data may be part of a work under the GPL, version 3. That is only for this
version of the GPL, not for later ones, and it only goes in this direction. For CC BY-SA 3.0 there is no such statement.

Hanken Grotesk and Noto Sans in `fonts/` stay under the SIL Open Font License 1.1; `keys.ttf` was drawn for Latent.
