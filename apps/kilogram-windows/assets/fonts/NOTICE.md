# Embedded fallback fonts

Kilogram embeds the following unmodified font files in its desktop executable.
It does not install system fonts, fetch fonts at runtime or require an external
font directory. The font portions remain under SIL Open Font License 1.1;
Kilogram's application license does not replace these font licenses.

- **Noto Sans CJK SC Regular 2.004** — © 2014-2021 Adobe
  (http://www.adobe.com/). Source: [Noto CJK Sans2.004](https://github.com/notofonts/noto-cjk/releases/tag/Sans2.004).
  Copyright notice is also retained in the original font metadata. License:
  [OFL-CJK.txt](OFL-CJK.txt).
- **Noto Emoji 3.002** — Copyright 2013 Google LLC. Source distributor:
  [Google Fonts](https://github.com/google/fonts/tree/8b0a1d0f5983c89bc2b93f1b5fb55f9e252744b5/ofl/notoemoji).
  License: [OFL-Emoji.txt](OFL-Emoji.txt).

Exact upstream commits, original internal font versions, byte sizes and SHA256
digests are recorded in [provenance.json](provenance.json). No outlines, character
maps, internal names or other font bytes were changed or subset by Kilogram.
The original reserved-name/copyright metadata is retained. The existing egui
fonts remain first in their original order; these two fonts are fallbacks.

The qualified subset is mixed Cyrillic/Latin, common CJK characters in the
Simplified-Chinese glyph style, combining accents and basic monochrome emoji.
The renderer has no OpenType complex shaping/emoji-ligature engine: ZWJ emoji
are separate component glyphs, and variation selectors do not select a color
emoji presentation. This is not a claim of all-Unicode or all-emoji coverage.
