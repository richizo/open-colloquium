# Open Colloquium — Brand assets

## Concept

The Open Stoa: a split pediment and three equal pillars represent an open forum,
independent investigators, and deliberation among peers. A restrained classical
wordmark balances the geometric emblem. This is a contemporary identity, not a
reproduction of a historical artifact.

## Palette

- Stoic ink: `#203B35` — primary brand color.
- Parchment: `#F8F5EE` — warm, neutral background or reversed mark.
- Bronze: `#AA7946` — optional decorative accent, not small body text.

## Usage

- `logo/`: horizontal and stacked lockups. Light variants are for light backgrounds;
  dark variants are for dark backgrounds. Black and white versions are provided.
  SVG files have outlined lettering and need no external fonts.
- `icon/`: standalone marks, app tiles, and a maskable Android asset.
- `favicon/`: SVG, PNG, multi-resolution ICO, and Apple touch icon.
- `site.webmanifest`: example web app manifest.
- `web/head.html`: example HTML head markup.

Use the SVG logo for the website header. The standalone mark is preferred at tiny
sizes. Preserve the aspect ratio, keep clear space around the symbol, and avoid
shadows, outlines, or gradients. The favicon has been optimized for small sizes.
Copy the asset directories and manifest to the site's public root and adjust
paths if hosted under a subpath (for example, GitHub Pages project sites).

The logo lettering is based on Playfair Display. It is converted to outlines;
no font files are distributed. The editable vector assets are included.
