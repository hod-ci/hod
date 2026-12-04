# Brand images

Images that live outside the repo's pages, uploaded by hand. The mark itself is
`docs/content/public/mark-light.svg` and `mark-dark.svg`; these images are made
from it.

| File | Where it goes |
|---|---|
| `avatar-500.png` | The hod-ci organization's picture: org Settings → Profile picture |
| `social-1280x640.png` | hod-ci/hod's link preview: repo Settings → Social preview |

## How the mark was made

1. GPT Image 2.6 Sunburst (via OpenRouter) drew sheets of variations. The
   brief: an open V trough on a pole, loaded with whole bricks tilted 45° in
   steps, in brush and ink.
2. The chosen sheet cell was traced to SVG with vtracer, ink and bricks
   separately, into a 100 × 100 viewBox.
3. The avatar and social preview were laid out in FigCraft, around the
   traced mark, with three courses of bricks from
   `docs/theme/illustrations/draw.py` along the bottom.

The UI's `ui/src/components/Mark.tsx`, both favicons and the hod in
`docs/theme/illustrations/install.svg` all use the same paths. To change the
mark, change `mark-light.svg` and `mark-dark.svg`, copy the paths into the
others, and re-run `python3 docs/theme/illustrations/draw.py`.
